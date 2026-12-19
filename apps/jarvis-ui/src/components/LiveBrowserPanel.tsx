import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { jarvisClient } from "../lib/client";
import type { BrowserStatus, ImageAttachment } from "../types/jarvis";

interface LiveBrowserPanelProps {
  capturedScreenshots: ImageAttachment[];
  onSendToChat: (prompt: string) => void;
  onOpenLightbox: (shot: ImageAttachment) => void;
  isMaximized?: boolean;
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
  { id: "desktop", label: "Desktop · 1280×800", shortLabel: "1280×800", width: 1280, height: 800, mobile: false, dpr: 1 },
  { id: "wide", label: "Wide · 1440×900", shortLabel: "1440×900", width: 1440, height: 900, mobile: false, dpr: 1 },
  { id: "tablet", label: "Tablet · 768×1024", shortLabel: "Tablet", width: 768, height: 1024, mobile: true, dpr: 2 },
  { id: "mobile", label: "Mobile · 390×844", shortLabel: "Mobile", width: 390, height: 844, mobile: true, dpr: 2 },
  { id: "custom", label: "Custom Size…", shortLabel: "Custom", width: 1024, height: 768, mobile: false, dpr: 1 },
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
  capturedScreenshots,
  onSendToChat,
  onOpenLightbox,
  isMaximized = false,
}) => {
  const [status, setStatus] = useState<BrowserStatus | null>(null);
  const [activeTabId, setActiveTabId] = useState<string | null>(null);
  const [urlInput, setUrlInput] = useState("");
  const [urlFocused, setUrlFocused] = useState(false);
  const urlFocusedRef = useRef(false);
  const [starting, setStarting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [copiedFlag, setCopiedFlag] = useState<"url" | "selector" | null>(null);

  // Live screencast & viewport emulation state
  const [wsState, setWsState] = useState<"idle" | "connecting" | "live" | "error">("idle");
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

  // DevTools bottom drawer state (Console, Network, Captures)
  const [drawerTab, setDrawerTab] = useState<"none" | "console" | "network" | "captures">("none");
  const [consoleLogs, setConsoleLogs] = useState<ConsoleEntry[]>([]);
  const [consoleFilter, setConsoleFilter] = useState<"all" | "error" | "warn">("all");
  const [networkEntries, setNetworkEntries] = useState<NetworkEntry[]>([]);
  const [networkFilter, setNetworkFilter] = useState<"all" | "xhr" | "failed">("all");
  const [localSnapshots, setLocalSnapshots] = useState<ImageAttachment[]>([]);

  const wsRef = useRef<WebSocket | null>(null);
  const imgRef = useRef<HTMLImageElement>(null);
  const viewportRef = useRef<HTMLDivElement>(null);
  const lastMoveSentRef = useRef<number>(0);
  const lastInspectSentRef = useRef<number>(0);
  const lastFitSizeRef = useRef<{ w: number; h: number }>({ w: 0, h: 0 });
  const activeTabUrlRef = useRef<string>("");
  const lastManualTabSwitchAtRef = useRef<number>(0);
  const lastServerTargetIdRef = useRef<string | null>(null);
  const pasteHandledAtRef = useRef<number>(0);
  const presetIdRef = useRef<ViewportPresetId>(presetId);
  presetIdRef.current = presetId;

  const allCaptures = useMemo(
    () => [...localSnapshots, ...capturedScreenshots],
    [localSnapshots, capturedScreenshots]
  );

  useEffect(() => {
    urlFocusedRef.current = urlFocused;
  }, [urlFocused]);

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

  // Keep latest applyViewportToCdp in a ref for ws.onopen
  const applyViewportRef = useRef<() => void>(() => {});
  useEffect(() => {
    applyViewportRef.current = () => applyViewportToCdp(presetId, rotated, customW, customH);
  }, [applyViewportToCdp, presetId, rotated, customW, customH]);

  const refreshStatus = useCallback(async () => {
    try {
      const s = await jarvisClient.getBrowserStatus();
      setStatus(s);
      const serverTarget = s.active_target_id ?? null;
      const prevServerTarget = lastServerTargetIdRef.current;
      lastServerTargetIdRef.current = serverTarget;
      const recentlySwitchedManually = Date.now() - lastManualTabSwitchAtRef.current < 3500;

      setActiveTabId((prev) => {
        if (!s.running || s.tabs.length === 0) return null;
        const serverTargetValid = Boolean(serverTarget && s.tabs.some((t) => t.id === serverTarget));
        // Auto-follow when backend active_target_id changes (e.g. agent opens/switches tab in Playwright)
        if (
          serverTargetValid &&
          serverTarget &&
          serverTarget !== prev &&
          serverTarget !== prevServerTarget &&
          !recentlySwitchedManually
        ) {
          return serverTarget;
        }
        if (prev && s.tabs.some((t) => t.id === prev)) return prev;
        return (serverTargetValid ? serverTarget : null) ?? s.tabs[0]?.id ?? null;
      });
    } catch {
      // ignore transient errors
    }
  }, []);

  useEffect(() => {
    void refreshStatus();
    const timer = window.setInterval(() => {
      void refreshStatus();
    }, 3000);
    return () => window.clearInterval(timer);
  }, [refreshStatus]);

  const activeTab = status?.tabs.find((t) => t.id === activeTabId) ?? null;
  useEffect(() => {
    activeTabUrlRef.current = activeTab?.url || "";
    if (!urlFocused && activeTab?.url) {
      setUrlInput(activeTab.url === "about:blank" ? "" : activeTab.url);
    }
  }, [activeTab?.url, urlFocused]);

  // Auto-Fit ResizeObserver when presetId === "fit" (also re-syncs on wsState === "live" and isMaximized toggle)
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

    // Immediate sync right after WebSocket connects or maximize state toggles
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

  // Connect CDP screencast WebSocket whenever activeTabId changes
  useEffect(() => {
    if (!status?.running || !activeTabId) {
      if (wsRef.current) {
        wsRef.current.close();
        wsRef.current = null;
      }
      setWsState("idle");
      return;
    }

    setWsState("connecting");
    setError(null);
    setHoverElement(null);
    setPickedElement(null);
    const ws = new WebSocket(jarvisClient.getBrowserWebSocketUrl(activeTabId));
    wsRef.current = ws;

    ws.onopen = () => {
      setWsState("live");
      // For fixed presets, apply viewport immediately upon attaching (fit preset syncs in the live effect above)
      if (presetIdRef.current !== "fit") {
        window.setTimeout(() => applyViewportRef.current(), 80);
      }
    };

    ws.onmessage = (event) => {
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
          const snap: ImageAttachment = {
            id: `snap_${Date.now()}`,
            mime_type: "image/png",
            data_url: `data:image/png;base64,${msg.data}`,
            label: `${activeTabUrlRef.current || "Browser"} (${msg.width ?? viewportDims.width}×${msg.height ?? viewportDims.height})`,
          };
          setLocalSnapshots((prev) => [snap, ...prev].slice(0, 20));
          onOpenLightbox(snap);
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
      setWsState("error");
    };

    ws.onclose = () => {
      if (wsRef.current === ws) {
        wsRef.current = null;
      }
      setWsState((cur) => (cur === "error" ? "error" : "idle"));
    };

    return () => {
      if (wsRef.current === ws) {
        wsRef.current = null;
      }
      ws.close();
    };
  }, [status?.running, activeTabId, refreshStatus, onOpenLightbox]);

  const handleLaunchBrowser = async (initialUrl?: string) => {
    if (starting) return;
    setStarting(true);
    setError(null);
    try {
      const s = await jarvisClient.startSharedBrowser();
      setStatus(s);
      let targetId = s.active_target_id ?? s.tabs[0]?.id ?? null;
      if (initialUrl) {
        const cleanUrl = normalizeUrl(initialUrl);
        if (cleanUrl) {
          const tab = await jarvisClient.newBrowserTab(cleanUrl);
          targetId = tab.id;
          lastManualTabSwitchAtRef.current = Date.now();
          lastServerTargetIdRef.current = targetId;
          setUrlInput(cleanUrl);
          await refreshStatus();
        }
      }
      lastServerTargetIdRef.current = targetId;
      setActiveTabId(targetId);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setStarting(false);
    }
  };

  const handleStopBrowser = async () => {
    try {
      if (wsRef.current) {
        wsRef.current.close();
        wsRef.current = null;
      }
      const s = await jarvisClient.stopSharedBrowser();
      setStatus(s);
      setActiveTabId(null);
      setFrameSrc(null);
      setWsState("idle");
      setPickMode(false);
      setHoverElement(null);
      setPickedElement(null);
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
    sendWs({ type: "navigate", url: targetUrl });
    viewportRef.current?.focus();
  };

  const handleNewTab = async () => {
    try {
      const tab = await jarvisClient.newBrowserTab("about:blank");
      lastManualTabSwitchAtRef.current = Date.now();
      lastServerTargetIdRef.current = tab.id;
      setActiveTabId(tab.id);
      setUrlInput("");
      setFrameSrc(null);
      setConsoleLogs([]);
      setNetworkEntries([]);
      await refreshStatus();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  const handleSelectTab = async (id: string) => {
    lastManualTabSwitchAtRef.current = Date.now();
    lastServerTargetIdRef.current = id;
    setActiveTabId(id);
    setFrameSrc(null);
    setConsoleLogs([]);
    setNetworkEntries([]);
    setHoverElement(null);
    setPickedElement(null);
    try {
      await jarvisClient.activateBrowserTab(id);
    } catch {
      // ignore
    }
  };

  const handleCloseTab = async (id: string, e: React.MouseEvent) => {
    e.stopPropagation();
    try {
      lastManualTabSwitchAtRef.current = Date.now();
      const s = await jarvisClient.closeBrowserTab(id);
      setStatus(s);
      if (activeTabId === id) {
        const nextId = s.active_target_id ?? s.tabs[0]?.id ?? null;
        lastServerTargetIdRef.current = nextId;
        setActiveTabId(nextId);
        setFrameSrc(null);
      }
    } catch {
      // ignore
    }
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
    window.setTimeout(() => setCopiedFlag((c) => (c === kind ? null : c)), 1400);
  };

  // Compute the actual rendered frame rectangle inside <img> (accounting for object-fit: contain)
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

  // Map mouse pointer position on the scaled <img> directly to exact CDP viewport coordinates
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
    if (pickMode) return;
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
    // Let global panel toggle/maximize shortcuts (Ctrl+\, Ctrl+Shift+\) pass through
    if (
      (e.ctrlKey || e.metaKey) &&
      (e.code === "Backslash" || e.key === "\\" || e.key === "|")
    ) {
      return;
    }
    if (!wsRef.current || wsRef.current.readyState !== WebSocket.OPEN) return;
    const modifiers = computeModifiers(e);

    // Allow native onPaste to fire on Ctrl+V / Cmd+V, with Clipboard API fallback if paste doesn't trigger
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
            // ignore permission denial when native paste already handled or unavailable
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

  const filteredConsole = useMemo(() => {
    if (consoleFilter === "error") return consoleLogs.filter((l) => l.level === "error");
    if (consoleFilter === "warn")
      return consoleLogs.filter((l) => l.level === "warn" || l.level === "error");
    return consoleLogs;
  }, [consoleLogs, consoleFilter]);

  const filteredNetwork = useMemo(() => {
    if (networkFilter === "failed") return networkEntries.filter((n) => n.failed);
    if (networkFilter === "xhr") {
      return networkEntries.filter((n) =>
        ["XHR", "Fetch"].includes(n.resourceType)
      );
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

  return (
    <div className="rp-body rp-browser-wrap">
      {/* Row 1: Compact Tab Strip + Live Status Dot */}
      {status?.running && status.tabs.length > 0 && (
        <div className="lb-tab-strip">
          <div className="rp-btabs" role="tablist" aria-label="Shared browser tabs">
            {status.tabs.map((tab) => {
              const isSel = tab.id === activeTabId;
              return (
                <div
                  key={tab.id}
                  role="tab"
                  tabIndex={0}
                  aria-selected={isSel}
                  className={`rp-btab ${isSel ? "active" : ""}`}
                  title={`${tab.title}\n${tab.url}`}
                  onClick={() => void handleSelectTab(tab.id)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter" || e.key === " ") {
                      e.preventDefault();
                      void handleSelectTab(tab.id);
                    }
                  }}
                >
                  <span className="lb-tab-favicon" aria-hidden="true">
                    {isSel ? (
                      <span className={`rp-btab-dot ${wsState === "live" ? "on" : ""}`} />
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
                  <span className="truncate">{tab.title || "New Tab"}</span>
                  {status.tabs.length > 1 && (
                    <button
                      type="button"
                      className="rp-btab-close"
                      title="Close tab"
                      aria-label={`Close ${tab.title}`}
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
              className="rp-btab-add"
              title="Open new browser tab"
              aria-label="New tab"
              onClick={() => void handleNewTab()}
            >
              +
            </button>
          </div>
          <span
            className={`lb-live-badge ${wsState === "live" ? "live" : ""}`}
            title={`Shared Chromium CDP · ${viewportDims.width}×${viewportDims.height}`}
          >
            <span className={`rp-btab-dot ${wsState === "live" ? "on" : ""}`} />
            <span>{wsState === "live" ? "Live" : wsState === "connecting" ? "Sync" : "Idle"}</span>
          </span>
        </div>
      )}

      {/* Row 2: Unified OmniBar (Nav + URL + Viewport Preset + Pick + Snapshot + Copy URL) */}
      <form className="lb-omnibar" onSubmit={(e) => void handleNavigateSubmit(e)}>
        <div className="lb-nav-group">
          <button
            type="button"
            className="lb-icon-btn"
            title="Back"
            aria-label="Back"
            disabled={wsState !== "live"}
            onClick={() => sendWs({ type: "back" })}
          >
            <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
              <polyline points="15 18 9 12 15 6" />
            </svg>
          </button>
          <button
            type="button"
            className="lb-icon-btn"
            title="Forward"
            aria-label="Forward"
            disabled={wsState !== "live"}
            onClick={() => sendWs({ type: "forward" })}
          >
            <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
              <polyline points="9 18 15 12 9 6" />
            </svg>
          </button>
          <button
            type="button"
            className="lb-icon-btn"
            title="Reload page"
            aria-label="Reload page"
            disabled={wsState !== "live"}
            onClick={() => sendWs({ type: "reload" })}
          >
            <svg width="12.5" height="12.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
              <polyline points="23 4 23 10 17 10" />
              <path d="M20.49 15a9 9 0 1 1-2.12-9.36L23 10" />
            </svg>
          </button>
        </div>

        <div className={`lb-url-wrap ${isUrlDirty ? "has-go" : ""}`}>
          <input
            type="text"
            className="rp-url-input"
            value={urlInput}
            onFocus={() => setUrlFocused(true)}
            onBlur={() => setUrlFocused(false)}
            onChange={(e) => setUrlInput(e.target.value)}
            placeholder="Enter URL (GitHub, Jira, SSO, localhost...)"
            aria-label="Shared browser URL"
          />
          {isUrlDirty && (
            <button
              type="submit"
              className="lb-url-go-btn"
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

        {status?.running && (
          <div className="lb-omni-controls">
            <select
              className="lb-vp-select"
              value={presetId}
              aria-label="Browser viewport preset"
              title={`Viewport: ${viewportDims.width}×${viewportDims.height}${isMobileEmulated ? " · Touch" : ""}`}
              disabled={wsState !== "live"}
              onChange={(e) => handlePresetChange(e.target.value as ViewportPresetId)}
            >
              {VIEWPORT_PRESETS.map((p) => (
                <option key={p.id} value={p.id}>
                  {p.shortLabel}
                </option>
              ))}
            </select>

            {presetId !== "fit" && (
              <button
                type="button"
                className={`lb-icon-btn ${rotated ? "active-subtle" : ""}`}
                title="Rotate orientation (Portrait / Landscape)"
                aria-label="Rotate viewport orientation"
                disabled={wsState !== "live"}
                onClick={handleRotate}
              >
                <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2">
                  <rect x="6" y="3" width="12" height="18" rx="2" />
                  <path d="M2 12h2M20 12h2" />
                </svg>
              </button>
            )}

            <span className="lb-omni-sep" aria-hidden="true" />

            <button
              type="button"
              className={`lb-icon-btn ${pickMode ? "active" : ""}`}
              title={
                pickMode
                  ? "Cancel element picker (Esc)"
                  : "Pick an element on the page to send its selector & DOM context to Jarvis"
              }
              aria-label="Pick element"
              disabled={wsState !== "live"}
              onClick={() => {
                setPickMode((prev) => {
                  if (prev) setHoverElement(null);
                  else setPickedElement(null);
                  return !prev;
                });
              }}
            >
              <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2">
                <circle cx="12" cy="12" r="8" />
                <path d="M12 2v4M12 18v4M2 12h4M18 12h4" />
              </svg>
            </button>

            <button
              type="button"
              className="lb-icon-btn"
              title="Capture screenshot"
              aria-label="Capture screenshot"
              disabled={wsState !== "live"}
              onClick={() => sendWs({ type: "snapshot" })}
            >
              <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2">
                <path d="M23 19a2 2 0 0 1-2 2H3a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h4l2-3h6l2 3h4a2 2 0 0 1 2 2z" />
                <circle cx="12" cy="13" r="4" />
              </svg>
            </button>

            <button
              type="button"
              className={`lb-icon-btn ${copiedFlag === "url" ? "active-subtle" : ""}`}
              title={copiedFlag === "url" ? "URL copied!" : "Copy current URL"}
              aria-label="Copy current URL"
              disabled={!currentUrl || currentUrl === "about:blank"}
              onClick={() => handleCopyText("url", currentUrl)}
            >
              {copiedFlag === "url" ? (
                <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.4" strokeLinecap="round" strokeLinejoin="round">
                  <polyline points="20 6 9 17 4 12" />
                </svg>
              ) : (
                <svg width="12.5" height="12.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2">
                  <rect x="9" y="9" width="13" height="13" rx="2" />
                  <path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1" />
                </svg>
              )}
            </button>
          </div>
        )}
      </form>

      {/* Inline Custom Viewport Inputs (only shown when Custom preset is selected) */}
      {status?.running && presetId === "custom" && (
        <div className="lb-vp-custom-row">
          <span>Custom viewport</span>
          <form
            className="rp-vp-custom"
            onSubmit={(e) => {
              e.preventDefault();
              applyViewportToCdp("custom", false, customW, customH);
            }}
          >
            <input
              type="number"
              min={280}
              max={2560}
              value={customW}
              onChange={(e) => setCustomW(e.target.value)}
              onBlur={() => applyViewportToCdp("custom", false, customW, customH)}
              aria-label="Custom viewport width"
            />
            <span>×</span>
            <input
              type="number"
              min={280}
              max={2000}
              value={customH}
              onChange={(e) => setCustomH(e.target.value)}
              onBlur={() => applyViewportToCdp("custom", false, customW, customH)}
              aria-label="Custom viewport height"
            />
          </form>
        </div>
      )}

      {error && <div className="rp-error-box">{error}</div>}

      {/* Main Content: Empty Launcher OR Live Shared CDP Viewport */}
      {!status?.running ? (
        <div className="rp-browser-empty">
          <div className="rp-shared-badge">Shared CDP · Agent + You</div>
          <div className="rp-browser-empty-title">Launch Jarvis Shared Browser</div>
          <p className="muted" style={{ margin: 0, textAlign: "center", maxWidth: 300 }}>
            One real Chromium session shared with your running agent via Playwright MCP — watch it browse live, switch device viewports, pick elements, or click in for SSO &amp; MFA.
          </p>
          <button
            type="button"
            className="btn-primary"
            disabled={starting}
            onClick={() => void handleLaunchBrowser()}
          >
            {starting ? "Launching Chromium…" : "Launch Shared Browser"}
          </button>
          <div className="rp-preset-urls">
            {[
              { label: "GitHub", url: "https://github.com" },
              { label: "localhost:3000", url: "http://localhost:3000" },
              { label: "localhost:5173", url: "http://localhost:5173" },
            ].map((preset) => (
              <button
                key={preset.label}
                type="button"
                className="rp-mini-btn"
                disabled={starting}
                onClick={() => void handleLaunchBrowser(preset.url)}
              >
                {preset.label}
              </button>
            ))}
          </div>
        </div>
      ) : (
        <>
          <div
            ref={viewportRef}
            tabIndex={0}
            className={`rp-cdp-stage ${presetId === "fit" ? "fit-mode" : ""} ${
              viewportFocused ? "focused" : ""
            } ${pickMode ? "picking" : ""}`}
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
                className={`rp-cdp-img ${presetId === "fit" ? "rp-cdp-img-fit" : ""}`}
                draggable={false}
                onContextMenu={(e) => e.preventDefault()}
                onMouseDown={handleMouseDown}
                onMouseUp={handleMouseUp}
                onMouseMove={handleMouseMove}
              />
            ) : (
              <div className="rp-empty-state">
                {wsState === "connecting"
                  ? "Connecting to shared Chromium CDP stream…"
                  : "Waiting for browser frame… Enter a URL above or ask Jarvis to browse."}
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

          {/* Collapsible DevTools Drawer: Console | Network | Captures */}
          {drawerTab !== "none" && (
            <div className="rp-devtools-drawer">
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
                          {f === "all" ? `All (${consoleLogs.length})` : f === "error" ? `Errors (${errorCount})` : `Warns (${warnCount})`}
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
                        onClick={() => setLocalSnapshots([])}
                      >
                        Clear snaps
                      </button>
                    )}
                  </div>
                  <div className="rp-dt-list rp-captures-strip">
                    {allCaptures.length === 0 ? (
                      <div className="rp-dt-empty">Click the camera icon to capture a snapshot.</div>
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

          {/* Status & DevTools Toggle Footer */}
          <div className="rp-cdp-statusbar">
            <div className="rp-cdp-status-left">
              <span className="rp-cdp-live-pill" title="Shared Chromium CDP — Agent + You">
                <span className={`rp-btab-dot ${wsState === "live" ? "on" : ""}`} />
                <span>Shared CDP</span>
              </span>

              <button
                type="button"
                className={`rp-dt-tab ${drawerTab === "console" ? "active" : ""}`}
                onClick={() => setDrawerTab((t) => (t === "console" ? "none" : "console"))}
              >
                <span>Console</span>
                {errorCount > 0 ? (
                  <span className="rp-dt-badge err">{errorCount}</span>
                ) : warnCount > 0 ? (
                  <span className="rp-dt-badge warn">{warnCount}</span>
                ) : null}
              </button>

              <button
                type="button"
                className={`rp-dt-tab ${drawerTab === "network" ? "active" : ""}`}
                onClick={() => setDrawerTab((t) => (t === "network" ? "none" : "network"))}
              >
                <span>Network</span>
                {failedNetCount > 0 ? (
                  <span className="rp-dt-badge err">{failedNetCount}</span>
                ) : networkEntries.length > 0 ? (
                  <span className="rp-dt-badge">{networkEntries.length}</span>
                ) : null}
              </button>

              {allCaptures.length > 0 && (
                <button
                  type="button"
                  className={`rp-dt-tab ${drawerTab === "captures" ? "active" : ""}`}
                  onClick={() => setDrawerTab((t) => (t === "captures" ? "none" : "captures"))}
                >
                  <span>Snaps</span>
                  <span className="rp-dt-badge">{allCaptures.length}</span>
                </button>
              )}
            </div>

            <div className="rp-cdp-status-right">
              <span className="lb-status-dim" title="Active browser viewport dimensions">
                {viewportDims.width}×{viewportDims.height}
                {isMobileEmulated ? " · Touch" : ""}
              </span>
              <button
                type="button"
                className="rp-link-btn"
                title="Ask Jarvis to inspect and act on this live shared page via Playwright"
                onClick={() =>
                  onSendToChat(
                    currentUrl && currentUrl !== "about:blank"
                      ? `Inspect the currently open page in our shared browser (${currentUrl}) using Playwright and summarize what you see.`
                      : "Inspect the currently open tab in our shared browser using Playwright and tell me what's there."
                  )
                }
              >
                Inspect
              </button>
              {status.managed && (
                <button
                  type="button"
                  className="rp-link-btn"
                  title="Stop shared Chromium process"
                  onClick={() => void handleStopBrowser()}
                >
                  Stop
                </button>
              )}
            </div>
          </div>
        </>
      )}
    </div>
  );
};
