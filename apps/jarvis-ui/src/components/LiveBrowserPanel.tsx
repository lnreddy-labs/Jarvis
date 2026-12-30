import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { emitToast } from "../lib/toast";
import {
  browserActions,
  selectThreadBrowserView,
  useBrowserStore,
} from "../state/browserStore";
import { useNavigationStore } from "../state/navigationStore";
import type { BrowserDevToolsDrawerTab, BrowserTabScope } from "../types/jarvis";
import { BrowserBanners } from "./browser/BrowserBanners";
import { BrowserDevToolsDrawer } from "./browser/BrowserDevToolsDrawer";
import { BrowserOmniBar } from "./browser/BrowserOmniBar";
import { BrowserTabStrip } from "./browser/BrowserTabStrip";
import { BrowserViewport } from "./browser/BrowserViewport";
import type {
  BrowserWsState,
  ConsoleEntry,
  InspectedElement,
  LiveBrowserPanelProps,
  NetworkEntry,
  ViewportPresetId,
} from "./browser/types";
import { useBrowserCdp } from "./browser/useBrowserCdp";
import { useBrowserTabs } from "./browser/useBrowserTabs";
import {
  computeHighlightOverlayStyle,
  formatConsoleErrorsPrompt,
  formatFailedNetworkPrompt,
  formatPickedElementPrompt,
} from "./browser/utils";
import "./LiveBrowserPanel.css";

export type { LiveBrowserPanelProps };

