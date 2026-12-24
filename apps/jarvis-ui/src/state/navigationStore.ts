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
  MissionsSubTab,
  RightPanelTab,
  ScheduleSubTab,
  SettingsSection,
  SurfaceId,
  WorkforceSubTab,
  WorkspaceTab,
} from "../types/jarvis";
import { createStore, useStore } from "./createStore";
import { browserActions } from "./browserStore";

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

function readInitialRightPanelTab(): RightPanelTab {
  try {
    const saved = window.localStorage.getItem("jarvis.rightPanel.tab");
    if (saved === "files" || saved === "tasks") return saved;
  } catch {
    // ignore
  }
  return "files";
}

function readInitialRightPanelWidth(): number {
  try {
    const saved = Number(window.localStorage.getItem("jarvis.rightPanel.width"));
    const maxWidth = Math.max(720, Math.floor(window.innerWidth * 0.78));
    if (saved >= 320 && saved <= maxWidth) return saved;
    if (saved > maxWidth) return maxWidth;
  } catch {
    // ignore
  }
  return 410;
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

const initialVp = getViewportMode();
const initialLink = parseInitialDeepLink();
const initialThemePref = readStoredThemePreference();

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
  inspectorOpen: false,
  rightPanelTab: readInitialRightPanelTab(),
  rightPanelWidth: readInitialRightPanelWidth(),
  rightPanelMaximized: false,
  splitMode: false,
  paletteOpen: false,
  quickCmdOpen: false,
  quickCmdMode: "ask",
  homeVoiceOpen: false,
  themePreference: initialThemePref,
  resolvedTheme: resolveTheme(initialThemePref),
});

export const navigationActions = {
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
        rightPanelMaximized: false,
        ...(prev.isMobile ? { sidebarOpen: false, inspectorOpen: false } : {}),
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
      return next;
    });
  },

  openLegacyTab(tab: WorkspaceTab | string, extras?: { kbPath?: string | null; agentId?: string | null }) {
    const resolved = resolveTargetString(tab, extras);
    if (resolved.openBrowser) {
      navigationActions.openBrowserInspector();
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

  openBrowserInspector() {
    navigationStore.setState((prev) => ({
      ...prev,
      activeSurface: "chat",
      inspectorOpen: false,
      rightPanelMaximized: false,
      ...(prev.isMobile ? { sidebarOpen: false } : {}),
    }));
    browserActions.openStage();
  },

  setScheduleSubTab(subTab: ScheduleSubTab) {
    navigationStore.setState({ scheduleSubTab: subTab });
  },

  setRightPanelTab(tab: RightPanelTab) {
    navigationStore.setState({ rightPanelTab: tab });
    try {
      window.localStorage.setItem("jarvis.rightPanel.tab", tab);
    } catch {
      // ignore
    }
  },

  setRightPanelWidth(width: number, persist = false) {
    navigationStore.setState({ rightPanelWidth: width });
    if (persist) {
      try {
        window.localStorage.setItem("jarvis.rightPanel.width", String(width));
      } catch {
        // ignore
      }
    }
  },

  toggleSidebar() {
    navigationStore.setState((prev) => ({
      ...prev,
      ...(prev.isMobile ? { inspectorOpen: false } : {}),
      sidebarOpen: !prev.sidebarOpen,
    }));
  },

  setSidebarOpen(open: boolean) {
    navigationStore.setState({ sidebarOpen: open });
  },

  toggleInspector() {
    const willOpen = !navigationStore.getState().inspectorOpen;
    if (willOpen) {
      browserActions.closeStage();
    }
    navigationStore.setState((prev) => {
      const next = !prev.inspectorOpen;
      return {
        ...prev,
        ...(prev.isMobile ? { sidebarOpen: false } : {}),
        inspectorOpen: next,
        rightPanelMaximized: next ? prev.rightPanelMaximized : false,
      };
    });
  },

  setInspectorOpen(open: boolean) {
    if (open) {
      browserActions.closeStage();
    }
    navigationStore.setState((prev) => ({
      ...prev,
      inspectorOpen: open,
      rightPanelMaximized: open ? prev.rightPanelMaximized : false,
    }));
  },

  toggleInspectorMaximized() {
    if (!navigationStore.getState().inspectorOpen) {
      browserActions.closeStage();
    }
    navigationStore.setState((prev) => {
      if (!prev.inspectorOpen) {
        return {
          ...prev,
          ...(prev.isMobile ? { sidebarOpen: false } : {}),
          inspectorOpen: true,
          rightPanelMaximized: true,
        };
      }
      return { ...prev, rightPanelMaximized: !prev.rightPanelMaximized };
    });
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
    navigationStore.setState((prev) => ({
      ...prev,
      isMobile,
      isCompact,
      ...(isMobile ? { sidebarOpen: false, inspectorOpen: false, splitMode: false } : {}),
      ...(!isMobile && isCompact ? { inspectorOpen: false } : {}),
    }));
  },
};

export function useNavigationStore<S = NavigationState>(
  selector?: (state: NavigationState) => S
): S {
  return useStore(navigationStore, selector);
}
