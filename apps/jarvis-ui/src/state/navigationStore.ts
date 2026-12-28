import {
  readStoredThemePreference,
  resolveTheme,
  persistThemePreference,
  type ResolvedTheme,
  type ThemePreference,
} from "../lib/theme";
import type {
  ActivitySubTab,
  DeepLinkTarget,
  LegacyRightPanelTab,
  MissionsSubTab,
  RightPanelTab,
  ScheduleSubTab,
  SettingsSection,
  SurfaceId,
  ThreadRightPanelState,
  WorkforceSubTab,
  WorkspaceTab,
} from "../types/jarvis";
import { createStore, useStore } from "./createStore";

export const SURFACE_LABELS: Record<SurfaceId, string> = {
  home: "Home",
  chat: "Chat",
  missions: "Missions",
  schedule: "Schedule",
  workforce: "Workforce",
  activity: "Activity",
  settings: "Settings",
};

const VALID_SURFACES = new Set<SurfaceId>([
  "home",
  "chat",
  "missions",
  "schedule",
  "workforce",
  "activity",
  "settings",
]);

const VALID_MISSIONS_SUB = new Set<MissionsSubTab>(["active", "deliverables"]);
const VALID_SCHEDULE_SUB = new Set<ScheduleSubTab>(["automations", "tasks"]);
const VALID_WORKFORCE_SUB = new Set<WorkforceSubTab>(["specialists", "templates", "knowledge"]);
const VALID_ACTIVITY_SUB = new Set<ActivitySubTab>(["approvals", "traces", "subagents", "usage"]);
const VALID_SETTINGS_SEC = new Set<SettingsSection>([
  "general",
  "models",
  "voice",
  "mcp",
  "secrets",
  "guardrails",
  "autonomy",
  "notifications",
  "system",
]);

export const DEFAULT_THREAD_PANEL_KEY = "__default__";
const THREAD_PANELS_STORAGE_KEY = "jarvis.threadRightPanels.v1";
const WORKBENCH_WIDTH_STORAGE_KEY = "jarvis.rightPanel.width";
const BROWSER_WIDTH_STORAGE_KEY = "jarvis.browserStage.width";
const RIGHT_PANEL_TAB_STORAGE_KEY = "jarvis.rightPanel.tab";
const DEFAULT_WORKBENCH_WIDTH = 410;
const DEFAULT_BROWSER_WIDTH = 540;
const MIN_RIGHT_PANEL_WIDTH = 320;
const MIN_BROWSER_PANEL_WIDTH = 360;
const MAX_STORED_THREAD_PANELS = 40;

let activeThreadResolver: () => string | null = () => null;

export function registerActiveThreadResolver(fn: () => string | null): void {
  activeThreadResolver = fn;
}

export function resolveActiveThreadId(explicitThreadId?: string | null): string | null {
  if (explicitThreadId && explicitThreadId.trim()) return explicitThreadId.trim();
  const resolved = activeThreadResolver();
  return resolved && resolved.trim() ? resolved.trim() : null;
}

function panelKeyFor(threadId?: string | null): string {
  return threadId && threadId.trim() ? threadId.trim() : DEFAULT_THREAD_PANEL_KEY;
}

export function normalizeRightPanelTab(raw?: string | null): RightPanelTab {
  if (raw === "browser") return "browser";
  if (raw === "work" || raw === "tasks") return "work";
  return "files";
}

export function createDefaultThreadRightPanelState(
  initialTab?: LegacyRightPanelTab
): ThreadRightPanelState {
  return {
    open: false,
    activeTab: normalizeRightPanelTab(initialTab ?? readDefaultRightPanelTab()),
    maximized: false,
    workAutoOpenDismissed: false,
    filesSubMode: "explorer",
    relDir: "",
    fileFilter: "",
    selectedFilePath: null,
    viewerMode: "file",
    selectedSubagentId: null,
    showRawEvents: false,
    browserTabId: null,
    browserDrawerTab: "none",
    browserTabScope: "thread",
  };
}

export function getViewportMode() {
  if (typeof window === "undefined") {
    return { isMobile: false, isCompact: false };
  }
  return {
    isMobile: window.innerWidth < 768,
    isCompact: window.innerWidth < 1100,
  };
}

/**
 * Clamps the right workbench width safely to the current viewport while
 * preserving at least 420px for the Chat canvas on desktop.
 */
