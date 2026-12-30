import { useCallback, useEffect, useRef } from "react";
import { emitToast } from "../../lib/toast";
import { browserActions } from "../../state/browserStore";
import type { ImageAttachment } from "../../types/jarvis";
import type {
  BrowserWsState,
  ConsoleEntry,
  InspectedElement,
  NetworkEntry,
  ViewportPresetId,
} from "./types";
import {
  SPECIAL_KEY_CODES,
  VIEWPORT_PRESETS,
  buttonName,
  computeModifiers,
  computeRenderedImageRect,
  getBrowserCdpWsUrl,
  getFitDeviceScaleFactor,
} from "./utils";

export interface UseBrowserCdpOptions {
  running: boolean;
  activeTabId: string | null;
  wsState: BrowserWsState;
  setWsState: React.Dispatch<React.SetStateAction<BrowserWsState>>;
  wsReconnectNonce: number;
  setWsReconnectNonce: React.Dispatch<React.SetStateAction<number>>;
  isMaximized: boolean;
  presetId: ViewportPresetId;
  rotated: boolean;
  customW: string;
  customH: string;
  viewportDims: { width: number; height: number };
  setViewportDims: React.Dispatch<React.SetStateAction<{ width: number; height: number }>>;
  setIsMobileEmulated: React.Dispatch<React.SetStateAction<boolean>>;
  setFrameSrc: React.Dispatch<React.SetStateAction<string | null>>;
  setError: React.Dispatch<React.SetStateAction<string | null>>;
  setUrlInput: React.Dispatch<React.SetStateAction<string>>;
  urlFocusedRef: React.MutableRefObject<boolean>;
  activeTabUrlRef: React.MutableRefObject<string>;
  threadIdRef: React.MutableRefObject<string | null>;
  snapIntentRef: React.MutableRefObject<"chat" | "lightbox">;
  onAttachScreenshotRef: React.MutableRefObject<
    ((attachment: ImageAttachment, prompt?: string) => void) | undefined
  >;
  onOpenLightbox: (shot: ImageAttachment) => void;
  refreshStatus: () => Promise<void>;
  pickMode: boolean;
  setPickMode: React.Dispatch<React.SetStateAction<boolean>>;
  setHoverElement: React.Dispatch<React.SetStateAction<InspectedElement | null>>;
  setPickedElement: React.Dispatch<React.SetStateAction<InspectedElement | null>>;
  setElementNote: React.Dispatch<React.SetStateAction<string>>;
  setConsoleLogs: React.Dispatch<React.SetStateAction<ConsoleEntry[]>>;
  setNetworkEntries: React.Dispatch<React.SetStateAction<NetworkEntry[]>>;
  isAgentActivelyDriving: boolean;
  triggerDrivingPrompt: () => void;
  viewportRef: React.RefObject<HTMLDivElement>;
  imgRef: React.RefObject<HTMLImageElement>;
}

export function useBrowserCdp(opts: UseBrowserCdpOptions) {
  const {
    running,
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
    isAgentActivelyDriving,
    triggerDrivingPrompt,
    viewportRef,
    imgRef,
  } = opts;

  const wsRef = useRef<WebSocket | null>(null);
  const wsRetriesRef = useRef(0);
  const wsReconnectTimerRef = useRef<number | null>(null);
  const lastMoveSentRef = useRef<number>(0);
  const lastInspectSentRef = useRef<number>(0);
  const lastFitSizeRef = useRef<{ w: number; h: number }>({ w: 0, h: 0 });
  const pasteHandledAtRef = useRef<number>(0);

  const presetIdRef = useRef<ViewportPresetId>(presetId);
  presetIdRef.current = presetId;
  const isAgentDrivingRef = useRef(isAgentActivelyDriving);
  isAgentDrivingRef.current = isAgentActivelyDriving;
  const viewportDimsRef = useRef(viewportDims);
  viewportDimsRef.current = viewportDims;

  const sendWs = useCallback((payload: Record<string, unknown>) => {
    const ws = wsRef.current;
    if (ws && ws.readyState === WebSocket.OPEN) {
      ws.send(JSON.stringify(payload));
    }
  }, []);

  const closeWs = useCallback(() => {
    if (wsRef.current) {
      wsRef.current.close();
      wsRef.current = null;
    }
  }, []);

  const resetRetries = useCallback(() => {
    wsRetriesRef.current = 0;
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
    [customH, customW, sendWs, setIsMobileEmulated, viewportRef]
  );

  const applyViewportRef = useRef<() => void>(() => {});
  useEffect(() => {
    applyViewportRef.current = () => applyViewportToCdp(presetId, rotated, customW, customH);
  }, [applyViewportToCdp, presetId, rotated, customW, customH]);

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
  }, [presetId, wsState, isMaximized, applyViewportToCdp, viewportRef]);

  // Connect CDP screencast WebSocket whenever activeTabId changes (with clean reset + bounded auto-reconnect)
  useEffect(() => {
    if (wsReconnectTimerRef.current !== null) {
      window.clearTimeout(wsReconnectTimerRef.current);
      wsReconnectTimerRef.current = null;
    }

    if (!running || !activeTabId) {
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

    const ws = new WebSocket(getBrowserCdpWsUrl(activeTabId));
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
  }, [
    running,
    activeTabId,
    wsReconnectNonce,
    refreshStatus,
    onOpenLightbox,
    setWsState,
    setFrameSrc,
    setError,
    setConsoleLogs,
    setNetworkEntries,
    setHoverElement,
    setPickedElement,
    setViewportDims,
    setIsMobileEmulated,
    setUrlInput,
    setPickMode,
    setElementNote,
    setWsReconnectNonce,
    urlFocusedRef,
    activeTabUrlRef,
    threadIdRef,
    snapIntentRef,
    onAttachScreenshotRef,
  ]);

  const mapCoords = useCallback(
    (clientX: number, clientY: number): { x: number; y: number } | null => {
      const rect = computeRenderedImageRect(imgRef.current, viewportDims);
      if (!rect || rect.width <= 0 || rect.height <= 0) return null;
      const relX = (clientX - rect.left) / rect.width;
      const relY = (clientY - rect.top) / rect.height;
      if (relX < 0 || relX > 1 || relY < 0 || relY > 1) return null;
      return {
        x: Math.round(relX * viewportDims.width),
        y: Math.round(relY * viewportDims.height),
      };
    },
    [imgRef, viewportDims]
  );

  const mapCoordsRef = useRef(mapCoords);
  mapCoordsRef.current = mapCoords;

  // Crisp non-passive wheel scrolling on the viewport stage
  useEffect(() => {
    const el = viewportRef.current;
    if (!el || !running) return;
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
  }, [running, sendWs, viewportRef]);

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

  return {
    sendWs,
    closeWs,
    resetRetries,
    applyViewportToCdp,
    handleMouseDown,
    handleMouseUp,
    handleMouseMove,
    handlePaste,
    handleKeyDown,
    handleKeyUp,
  };
}
