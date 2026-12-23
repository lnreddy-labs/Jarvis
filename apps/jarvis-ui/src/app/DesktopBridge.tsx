import React, { useEffect } from "react";
import { requestNotificationPermissionIfNeeded } from "../lib/notifications";
import { applyDomTheme, resolveTheme, syncNativeWindowTheme } from "../lib/theme";
import {
  navigationActions,
  resolveTargetString,
  useNavigationStore,
} from "../state/navigationStore";

/**
 * Bridges desktop (Tauri v2) events, native window theme, OS notification
 * permission, and responsive viewport breakpoints into navigationStore.
 */
export const DesktopBridge: React.FC = () => {
  const themePreference = useNavigationStore((s) => s.themePreference);

  // Tauri global hotkey + tray navigation events
  useEffect(() => {
    let disposed = false;
    const unlisteners: Array<() => void> = [];
    void (async () => {
      try {
        const { listen } = await import("@tauri-apps/api/event");
        const offQuick = await listen("jarvis:quick-command", () => {
          navigationActions.openQuickCommand("ask");
        });
        const offNav = await listen<string>("jarvis:navigate", (event) => {
          const raw = String(event.payload ?? "").trim();
          if (!raw) return;
          const resolved = resolveTargetString(raw);
          if (resolved.openBrowser) {
            navigationActions.openBrowserInspector();
          } else {
            navigationActions.openSurface(resolved.surface, {
              subTab: resolved.subTab,
              agentId: resolved.agentId,
              kbPath: resolved.kbPath,
            });
          }
        });
        if (disposed) {
          offQuick();
          offNav();
        } else {
          unlisteners.push(offQuick, offNav);
        }
      } catch {
        // running in regular browser dev mode
      }
    })();
    return () => {
      disposed = true;
      unlisteners.forEach((off) => off());
    };
  }, []);

  // Theme sync (DOM + native Tauri titlebar + system prefers-color-scheme)
  useEffect(() => {
    const sync = () => {
      const next = resolveTheme(themePreference);
      applyDomTheme(next);
      navigationActions.syncResolvedTheme();
    };
    sync();
    void syncNativeWindowTheme(themePreference);

    if (themePreference !== "system" || typeof window === "undefined" || !window.matchMedia) {
      return;
    }
    const mq = window.matchMedia("(prefers-color-scheme: light)");
    mq.addEventListener("change", sync);
    return () => mq.removeEventListener("change", sync);
  }, [themePreference]);

  // Responsive breakpoints
  useEffect(() => {
    const mobileMq = window.matchMedia("(max-width: 767px)");
    const compactMq = window.matchMedia("(max-width: 1099px)");
    const sync = () => {
      navigationActions.syncViewport(mobileMq.matches, compactMq.matches);
    };
    mobileMq.addEventListener("change", sync);
    compactMq.addEventListener("change", sync);
    return () => {
      mobileMq.removeEventListener("change", sync);
      compactMq.removeEventListener("change", sync);
    };
  }, []);

  // Notification permission
  useEffect(() => {
    if (typeof window === "undefined") return;
    const isTauri = "__TAURI_INTERNALS__" in window || "__TAURI__" in window;
    if (isTauri) {
      void requestNotificationPermissionIfNeeded();
    }
    const onFirstInteraction = () => {
      void requestNotificationPermissionIfNeeded();
    };
    window.addEventListener("pointerdown", onFirstInteraction, { once: true });
    window.addEventListener("keydown", onFirstInteraction, { once: true });
    return () => {
      window.removeEventListener("pointerdown", onFirstInteraction);
      window.removeEventListener("keydown", onFirstInteraction);
    };
  }, []);

  return null;
};
