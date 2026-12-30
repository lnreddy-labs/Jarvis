import type { RightPanelTab, ThreadRightPanelState } from "../../types/jarvis";

export const THREAD_PANELS_STORAGE_KEY = "jarvis.threadRightPanels.v1";
export const WORKBENCH_WIDTH_STORAGE_KEY = "jarvis.rightPanel.width";
export const BROWSER_WIDTH_STORAGE_KEY = "jarvis.browserStage.width";
export const RIGHT_PANEL_TAB_STORAGE_KEY = "jarvis.rightPanel.tab";

export function safeLocalStorageGet(key: string): string | null {
  if (typeof window === "undefined") return null;
  try {
    return window.localStorage.getItem(key);
  } catch {
    return null;
  }
}

export function safeLocalStorageSet(key: string, value: string): void {
  if (typeof window === "undefined") return;
  try {
    window.localStorage.setItem(key, value);
  } catch {
    // ignore storage errors
  }
}

export function safeSessionStorageGet(key: string): string | null {
  if (typeof window === "undefined" || typeof window.sessionStorage === "undefined") {
    return null;
  }
  try {
    return window.sessionStorage.getItem(key);
  } catch {
    return null;
  }
}

export function safeSessionStorageSet(key: string, value: string): void {
  if (typeof window === "undefined" || typeof window.sessionStorage === "undefined") {
    return;
  }
  try {
    window.sessionStorage.setItem(key, value);
  } catch {
    // ignore storage errors
  }
}

export function readDefaultRightPanelTab(): RightPanelTab {
  const saved = safeLocalStorageGet(RIGHT_PANEL_TAB_STORAGE_KEY);
  if (saved === "browser") return "browser";
  if (saved === "work" || saved === "tasks") return "work";
  return "files";
}

export function persistDefaultRightPanelTab(tab: RightPanelTab): void {
  safeLocalStorageSet(RIGHT_PANEL_TAB_STORAGE_KEY, tab);
}

export function readStoredNumericWidth(key: string): number | null {
  const raw = safeLocalStorageGet(key);
  if (raw === null) return null;
  const saved = Number(raw);
  return Number.isFinite(saved) ? saved : null;
}

export function persistStoredWidth(mode: "browser" | "workbench", width: number): void {
  safeLocalStorageSet(
    mode === "browser" ? BROWSER_WIDTH_STORAGE_KEY : WORKBENCH_WIDTH_STORAGE_KEY,
    String(width)
  );
}

export function readRawStoredThreadPanels(): Record<string, Partial<ThreadRightPanelState>> {
  const raw = safeSessionStorageGet(THREAD_PANELS_STORAGE_KEY);
  if (!raw) return {};
  try {
    const parsed = JSON.parse(raw) as Record<string, Partial<ThreadRightPanelState>>;
    if (!parsed || typeof parsed !== "object") return {};
    return parsed;
  } catch {
    return {};
  }
}

export function writeStoredThreadPanels(map: Record<string, ThreadRightPanelState>): void {
  try {
    safeSessionStorageSet(THREAD_PANELS_STORAGE_KEY, JSON.stringify(map));
  } catch {
    // ignore serialization errors
  }
}