export const LiveBrowserPanel: React.FC<LiveBrowserPanelProps> = ({
  threadId = null,
  threadTitle = null,
  threads = [],
  preferredTabId = null,
  onActiveTabChange,
  drawerTab: controlledDrawerTab,
  onDrawerTabChange,
  tabScope: controlledTabScope,
  onTabScopeChange,
  onSelectThread,
  embeddedInWorkbench = false,
  capturedScreenshots,
  onSendToChat,
  onAttachScreenshotToChat,
  onOpenLightbox,
  isMaximized = false,
  onToggleMaximize,
  onClose,
}) => {
  const browser = useBrowserStore();
  const rightPanelByThread = useNavigationStore((s) => s.rightPanelByThread);
  const rightPanelTab = useNavigationStore((s) => s.rightPanelTab);

  const threadView = useMemo(
    () =>
      selectThreadBrowserView(
        browser,
        { rightPanelByThread, rightPanelTab },
        threadId
      ),
    [browser, rightPanelByThread, rightPanelTab, threadId]
  );

  const status = browser.status;
  const isThreadIsolated = threadView.isThreadIsolated;

  const [activeTabId, setActiveTabId] = useState<string | null>(preferredTabId ?? null);
  const [urlInput, setUrlInput] = useState("");
  const [emptyUrlInput, setEmptyUrlInput] = useState("");
  const [urlFocused, setUrlFocused] = useState(false);
  const urlFocusedRef = useRef(false);
  const [starting, setStarting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [copiedFlag, setCopiedFlag] = useState<"url" | "selector" | null>(null);
  const [handoffNote, setHandoffNote] = useState("");
  const [showDrivingPrompt, setShowDrivingPrompt] = useState(false);
  const [menuOpen, setMenuOpen] = useState(false);

  // Live screencast & viewport emulation state
  const [wsState, setWsState] = useState<BrowserWsState>("idle");
  const [wsReconnectNonce, setWsReconnectNonce] = useState(0);
  const [frameSrc, setFrameSrc] = useState<string | null>(null);
  const [viewportDims, setViewportDims] = useState<{ width: number; height: number }>({
    width: 1280,
    height: 800,
  });
  const [viewportFocused, setViewportFocused] = useState(false);
  const [presetId, setPresetId] = useState<ViewportPresetId>("fit");
  const [rotated, setRotated] = useState(false);
  const [customW, setCustomW] = useState("1024");
  const [customH, setCustomH] = useState("768");
  const [isMobileEmulated, setIsMobileEmulated] = useState(false);

  // Element Picker & DevTools Drawer state
  const [pickMode, setPickMode] = useState(false);
  const [hoverElement, setHoverElement] = useState<InspectedElement | null>(null);
  const [pickedElement, setPickedElement] = useState<InspectedElement | null>(null);
  const [elementNote, setElementNote] = useState("");
  const [consoleLogs, setConsoleLogs] = useState<ConsoleEntry[]>([]);
  const [consoleFilter, setConsoleFilter] = useState<"all" | "error" | "warn">("all");
  const [networkEntries, setNetworkEntries] = useState<NetworkEntry[]>([]);
  const [networkFilter, setNetworkFilter] = useState<"all" | "xhr" | "failed">("all");

  const [localDrawerTab, setLocalDrawerTab] = useState<BrowserDevToolsDrawerTab>("none");
  const drawerTab = controlledDrawerTab ?? localDrawerTab;
  const setDrawerTab = useCallback(
    (
      next:
        | BrowserDevToolsDrawerTab
        | ((prev: BrowserDevToolsDrawerTab) => BrowserDevToolsDrawerTab)
    ) => {
      const resolved = typeof next === "function" ? next(drawerTab) : next;
      if (onDrawerTabChange) onDrawerTabChange(resolved);
      else setLocalDrawerTab(resolved);
    },
    [drawerTab, onDrawerTabChange]
  );

  const [localTabScope, setLocalTabScope] = useState<BrowserTabScope>("thread");
  const tabScope = controlledTabScope ?? localTabScope;
  const setTabScope = useCallback(
    (next: BrowserTabScope) => {
      if (onTabScopeChange) onTabScopeChange(next);
      else setLocalTabScope(next);
    },
    [onTabScopeChange]
  );

  const imgRef = useRef<HTMLImageElement>(null);
  const viewportRef = useRef<HTMLDivElement>(null);
  const menuWrapRef = useRef<HTMLDivElement>(null);
  const activeTabUrlRef = useRef<string>("");
  const drivingPromptTimerRef = useRef<number | null>(null);
  const snapIntentRef = useRef<"chat" | "lightbox">("chat");
  const threadIdRef = useRef<string | null>(threadId);
  threadIdRef.current = threadId;
  const onAttachScreenshotRef = useRef(onAttachScreenshotToChat);
  onAttachScreenshotRef.current = onAttachScreenshotToChat;

  const sendWsProxyRef = useRef<(payload: Record<string, unknown>) => void>(() => {});
  const closeWsProxyRef = useRef<() => void>(() => {});

  const refreshStatus = useCallback(async () => {
    await browserActions.refreshStatus();
  }, []);

  useEffect(() => {
    urlFocusedRef.current = urlFocused;
  }, [urlFocused]);

  useEffect(() => {
    void refreshStatus();
  }, [refreshStatus]);

  useEffect(() => {
    return () => {
      if (drivingPromptTimerRef.current !== null) {
        window.clearTimeout(drivingPromptTimerRef.current);
      }
    };
  }, []);

  // Close overflow menu on outside click or Escape
  useEffect(() => {
    if (!menuOpen) return;
    const handlePointerDown = (e: MouseEvent) => {
      if (menuWrapRef.current && !menuWrapRef.current.contains(e.target as Node)) {
        setMenuOpen(false);
      }
    };
    const handleKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setMenuOpen(false);
    };
    window.addEventListener("mousedown", handlePointerDown);
    window.addEventListener("keydown", handleKey);
    return () => {
      window.removeEventListener("mousedown", handlePointerDown);
      window.removeEventListener("keydown", handleKey);
    };
  }, [menuOpen]);

  const tabs = useBrowserTabs({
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
    sendWs: (payload) => sendWsProxyRef.current(payload),
    closeWs: () => closeWsProxyRef.current(),
  });

  useEffect(() => {
    if (!tabs.isAgentActivelyDriving && showDrivingPrompt) {
      setShowDrivingPrompt(false);
    }
  }, [tabs.isAgentActivelyDriving, showDrivingPrompt]);

  const triggerDrivingPrompt = useCallback(() => {
    setShowDrivingPrompt(true);
    if (drivingPromptTimerRef.current !== null) {
      window.clearTimeout(drivingPromptTimerRef.current);
    }
    drivingPromptTimerRef.current = window.setTimeout(() => {
      drivingPromptTimerRef.current = null;
      setShowDrivingPrompt(false);
    }, 5000);
  }, []);

  const cdp = useBrowserCdp({
    running: Boolean(status?.running),
    activeTabId,
    wsState,
    setWsState,
    wsReconnectNonce,
    setWsReconnectNonce,
    isMaximized,
    presetId,
    rotated,
    customW,
    customH,
    viewportDims,
    setViewportDims,
    setIsMobileEmulated,
    setFrameSrc,
    setError,
    setUrlInput,
    urlFocusedRef,
    activeTabUrlRef,
    threadIdRef,
    snapIntentRef,
    onAttachScreenshotRef,
    onOpenLightbox,
    refreshStatus,
    pickMode,
    setPickMode,
    setHoverElement,
    setPickedElement,
    setElementNote,
    setConsoleLogs,
    setNetworkEntries,
    isAgentActivelyDriving: tabs.isAgentActivelyDriving,
    triggerDrivingPrompt,
    viewportRef,
    imgRef,
  });

  sendWsProxyRef.current = cdp.sendWs;
  closeWsProxyRef.current = cdp.closeWs;

  const handleManualReconnect = () => {
    cdp.resetRetries();
    setError(null);
    void refreshStatus();
    setWsReconnectNonce((n) => n + 1);
  };

  const handleToggleIsolation = () => {
    if (!threadId || browser.isolationBusy) return;
    void browserActions.setThreadIsolation(threadId, !isThreadIsolated);
  };

  const handleTakeControl = async () => {
    setShowDrivingPrompt(false);
    await browserActions.takeControl(undefined, {
      url:
        tabs.activeTab?.url && tabs.activeTab.url !== "about:blank"
          ? tabs.activeTab.url
          : undefined,
      threadId: tabs.effectiveControlThreadId ?? undefined,
      tabId: activeTabId ?? undefined,
    });
    viewportRef.current?.focus();
  };

  const handleHandBackSubmit = async (e?: React.FormEvent) => {
    e?.preventDefault();
    const note = handoffNote.trim();
    const res = await browserActions.handBack(note || undefined, {
      threadId: tabs.activeViewHandoff?.thread_id ?? tabs.effectiveControlThreadId ?? undefined,
      tabId: tabs.activeViewHandoff?.tab_id ?? activeTabId ?? undefined,
    });
    if (res) setHandoffNote("");
  };

  const handleSnapToChat = () => {
    if (wsState !== "live") return;
    snapIntentRef.current = "chat";
    cdp.sendWs({ type: "snapshot" });
  };

  const handlePresetChange = (nextId: ViewportPresetId) => {
    setPresetId(nextId);
    setRotated(false);
    if (nextId !== "custom") cdp.applyViewportToCdp(nextId, false);
    else cdp.applyViewportToCdp("custom", false, customW, customH);
  };

  const handleRotate = () => {
    if (presetId === "fit") return;
    if (presetId === "custom") {
      setCustomW(customH);
      setCustomH(customW);
      cdp.applyViewportToCdp("custom", false, customH, customW);
      return;
    }
    const nextRot = !rotated;
    setRotated(nextRot);
    cdp.applyViewportToCdp(presetId, nextRot);
  };

  const handleCopyText = (kind: "url" | "selector", text: string) => {
    if (!text) return;
    void navigator.clipboard.writeText(text);
    setCopiedFlag(kind);
    if (kind === "url") emitToast({ kind: "ok", title: "URL copied to clipboard" });
    window.setTimeout(() => setCopiedFlag((c) => (c === kind ? null : c)), 1400);
  };

  const currentUrl = tabs.activeTab?.url || urlInput;
  const activeUrlNormalized = tabs.activeTab?.url === "about:blank" ? "" : tabs.activeTab?.url || "";
  const isUrlDirty =
    urlInput.trim().length > 0 &&
    (!status?.running || urlInput.trim() !== activeUrlNormalized.trim());

  const activeHighlight = pickMode ? hoverElement : pickedElement;
  const overlayStyle = computeHighlightOverlayStyle(
    activeHighlight,
    viewportRef.current,
    imgRef.current,
    viewportDims
  );

  const errorCount = consoleLogs.filter((l) => l.level === "error").length;
  const warnCount = consoleLogs.filter((l) => l.level === "warn").length;
  const failedNetCount = networkEntries.filter((n) => n.failed).length;
  const hasMenuErrorDot = errorCount > 0 || failedNetCount > 0;
  const hasMenuWarnDot = !hasMenuErrorDot && warnCount > 0;

  const filteredConsole = useMemo(() => {
    if (consoleFilter === "error") return consoleLogs.filter((l) => l.level === "error");
    if (consoleFilter === "warn") {
      return consoleLogs.filter((l) => l.level === "warn" || l.level === "error");
    }
    return consoleLogs;
  }, [consoleLogs, consoleFilter]);

  const filteredNetwork = useMemo(() => {
    if (networkFilter === "failed") return networkEntries.filter((n) => n.failed);
    if (networkFilter === "xhr") {
      return networkEntries.filter((n) => ["XHR", "Fetch"].includes(n.resourceType));
    }
    return networkEntries;
  }, [networkEntries, networkFilter]);

  const allCaptures = useMemo(
    () => [...threadView.localSnapshots, ...capturedScreenshots],
    [threadView.localSnapshots, capturedScreenshots]
  );

  const handleSendPickedElement = (e?: React.FormEvent) => {
    e?.preventDefault();
    if (!pickedElement) return;
    onSendToChat(
      formatPickedElementPrompt(
        pickedElement,
        elementNote,
        currentUrl,
        viewportDims,
        isMobileEmulated
      )
    );
    setPickedElement(null);
    setElementNote("");
  };

  const handleSendConsoleErrors = () => {
    const prompt = formatConsoleErrorsPrompt(consoleLogs, currentUrl);
    if (prompt) onSendToChat(prompt);
  };

  const handleSendFailedNetwork = () => {
    const prompt = formatFailedNetworkPrompt(networkEntries, currentUrl);
    if (prompt) onSendToChat(prompt);
  };

  return (
    <div className="lb-panel">
      {/* Row 1: Compact Thread-Aware Tab Strip + Session Isolation Toggle + Live Control Pill */}
      {status?.running && (
        <BrowserTabStrip
          visibleTabs={tabs.visibleTabs}
          totalTabCount={tabs.allTabs.length}
          threadTabCount={tabs.threadTabs.length}
          hasOtherTabs={tabs.hasOtherTabs}
          tabScope={tabScope}
          onTabScopeChange={setTabScope}
          activeTabId={activeTabId}
          threadId={threadId}
          threadTitleById={tabs.threadTitleById}
          tabControlOwners={browser.tabControlOwners}
          wsState={wsState}
          headed={Boolean(status.headed)}
          isHumanInControl={tabs.isHumanInControl}
          isAgentActivelyDriving={tabs.isAgentActivelyDriving}
          drivingOtherThreadTitle={tabs.drivingOtherThreadTitle}
          activeDriverName={tabs.activeDriverName}
          hudLabel={tabs.hudLabel}
          viewportDims={viewportDims}
          controlBusy={browser.controlBusy}
          isThreadIsolated={isThreadIsolated}
          isolationBusy={browser.isolationBusy}
          onToggleIsolation={handleToggleIsolation}
          onSelectTab={(id) => void tabs.handleSelectTab(id)}
          onCloseTab={(id, e) => void tabs.handleCloseTab(id, e)}
          onNewTab={() => void tabs.handleNewTab()}
          onTakeControl={() => void handleTakeControl()}
        />
      )}

      {/* Row 2: Minimal Calm OmniBar */}
      <BrowserOmniBar
        wsState={wsState}
        running={Boolean(status?.running)}
        managed={Boolean(status?.managed)}
        headed={Boolean(status?.headed)}
        urlInput={urlInput}
        isUrlDirty={isUrlDirty}
        starting={starting}
        currentUrl={currentUrl}
        copiedFlag={copiedFlag}
        menuOpen={menuOpen}
        menuWrapRef={menuWrapRef}
        pickMode={pickMode}
        hasMenuErrorDot={hasMenuErrorDot}
        hasMenuWarnDot={hasMenuWarnDot}
        autoOpenOnAgentBrowse={browser.autoOpenOnAgentBrowse}
        presetId={presetId}
        rotated={rotated}
        customW={customW}
        customH={customH}
        viewportDims={viewportDims}
        isMobileEmulated={isMobileEmulated}
        drawerTab={drawerTab}
        errorCount={errorCount}
        warnCount={warnCount}
        consoleCount={consoleLogs.length}
        failedNetCount={failedNetCount}
        networkCount={networkEntries.length}
        capturesCount={allCaptures.length}
        popoutBusy={browser.popoutBusy}
        embeddedInWorkbench={embeddedInWorkbench}
        isMaximized={isMaximized}
        onNavigateSubmit={(e) => void tabs.handleNavigateSubmit(e)}
        onUrlFocus={() => setUrlFocused(true)}
        onUrlBlur={() => setUrlFocused(false)}
        onUrlChange={setUrlInput}
        onBack={() => cdp.sendWs({ type: "back" })}
        onForward={() => cdp.sendWs({ type: "forward" })}
        onReload={() => cdp.sendWs({ type: "reload" })}
        onSnapToChat={handleSnapToChat}
        onToggleMenu={() => setMenuOpen((o) => !o)}
        onCloseMenu={() => setMenuOpen(false)}
        onToggleAutoOpen={() => browserActions.setAutoOpen(!browser.autoOpenOnAgentBrowse)}
        onTogglePickMode={() => {
          setPickMode((prev) => {
            if (prev) setHoverElement(null);
            else setPickedElement(null);
            return !prev;
          });
        }}
        onPresetChange={handlePresetChange}
        onCustomWChange={setCustomW}
        onCustomHChange={setCustomH}
        onApplyCustomViewport={() => cdp.applyViewportToCdp("custom", false, customW, customH)}
        onRotate={handleRotate}
        onToggleDrawerTab={(tab) => setDrawerTab((t) => (t === tab ? "none" : tab))}
        onTogglePopout={() => void browserActions.togglePopout()}
        onCopyUrl={() => handleCopyText("url", currentUrl)}
        onStopBrowser={() => void tabs.handleStopBrowser()}
        onToggleMaximize={onToggleMaximize}
        onClose={onClose}
      />

      {/* Banners: Cross-Thread Context, Human Control Handoff, Error/Reconnect */}
      <BrowserBanners
        running={Boolean(status?.running)}
        isOtherThreadTab={tabs.isOtherThreadTab}
        otherThreadTitle={tabs.otherThreadTitle}
        activeTabOwnerThreadId={tabs.activeTabOwnerThreadId}
        onNewTab={() => void tabs.handleNewTab()}
        onAttachActiveTabToThread={() => void tabs.handleAttachActiveTabToThread()}
        onSelectThread={onSelectThread}
        isHumanInControl={tabs.isHumanInControl}
        isOtherThreadHandoff={tabs.isOtherThreadHandoff}
        handoffThreadTitle={tabs.handoffThreadTitle}
        handoffReason={tabs.handoffReason}
        handoffOwnerThreadId={tabs.handoffOwnerThreadId}
        handoffNote={handoffNote}
        onHandoffNoteChange={setHandoffNote}
        controlBusy={browser.controlBusy}
        onHandBackSubmit={(e) => void handleHandBackSubmit(e)}
        error={error}
        activeTabId={activeTabId}
        onManualReconnect={handleManualReconnect}
        onDismissError={() => setError(null)}
      />

      {/* Main Content: Stopped Empty State OR Live Co-Browsing Stage */}
      <BrowserViewport
        running={Boolean(status?.running)}
        threadId={threadId}
        isThreadIsolated={isThreadIsolated}
        isolationBusy={browser.isolationBusy}
        onToggleIsolation={handleToggleIsolation}
        emptyUrlInput={emptyUrlInput}
        onEmptyUrlChange={setEmptyUrlInput}
        starting={starting}
        onLaunchBrowser={(url) => void tabs.handleLaunchBrowser(url)}
        viewportRef={viewportRef}
        imgRef={imgRef}
        viewportFocused={viewportFocused}
        onViewportFocus={() => setViewportFocused(true)}
        onViewportBlur={() => setViewportFocused(false)}
        pickMode={pickMode}
        onCancelPickMode={() => {
          setPickMode(false);
          setHoverElement(null);
        }}
        onClearHoverElement={() => setHoverElement(null)}
        isAgentActivelyDriving={tabs.isAgentActivelyDriving}
        isHumanInControl={tabs.isHumanInControl}
        frameSrc={frameSrc}
        presetId={presetId}
        wsState={wsState}
        activeTabId={activeTabId}
        onManualReconnect={handleManualReconnect}
        onMouseDown={cdp.handleMouseDown}
        onMouseUp={cdp.handleMouseUp}
        onMouseMove={cdp.handleMouseMove}
        onKeyDown={cdp.handleKeyDown}
        onKeyUp={cdp.handleKeyUp}
        onPaste={cdp.handlePaste}
        overlayStyle={overlayStyle}
        activeHighlight={activeHighlight}
        showDrivingPrompt={showDrivingPrompt}
        controlBusy={browser.controlBusy}
        onTakeControl={() => void handleTakeControl()}
        onDismissDrivingPrompt={() => setShowDrivingPrompt(false)}
        activeDriverName={tabs.activeDriverName}
        hudLabel={tabs.hudLabel}
        pickedElement={pickedElement}
        elementNote={elementNote}
        copiedFlag={copiedFlag}
        onElementNoteChange={setElementNote}
        onCopySelector={(sel) => handleCopyText("selector", sel)}
        onDismissPickedElement={() => setPickedElement(null)}
        onSendPickedElement={handleSendPickedElement}
      />

      {/* Collapsible DevTools Drawer: Console | Network | Captures */}
      {status?.running && drawerTab !== "none" && (
        <BrowserDevToolsDrawer
          drawerTab={drawerTab}
          onSelectDrawerTab={setDrawerTab}
          viewportDims={viewportDims}
          consoleLogs={consoleLogs}
          filteredConsole={filteredConsole}
          consoleFilter={consoleFilter}
          onConsoleFilterChange={setConsoleFilter}
          errorCount={errorCount}
          warnCount={warnCount}
          onSendConsoleErrors={handleSendConsoleErrors}
          onClearConsole={() => setConsoleLogs([])}
          networkEntries={networkEntries}
          filteredNetwork={filteredNetwork}
          networkFilter={networkFilter}
          onNetworkFilterChange={setNetworkFilter}
          failedNetCount={failedNetCount}
          onSendFailedNetwork={handleSendFailedNetwork}
          onClearNetwork={() => setNetworkEntries([])}
          allCaptures={allCaptures}
          localSnapshotsCount={threadView.localSnapshots.length}
          onClearLocalSnapshots={() => browserActions.clearLocalSnapshots(threadId)}
          onOpenLightbox={onOpenLightbox}
        />
      )}
    </div>
  );
};

export default LiveBrowserPanel;