export function clampRightPanelWidth(
  width: number,
  opts?: { tab?: RightPanelTab; sidebarOpen?: boolean; viewportWidth?: number }
): number {
  const minWidth = opts?.tab === "browser" ? MIN_BROWSER_PANEL_WIDTH : MIN_RIGHT_PANEL_WIDTH;
  const vw =
    opts?.viewportWidth ?? (typeof window !== "undefined" ? window.innerWidth : 1440);
  const sidebarW = opts?.sidebarOpen === false ? 0 : 276;
  const availableForPanel = vw - sidebarW - 420;
  const ratioMax = Math.floor(vw * 0.72);
  const maxWidth = Math.max(minWidth, Math.min(ratioMax, Math.max(minWidth, availableForPanel)));
  const numeric = Number.isFinite(width) ? Math.round(width) : DEFAULT_WORKBENCH_WIDTH;
  return Math.max(minWidth, Math.min(maxWidth, numeric));
}

function readDefaultRightPanelTab(): RightPanelTab {
  if (typeof window === "undefined") return "files";
  try {
    const saved = window.localStorage.getItem(RIGHT_PANEL_TAB_STORAGE_KEY);
    if (saved) return normalizeRightPanelTab(saved);
  } catch {
    // ignore
  }
  return "files";
}

function readStoredWidth(key: string, fallback: number, tab: RightPanelTab): number {
  if (typeof window === "undefined") return fallback;
  try {
    const saved = Number(window.localStorage.getItem(key));
    if (Number.isFinite(saved) && saved >= MIN_RIGHT_PANEL_WIDTH) {
      return clampRightPanelWidth(saved, { tab, sidebarOpen: true });
    }
  } catch {
    // ignore
  }
  return clampRightPanelWidth(fallback, { tab, sidebarOpen: true });
}

function readStoredThreadPanels(): Record<string, ThreadRightPanelState> {
  if (typeof window === "undefined" || typeof window.sessionStorage === "undefined") {
    return {};
  }
  try {
    const raw = window.sessionStorage.getItem(THREAD_PANELS_STORAGE_KEY);
    if (!raw) return {};
    const parsed = JSON.parse(raw) as Record<string, Partial<ThreadRightPanelState>>;
    if (!parsed || typeof parsed !== "object") return {};
    const out: Record<string, ThreadRightPanelState> = {};
    for (const [tid, entry] of Object.entries(parsed).slice(0, MAX_STORED_THREAD_PANELS)) {
      if (!entry || typeof entry !== "object") continue;
      const base = createDefaultThreadRightPanelState();
      out[tid] = {
        ...base,
        open: Boolean(entry.open),
        activeTab: normalizeRightPanelTab(entry.activeTab),
        maximized: false, // never restore stuck maximized across page reloads
        workAutoOpenDismissed: Boolean(entry.workAutoOpenDismissed),
        filesSubMode: entry.filesSubMode === "changes" ? "changes" : "explorer",
        relDir: typeof entry.relDir === "string" ? entry.relDir : "",
        fileFilter: typeof entry.fileFilter === "string" ? entry.fileFilter : "",
        selectedFilePath:
          typeof entry.selectedFilePath === "string" ? entry.selectedFilePath : null,
        viewerMode: entry.viewerMode === "diff" ? "diff" : "file",
        selectedSubagentId:
          typeof entry.selectedSubagentId === "string" ? entry.selectedSubagentId : null,
        showRawEvents: Boolean(entry.showRawEvents),
        browserTabId: typeof entry.browserTabId === "string" ? entry.browserTabId : null,
        browserDrawerTab:
          entry.browserDrawerTab === "console" ||
          entry.browserDrawerTab === "network" ||
          entry.browserDrawerTab === "captures"
            ? entry.browserDrawerTab
            : "none",
        browserTabScope: entry.browserTabScope === "all" ? "all" : "thread",
      };
    }
    return out;
  } catch {
    return {};
  }
}

function persistThreadPanels(map: Record<string, ThreadRightPanelState>): void {
  if (typeof window === "undefined" || typeof window.sessionStorage === "undefined") return;
  try {
    const keys = Object.keys(map);
    const trimmed =
      keys.length > MAX_STORED_THREAD_PANELS
        ? Object.fromEntries(keys.slice(-MAX_STORED_THREAD_PANELS).map((k) => [k, map[k]]))
        : map;
    window.sessionStorage.setItem(THREAD_PANELS_STORAGE_KEY, JSON.stringify(trimmed));
  } catch {
    // ignore storage errors
  }
}

