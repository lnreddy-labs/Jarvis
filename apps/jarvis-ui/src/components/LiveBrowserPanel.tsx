import React, { useCallback, useEffect, useRef, useState } from "react";
import { jarvisClient } from "../lib/client";
import type { BrowserStatus, ImageAttachment } from "../types/jarvis";

interface LiveBrowserPanelProps {
  capturedScreenshots: ImageAttachment[];
  onSendToChat: (prompt: string) => void;
  onOpenLightbox: (shot: ImageAttachment) => void;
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

export const LiveBrowserPanel: React.FC<LiveBrowserPanelProps> = ({
  capturedScreenshots,
  onSendToChat,
  onOpenLightbox,
}) => {
  const [subMode, setSubMode] = useState<"live" | "captures">("live");
  const [status, setStatus] = useState<BrowserStatus | null>(null);
  const [activeTabId, setActiveTabId] = useState<string | null>(null);
  const [urlInput, setUrlInput] = useState("");
  const [urlFocused, setUrlFocused] = useState(false);
  const [starting, setStarting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // Live screencast state
  const [wsState, setWsState] = useState<"idle" | "connecting" | "live" | "error">("idle");
  const [frameSrc, setFrameSrc] = useState<string | null>(null);
  const [viewportDims, setViewportDims] = useState<{ width: number; height: number }>({
    width: 1280,
    height: 840,
  });
  const [viewportFocused, setViewportFocused] = useState(false);

  const wsRef = useRef<WebSocket | null>(null);
  const imgRef = useRef<HTMLImageElement>(null);
  const viewportRef = useRef<HTMLDivElement>(null);
  const lastMoveSentRef = useRef<number>(0);

  const refreshStatus = useCallback(async () => {
    try {
      const s = await jarvisClient.getBrowserStatus();
      setStatus(s);
      if (s.viewport_width && s.viewport_height) {
        setViewportDims((prev) =>
          prev.width === s.viewport_width && prev.height === s.viewport_height
            ? prev
            : { width: s.viewport_width, height: s.viewport_height }
        );
      }
      setActiveTabId((prev) => {
        if (!s.running || s.tabs.length === 0) return null;
        if (prev && s.tabs.some((t) => t.id === prev)) return prev;
        return s.active_target_id ?? s.tabs[0]?.id ?? null;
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

  // Keep URL bar synced with active tab unless the user is typing in it
  const activeTab = status?.tabs.find((t) => t.id === activeTabId) ?? null;
  useEffect(() => {
    if (!urlFocused && activeTab?.url) {
      setUrlInput(activeTab.url === "about:blank" ? "" : activeTab.url);
    }
  }, [activeTab?.url, urlFocused]);

  // Connect CDP screencast WebSocket whenever activeTabId changes
  useEffect(() => {
    if (!status?.running || !activeTabId || subMode !== "live") {
      if (wsRef.current) {
        wsRef.current.close();
        wsRef.current = null;
      }
      setWsState("idle");
      return;
    }

    setWsState("connecting");
    setError(null);
    const ws = new WebSocket(jarvisClient.getBrowserWebSocketUrl(activeTabId));
    wsRef.current = ws;

    ws.onopen = () => {
      setWsState("live");
    };

    ws.onmessage = (event) => {
      try {
        const msg = JSON.parse(String(event.data)) as {
          type?: string;
          data?: string;
          width?: number;
          height?: number;
          url?: string;
          message?: string;
        };
        if (msg.type === "frame" && msg.data) {
          setFrameSrc(`data:image/jpeg;base64,${msg.data}`);
          if (msg.width && msg.height) {
            setViewportDims({ width: Math.round(msg.width), height: Math.round(msg.height) });
          }
        } else if (msg.type === "navigated" && typeof msg.url === "string") {
          if (!urlFocused) {
            setUrlInput(msg.url === "about:blank" ? "" : msg.url);
          }
          void refreshStatus();
        } else if (msg.type === "error" && msg.message) {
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
  }, [status?.running, activeTabId, subMode, refreshStatus, urlFocused]);

  const sendWs = useCallback((payload: Record<string, unknown>) => {
    const ws = wsRef.current;
    if (ws && ws.readyState === WebSocket.OPEN) {
      ws.send(JSON.stringify(payload));
    }
  }, []);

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
          setUrlInput(cleanUrl);
          await refreshStatus();
        }
      }
      setActiveTabId(targetId);
      setSubMode("live");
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
      setActiveTabId(tab.id);
      setUrlInput("");
      setFrameSrc(null);
      await refreshStatus();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  const handleSelectTab = async (id: string) => {
    setActiveTabId(id);
    setFrameSrc(null);
    try {
      await jarvisClient.activateBrowserTab(id);
    } catch {
      // ignore
    }
  };

  const handleCloseTab = async (id: string, e: React.MouseEvent) => {
    e.stopPropagation();
    try {
      const s = await jarvisClient.closeBrowserTab(id);
      setStatus(s);
      if (activeTabId === id) {
        setActiveTabId(s.tabs[0]?.id ?? null);
        setFrameSrc(null);
      }
    } catch {
      // ignore
    }
  };

  // Map mouse pointer position on the scaled <img> directly to exact CDP viewport coordinates
  const mapCoords = (clientX: number, clientY: number): { x: number; y: number } | null => {
    const img = imgRef.current;
    if (!img) return null;
    const rect = img.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) return null;
    const relX = (clientX - rect.left) / rect.width;
    const relY = (clientY - rect.top) / rect.height;
    if (relX < 0 || relX > 1 || relY < 0 || relY > 1) return null;
    return {
      x: Math.round(relX * viewportDims.width),
      y: Math.round(relY * viewportDims.height),
    };
  };

  const buttonName = (b: number) => (b === 2 ? "right" : b === 1 ? "middle" : "left");

  const handleMouseDown = (e: React.MouseEvent<HTMLImageElement>) => {
    e.preventDefault();
    viewportRef.current?.focus();
    const pt = mapCoords(e.clientX, e.clientY);
    if (!pt) return;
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
    const now = performance.now();
    if (now - lastMoveSentRef.current < 36) return;
    lastMoveSentRef.current = now;
    const pt = mapCoords(e.clientX, e.clientY);
    if (!pt) return;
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

  const handleWheel = (e: React.WheelEvent<HTMLImageElement>) => {
    const pt = mapCoords(e.clientX, e.clientY);
    if (!pt) return;
    sendWs({
      type: "wheel",
      x: pt.x,
      y: pt.y,
      delta_x: Math.round(e.deltaX),
      delta_y: Math.round(e.deltaY),
    });
  };

  const handleKeyDown = (e: React.KeyboardEvent<HTMLDivElement>) => {
    if (!wsRef.current || wsRef.current.readyState !== WebSocket.OPEN) return;
    const modifiers = computeModifiers(e);

    // Handle paste into shared browser (Ctrl/Cmd + V)
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "v") {
      e.preventDefault();
      void navigator.clipboard.readText().then((txt) => {
        if (txt) sendWs({ type: "text", text: txt });
      });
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

  return (
    <div className="rp-body rp-browser-wrap">
      {/* Shared Browser Tabs Strip (when running) */}
      {status?.running && status.tabs.length > 0 && (
        <div className="rp-btab-strip">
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
                  <span className={`rp-btab-dot ${isSel && wsState === "live" ? "on" : ""}`} />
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
        </div>
      )}

      {/* Navigation & Address Bar */}
      <form className="rp-browser-bar" onSubmit={(e) => void handleNavigateSubmit(e)}>
        <button
          type="button"
          className="rp-mini-icon-btn"
          title="Back"
          disabled={wsState !== "live"}
          onClick={() => sendWs({ type: "back" })}
        >
          ←
        </button>
        <button
          type="button"
          className="rp-mini-icon-btn"
          title="Forward"
          disabled={wsState !== "live"}
          onClick={() => sendWs({ type: "forward" })}
        >
          →
        </button>
        <button
          type="button"
          className="rp-mini-icon-btn"
          title="Reload page"
          disabled={wsState !== "live"}
          onClick={() => sendWs({ type: "reload" })}
        >
          ↻
        </button>

        <input
          type="text"
          className="rp-url-input"
          value={urlInput}
          onFocus={() => setUrlFocused(true)}
          onBlur={() => setUrlFocused(false)}
          onChange={(e) => setUrlInput(e.target.value)}
          placeholder="Enter URL (works with GitHub, Jira, SSO, localhost...)"
          aria-label="Shared browser URL"
        />

        <button type="submit" className="rp-mini-btn" disabled={starting}>
          Go
        </button>

        {status?.running && (
          <button
            type="button"
            className="rp-mini-btn rp-mini-btn-accent"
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
        )}
      </form>

      {/* Optional Captures Switcher */}
      {capturedScreenshots.length > 0 && (
        <div className="rp-subbar">
          <div className="rp-seg">
            <button
              type="button"
              className={`rp-seg-btn ${subMode === "live" ? "active" : ""}`}
              onClick={() => setSubMode("live")}
            >
              Live Browser
            </button>
            <button
              type="button"
              className={`rp-seg-btn ${subMode === "captures" ? "active" : ""}`}
              onClick={() => setSubMode("captures")}
            >
              Captures ({capturedScreenshots.length})
            </button>
          </div>
          {status?.running && (
            <button
              type="button"
              className="rp-mini-btn rp-mini-btn-danger"
              title="Stop shared Chromium process"
              onClick={() => void handleStopBrowser()}
            >
              Stop
            </button>
          )}
        </div>
      )}

      {error && <div className="rp-error-box">{error}</div>}

      {/* Main Content: Captures Gallery OR Live Shared CDP Viewport */}
      {subMode === "captures" && capturedScreenshots.length > 0 ? (
        <div className="rp-scroll-list rp-captures-grid">
          {capturedScreenshots.map((shot) => (
            <button
              key={shot.id}
              type="button"
              className="rp-capture-card"
              onClick={() => onOpenLightbox(shot)}
            >
              <img src={shot.data_url} alt={shot.label || "Captured screenshot"} />
              <span className="truncate">{shot.label || "Playwright capture"}</span>
            </button>
          ))}
        </div>
      ) : !status?.running ? (
        <div className="rp-browser-empty">
          <div className="rp-shared-badge">Shared CDP · Agent + You</div>
          <div className="rp-browser-empty-title">Launch Jarvis Shared Browser</div>
          <p className="muted" style={{ margin: 0, textAlign: "center", maxWidth: 300 }}>
            One real Chromium session shared with your running agent via Playwright MCP — watch it browse live, or click straight in to handle SSO &amp; MFA logins.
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
            className={`rp-cdp-stage ${viewportFocused ? "focused" : ""}`}
            onFocus={() => setViewportFocused(true)}
            onBlur={() => setViewportFocused(false)}
            onKeyDown={handleKeyDown}
            onKeyUp={handleKeyUp}
          >
            {frameSrc ? (
              <img
                ref={imgRef}
                src={frameSrc}
                alt="Live shared browser viewport"
                className="rp-cdp-img"
                draggable={false}
                onContextMenu={(e) => e.preventDefault()}
                onMouseDown={handleMouseDown}
                onMouseUp={handleMouseUp}
                onMouseMove={handleMouseMove}
                onWheel={handleWheel}
              />
            ) : (
              <div className="rp-empty-state">
                {wsState === "connecting"
                  ? "Connecting to shared Chromium CDP stream…"
                  : "Waiting for browser frame… Enter a URL above or ask Jarvis to browse."}
              </div>
            )}
          </div>

          <div className="rp-cdp-statusbar">
            <span className="rp-cdp-live-pill">
              <span className={`rp-btab-dot ${wsState === "live" ? "on" : ""}`} />
              <span>Shared CDP · Agent + You</span>
            </span>
            <div className="rp-cdp-status-right">
              <span className="muted">
                {viewportFocused ? "Keyboard active" : "Click page to interact"}
              </span>
              {status.managed && capturedScreenshots.length === 0 && (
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
