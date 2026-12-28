import React, { useEffect } from "react";
import { navigationActions, navigationStore } from "../state/navigationStore";

/**
 * Registers all global keyboard shortcuts cleanly in one place.
 */
export const GlobalShortcuts: React.FC = () => {
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      const altSpace = e.altKey && !e.ctrlKey && !e.metaKey && e.code === "Space";
      const ctrlShiftJ =
        (e.ctrlKey || e.metaKey) && e.shiftKey && e.key.toLowerCase() === "j";
      if (altSpace || ctrlShiftJ) {
        e.preventDefault();
        navigationActions.toggleQuickCommand("ask");
        return;
      }

      const isBackslashKey = e.code === "Backslash" || e.key === "\\" || e.key === "|";
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") {
        e.preventDefault();
        const cur = navigationStore.getState();
        navigationActions.setPaletteOpen(!cur.paletteOpen);
      } else if ((e.metaKey || e.ctrlKey) && e.key === ",") {
        e.preventDefault();
        navigationActions.toggleSettings();
      } else if ((e.metaKey || e.ctrlKey) && isBackslashKey) {
        e.preventDefault();
        const cur = navigationStore.getState();
        if (cur.activeSurface !== "chat") {
          navigationActions.openSurface("chat");
        }
        if (e.shiftKey) {
          navigationActions.toggleInspectorMaximized();
        } else {
          navigationActions.toggleInspector();
        }
      } else if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "b") {
        e.preventDefault();
        navigationActions.toggleSidebar();
      } else if (e.key === "Escape") {
        const cur = navigationStore.getState();
        if (cur.isMobile || cur.isCompact) {
          if (cur.inspectorOpen) navigationActions.setInspectorOpen(false);
          if (cur.isMobile && cur.sidebarOpen) navigationActions.setSidebarOpen(false);
        }
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, []);

  return null;
};