/**
 * Pure resolver supporting both legacy 10-tab `?tab=...` / tray targets
 * and canonical 6-surface `?surface=...&sub=...` targets.
 */
export function resolveTargetString(
  rawTarget?: string | null,
  extras?: {
    sub?: string | null;
    threadId?: string | null;
    missionId?: string | null;
    agentId?: string | null;
    kbPath?: string | null;
    view?: string | null;
  }
): DeepLinkTarget {
  const cleaned = (rawTarget ?? "").trim().toLowerCase();
  const [head, colonSub] = cleaned.split(":");
  const sub = (extras?.sub ?? colonSub ?? "").trim().toLowerCase() || null;

  switch (head) {
    case "home":
    case "today":
      return { surface: "home", threadId: extras?.threadId ?? null };
    case "browser":
      return {
        surface: "chat",
        threadId: extras?.threadId ?? null,
        openBrowser: true,
      };
    case "chat":
    case "sessions":
      return { surface: "chat", threadId: extras?.threadId ?? null };
    case "missions":
      if (sub === "schedules" || sub === "automations") {
        return { surface: "schedule", subTab: "automations" };
      }
      return {
        surface: "missions",
        subTab: sub && VALID_MISSIONS_SUB.has(sub as MissionsSubTab) ? sub : "active",
        missionId: extras?.missionId ?? null,
      };
    case "schedule":
    case "automations":
    case "schedules":
      return {
        surface: "schedule",
        subTab: sub && VALID_SCHEDULE_SUB.has(sub as ScheduleSubTab) ? sub : "automations",
      };
    case "tasks":
      return { surface: "schedule", subTab: "tasks" };
    case "swarm":
    case "subagents":
      if (extras?.view === "subagents" || sub === "subagents") {
        return { surface: "activity", subTab: "subagents" };
      }
      return {
        surface: "missions",
        subTab: "active",
        missionId: extras?.missionId ?? null,
      };
    case "workforce":
      return {
        surface: "workforce",
        subTab: sub && VALID_WORKFORCE_SUB.has(sub as WorkforceSubTab) ? sub : "specialists",
        agentId: extras?.agentId ?? null,
        kbPath: extras?.kbPath ?? null,
      };
    case "studio":
      return {
        surface: "workforce",
        subTab: "specialists",
        agentId: extras?.agentId ?? null,
      };
    case "memory":
    case "kb":
    case "wiki":
      return {
        surface: "workforce",
        subTab: "knowledge",
        kbPath: extras?.kbPath ?? null,
      };
    case "activity":
      return {
        surface: "activity",
        subTab: sub && VALID_ACTIVITY_SUB.has(sub as ActivitySubTab) ? sub : null,
        threadId: extras?.threadId ?? null,
      };
    case "approvals":
      return {
        surface: "activity",
        subTab: "approvals",
        threadId: extras?.threadId ?? null,
      };
    case "traces":
      return { surface: "activity", subTab: "traces" };
    case "usage":
      return { surface: "activity", subTab: "usage" };
    case "integrations":
    case "mcp":
      return { surface: "settings", subTab: "mcp" };
    case "settings":
      return {
        surface: "settings",
        subTab: sub && VALID_SETTINGS_SEC.has(sub as SettingsSection) ? sub : "general",
      };
    default:
      if (VALID_SURFACES.has(head as SurfaceId)) {
        return { surface: head as SurfaceId, subTab: sub };
      }
      return { surface: "chat", threadId: extras?.threadId ?? null };
  }
}

export function parseInitialDeepLink(): DeepLinkTarget {
  if (typeof window === "undefined") {
    return { surface: "chat" };
  }
  const params = new URLSearchParams(window.location.search);
  const surfaceParam = params.get("surface")?.trim() || null;
  const tabParam = params.get("tab")?.trim() || null;
  const subParam = params.get("sub")?.trim() || null;
  const viewParam = params.get("view")?.trim() || null;
  const threadParam = params.get("thread")?.trim() || null;
  const missionParam = params.get("mission")?.trim() || params.get("swarm")?.trim() || null;
  const agentParam = params.get("agent")?.trim() || null;
  const pathParam = params.get("path")?.trim() || null;

  if (surfaceParam) {
    return resolveTargetString(surfaceParam, {
      sub: subParam,
      view: viewParam,
      threadId: threadParam,
      missionId: missionParam,
      agentId: agentParam,
      kbPath: pathParam,
    });
  }

  if (tabParam) {
    return resolveTargetString(tabParam, {
      sub: subParam,
      view: viewParam,
      threadId: threadParam,
      missionId: missionParam,
      agentId: agentParam,
      kbPath: pathParam,
    });
  }

  return {
    surface: "chat",
    threadId: threadParam,
    missionId: missionParam,
  };
}

