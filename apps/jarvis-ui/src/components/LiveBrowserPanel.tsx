import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { jarvisClient } from "../lib/client";
import { emitToast } from "../lib/toast";
import {
  browserActions,
  selectBrowserControlForView,
  selectThreadBrowserView,
  useBrowserStore,
} from "../state/browserStore";
import { useNavigationStore } from "../state/navigationStore";
import type {
  BrowserDevToolsDrawerTab,
  BrowserTabScope,
  ImageAttachment,
  ThreadRecord,
} from "../types/jarvis";
import "./LiveBrowserPanel.css";

export interface LiveBrowserPanelProps {
  threadId?: string | null;
  threadTitle?: string | null;
  threads?: ThreadRecord[];
  preferredTabId?: string | null;
  onActiveTabChange?: (tabId: string | null) => void;
  drawerTab?: BrowserDevToolsDrawerTab;
  onDrawerTabChange?: (tab: BrowserDevToolsDrawerTab) => void;
  tabScope?: BrowserTabScope;
  onTabScopeChange?: (scope: BrowserTabScope) => void;
  onSelectThread?: (threadId: string) => void;
  embeddedInWorkbench?: boolean;
  capturedScreenshots: ImageAttachment[];
  onSendToChat: (prompt: string) => void;
  onAttachScreenshotToChat?: (attachment: ImageAttachment, prompt?: string) => void;
  onOpenLightbox: (shot: ImageAttachment) => void;
  isMaximized?: boolean;
  onToggleMaximize?: () => void;
  onClose?: () => void;
}

type ViewportPresetId = "fit" | "desktop" | "wide" | "tablet" | "mobile" | "custom";

interface ViewportPreset {
  id: ViewportPresetId;
  label: string;
  shortLabel: string;
  width: number;
  height: number;
  mobile: boolean;
  dpr: number;
}

const VIEWPORT_PRESETS: ViewportPreset[] = [
  { id: "fit", label: "Fit Panel (Responsive)", shortLabel: "Fit", width: 0, height: 0, mobile: false, dpr: 1 },
  { id: "desktop", label: "Desktop 1280×800", shortLabel: "1280×800", width: 1280, height: 800, mobile: false, dpr: 1 },
  { id: "wide", label: "Wide 1440×900", shortLabel: "1440×900", width: 1440, height: 900, mobile: false, dpr: 1 },
  { id: "tablet", label: "Tablet 768×1024", shortLabel: "Tablet", width: 768, height: 1024, mobile: true, dpr: 2 },
  { id: "mobile", label: "Mobile 390×844", shortLabel: "Mobile", width: 390, height: 844, mobile: true, dpr: 2 },
  { id: "custom", label: "Custom", shortLabel: "Custom", width: 1024, height: 768, mobile: false, dpr: 1 },
];

interface InspectedElement {
  tag: string;
  id: string;
  classes: string[];
  selector: string;
  role: string;
  name: string;
  href: string;
  text: string;
  outerHtml: string;
  rect: { x: number; y: number; width: number; height: number };
  styles: {
    color: string;
    background: string;
    fontSize: string;
    display: string;
    padding: string;
  };
}

interface ConsoleEntry {
  id: string;
  level: "log" | "info" | "warn" | "error" | "debug";
  text: string;
  url?: string;
  line?: number;
  source?: string;
  timestamp: number;
}

interface NetworkEntry {
  requestId: string;
  method: string;
  url: string;
  resourceType: string;
  status: number | null;
  statusText?: string;
  failed: boolean;
  errorText?: string;
  startTs: number;
  durationMs?: number;
}

function normalizeUrl(input: string): string {
  const trimmed = input.trim();
  if (!trimmed) return "";
  if (/^[a-zA-Z][a-zA-Z0-9+.-]*:\/\//.test(trimmed) || trimmed === "about:blank") {
    return trimmed;
  }
  if (/^(localhost|127\.0\.0\.1|0\.0\.0\.0|\[::1\])(:\d+)?(\/|$)/i.test(trimmed)) {
    return `http://${trimmed}`;
  }
  return `https://${trimmed}`;
}

function computeModifiers(e: {
  altKey: boolean;
  ctrlKey: boolean;
  metaKey: boolean;
  shiftKey: boolean;
}): number {
  let m = 0;
  if (e.altKey) m |= 1;
  if (e.ctrlKey) m |= 2;
  if (e.metaKey) m |= 4;
  if (e.shiftKey) m |= 8;
  return m;
}

function shortUrlPath(raw: string): string {
  try {
    const u = new URL(raw);
    const p = `${u.pathname}${u.search}`;
    return p === "/" ? u.host : `${u.host}${p}`;
  } catch {
    return raw;
  }
}

function formatAgentName(raw?: string | null): string {
  const trimmed = (raw ?? "").trim();
  if (!trimmed || trimmed.toLowerCase() === "jarvis") return "Jarvis";
  return trimmed.charAt(0).toUpperCase() + trimmed.slice(1);
}

const SPECIAL_KEY_CODES: Record<string, number> = {
  Backspace: 8,
  Tab: 9,
  Enter: 13,
  Escape: 27,
  PageUp: 33,
  PageDown: 34,
  End: 35,
  Home: 36,
  ArrowLeft: 37,
  ArrowUp: 38,
  ArrowRight: 39,
  ArrowDown: 40,
  Delete: 46,
};