export interface NavigationState {
  activeSurface: SurfaceId;
  previousSurface: SurfaceId;
  missionsSubTab: MissionsSubTab;
  scheduleSubTab: ScheduleSubTab;
  workforceSubTab: WorkforceSubTab;
  activitySubTab: ActivitySubTab;
  settingsSection: SettingsSection;
  focusedSecretName: string | null;
  studioSelectedAgentId: string | null;
  memoryInitialPath: string | null;
  memoryPathNonce: number;
  initialDeepLink: DeepLinkTarget;
  // Shell chrome
  isMobile: boolean;
  isCompact: boolean;
  sidebarOpen: boolean;
  /** Per-thread Right Workbench state (Browser | Files | Work) */
  rightPanelByThread: Record<string, ThreadRightPanelState>;
  /** Saved panel widths by mode */
  rightPanelWidthByMode: {
    browser: number;
    workbench: number;
  };
  /** Convenience mirrors of the currently active thread's right panel state */
  inspectorOpen: boolean;
  rightPanelTab: RightPanelTab;
  rightPanelWidth: number;
  rightPanelMaximized: boolean;
  splitMode: boolean;
  paletteOpen: boolean;
  quickCmdOpen: boolean;
  quickCmdMode: "ask" | "capture";
  homeVoiceOpen: boolean;
  themePreference: ThemePreference;
  resolvedTheme: ResolvedTheme;
}

export function getThreadRightPanelState(
  state: Pick<NavigationState, "rightPanelByThread" | "rightPanelTab">,
  threadId?: string | null
): ThreadRightPanelState {
  const key = panelKeyFor(threadId);
  return (
    state.rightPanelByThread[key] ??
    createDefaultThreadRightPanelState(state.rightPanelTab)
  );
}

export function getWidthForRightPanelTab(
  state: Pick<NavigationState, "rightPanelWidthByMode" | "sidebarOpen">,
  tab: RightPanelTab
): number {
  const raw =
    tab === "browser"
      ? state.rightPanelWidthByMode.browser
      : state.rightPanelWidthByMode.workbench;
  return clampRightPanelWidth(raw, { tab, sidebarOpen: state.sidebarOpen });
}

function withActiveThreadMirrors(
  state: NavigationState,
  activeThreadId?: string | null
): NavigationState {
  const resolvedTid = resolveActiveThreadId(activeThreadId);
  const panel = getThreadRightPanelState(state, resolvedTid);
  const width = getWidthForRightPanelTab(state, panel.activeTab);
  return {
    ...state,
    inspectorOpen: panel.open,
    rightPanelTab: panel.activeTab,
    rightPanelMaximized: panel.open && panel.maximized,
    rightPanelWidth: width,
  };
}

const initialVp = getViewportMode();
const initialLink = parseInitialDeepLink();
const initialThemePref = readStoredThemePreference();
const initialRightPanelTab = readDefaultRightPanelTab();
const initialWorkbenchWidth = readStoredWidth(
  WORKBENCH_WIDTH_STORAGE_KEY,
  DEFAULT_WORKBENCH_WIDTH,
  "files"
);
const initialBrowserWidth = readStoredWidth(
  BROWSER_WIDTH_STORAGE_KEY,
  DEFAULT_BROWSER_WIDTH,
  "browser"
);
const initialThreadPanels = readStoredThreadPanels();

if (initialLink.openBrowser) {
  const key = panelKeyFor(initialLink.threadId);
  initialThreadPanels[key] = {
    ...(initialThreadPanels[key] ?? createDefaultThreadRightPanelState("browser")),
    open: true,
    activeTab: "browser",
  };
}

const initialActivePanel =
  initialThreadPanels[panelKeyFor(initialLink.threadId)] ??
  createDefaultThreadRightPanelState(initialRightPanelTab);

export const navigationStore = createStore<NavigationState>({
  activeSurface: initialLink.surface,
  previousSurface: initialLink.surface === "settings" ? "chat" : initialLink.surface,
  missionsSubTab:
    initialLink.surface === "missions" &&
    initialLink.subTab &&
    VALID_MISSIONS_SUB.has(initialLink.subTab as MissionsSubTab)
      ? (initialLink.subTab as MissionsSubTab)
      : "active",
  scheduleSubTab:
    initialLink.surface === "schedule" &&
    initialLink.subTab &&
    VALID_SCHEDULE_SUB.has(initialLink.subTab as ScheduleSubTab)
      ? (initialLink.subTab as ScheduleSubTab)
      : "automations",
  workforceSubTab:
    initialLink.surface === "workforce" &&
    initialLink.subTab &&
    VALID_WORKFORCE_SUB.has(initialLink.subTab as WorkforceSubTab)
      ? (initialLink.subTab as WorkforceSubTab)
      : "specialists",
  activitySubTab:
    initialLink.surface === "activity" &&
    initialLink.subTab &&
    VALID_ACTIVITY_SUB.has(initialLink.subTab as ActivitySubTab)
      ? (initialLink.subTab as ActivitySubTab)
      : "approvals",
  settingsSection:
    initialLink.surface === "settings" &&
    initialLink.subTab &&
    VALID_SETTINGS_SEC.has(initialLink.subTab as SettingsSection)
      ? (initialLink.subTab as SettingsSection)
      : "general",
  focusedSecretName: null,
  studioSelectedAgentId: initialLink.agentId ?? null,
  memoryInitialPath: initialLink.kbPath ?? null,
  memoryPathNonce: initialLink.kbPath ? 1 : 0,
  initialDeepLink: initialLink,
  isMobile: initialVp.isMobile,
  isCompact: initialVp.isCompact,
  sidebarOpen: !initialVp.isMobile,
  rightPanelByThread: initialThreadPanels,
  rightPanelWidthByMode: {
    browser: initialBrowserWidth,
    workbench: initialWorkbenchWidth,
  },
  inspectorOpen: initialActivePanel.open,
  rightPanelTab: initialActivePanel.activeTab,
  rightPanelWidth:
    initialActivePanel.activeTab === "browser" ? initialBrowserWidth : initialWorkbenchWidth,
  rightPanelMaximized: initialActivePanel.open && initialActivePanel.maximized,
  splitMode: false,
  paletteOpen: false,
  quickCmdOpen: false,
  quickCmdMode: "ask",
  homeVoiceOpen: false,
  themePreference: initialThemePref,
  resolvedTheme: resolveTheme(initialThemePref),
});

function updateThreadPanel(
  threadId: string | null | undefined,
  updater: (current: ThreadRightPanelState, prevNav: NavigationState) => ThreadRightPanelState,
  extraNavPatch?: (
    prevNav: NavigationState,
    nextPanel: ThreadRightPanelState
  ) => Partial<NavigationState>
) {
  const key = panelKeyFor(resolveActiveThreadId(threadId));
  navigationStore.setState((prev) => {
    const current = prev.rightPanelByThread[key] ?? createDefaultThreadRightPanelState(prev.rightPanelTab);
    const nextPanel = updater(current, prev);
    const nextMap: Record<string, ThreadRightPanelState> = {
      ...prev.rightPanelByThread,
      [key]: nextPanel,
    };
    persistThreadPanels(nextMap);
    const extra = extraNavPatch ? extraNavPatch(prev, nextPanel) : {};
    const nextState: NavigationState = {
      ...prev,
      ...extra,
      rightPanelByThread: nextMap,
    };
    return withActiveThreadMirrors(nextState);
  });
}