function getFitDeviceScaleFactor(): number {
  const dpr = typeof window !== "undefined" ? window.devicePixelRatio || 1 : 1;
  return Math.min(Math.max(dpr, 1), 2);
}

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
  // Shared reactive browser state from browserStore + thread-scoped projection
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
  const autoOpenOnAgentBrowse = browser.autoOpenOnAgentBrowse;
  const controlBusy = browser.controlBusy;
  const popoutBusy = browser.popoutBusy;

  const [activeTabId, setActiveTabId] = useState<string | null>(preferredTabId ?? null);
  const [urlInput, setUrlInput] = useState("");
  const [emptyUrlInput, setEmptyUrlInput] = useState("");
  const [urlFocused, setUrlFocused] = useState(false);
  const urlFocusedRef = useRef(false);
  const [starting, setStarting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [copiedFlag, setCopiedFlag] = useState<"url" | "selector" | null>(null);

  // Handoff note + driving protection prompt + overflow menu
  const [handoffNote, setHandoffNote] = useState("");
  const [showDrivingPrompt, setShowDrivingPrompt] = useState(false);
  const [menuOpen, setMenuOpen] = useState(false);

  // Live screencast & viewport emulation state
  const [wsState, setWsState] = useState<"idle" | "connecting" | "live" | "error">("idle");
  const [wsReconnectNonce, setWsReconnectNonce] = useState(0);
  const [frameSrc, setFrameSrc] = useState<string | null>(null);
  const [viewportDims, setViewportDims] = useState<{ width: number; height: number }>({
    width: 1280,
    height: 800,
  });
  const [viewportFocused, setViewportFocused] = useState(false);

  // Viewport resolution controls (default to Auto-Fit Panel)
  const [presetId, setPresetId] = useState<ViewportPresetId>("fit");
  const [rotated, setRotated] = useState(false);
  const [customW, setCustomW] = useState("1024");
  const [customH, setCustomH] = useState("768");
  const [isMobileEmulated, setIsMobileEmulated] = useState(false);

  // Element Picker state
  const [pickMode, setPickMode] = useState(false);
  const [hoverElement, setHoverElement] = useState<InspectedElement | null>(null);
  const [pickedElement, setPickedElement] = useState<InspectedElement | null>(null);
  const [elementNote, setElementNote] = useState("");

  // DevTools bottom drawer state (Console, Network, Captures) + Tab scope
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

  const [consoleLogs, setConsoleLogs] = useState<ConsoleEntry[]>([]);
  const [consoleFilter, setConsoleFilter] = useState<"all" | "error" | "warn">("all");
  const [networkEntries, setNetworkEntries] = useState<NetworkEntry[]>([]);
  const [networkFilter, setNetworkFilter] = useState<"all" | "xhr" | "failed">("all");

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
  const otherThreadTitle = isOtherThreadTab && activeTabOwnerThreadId
    ? threadTitleById.get(activeTabOwnerThreadId) || "another thread"
    : null;
  const isOtherThreadHandoff = Boolean(
    isHumanInControl &&
      threadId &&
      handoffOwnerThreadId &&
      handoffOwnerThreadId !== threadId
  );
  const handoffThreadTitle =
    handoffOwnerThreadId ? threadTitleById.get(handoffOwnerThreadId) || "another thread" : null;

  const localSnapshots = threadView.localSnapshots;

  const wsRef = useRef<WebSocket | null>(null);
  const wsRetriesRef = useRef(0);
  const wsReconnectTimerRef = useRef<number | null>(null);
  const imgRef = useRef<HTMLImageElement>(null);
  const viewportRef = useRef<HTMLDivElement>(null);
  const menuWrapRef = useRef<HTMLDivElement>(null);
  const lastMoveSentRef = useRef<number>(0);
  const lastInspectSentRef = useRef<number>(0);
  const lastFitSizeRef = useRef<{ w: number; h: number }>({ w: 0, h: 0 });
  const activeTabUrlRef = useRef<string>("");
  const lastManualTabSwitchAtRef = useRef<number>(0);
  const lastServerTargetIdRef = useRef<string | null>(null);
  const pasteHandledAtRef = useRef<number>(0);
  const drivingPromptTimerRef = useRef<number | null>(null);
  const snapIntentRef = useRef<"chat" | "lightbox">("chat");
  const threadIdRef = useRef<string | null>(threadId);
  threadIdRef.current = threadId;
  const onActiveTabChangeRef = useRef(onActiveTabChange);
  onActiveTabChangeRef.current = onActiveTabChange;
  const presetIdRef = useRef<ViewportPresetId>(presetId);
  presetIdRef.current = presetId;

  const isAgentDrivingRef = useRef(isAgentActivelyDriving);
  isAgentDrivingRef.current = isAgentActivelyDriving;

  const onAttachScreenshotRef = useRef(onAttachScreenshotToChat);
  onAttachScreenshotRef.current = onAttachScreenshotToChat;

  const viewportDimsRef = useRef(viewportDims);
  viewportDimsRef.current = viewportDims;

  const allCaptures = useMemo(
    () => [...localSnapshots, ...capturedScreenshots],
    [localSnapshots, capturedScreenshots]
  );

  const selectAndRememberTab = useCallback((nextId: string | null) => {
    setActiveTabId(nextId);
    onActiveTabChangeRef.current?.(nextId);
  }, []);

  useEffect(() => {
    urlFocusedRef.current = urlFocused;
  }, [urlFocused]);

  // Dismiss driving protection prompt automatically once human takes control or agent stops browsing
  useEffect(() => {
    if (!isAgentActivelyDriving && showDrivingPrompt) {
      setShowDrivingPrompt(false);
    }
  }, [isAgentActivelyDriving, showDrivingPrompt]);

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

  const sendWs = useCallback((payload: Record<string, unknown>) => {
    const ws = wsRef.current;
    if (ws && ws.readyState === WebSocket.OPEN) {
      ws.send(JSON.stringify(payload));
    }
  }, []);

  // Compute and push the active viewport size to CDP
  const applyViewportToCdp = useCallback(
    (targetPreset: ViewportPresetId, isRot: boolean, cW?: string, cH?: string) => {
      if (targetPreset === "fit") {
        const el = viewportRef.current;
        if (!el) return;
        const rect = el.getBoundingClientRect();
        const w = Math.max(320, Math.min(2560, Math.floor(rect.width)));
        const h = Math.max(240, Math.min(2000, Math.floor(rect.height)));
        if (w <= 0 || h <= 0) return;
        lastFitSizeRef.current = { w, h };
        setIsMobileEmulated(false);
        sendWs({
          type: "resize",
          width: w,
          height: h,
          mobile: false,
          device_scale_factor: getFitDeviceScaleFactor(),
        });
        return;
      }

      const preset = VIEWPORT_PRESETS.find((p) => p.id === targetPreset) ?? VIEWPORT_PRESETS[1];
      let w = preset.width;
      let h = preset.height;
      if (targetPreset === "custom") {
        w = Math.max(280, Math.min(2560, parseInt(cW ?? customW, 10) || 1024));
        h = Math.max(280, Math.min(2000, parseInt(cH ?? customH, 10) || 768));
      } else if (isRot) {
        [w, h] = [h, w];
      }
      setIsMobileEmulated(preset.mobile);
      sendWs({
        type: "resize",
        width: w,
        height: h,
        mobile: preset.mobile,
        device_scale_factor: preset.dpr,
      });
    },
    [customH, customW, sendWs]
  );

  const applyViewportRef = useRef<() => void>(() => {});
  useEffect(() => {
    applyViewportRef.current = () => applyViewportToCdp(presetId, rotated, customW, customH);
  }, [applyViewportToCdp, presetId, rotated, customW, customH]);

  const refreshStatus = useCallback(async () => {
    await browserActions.refreshStatus();
  }, []);

  // Initial status fetch on mount (ongoing polling is managed centrally by browserStore)
  useEffect(() => {
    void refreshStatus();
  }, [refreshStatus]);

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
  }, [threadId, preferredTabId, status]);

  // Synchronize activeTabId whenever browserStore.status updates (handles agent tab switches, popout restarts, handoffs)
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
        preferredValid ?? ownedTab ?? (serverTargetValid ? serverTarget : null) ?? status.tabs[0]?.id ?? null;
      onActiveTabChangeRef.current?.(fallback);
      return fallback;
    });
  }, [status, threadId, preferredTabId]);

  useEffect(() => {
    activeTabUrlRef.current = activeTab?.url || "";
    if (!urlFocused) {
      setUrlInput(activeTab?.url && activeTab.url !== "about:blank" ? activeTab.url : "");
    }
  }, [activeTab?.url, activeTab?.id, urlFocused]);

  // Auto-Fit ResizeObserver when presetId === "fit"
  useEffect(() => {
    if (presetId !== "fit" || wsState !== "live") return;
    const el = viewportRef.current;
    if (!el) return;

    let timer: number | null = null;
    const scheduleFit = (delayMs: number, force = false) => {
      if (timer !== null) window.clearTimeout(timer);
      timer = window.setTimeout(() => {
        timer = null;
        const currentEl = viewportRef.current;
        if (!currentEl) return;
        const rect = currentEl.getBoundingClientRect();
        const w = Math.max(320, Math.min(2560, Math.floor(rect.width)));
        const h = Math.max(240, Math.min(2000, Math.floor(rect.height)));
        if (w <= 0 || h <= 0) return;
        if (
          !force &&
          Math.abs(w - lastFitSizeRef.current.w) < 6 &&
          Math.abs(h - lastFitSizeRef.current.h) < 6
        ) {
          return;
        }
        applyViewportToCdp("fit", false);
      }, delayMs);
    };

    lastFitSizeRef.current = { w: 0, h: 0 };
    scheduleFit(70, true);

    if (typeof ResizeObserver === "undefined") {
      return () => {
        if (timer !== null) window.clearTimeout(timer);
      };
    }

    const ro = new ResizeObserver(() => {
      scheduleFit(140, false);
    });
    ro.observe(el);
    return () => {
      if (timer !== null) window.clearTimeout(timer);
      ro.disconnect();
    };
  }, [presetId, wsState, isMaximized, applyViewportToCdp]);

  // Connect CDP screencast WebSocket whenever activeTabId changes (with clean reset + bounded auto-reconnect)
  useEffect(() => {
    if (wsReconnectTimerRef.current !== null) {
      window.clearTimeout(wsReconnectTimerRef.current);
      wsReconnectTimerRef.current = null;
    }

    if (!status?.running || !activeTabId) {
      if (wsRef.current) {
        wsRef.current.close();
        wsRef.current = null;
      }
      wsRetriesRef.current = 0;
      setWsState("idle");
      setFrameSrc(null);
      return;
    }

    let cancelled = false;
    setWsState("connecting");
    setError(null);
    setFrameSrc(null);
    setConsoleLogs([]);
    setNetworkEntries([]);
    setHoverElement(null);
    setPickedElement(null);

    const ws = new WebSocket(jarvisClient.getBrowserWebSocketUrl(activeTabId));
    wsRef.current = ws;

    ws.onopen = () => {
      if (cancelled) return;
      wsRetriesRef.current = 0;
      setWsState("live");
      if (presetIdRef.current !== "fit") {
        window.setTimeout(() => applyViewportRef.current(), 80);
      }
    };

    ws.onmessage = (event) => {
      if (cancelled) return;
      try {
        const msg = JSON.parse(String(event.data)) as Record<string, unknown>;
        const type = msg.type as string | undefined;

        if (type === "frame" && typeof msg.data === "string") {
          setFrameSrc(`data:image/jpeg;base64,${msg.data}`);
          if (typeof msg.width === "number" && typeof msg.height === "number") {
            setViewportDims({ width: Math.round(msg.width), height: Math.round(msg.height) });
          }
        } else if (type === "resized") {
          if (typeof msg.width === "number" && typeof msg.height === "number") {
            setViewportDims({ width: Math.round(msg.width), height: Math.round(msg.height) });
          }
          if (typeof msg.mobile === "boolean") {
            setIsMobileEmulated(msg.mobile);
          }
        } else if (type === "navigated" && typeof msg.url === "string") {
          if (!urlFocusedRef.current) {
            setUrlInput(msg.url === "about:blank" ? "" : msg.url);
          }
          setHoverElement(null);
          void refreshStatus();
        } else if (type === "inspect_result") {
          const mode = msg.mode as string | undefined;
          const elem = (msg.element as InspectedElement | null) ?? null;
          if (mode === "pick") {
            setPickedElement(elem);
            setHoverElement(null);
            setPickMode(false);
            setElementNote("");
          } else {
            setHoverElement(elem);
          }
        } else if (type === "snapshot" && typeof msg.data === "string") {
          const dims = viewportDimsRef.current;
          const snap: ImageAttachment = {
            id: `snap_${Date.now()}`,
            mime_type: "image/png",
            data_url: `data:image/png;base64,${msg.data}`,
            label: `${activeTabUrlRef.current || "Browser"} (${msg.width ?? dims.width}×${msg.height ?? dims.height})`,
          };
          browserActions.addLocalSnapshot(threadIdRef.current, snap);
          if (snapIntentRef.current === "chat") {
            if (onAttachScreenshotRef.current) {
              onAttachScreenshotRef.current(snap);
            } else {
              browserActions.stageScreenshotForChat(snap, undefined, threadIdRef.current);
            }
            emitToast({
              kind: "ok",
              title: "Screenshot attached to Chat",
            });
          } else {
            onOpenLightbox(snap);
          }
        } else if (type === "console") {
          const level = (msg.level as ConsoleEntry["level"]) || "log";
          const entry: ConsoleEntry = {
            id: `c_${Date.now()}_${Math.random().toString(36).slice(2, 6)}`,
            level,
            text: String(msg.text || ""),
            url: typeof msg.url === "string" && msg.url ? msg.url : undefined,
            line: typeof msg.line === "number" ? msg.line : undefined,
            source: typeof msg.source === "string" ? msg.source : undefined,
            timestamp: typeof msg.timestamp === "number" ? msg.timestamp : Date.now(),
          };
          setConsoleLogs((prev) => [...prev.slice(-149), entry]);
        } else if (type === "network") {
          const phase = msg.phase as string;
          const requestId = String(msg.request_id || "");
          if (!requestId) return;
          const ts = typeof msg.timestamp === "number" ? msg.timestamp : Date.now();
          setNetworkEntries((prev) => {
            const idx = prev.findIndex((item) => item.requestId === requestId);
            if (phase === "start") {
              const next: NetworkEntry = {
                requestId,
                method: String(msg.method || "GET"),
                url: String(msg.url || ""),
                resourceType: String(msg.resource_type || "Other"),
                status: null,
                failed: false,
                startTs: ts,
              };
              if (idx >= 0) {
                const copy = [...prev];
                copy[idx] = { ...copy[idx], ...next };
                return copy;
              }
              return [...prev.slice(-149), next];
            }
            if (phase === "response") {
              const statusCode = typeof msg.status === "number" ? msg.status : 0;
              const failed = statusCode >= 400;
              if (idx >= 0) {
                const copy = [...prev];
                copy[idx] = {
                  ...copy[idx],
                  status: statusCode,
                  statusText: String(msg.status_text || ""),
                  failed,
                  durationMs: Math.max(0, ts - copy[idx].startTs),
                };
                return copy;
              }
              return [
                ...prev.slice(-149),
                {
                  requestId,
                  method: "GET",
                  url: String(msg.url || ""),
                  resourceType: String(msg.resource_type || "Other"),
                  status: statusCode,
                  statusText: String(msg.status_text || ""),
                  failed,
                  startTs: ts,
                },
              ];
            }
            if (phase === "failed" && idx >= 0) {
              const copy = [...prev];
              copy[idx] = {
                ...copy[idx],
                failed: !msg.canceled,
                errorText: String(msg.error_text || "Failed"),
                durationMs: Math.max(0, ts - copy[idx].startTs),
              };
              return copy;
            }
            return prev;
          });
        } else if (type === "error" && typeof msg.message === "string") {
          setError(msg.message);
          setWsState("error");
        }
      } catch {
        // ignore malformed frames
      }
    };

    ws.onerror = () => {
      if (cancelled) return;
      setWsState("error");
    };

    ws.onclose = () => {
      if (wsRef.current === ws) {
        wsRef.current = null;
      }
      if (cancelled) return;
      setWsState((cur) => (cur === "error" ? "error" : "idle"));
      // Auto-retry a few times on transient closes (e.g. popout headed/headless restart)
      if (wsRetriesRef.current < 3) {
        const attempt = wsRetriesRef.current + 1;
        wsRetriesRef.current = attempt;
        wsReconnectTimerRef.current = window.setTimeout(() => {
          wsReconnectTimerRef.current = null;
          void refreshStatus();
          setWsReconnectNonce((n) => n + 1);
        }, attempt * 750);
      }
    };

    return () => {
      cancelled = true;
      if (wsReconnectTimerRef.current !== null) {
        window.clearTimeout(wsReconnectTimerRef.current);
        wsReconnectTimerRef.current = null;
      }
      if (wsRef.current === ws) {
        wsRef.current = null;
      }
      ws.close();
    };
  }, [status?.running, activeTabId, wsReconnectNonce, refreshStatus, onOpenLightbox]);

  const handleManualReconnect = () => {
    wsRetriesRef.current = 0;
    setError(null);
    void refreshStatus();
    setWsReconnectNonce((n) => n + 1);
  };

  const handleLaunchBrowser = async (initialUrl?: string) => {
    if (starting) return;
    setStarting(true);
    setError(null);
    try {
      const s = await jarvisClient.startSharedBrowser();
      browserActions.setStatus(s);
      let targetId = s.active_target_id ?? s.tabs[0]?.id ?? null;
      if (initialUrl) {
        const cleanUrl = normalizeUrl(initialUrl);
        if (cleanUrl) {
          const tab = await jarvisClient.newBrowserTab(cleanUrl, {
            thread_id: threadId ?? undefined,
            label: threadTitle ?? undefined,
          });
          targetId = tab.id;
          lastManualTabSwitchAtRef.current = Date.now();
          lastServerTargetIdRef.current = targetId;
          setUrlInput(cleanUrl);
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
      if (wsRef.current) {
        wsRef.current.close();
        wsRef.current = null;
      }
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
    // If navigating while viewing another thread's tab, open a fresh tab for THIS thread instead of overwriting theirs
    if (isOtherThreadTab && threadId) {
      try {
        const tab = await jarvisClient.newBrowserTab(targetUrl, {
          thread_id: threadId,
          label: threadTitle ?? undefined,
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

  const handleTakeControl = async () => {
    setShowDrivingPrompt(false);
    await browserActions.takeControl(undefined, {
      url: activeTab?.url && activeTab.url !== "about:blank" ? activeTab.url : undefined,
      threadId: effectiveControlThreadId ?? undefined,
      tabId: activeTabId ?? undefined,
    });
    viewportRef.current?.focus();
  };

  const handleHandBackSubmit = async (e?: React.FormEvent) => {
    e?.preventDefault();
    const note = handoffNote.trim();
    const res = await browserActions.handBack(note || undefined, {
      threadId: activeViewHandoff?.thread_id ?? effectiveControlThreadId ?? undefined,
      tabId: activeViewHandoff?.tab_id ?? activeTabId ?? undefined,
    });
    if (res) {
      setHandoffNote("");
    }
  };

  const handleSnapToChat = () => {
    if (wsState !== "live") return;
    snapIntentRef.current = "chat";
    sendWs({ type: "snapshot" });
  };

  const handlePresetChange = (nextId: ViewportPresetId) => {
    setPresetId(nextId);
    setRotated(false);
    if (nextId !== "custom") {
      applyViewportToCdp(nextId, false);
    } else {
      applyViewportToCdp("custom", false, customW, customH);
    }
  };

  const handleRotate = () => {
    if (presetId === "fit") return;
    if (presetId === "custom") {
      const nextW = customH;
      const nextH = customW;
      setCustomW(nextW);
      setCustomH(nextH);
      applyViewportToCdp("custom", false, nextW, nextH);
      return;
    }
    const nextRot = !rotated;
    setRotated(nextRot);
    applyViewportToCdp(presetId, nextRot);
  };

  const handleCopyText = (kind: "url" | "selector", text: string) => {
    if (!text) return;
    void navigator.clipboard.writeText(text);
    setCopiedFlag(kind);
    if (kind === "url") {
      emitToast({ kind: "ok", title: "URL copied to clipboard" });
    }
    window.setTimeout(() => setCopiedFlag((c) => (c === kind ? null : c)), 1400);
  };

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

  // Compute actual rendered frame rectangle inside <img> (accounting for object-fit: contain)
  const getRenderedImageRect = useCallback(() => {
    const img = imgRef.current;
    if (!img) return null;
    const box = img.getBoundingClientRect();
    if (box.width <= 0 || box.height <= 0) return null;
    const natW = img.naturalWidth || viewportDims.width;
    const natH = img.naturalHeight || viewportDims.height;
    if (natW <= 0 || natH <= 0) {
      return { left: box.left, top: box.top, width: box.width, height: box.height };
    }
    const boxAspect = box.width / box.height;
    const natAspect = natW / natH;
    let renderW = box.width;
    let renderH = box.height;
    let offsetX = 0;
    let offsetY = 0;
    if (Math.abs(boxAspect - natAspect) > 0.002) {
      if (boxAspect > natAspect) {
        renderH = box.height;
        renderW = box.height * natAspect;
        offsetX = (box.width - renderW) / 2;
      } else {
        renderW = box.width;
        renderH = box.width / natAspect;
        offsetY = (box.height - renderH) / 2;
      }
    }
    return {
      left: box.left + offsetX,
      top: box.top + offsetY,
      width: renderW,
      height: renderH,
    };
  }, [viewportDims.width, viewportDims.height]);

  const mapCoords = useCallback(
    (clientX: number, clientY: number): { x: number; y: number } | null => {
      const rect = getRenderedImageRect();
      if (!rect || rect.width <= 0 || rect.height <= 0) return null;
      const relX = (clientX - rect.left) / rect.width;
      const relY = (clientY - rect.top) / rect.height;
      if (relX < 0 || relX > 1 || relY < 0 || relY > 1) return null;
      return {
        x: Math.round(relX * viewportDims.width),
        y: Math.round(relY * viewportDims.height),
      };
    },
    [getRenderedImageRect, viewportDims.width, viewportDims.height]
  );

  const mapCoordsRef = useRef(mapCoords);
  mapCoordsRef.current = mapCoords;

  // Crisp non-passive wheel scrolling on the viewport stage
  useEffect(() => {
    const el = viewportRef.current;
    if (!el || !status?.running) return;
    const onNativeWheel = (e: WheelEvent) => {
      if (isAgentDrivingRef.current) return;
      const pt = mapCoordsRef.current(e.clientX, e.clientY);
      if (!pt) return;
      e.preventDefault();
      let dx = e.deltaX;
      let dy = e.deltaY;
      if (e.deltaMode === 1) {
        dx *= 36;
        dy *= 36;
      } else if (e.deltaMode === 2) {
        dx *= 600;
        dy *= 600;
      }
      const deltaX = Math.max(-900, Math.min(900, Math.round(dx)));
      const deltaY = Math.max(-900, Math.min(900, Math.round(dy)));
      if (deltaX === 0 && deltaY === 0) return;
      sendWs({
        type: "wheel",
        x: pt.x,
        y: pt.y,
        delta_x: deltaX,
        delta_y: deltaY,
      });
    };
    el.addEventListener("wheel", onNativeWheel, { passive: false });
    return () => el.removeEventListener("wheel", onNativeWheel);
  }, [status?.running, sendWs]);

  const buttonName = (b: number) => (b === 2 ? "right" : b === 1 ? "middle" : "left");

  const handleMouseDown = (e: React.MouseEvent<HTMLImageElement>) => {
    e.preventDefault();
    const pt = mapCoords(e.clientX, e.clientY);
    if (!pt) return;

    if (pickMode) {
      sendWs({ type: "inspect_point", x: pt.x, y: pt.y, mode: "pick" });
      return;
    }

    // Agent-Driving Protection: gently prompt instead of silently fighting Playwright clicks
    if (isAgentActivelyDriving) {
      triggerDrivingPrompt();
      return;
    }

    viewportRef.current?.focus();
    sendWs({
      type: "mouse",
      action: "mousePressed",
      x: pt.x,
      y: pt.y,
      button: buttonName(e.button),
      click_count: e.detail >= 2 ? 2 : 1,
      modifiers: computeModifiers(e),
    });
  };

  const handleMouseUp = (e: React.MouseEvent<HTMLImageElement>) => {
    e.preventDefault();
    if (pickMode || isAgentActivelyDriving) return;
    const pt = mapCoords(e.clientX, e.clientY);
    if (!pt) return;
    sendWs({
      type: "mouse",
      action: "mouseReleased",
      x: pt.x,
      y: pt.y,
      button: buttonName(e.button),
      click_count: 1,
      modifiers: computeModifiers(e),
    });
  };

  const handleMouseMove = (e: React.MouseEvent<HTMLImageElement>) => {
    const pt = mapCoords(e.clientX, e.clientY);
    if (!pt) return;

    const now = performance.now();
    if (pickMode) {
      if (now - lastInspectSentRef.current < 65) return;
      lastInspectSentRef.current = now;
      sendWs({ type: "inspect_point", x: pt.x, y: pt.y, mode: "hover" });
      return;
    }

    if (isAgentActivelyDriving) return;

    if (now - lastMoveSentRef.current < 36) return;
    lastMoveSentRef.current = now;
    sendWs({
      type: "mouse",
      action: "mouseMoved",
      x: pt.x,
      y: pt.y,
      button: "none",
      click_count: 0,
      modifiers: computeModifiers(e),
    });
  };

  const handlePaste = (e: React.ClipboardEvent<HTMLDivElement>) => {
    if (isAgentActivelyDriving) return;
    if (!wsRef.current || wsRef.current.readyState !== WebSocket.OPEN) return;
    const text = e.clipboardData?.getData("text/plain") ?? "";
    if (!text) return;
    e.preventDefault();
    pasteHandledAtRef.current = performance.now();
    sendWs({ type: "text", text });
  };

  const handleKeyDown = (e: React.KeyboardEvent<HTMLDivElement>) => {
    if (e.key === "Escape" && pickMode) {
      setPickMode(false);
      setHoverElement(null);
      return;
    }
    // Let global panel/browser shortcuts (Ctrl+\, Ctrl+Shift+\, Ctrl+Shift+B) pass through
    if (
      (e.ctrlKey || e.metaKey) &&
      (e.code === "Backslash" ||
        e.key === "\\" ||
        e.key === "|" ||
        (e.shiftKey && e.key.toLowerCase() === "b"))
    ) {
      return;
    }
    if (isAgentActivelyDriving) return;
    if (!wsRef.current || wsRef.current.readyState !== WebSocket.OPEN) return;
    const modifiers = computeModifiers(e);

    if ((e.ctrlKey || e.metaKey) && !e.altKey && e.key.toLowerCase() === "v") {
      const triggeredAt = performance.now();
      window.setTimeout(() => {
        if (pasteHandledAtRef.current >= triggeredAt) return;
        void navigator.clipboard
          ?.readText()
          .then((txt) => {
            if (txt) sendWs({ type: "text", text: txt });
          })
          .catch(() => {
            // ignore permission denial
          });
      }, 45);
      return;
    }

    if (e.key.length === 1 && !e.ctrlKey && !e.metaKey && !e.altKey) {
      e.preventDefault();
      sendWs({ type: "text", text: e.key });
      return;
    }

    const vk = SPECIAL_KEY_CODES[e.key] ?? e.keyCode ?? 0;
    if (vk > 0 || e.ctrlKey || e.metaKey || e.altKey) {
      e.preventDefault();
      sendWs({
        type: "key",
        action: "rawKeyDown",
        key: e.key,
        code: e.code,
        text: e.key === "Enter" ? "\r" : undefined,
        key_code: vk,
        modifiers,
      });
    }
  };

  const handleKeyUp = (e: React.KeyboardEvent<HTMLDivElement>) => {
    if (isAgentActivelyDriving) return;
    if (!wsRef.current || wsRef.current.readyState !== WebSocket.OPEN) return;
    const vk = SPECIAL_KEY_CODES[e.key] ?? e.keyCode ?? 0;
    if (vk > 0) {
      sendWs({
        type: "key",
        action: "keyUp",
        key: e.key,
        code: e.code,
        key_code: vk,
        modifiers: computeModifiers(e),
      });
    }
  };

  const currentUrl = activeTab?.url || urlInput;
  const activeUrlNormalized = activeTab?.url === "about:blank" ? "" : activeTab?.url || "";
  const isUrlDirty =
    urlInput.trim().length > 0 &&
    (!status?.running || urlInput.trim() !== activeUrlNormalized.trim());

  // Compute highlight box coordinates on the rendered <img>
  const computeOverlayStyle = (elem: InspectedElement | null): React.CSSProperties | null => {
    if (!elem || !viewportRef.current) return null;
    if (elem.rect.width <= 0 || elem.rect.height <= 0) return null;
    const imgRect = getRenderedImageRect();
    const stageRect = viewportRef.current.getBoundingClientRect();
    if (!imgRect || imgRect.width <= 0 || imgRect.height <= 0) return null;

    const scaleX = imgRect.width / viewportDims.width;
    const scaleY = imgRect.height / viewportDims.height;
    const left = imgRect.left - stageRect.left + elem.rect.x * scaleX;
    const top = imgRect.top - stageRect.top + elem.rect.y * scaleY;
    const width = Math.max(4, elem.rect.width * scaleX);
    const height = Math.max(4, elem.rect.height * scaleY);
    return { left, top, width, height };
  };

  const activeHighlight = pickMode ? hoverElement : pickedElement;
  const overlayStyle = computeOverlayStyle(activeHighlight);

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

  const handleSendPickedElement = (e?: React.FormEvent) => {
    e?.preventDefault();
    if (!pickedElement) return;
    const instruction =
      elementNote.trim() || "Inspect this element in our shared browser and help me work with it.";
    const lines = [
      instruction,
      "",
      `Page: ${currentUrl || "about:blank"} (${viewportDims.width}×${viewportDims.height}${isMobileEmulated ? " mobile" : ""})`,
      `Selector: \`${pickedElement.selector}\``,
      `Element: \`<${pickedElement.tag}${pickedElement.id ? `#${pickedElement.id}` : ""}${pickedElement.classes.length ? `.${pickedElement.classes.slice(0, 3).join(".")}` : ""}>\` (${pickedElement.rect.width}×${pickedElement.rect.height}px)`,
      pickedElement.text ? `Text: "${pickedElement.text}"` : "",
      pickedElement.styles.fontSize
        ? `Styles: font-size ${pickedElement.styles.fontSize}, color ${pickedElement.styles.color}, bg ${pickedElement.styles.background}`
        : "",
      pickedElement.outerHtml ? `HTML: \`${pickedElement.outerHtml}\`` : "",
    ].filter(Boolean);
    onSendToChat(lines.join("\n"));
    setPickedElement(null);
    setElementNote("");
  };

  const handleSendConsoleErrors = () => {
    const issues = consoleLogs
      .filter((l) => l.level === "error" || l.level === "warn")
      .slice(-15);
    const list = issues.length > 0 ? issues : consoleLogs.slice(-15);
    if (list.length === 0) return;
    const summary = list
      .map(
        (item) =>
          `- [${item.level.toUpperCase()}] ${item.text}${item.url ? ` (${shortUrlPath(item.url)}${item.line != null ? `:${item.line}` : ""})` : ""}`
      )
      .join("\n");
    onSendToChat(
      `Debug these browser console logs from ${currentUrl || "our shared browser"}:\n\n${summary}`
    );
  };

  const handleSendFailedNetwork = () => {
    const bad = networkEntries.filter((n) => n.failed).slice(-15);
    if (bad.length === 0) return;
    const summary = bad
      .map(
        (n) =>
          `- ${n.method} ${n.url} → ${n.status ? `HTTP ${n.status} ${n.statusText || ""}`.trim() : n.errorText || "FAILED"} (${n.resourceType})`
      )
      .join("\n");
    onSendToChat(
      `Investigate these failed network requests on ${currentUrl || "our shared browser"}:\n\n${summary}`
    );
  };

  const activeDriverName = formatAgentName(liveActionAgent);
  const hudLabel = liveActionLabel?.trim() || "Browsing…";
  const drivingOtherThreadTitle =
    drivingThreadId && threadId && drivingThreadId !== threadId
      ? threadTitleById.get(drivingThreadId) || "Another thread"
      : null;

  const allTabs = status?.tabs ?? [];
  const threadTabs = useMemo(
    () => (threadId ? allTabs.filter((t) => t.owner_thread_id === threadId) : allTabs),
    [allTabs, threadId]
  );
  const hasOtherTabs = threadId ? allTabs.length > threadTabs.length : false;
  const effectiveShowAllTabs = tabScope === "all" || threadTabs.length === 0;
  const visibleTabs = useMemo(() => {
    if (effectiveShowAllTabs) return allTabs;
    // Always keep the currently selected tab visible even if it belongs to another thread
    if (activeTabId && !threadTabs.some((t) => t.id === activeTabId)) {
      const sel = allTabs.find((t) => t.id === activeTabId);
      return sel ? [...threadTabs, sel] : threadTabs;
    }
    return threadTabs;
  }, [effectiveShowAllTabs, allTabs, threadTabs, activeTabId]);

  return (
    <div className="lb-panel">
      {/* Row 1: Compact Thread-Aware Tab Strip + Live Control State Pill */}
      {status?.running && (
        <div className="lb-calm-tabstrip">
          <div className="lb-tabs-scroll" role="tablist" aria-label="Browser tabs">
            {visibleTabs.map((tab) => {
              const isSel = tab.id === activeTabId;
              const isAgentTab = Boolean(tab.is_agent_tab);
              const isTabHumanControlled = Boolean(
                tab.control_owner === "human" || browser.tabControlOwners[tab.id] === "human"
              );
              const tabOwnerTid = tab.owner_thread_id ?? null;
              const belongsToOtherThread = Boolean(
                threadId && tabOwnerTid && tabOwnerTid !== threadId
              );
              const tabOwnerThreadTitle = tabOwnerTid
                ? threadTitleById.get(tabOwnerTid) || "Another thread"
                : null;
              const ownerTooltip = tab.owner_label || tab.owner_agent_id;
              const tabTitle = [
                isTabHumanControlled
                  ? tab.handoff_reason
                    ? `Human control · ${tab.handoff_reason}`
                    : "Human control active on this tab"
                  : "",
                belongsToOtherThread && tabOwnerThreadTitle
                  ? `Thread: ${tabOwnerThreadTitle}`
                  : isAgentTab && ownerTooltip
                    ? `Agent tab · ${ownerTooltip}`
                    : isAgentTab
                      ? "Agent tab"
                      : "",
                tab.title || "New Tab",
                tab.url,
              ]
                .filter(Boolean)
                .join("\n");

              return (
                <div
                  key={tab.id}
                  role="tab"
                  tabIndex={0}
                  aria-selected={isSel}
                  className={`lb-tab ${isSel ? "active" : ""} ${isAgentTab ? "is-agent-tab" : ""} ${
                    isTabHumanControlled ? "is-human-tab" : ""
                  } ${belongsToOtherThread ? "is-other-thread" : ""}`}
                  title={tabTitle}
                  onClick={() => void handleSelectTab(tab.id)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter" || e.key === " ") {
                      e.preventDefault();
                      void handleSelectTab(tab.id);
                    }
                  }}
                >
                  <span className="lb-tab-icon" aria-hidden="true">
                    {isTabHumanControlled ? (
                      <span className="lb-dot warn" />
                    ) : isSel ? (
                      <span className={`lb-dot ${wsState === "live" ? "live" : ""}`} />
                    ) : (
                      <svg
                        width="11"
                        height="11"
                        viewBox="0 0 24 24"
                        fill="none"
                        stroke="currentColor"
                        strokeWidth="2"
                      >
                        <circle cx="12" cy="12" r="9" />
                        <line x1="3" y1="12" x2="21" y2="12" />
                      </svg>
                    )}
                  </span>

                  <span className="lb-tab-title">{tab.title || "New Tab"}</span>

                  {isTabHumanControlled ? (
                    <span
                      className="lb-human-pill"
                      title={tab.handoff_reason || "You are driving this tab"}
                    >
                      <span className="lb-human-pill-dot" />
                      <span>Control</span>
                    </span>
                  ) : belongsToOtherThread ? (
                    <span
                      className="lb-thread-pill"
                      title={
                        tabOwnerThreadTitle
                          ? `Opened in "${tabOwnerThreadTitle}"`
                          : "Opened in another thread"
                      }
                    >
                      Other
                    </span>
                  ) : isAgentTab ? (
                    <span
                      className="lb-agent-pill"
                      title={ownerTooltip ? `Owned by ${ownerTooltip}` : "Background agent tab"}
                    >
                      <span className="lb-agent-pill-dot" />
                      <span>Agent</span>
                    </span>
                  ) : null}

                  {status.tabs.length > 1 && (
                    <button
                      type="button"
                      className="lb-tab-close"
                      title="Close tab"
                      aria-label={`Close ${tab.title || "tab"}`}
                      onClick={(e) => void handleCloseTab(tab.id, e)}
                    >
                      ×
                    </button>
                  )}
                </div>
              );
            })}
            <button
              type="button"
              className="lb-tab-new"
              title="Open new browser tab for this thread"
              aria-label="New tab"
              onClick={() => void handleNewTab()}
            >
              +
            </button>
            {threadId && threadTabs.length > 0 && hasOtherTabs && (
              <button
                type="button"
                className={`lb-scope-toggle ${tabScope === "all" ? "is-all" : ""}`}
                title={
                  tabScope === "all"
                    ? `Show only this thread's tabs (${threadTabs.length})`
                    : `Show all shared Chromium tabs (${allTabs.length})`
                }
                onClick={() => setTabScope(tabScope === "all" ? "thread" : "all")}
              >
                {tabScope === "all" ? `Thread (${threadTabs.length})` : `All (${allTabs.length})`}
              </button>
            )}
          </div>

          <div className="lb-control-cluster">
            {status.headed && (
              <span className="lb-state-pill is-headed" title="Native Chromium window is open">
                Native
              </span>
            )}

            {isHumanInControl ? (
              <span className="lb-state-pill is-human" title="You are currently driving this tab">
                <span className="lb-dot warn" />
                <span>In Control</span>
              </span>
            ) : isAgentActivelyDriving ? (
              <>
                <span
                  className="lb-state-pill is-driving"
                  title={`${
                    drivingOtherThreadTitle ? `${drivingOtherThreadTitle} · ` : ""
                  }${activeDriverName} is actively driving · ${hudLabel}`}
                >
                  <span className="lb-dot pulsing" />
                  <span>{drivingOtherThreadTitle ? "Other Thread" : "Agent Driving"}</span>
                </span>
                <button
                  type="button"
                  className="lb-take-btn"
                  disabled={controlBusy}
                  onClick={() => void handleTakeControl()}
                >
                  Take Control
                </button>
              </>
            ) : (
              <>
                <span
                  className="lb-state-pill is-live"
                  title={`Shared Chromium · ${viewportDims.width}×${viewportDims.height}`}
                >
                  <span className={`lb-dot ${wsState === "live" ? "live" : ""}`} />
                  <span>{wsState === "live" ? "Live" : wsState === "connecting" ? "Sync" : "Idle"}</span>
                </span>
                <button
                  type="button"
                  className="lb-take-btn"
                  disabled={controlBusy}
                  title="Pause agent browsing on this tab and take control"
                  onClick={() => void handleTakeControl()}
                >
                  Take Control
                </button>
              </>
            )}
          </div>
        </div>
      )}

      {/* Row 2: Minimal Calm OmniBar (5 Essentials: Nav, URL, Snap, ⋯ Menu, Max/Close) */}
      <form className="lb-calm-omnibar" onSubmit={(e) => void handleNavigateSubmit(e)}>
        <div className="lb-nav-btns">
          <button
            type="button"
            className="lb-btn-icon"
            title="Back"
            aria-label="Back"
            disabled={wsState !== "live"}
            onClick={() => sendWs({ type: "back" })}
          >
            <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
              <polyline points="15 18 9 12 15 6" />
            </svg>
          </button>
          <button
            type="button"
            className="lb-btn-icon"
            title="Forward"
            aria-label="Forward"
            disabled={wsState !== "live"}
            onClick={() => sendWs({ type: "forward" })}
          >
            <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
              <polyline points="9 18 15 12 9 6" />
            </svg>
          </button>
          <button
            type="button"
            className="lb-btn-icon"
            title="Reload"
            aria-label="Reload page"
            disabled={wsState !== "live"}
            onClick={() => sendWs({ type: "reload" })}
          >
            <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
              <polyline points="23 4 23 10 17 10" />
              <path d="M20.49 15a9 9 0 1 1-2.12-9.36L23 10" />
            </svg>
          </button>
        </div>

        <div className={`lb-url-box ${isUrlDirty ? "has-go" : ""}`}>
          <input
            type="text"
            className="lb-url-input"
            value={urlInput}
            onFocus={() => setUrlFocused(true)}
            onBlur={() => setUrlFocused(false)}
            onChange={(e) => setUrlInput(e.target.value)}
            placeholder="Enter URL (auto-launches browser)…"
            aria-label="Browser URL"
          />
          {isUrlDirty && (
            <button
              type="submit"
              className="lb-url-go"
              title="Navigate (Enter)"
              aria-label="Navigate to URL"
              disabled={starting}
            >
              <svg width="11" height="11" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.4" strokeLinecap="round" strokeLinejoin="round">
                <line x1="5" y1="12" x2="19" y2="12" />
                <polyline points="12 5 19 12 12 19" />
              </svg>
            </button>
          )}
        </div>

        <div className="lb-omni-actions">
          <button
            type="button"
            className="lb-snap-btn"
            title="Capture screenshot and attach directly to Chat"
            aria-label="Snap screenshot to Chat"
            disabled={wsState !== "live"}
            onClick={handleSnapToChat}
          >
            <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
              <path d="M23 19a2 2 0 0 1-2 2H3a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h4l2-3h6l2 3h4a2 2 0 0 1 2 2z" />
              <circle cx="12" cy="13" r="4" />
            </svg>
            <span>Snap</span>
          </button>

          {/* ⋯ Power Overflow Menu */}
          <div className="lb-menu-wrap" ref={menuWrapRef}>
            <button
              type="button"
              className={`lb-btn-icon ${menuOpen ? "is-open" : ""} ${pickMode ? "is-accent" : ""}`}
              title="Browser tools & settings"
              aria-label="Browser tools menu"
              aria-expanded={menuOpen}
              onClick={() => setMenuOpen((o) => !o)}
            >
              <svg width="15" height="15" viewBox="0 0 24 24" fill="currentColor">
                <circle cx="5" cy="12" r="1.8" />
                <circle cx="12" cy="12" r="1.8" />
                <circle cx="19" cy="12" r="1.8" />
              </svg>
              {hasMenuErrorDot && <span className="lb-badge-dot" />}
              {hasMenuWarnDot && <span className="lb-badge-dot warn" />}
            </button>

            {menuOpen && (
              <div className="lb-overflow-menu" role="menu">
                {/* Auto-open toggle */}
                <button
                  type="button"
                  role="menuitemcheckbox"
                  aria-checked={autoOpenOnAgentBrowse}
                  className="lb-menu-item"
                  onClick={() => browserActions.setAutoOpen(!autoOpenOnAgentBrowse)}
                >
                  <span className="lb-menu-item-left">
                    <span className="lb-menu-item-icon">
                      <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2">
                        <rect x="3" y="4" width="18" height="16" rx="2" />
                        <line x1="14" y1="4" x2="14" y2="20" />
                      </svg>
                    </span>
                    <span>Auto-open when Jarvis browses</span>
                  </span>
                  <span className={`lb-toggle-track ${autoOpenOnAgentBrowse ? "on" : ""}`}>
                    <span className="lb-toggle-thumb" />
                  </span>
                </button>

                {/* Pick Element → Ask Jarvis */}
                <button
                  type="button"
                  role="menuitem"
                  className={`lb-menu-item ${pickMode ? "is-active" : ""}`}
                  disabled={wsState !== "live"}
                  onClick={() => {
                    setPickMode((prev) => {
                      if (prev) setHoverElement(null);
                      else setPickedElement(null);
                      return !prev;
                    });
                    setMenuOpen(false);
                  }}
                >
                  <span className="lb-menu-item-left">
                    <span className="lb-menu-item-icon">
                      <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2">
                        <circle cx="12" cy="12" r="8" />
                        <path d="M12 2v4M12 18v4M2 12h4M18 12h4" />
                      </svg>
                    </span>
                    <span>Pick Element → Ask Jarvis</span>
                  </span>
                  {pickMode && <span className="lb-menu-item-right">Active</span>}
                </button>

                <div className="lb-menu-sep" />

                {/* Viewport inline selector */}
                <div className="lb-menu-section-label">Viewport</div>
                <div className="lb-menu-viewport-block">
                  <div className="lb-vp-pills">
                    {VIEWPORT_PRESETS.map((p) => (
                      <button
                        key={p.id}
                        type="button"
                        className={`lb-vp-pill ${presetId === p.id ? "active" : ""}`}
                        disabled={wsState !== "live"}
                        onClick={() => handlePresetChange(p.id)}
                      >
                        {p.shortLabel}
                      </button>
                    ))}
                  </div>

                  {status?.running && (
                    <div className="lb-vp-extra-row">
                      <span className="lb-vp-dim-label">
                        {viewportDims.width}×{viewportDims.height}
                        {isMobileEmulated ? " · Touch" : ""}
                      </span>

                      {presetId === "custom" ? (
                        <div className="lb-vp-custom-inputs">
                          <input
                            type="number"
                            min={280}
                            max={2560}
                            value={customW}
                            onChange={(e) => setCustomW(e.target.value)}
                            onBlur={() => applyViewportToCdp("custom", false, customW, customH)}
                            onKeyDown={(e) => {
                              if (e.key === "Enter") {
                                e.preventDefault();
                                applyViewportToCdp("custom", false, customW, customH);
                              }
                            }}
                            aria-label="Custom width"
                          />
                          <span>×</span>
                          <input
                            type="number"
                            min={280}
                            max={2000}
                            value={customH}
                            onChange={(e) => setCustomH(e.target.value)}
                            onBlur={() => applyViewportToCdp("custom", false, customW, customH)}
                            onKeyDown={(e) => {
                              if (e.key === "Enter") {
                                e.preventDefault();
                                applyViewportToCdp("custom", false, customW, customH);
                              }
                            }}
                            aria-label="Custom height"
                          />
                        </div>
                      ) : presetId !== "fit" ? (
                        <button
                          type="button"
                          className={`lb-vp-pill ${rotated ? "active" : ""}`}
                          disabled={wsState !== "live"}
                          onClick={handleRotate}
                        >
                          Rotate
                        </button>
                      ) : null}
                    </div>
                  )}
                </div>

                <div className="lb-menu-sep" />

                {/* DevTools Drawer */}
                <div className="lb-menu-section-label">DevTools Drawer</div>
                <button
                  type="button"
                  role="menuitem"
                  className={`lb-menu-item ${drawerTab === "console" ? "is-active" : ""}`}
                  disabled={!status?.running}
                  onClick={() => {
                    setDrawerTab((t) => (t === "console" ? "none" : "console"));
                    setMenuOpen(false);
                  }}
                >
                  <span className="lb-menu-item-left">
                    <span className="lb-menu-item-icon">
                      <svg width="13.5" height="13.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2">
                        <polyline points="4 17 10 11 4 5" />
                        <line x1="12" y1="19" x2="20" y2="19" />
                      </svg>
                    </span>
                    <span>Console</span>
                  </span>
                  <span className="lb-menu-item-right">
                    {errorCount > 0 ? (
                      <span className="lb-count-badge err">{errorCount}</span>
                    ) : warnCount > 0 ? (
                      <span className="lb-count-badge warn">{warnCount}</span>
                    ) : consoleLogs.length > 0 ? (
                      <span className="lb-count-badge">{consoleLogs.length}</span>
                    ) : null}
                  </span>
                </button>

                <button
                  type="button"
                  role="menuitem"
                  className={`lb-menu-item ${drawerTab === "network" ? "is-active" : ""}`}
                  disabled={!status?.running}
                  onClick={() => {
                    setDrawerTab((t) => (t === "network" ? "none" : "network"));
                    setMenuOpen(false);
                  }}
                >
                  <span className="lb-menu-item-left">
                    <span className="lb-menu-item-icon">
                      <svg width="13.5" height="13.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2">
                        <path d="M5 12h14M12 5l7 7-7 7" />
                      </svg>
                    </span>
                    <span>Network</span>
                  </span>
                  <span className="lb-menu-item-right">
                    {failedNetCount > 0 ? (
                      <span className="lb-count-badge err">{failedNetCount}</span>
                    ) : networkEntries.length > 0 ? (
                      <span className="lb-count-badge">{networkEntries.length}</span>
                    ) : null}
                  </span>
                </button>

                <button
                  type="button"
                  role="menuitem"
                  className={`lb-menu-item ${drawerTab === "captures" ? "is-active" : ""}`}
                  disabled={!status?.running}
                  onClick={() => {
                    setDrawerTab((t) => (t === "captures" ? "none" : "captures"));
                    setMenuOpen(false);
                  }}
                >
                  <span className="lb-menu-item-left">
                    <span className="lb-menu-item-icon">
                      <svg width="13.5" height="13.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2">
                        <rect x="3" y="3" width="18" height="18" rx="2" />
                        <circle cx="8.5" cy="8.5" r="1.5" />
                        <polyline points="21 15 16 10 5 21" />
                      </svg>
                    </span>
                    <span>Captures</span>
                  </span>
                  <span className="lb-menu-item-right">
                    {allCaptures.length > 0 && (
                      <span className="lb-count-badge">{allCaptures.length}</span>
                    )}
                  </span>
                </button>

                <div className="lb-menu-sep" />

                {/* Native Pop-Out / Return to Background */}
                <button
                  type="button"
                  role="menuitem"
                  className="lb-menu-item"
                  disabled={popoutBusy}
                  onClick={() => {
                    setMenuOpen(false);
                    void browserActions.togglePopout();
                  }}
                >
                  <span className="lb-menu-item-left">
                    <span className="lb-menu-item-icon">
                      <svg width="13.5" height="13.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2">
                        <path d="M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6" />
                        <polyline points="15 3 21 3 21 9" />
                        <line x1="10" y1="14" x2="21" y2="3" />
                      </svg>
                    </span>
                    <span>
                      {popoutBusy
                        ? "Switching window…"
                        : status?.headed
                          ? "Return to Background"
                          : "Pop Out Native Window"}
                    </span>
                  </span>
                  {status?.headed && <span className="lb-headed-pill">Open</span>}
                </button>

                {/* Copy Current URL */}
                <button
                  type="button"
                  role="menuitem"
                  className="lb-menu-item"
                  disabled={!currentUrl || currentUrl === "about:blank"}
                  onClick={() => {
                    handleCopyText("url", currentUrl);
                    setMenuOpen(false);
                  }}
                >
                  <span className="lb-menu-item-left">
                    <span className="lb-menu-item-icon">
                      <svg width="13.5" height="13.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2">
                        <rect x="9" y="9" width="13" height="13" rx="2" />
                        <path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1" />
                      </svg>
                    </span>
                    <span>{copiedFlag === "url" ? "Copied URL" : "Copy Current URL"}</span>
                  </span>
                </button>

                {/* Stop Browser */}
                {status?.running && status.managed && (
                  <>
                    <div className="lb-menu-sep" />
                    <button
                      type="button"
                      role="menuitem"
                      className="lb-menu-item is-danger"
                      onClick={() => void handleStopBrowser()}
                    >
                      <span className="lb-menu-item-left">
                        <span className="lb-menu-item-icon">
                          <svg width="13.5" height="13.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2">
                            <rect x="6" y="6" width="12" height="12" rx="2" />
                          </svg>
                        </span>
                        <span>Stop Browser</span>
                      </span>
                    </button>
                  </>
                )}
              </div>
            )}
          </div>

          {!embeddedInWorkbench && (onToggleMaximize || onClose) && (
            <span className="lb-omni-divider" aria-hidden="true" />
          )}

          {!embeddedInWorkbench && onToggleMaximize && (
            <button
              type="button"
              className={`lb-btn-icon ${isMaximized ? "is-active" : ""}`}
              title={isMaximized ? "Restore split view" : "Maximize browser stage"}
              aria-label={isMaximized ? "Restore browser stage" : "Maximize browser stage"}
              onClick={onToggleMaximize}
            >
              {isMaximized ? (
                <svg width="13.5" height="13.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
                  <polyline points="4 14 10 14 10 20" />
                  <polyline points="20 10 14 10 14 4" />
                  <line x1="14" y1="10" x2="21" y2="3" />
                  <line x1="3" y1="21" x2="10" y2="14" />
                </svg>
              ) : (
                <svg width="13.5" height="13.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
                  <polyline points="15 3 21 3 21 9" />
                  <polyline points="9 21 3 21 3 15" />
                  <line x1="21" y1="3" x2="14" y2="10" />
                  <line x1="3" y1="21" x2="10" y2="14" />
                </svg>
              )}
            </button>
          )}

          {!embeddedInWorkbench && onClose && (
            <button
              type="button"
              className="lb-btn-icon"
              title="Close browser stage"
              aria-label="Close browser stage"
              onClick={onClose}
            >
              <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
                <line x1="18" y1="6" x2="6" y2="18" />
                <line x1="6" y1="6" x2="18" y2="18" />
              </svg>
            </button>
          )}
        </div>
      </form>

      {/* Subtle Context Strip when viewing a tab owned by another thread */}
      {status?.running && isOtherThreadTab && (
        <div className="lb-thread-context-strip" role="status">
          <span className="lb-thread-context-text truncate">
            Viewing tab from <strong>{otherThreadTitle}</strong>
          </span>
          <div className="lb-thread-context-actions">
            <button
              type="button"
              className="lb-thread-context-btn"
              onClick={() => void handleNewTab()}
              title="Open a fresh tab dedicated to this thread"
            >
              + New tab
            </button>
            <button
              type="button"
              className="lb-thread-context-btn"
              onClick={() => void handleAttachActiveTabToThread()}
              title="Attach this tab to the current thread"
            >
              Attach here
            </button>
            {activeTabOwnerThreadId && onSelectThread && (
              <button
                type="button"
                className="lb-thread-context-btn is-link"
                onClick={() => onSelectThread(activeTabOwnerThreadId)}
              >
                Open thread →
              </button>
            )}
          </div>
        </div>
      )}

      {/* Amber "You're in control" Banner (right below OmniBar when human has control) */}
      {isHumanInControl && (
        <div className="lb-handoff-banner" role="status">
          <div className="lb-handoff-top">
            <div className="lb-handoff-info">
              <span className="lb-handoff-title">
                <span className="lb-dot warn" />
                <span>You&apos;re in control</span>
              </span>
              {isOtherThreadHandoff && handoffThreadTitle && (
                <span className="lb-handoff-reason">
                  (requested by <strong>{handoffThreadTitle}</strong>)
                </span>
              )}
              {handoffReason && (
                <span className="lb-handoff-reason">— {handoffReason}</span>
              )}
            </div>
            {isOtherThreadHandoff && handoffOwnerThreadId && onSelectThread && (
              <button
                type="button"
                className="lb-thread-context-btn is-link"
                onClick={() => onSelectThread(handoffOwnerThreadId)}
              >
                Go to thread →
              </button>
            )}
          </div>
          <form className="lb-handoff-form" onSubmit={(e) => void handleHandBackSubmit(e)}>
            <input
              type="text"
              className="lb-handoff-input"
              value={handoffNote}
              onChange={(e) => setHandoffNote(e.target.value)}
              placeholder="Optional note for Jarvis…"
              aria-label="Optional note for Jarvis when handing back control"
            />
            <button
              type="submit"
              className="lb-handback-btn"
              disabled={controlBusy}
            >
              {controlBusy ? "Handing back…" : "Hand Back to Jarvis"}
            </button>
          </form>
        </div>
      )}

      {error && (
        <div className="lb-error-strip">
          <span>{error}</span>
          <div className="lb-error-actions">
            {status?.running && activeTabId && (
              <button
                type="button"
                className="lb-thread-context-btn"
                onClick={handleManualReconnect}
              >
                Reconnect
              </button>
            )}
            <button
              type="button"
              className="lb-error-dismiss"
              aria-label="Dismiss error"
              onClick={() => setError(null)}
            >
              ×
            </button>
          </div>
        </div>
      )}

      {/* Main Content: Calm Stopped State OR Live Co-Browsing Stage */}
      {!status?.running ? (
        <div className="lb-empty-stage">
          <div className="lb-empty-icon" aria-hidden="true">
            <svg width="22" height="22" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.7" strokeLinecap="round" strokeLinejoin="round">
              <circle cx="12" cy="12" r="9.5" />
              <path d="M2.5 12h19" />
              <path d="M12 2.5a14.5 14.5 0 0 1 0 19" />
              <path d="M12 2.5a14.5 14.5 0 0 0 0 19" />
            </svg>
          </div>
          <div className="lb-empty-copy">
            <h3 className="lb-empty-title">Live Browser</h3>
            <p className="lb-empty-sub">
              Shared persistent browser — logins stay saved across threads and runs
            </p>
          </div>
          <form
            className="lb-empty-form"
            onSubmit={(e) => {
              e.preventDefault();
              void handleLaunchBrowser(emptyUrlInput.trim() || undefined);
            }}
          >
            <input
              type="text"
              className="lb-empty-url"
              value={emptyUrlInput}
              onChange={(e) => setEmptyUrlInput(e.target.value)}
              placeholder="https://… (optional)"
              aria-label="Initial URL to open"
            />
            <button type="submit" className="lb-launch-btn" disabled={starting}>
              {starting ? "Launching…" : "Launch Browser"}
            </button>
          </form>
        </div>
      ) : (
        <>
          <div
            ref={viewportRef}
            tabIndex={0}
            className={`lb-stage ${viewportFocused ? "focused" : ""} ${
              pickMode ? "picking" : ""
            } ${isAgentActivelyDriving ? "is-agent-driving" : ""} ${
              isHumanInControl ? "is-human-control" : ""
            }`}
            onFocus={() => setViewportFocused(true)}
            onBlur={() => setViewportFocused(false)}
            onKeyDown={handleKeyDown}
            onKeyUp={handleKeyUp}
            onPaste={handlePaste}
            onMouseLeave={() => {
              if (pickMode) setHoverElement(null);
            }}
          >
            {frameSrc ? (
              <img
                ref={imgRef}
                src={frameSrc}
                alt="Live shared browser viewport"
                className={`lb-stage-img ${presetId === "fit" ? "fit-mode" : ""}`}
                draggable={false}
                onContextMenu={(e) => e.preventDefault()}
                onMouseDown={handleMouseDown}
                onMouseUp={handleMouseUp}
                onMouseMove={handleMouseMove}
              />
            ) : (
              <div className="lb-stage-placeholder">
                <span>
                  {wsState === "connecting"
                    ? "Connecting to shared browser…"
                    : wsState === "error"
                      ? "Browser stream disconnected."
                      : "Enter a URL above or ask Jarvis to browse."}
                </span>
                {(wsState === "error" || (wsState === "idle" && activeTabId)) && (
                  <button
                    type="button"
                    className="lb-reconnect-btn"
                    onClick={handleManualReconnect}
                  >
                    Reconnect stream
                  </button>
                )}
              </div>
            )}

            {/* Element Picker Active Banner */}
            {pickMode && (
              <div className="lb-pick-hint">
                <span>Click any element to inspect · Esc to cancel</span>
                <button
                  type="button"
                  className="lb-pick-cancel"
                  onClick={() => {
                    setPickMode(false);
                    setHoverElement(null);
                  }}
                >
                  Cancel
                </button>
              </div>
            )}

            {/* Real-time Element Picker Highlight Overlay */}
            {overlayStyle && activeHighlight && (
              <div className="rp-picker-overlay" style={overlayStyle}>
                <span className="rp-picker-tag">
                  &lt;{activeHighlight.tag}
                  {activeHighlight.id ? `#${activeHighlight.id}` : ""}
                  {activeHighlight.classes.length > 0 ? `.${activeHighlight.classes[0]}` : ""}&gt;{" "}
                  {activeHighlight.rect.width}×{activeHighlight.rect.height}
                </span>
              </div>
            )}

            {/* Gentle 1-Click Driving Protection Prompt */}
            {showDrivingPrompt && isAgentActivelyDriving && (
              <div className="lb-driving-prompt" role="alert">
                <span>Jarvis is driving · Click &ldquo;Take Control&rdquo; to interact</span>
                <button
                  type="button"
                  className="lb-driving-prompt-btn"
                  disabled={controlBusy}
                  onClick={() => void handleTakeControl()}
                >
                  Take Control
                </button>
                <button
                  type="button"
                  className="lb-driving-prompt-close"
                  aria-label="Dismiss notice"
                  onClick={() => setShowDrivingPrompt(false)}
                >
                  ×
                </button>
              </div>
            )}

            {/* Translucent Live Action HUD */}
            {isAgentActivelyDriving && (
              <div className="lb-action-hud" aria-live="polite">
                <span className="lb-dot pulsing" />
                <span className="lb-action-hud-agent">{activeDriverName}</span>
                <span className="lb-action-hud-sep">·</span>
                <span className="lb-action-hud-label">{hudLabel}</span>
              </div>
            )}
          </div>

          {/* Picked Element Action Card (Point-and-Prompt) */}
          {pickedElement && (
            <form className="rp-picked-card" onSubmit={handleSendPickedElement}>
              <div className="rp-picked-head">
                <div className="rp-picked-meta truncate">
                  <span className="rp-picked-badge">&lt;{pickedElement.tag}&gt;</span>
                  <code className="rp-picked-sel truncate" title={pickedElement.selector}>
                    {pickedElement.selector}
                  </code>
                </div>
                <div className="rp-picked-actions">
                  <button
                    type="button"
                    className="rp-link-btn"
                    onClick={() => handleCopyText("selector", pickedElement.selector)}
                  >
                    {copiedFlag === "selector" ? "Copied" : "Copy"}
                  </button>
                  <button
                    type="button"
                    className="rp-link-btn"
                    onClick={() => setPickedElement(null)}
                    aria-label="Dismiss picked element"
                  >
                    ×
                  </button>
                </div>
              </div>
              {pickedElement.text && (
                <div className="rp-picked-text truncate">“{pickedElement.text}”</div>
              )}
              <div className="rp-picked-prompt-row">
                <input
                  type="text"
                  className="rp-url-input"
                  value={elementNote}
                  onChange={(e) => setElementNote(e.target.value)}
                  placeholder="Tell Jarvis what to do with this element…"
                  autoFocus
                />
                <button type="submit" className="rp-mini-btn rp-mini-btn-accent">
                  Send
                </button>
              </div>
            </form>
          )}

          {/* Collapsible DevTools Drawer: Console | Network | Captures (toggled from ⋯ menu) */}
          {drawerTab !== "none" && (
            <div className="lb-drawer-shell">
              <div className="lb-drawer-bar">
                <div className="lb-drawer-tabs">
                  <button
                    type="button"
                    className={`lb-drawer-tab ${drawerTab === "console" ? "active" : ""}`}
                    onClick={() => setDrawerTab("console")}
                  >
                    <span>Console</span>
                    {errorCount > 0 ? (
                      <span className="lb-count-badge err">{errorCount}</span>
                    ) : warnCount > 0 ? (
                      <span className="lb-count-badge warn">{warnCount}</span>
                    ) : null}
                  </button>
                  <button
                    type="button"
                    className={`lb-drawer-tab ${drawerTab === "network" ? "active" : ""}`}
                    onClick={() => setDrawerTab("network")}
                  >
                    <span>Network</span>
                    {failedNetCount > 0 ? (
                      <span className="lb-count-badge err">{failedNetCount}</span>
                    ) : networkEntries.length > 0 ? (
                      <span className="lb-count-badge">{networkEntries.length}</span>
                    ) : null}
                  </button>
                  <button
                    type="button"
                    className={`lb-drawer-tab ${drawerTab === "captures" ? "active" : ""}`}
                    onClick={() => setDrawerTab("captures")}
                  >
                    <span>Captures</span>
                    {allCaptures.length > 0 && (
                      <span className="lb-count-badge">{allCaptures.length}</span>
                    )}
                  </button>
                </div>

                <div className="lb-drawer-right">
                  <span className="lb-vp-dim-label">
                    {viewportDims.width}×{viewportDims.height}
                  </span>
                  <button
                    type="button"
                    className="lb-drawer-close"
                    title="Close DevTools drawer"
                    aria-label="Close DevTools drawer"
                    onClick={() => setDrawerTab("none")}
                  >
                    ×
                  </button>
                </div>
              </div>

              {drawerTab === "console" && (
                <>
                  <div className="rp-dt-header">
                    <div className="rp-seg">
                      {(["all", "error", "warn"] as const).map((f) => (
                        <button
                          key={f}
                          type="button"
                          className={`rp-seg-btn ${consoleFilter === f ? "active" : ""}`}
                          onClick={() => setConsoleFilter(f)}
                        >
                          {f === "all"
                            ? `All (${consoleLogs.length})`
                            : f === "error"
                              ? `Errors (${errorCount})`
                              : `Warns (${warnCount})`}
                        </button>
                      ))}
                    </div>
                    <div className="rp-dt-actions">
                      {consoleLogs.length > 0 && (
                        <button
                          type="button"
                          className="rp-mini-btn rp-mini-btn-accent"
                          onClick={handleSendConsoleErrors}
                          title="Send console errors & warnings to Jarvis chat"
                        >
                          Ask Jarvis
                        </button>
                      )}
                      <button
                        type="button"
                        className="rp-link-btn"
                        onClick={() => setConsoleLogs([])}
                      >
                        Clear
                      </button>
                    </div>
                  </div>
                  <div className="rp-dt-list">
                    {filteredConsole.length === 0 ? (
                      <div className="rp-dt-empty">No console entries yet.</div>
                    ) : (
                      filteredConsole.map((entry) => (
                        <div key={entry.id} className={`rp-dt-row rp-console-${entry.level}`}>
                          <span className="rp-dt-lvl">{entry.level}</span>
                          <span className="rp-dt-msg">{entry.text}</span>
                          {entry.url && (
                            <span className="rp-dt-src truncate">
                              {shortUrlPath(entry.url)}
                              {entry.line != null ? `:${entry.line}` : ""}
                            </span>
                          )}
                        </div>
                      ))
                    )}
                  </div>
                </>
              )}

              {drawerTab === "network" && (
                <>
                  <div className="rp-dt-header">
                    <div className="rp-seg">
                      {(["all", "xhr", "failed"] as const).map((f) => (
                        <button
                          key={f}
                          type="button"
                          className={`rp-seg-btn ${networkFilter === f ? "active" : ""}`}
                          onClick={() => setNetworkFilter(f)}
                        >
                          {f === "all"
                            ? `All (${networkEntries.length})`
                            : f === "xhr"
                              ? "Fetch/XHR"
                              : `Failed (${failedNetCount})`}
                        </button>
                      ))}
                    </div>
                    <div className="rp-dt-actions">
                      {failedNetCount > 0 && (
                        <button
                          type="button"
                          className="rp-mini-btn rp-mini-btn-accent"
                          onClick={handleSendFailedNetwork}
                          title="Send failed network requests to Jarvis chat"
                        >
                          Debug Failed
                        </button>
                      )}
                      <button
                        type="button"
                        className="rp-link-btn"
                        onClick={() => setNetworkEntries([])}
                      >
                        Clear
                      </button>
                    </div>
                  </div>
                  <div className="rp-dt-list">
                    {filteredNetwork.length === 0 ? (
                      <div className="rp-dt-empty">No network requests recorded yet.</div>
                    ) : (
                      filteredNetwork.map((req) => (
                        <div
                          key={req.requestId}
                          className={`rp-dt-row rp-net-row ${req.failed ? "failed" : ""}`}
                          title={req.url}
                        >
                          <span className="rp-net-method">{req.method}</span>
                          <span
                            className={`rp-net-status ${
                              req.failed
                                ? "err"
                                : req.status && req.status >= 300
                                  ? "warn"
                                  : req.status
                                    ? "ok"
                                    : "pending"
                            }`}
                          >
                            {req.status ?? (req.failed ? "ERR" : "…")}
                          </span>
                          <span className="rp-net-url truncate">{shortUrlPath(req.url)}</span>
                          <span className="rp-net-type">
                            {req.durationMs != null ? `${req.durationMs}ms` : req.resourceType}
                          </span>
                        </div>
                      ))
                    )}
                  </div>
                </>
              )}

              {drawerTab === "captures" && (
                <>
                  <div className="rp-dt-header">
                    <span className="muted" style={{ fontSize: 11 }}>
                      Snapshots &amp; Playwright captures ({allCaptures.length})
                    </span>
                    {localSnapshots.length > 0 && (
                      <button
                        type="button"
                        className="rp-link-btn"
                        onClick={() => browserActions.clearLocalSnapshots(threadId)}
                      >
                        Clear snaps
                      </button>
                    )}
                  </div>
                  <div className="rp-dt-list rp-captures-strip">
                    {allCaptures.length === 0 ? (
                      <div className="rp-dt-empty">Click Snap above to capture a screenshot.</div>
                    ) : (
                      allCaptures.map((shot) => (
                        <button
                          key={shot.id}
                          type="button"
                          className="rp-capture-thumb"
                          onClick={() => onOpenLightbox(shot)}
                          title={shot.label || "Snapshot"}
                        >
                          <img src={shot.data_url} alt={shot.label || "Capture"} />
                          <span className="truncate">{shot.label || "Snapshot"}</span>
                        </button>
                      ))
                    )}
                  </div>
                </>
              )}
            </div>
          )}
        </>
      )}
    </div>
  );
};