export const navigationActions = {
  syncActiveThreadContext(threadId: string | null) {
    navigationStore.setState((prev) => {
      // If a deep link opened `__default__` before threads finished loading, migrate it to the first selected thread once.
      const defaultEntry = prev.rightPanelByThread[DEFAULT_THREAD_PANEL_KEY];
      if (threadId && defaultEntry && !prev.rightPanelByThread[threadId]) {
        const nextMap = { ...prev.rightPanelByThread };
        nextMap[threadId] = defaultEntry;
        delete nextMap[DEFAULT_THREAD_PANEL_KEY];
        persistThreadPanels(nextMap);
        return withActiveThreadMirrors({ ...prev, rightPanelByThread: nextMap }, threadId);
      }
      return withActiveThreadMirrors(prev, threadId);
    });
  },

  openSurface(
    surface: SurfaceId,
    opts?: {
      subTab?: string | null;
      agentId?: string | null;
      kbPath?: string | null;
      secretName?: string | null;
    }
  ) {
    navigationStore.setState((prev) => {
      const next: NavigationState = {
        ...prev,
        previousSurface:
          surface === "settings" && prev.activeSurface !== "settings"
            ? prev.activeSurface
            : prev.previousSurface,
        activeSurface: surface,
        ...(prev.isMobile ? { sidebarOpen: false } : {}),
      };

      if (surface === "missions" && opts?.subTab && VALID_MISSIONS_SUB.has(opts.subTab as MissionsSubTab)) {
        next.missionsSubTab = opts.subTab as MissionsSubTab;
      }
      if (surface === "schedule" && opts?.subTab && VALID_SCHEDULE_SUB.has(opts.subTab as ScheduleSubTab)) {
        next.scheduleSubTab = opts.subTab as ScheduleSubTab;
      }
      if (surface === "workforce") {
        if (opts?.subTab && VALID_WORKFORCE_SUB.has(opts.subTab as WorkforceSubTab)) {
          next.workforceSubTab = opts.subTab as WorkforceSubTab;
        }
        if (opts?.agentId !== undefined) {
          next.studioSelectedAgentId = opts.agentId;
        }
        if (opts?.kbPath) {
          next.memoryInitialPath = opts.kbPath;
          next.memoryPathNonce = prev.memoryPathNonce + 1;
        }
      }
      if (surface === "activity" && opts?.subTab && VALID_ACTIVITY_SUB.has(opts.subTab as ActivitySubTab)) {
        next.activitySubTab = opts.subTab as ActivitySubTab;
      }
      if (surface === "settings") {
        if (opts?.subTab && VALID_SETTINGS_SEC.has(opts.subTab as SettingsSection)) {
          next.settingsSection = opts.subTab as SettingsSection;
        }
        if (opts?.secretName !== undefined) {
          next.focusedSecretName = opts.secretName;
        }
      }
      return withActiveThreadMirrors(next);
    });
  },

  openLegacyTab(
    tab: WorkspaceTab | string,
    extras?: { kbPath?: string | null; agentId?: string | null; threadId?: string | null }
  ) {
    const resolved = resolveTargetString(tab, extras);
    if (resolved.openBrowser) {
      navigationActions.openBrowserInspector(resolved.threadId ?? extras?.threadId ?? null);
      return;
    }
    navigationActions.openSurface(resolved.surface, {
      subTab: resolved.subTab,
      agentId: resolved.agentId,
      kbPath: resolved.kbPath,
    });
  },

  toggleSettings(section?: SettingsSection) {
    const cur = navigationStore.getState();
    if (cur.activeSurface === "settings" && (!section || cur.settingsSection === section)) {
      navigationActions.openSurface(cur.previousSurface || "chat");
    } else {
      navigationActions.openSurface("settings", { subTab: section ?? cur.settingsSection });
    }
  },

  closeSettings() {
    const cur = navigationStore.getState();
    if (cur.activeSurface === "settings") {
      navigationActions.openSurface(cur.previousSurface || "chat");
    }
  },

  openMemoryPage(targetPath?: string) {
    navigationActions.openSurface("workforce", {
      subTab: "knowledge",
      kbPath: targetPath ?? undefined,
    });
  },

  openThreadRightPanel(
    threadId: string | null | undefined,
    tab?: LegacyRightPanelTab,
    opts?: {
      maximized?: boolean;
      browserTabId?: string | null;
      navigateToChat?: boolean;
      fromUser?: boolean;
    }
  ) {
    updateThreadPanel(
      threadId,
      (cur) => {
        const nextTab = tab ? normalizeRightPanelTab(tab) : cur.activeTab;
        return {
          ...cur,
          open: true,
          activeTab: nextTab,
          maximized: opts?.maximized !== undefined ? opts.maximized : cur.maximized,
          workAutoOpenDismissed:
            nextTab === "work" && opts?.fromUser ? false : cur.workAutoOpenDismissed,
          browserTabId:
            opts?.browserTabId !== undefined ? opts.browserTabId : cur.browserTabId,
        };
      },
      (prev) => ({
        ...(opts?.navigateToChat ? { activeSurface: "chat" as SurfaceId } : {}),
        ...(prev.isMobile ? { sidebarOpen: false } : {}),
      })
    );
    if (tab && typeof window !== "undefined") {
      try {
        window.localStorage.setItem(RIGHT_PANEL_TAB_STORAGE_KEY, normalizeRightPanelTab(tab));
      } catch {
        // ignore
      }
    }
  },

  closeThreadRightPanel(
    threadId: string | null | undefined,
    opts?: { markWorkDismissed?: boolean }
  ) {
    updateThreadPanel(threadId, (cur) => ({
      ...cur,
      open: false,
      maximized: false,
      workAutoOpenDismissed:
        opts?.markWorkDismissed || cur.activeTab === "work" ? true : cur.workAutoOpenDismissed,
    }));
  },

  toggleThreadRightPanel(
    threadId: string | null | undefined,
    tab?: LegacyRightPanelTab
  ) {
    const resolvedTid = resolveActiveThreadId(threadId);
    const cur = getThreadRightPanelState(navigationStore.getState(), resolvedTid);
    const targetTab = tab ? normalizeRightPanelTab(tab) : cur.activeTab;
    if (cur.open && (!tab || cur.activeTab === targetTab)) {
      navigationActions.closeThreadRightPanel(resolvedTid, {
        markWorkDismissed: cur.activeTab === "work",
      });
    } else {
      navigationActions.openThreadRightPanel(resolvedTid, targetTab, { fromUser: true });
    }
  },

  toggleThreadRightPanelMaximized(
    threadId?: string | null,
    defaultTab?: LegacyRightPanelTab
  ) {
    const resolvedTid = resolveActiveThreadId(threadId);
    updateThreadPanel(
      resolvedTid,
      (cur) => {
        if (!cur.open) {
          return {
            ...cur,
            open: true,
            activeTab: defaultTab ? normalizeRightPanelTab(defaultTab) : cur.activeTab,
            maximized: true,
          };
        }
        return {
          ...cur,
          maximized: !cur.maximized,
        };
      },
      (prev, nextPanel) => ({
        ...(prev.isMobile && nextPanel.open ? { sidebarOpen: false } : {}),
      })
    );
  },

  setThreadRightPanelTab(
    threadId: string | null | undefined,
    tab: LegacyRightPanelTab
  ) {
    const normalized = normalizeRightPanelTab(tab);
    updateThreadPanel(threadId, (cur) => ({
      ...cur,
      activeTab: normalized,
      workAutoOpenDismissed: normalized === "work" ? false : cur.workAutoOpenDismissed,
    }));
    if (typeof window !== "undefined") {
      try {
        window.localStorage.setItem(RIGHT_PANEL_TAB_STORAGE_KEY, normalized);
      } catch {
        // ignore
      }
    }
  },

  patchThreadRightPanelState(
    threadId: string | null | undefined,
    patch: Partial<ThreadRightPanelState>
  ) {
    updateThreadPanel(threadId, (cur) => ({
      ...cur,
      ...patch,
      activeTab: patch.activeTab ? normalizeRightPanelTab(patch.activeTab) : cur.activeTab,
    }));
  },

  pruneThreadRightPanel(threadId: string) {
    if (!threadId) return;
    navigationStore.setState((prev) => {
      if (!(threadId in prev.rightPanelByThread)) return prev;
      const nextMap = { ...prev.rightPanelByThread };
      delete nextMap[threadId];
      persistThreadPanels(nextMap);
      return withActiveThreadMirrors({ ...prev, rightPanelByThread: nextMap });
    });
  },

  openBrowserInspector(
    threadId?: string | null,
    opts?: { tabId?: string | null; navigateToChat?: boolean }
  ) {
    navigationActions.openThreadRightPanel(threadId, "browser", {
      browserTabId: opts?.tabId,
      navigateToChat: opts?.navigateToChat !== false,
      fromUser: true,
    });
  },

  setScheduleSubTab(subTab: ScheduleSubTab) {
    navigationStore.setState({ scheduleSubTab: subTab });
  },

  setRightPanelTab(tab: LegacyRightPanelTab, threadId?: string | null) {
    navigationActions.setThreadRightPanelTab(threadId, tab);
  },

  setRightPanelWidthForTab(tab: RightPanelTab, width: number, persist = false) {
    const prev = navigationStore.getState();
    const clamped = clampRightPanelWidth(width, {
      tab,
      sidebarOpen: prev.sidebarOpen,
    });
    const modeKey = tab === "browser" ? "browser" : "workbench";
    navigationStore.setState((cur) => {
      const nextWidths = {
        ...cur.rightPanelWidthByMode,
        [modeKey]: clamped,
      };
      return withActiveThreadMirrors({
        ...cur,
        rightPanelWidthByMode: nextWidths,
      });
    });
    if (persist && typeof window !== "undefined") {
      try {
        window.localStorage.setItem(
          modeKey === "browser" ? BROWSER_WIDTH_STORAGE_KEY : WORKBENCH_WIDTH_STORAGE_KEY,
          String(clamped)
        );
      } catch {
        // ignore
      }
    }
  },

  setRightPanelWidth(width: number, persist = false) {
    const activeTab = navigationStore.getState().rightPanelTab;
    navigationActions.setRightPanelWidthForTab(activeTab, width, persist);
  },

  toggleSidebar() {
    navigationStore.setState((prev) => {
      const nextSidebarOpen = !prev.sidebarOpen;
      const nextState: NavigationState = {
        ...prev,
        sidebarOpen: nextSidebarOpen,
      };
      if (prev.isMobile && nextSidebarOpen) {
        const key = panelKeyFor(resolveActiveThreadId());
        const curPanel = prev.rightPanelByThread[key];
        if (curPanel?.open) {
          const nextMap = {
            ...prev.rightPanelByThread,
            [key]: { ...curPanel, open: false, maximized: false },
          };
          persistThreadPanels(nextMap);
          nextState.rightPanelByThread = nextMap;
        }
      }
      return withActiveThreadMirrors(nextState);
    });
  },

  setSidebarOpen(open: boolean) {
    navigationStore.setState((prev) => withActiveThreadMirrors({ ...prev, sidebarOpen: open }));
  },

  toggleInspector(threadId?: string | null) {
    navigationActions.toggleThreadRightPanel(threadId);
  },

  setInspectorOpen(open: boolean, threadId?: string | null) {
    if (open) {
      navigationActions.openThreadRightPanel(threadId, undefined, { fromUser: true });
    } else {
      navigationActions.closeThreadRightPanel(threadId);
    }
  },

  toggleInspectorMaximized(threadId?: string | null) {
    navigationActions.toggleThreadRightPanelMaximized(threadId);
  },

  setSplitMode(splitMode: boolean) {
    navigationStore.setState((prev) => ({
      ...prev,
      splitMode: prev.isMobile ? false : splitMode,
      ...(splitMode && !prev.isMobile ? { activeSurface: "chat" } : {}),
    }));
  },

  setPaletteOpen(open: boolean) {
    navigationStore.setState({ paletteOpen: open });
  },

  openQuickCommand(mode: "ask" | "capture" = "ask") {
    navigationStore.setState({ quickCmdMode: mode, quickCmdOpen: true });
  },

  toggleQuickCommand(mode: "ask" | "capture" = "ask") {
    navigationStore.setState((prev) => ({
      ...prev,
      quickCmdMode: mode,
      quickCmdOpen: !prev.quickCmdOpen,
    }));
  },

  closeQuickCommand() {
    navigationStore.setState({ quickCmdOpen: false });
  },

  setHomeVoiceOpen(open: boolean) {
    navigationStore.setState({ homeVoiceOpen: open });
  },

  setTheme(pref: ThemePreference) {
    persistThemePreference(pref);
    navigationStore.setState({
      themePreference: pref,
      resolvedTheme: resolveTheme(pref),
    });
  },

  toggleTheme() {
    const cur = navigationStore.getState();
    const next: ThemePreference = cur.resolvedTheme === "dark" ? "light" : "dark";
    navigationActions.setTheme(next);
  },

  syncResolvedTheme() {
    const cur = navigationStore.getState();
    navigationStore.setState({ resolvedTheme: resolveTheme(cur.themePreference) });
  },

  syncViewport(isMobile: boolean, isCompact: boolean) {
    navigationStore.setState((prev) => {
      let nextMap = prev.rightPanelByThread;
      if (isMobile || (!isMobile && isCompact)) {
        const key = panelKeyFor(resolveActiveThreadId());
        const curPanel = prev.rightPanelByThread[key];
        if (curPanel?.open) {
          nextMap = {
            ...prev.rightPanelByThread,
            [key]: { ...curPanel, open: false, maximized: false },
          };
          persistThreadPanels(nextMap);
        }
      }
      return withActiveThreadMirrors({
        ...prev,
        isMobile,
        isCompact,
        rightPanelByThread: nextMap,
        ...(isMobile ? { sidebarOpen: false, splitMode: false } : {}),
      });
    });
  },
};

export function useNavigationStore<S = NavigationState>(
  selector?: (state: NavigationState) => S
): S {
  return useStore(navigationStore, selector);
}
