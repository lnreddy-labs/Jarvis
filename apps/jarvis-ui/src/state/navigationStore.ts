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
  FocusedChatPane,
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
import {
  applySurfaceTransition,
  deriveInitialSubTabs,
  parseInitialDeepLink,
  resolveTargetString,
  type OpenSurfaceOptions,
} from "./navigation/routeResolver";
import {
  BROWSER_WIDTH_STORAGE_KEY,
  WORKBENCH_WIDTH_STORAGE_KEY,
  persistDefaultRightPanelTab,
  persistStoredWidth,
} from "./navigation/storage";
import {
  bootstrapInitialThreadPanels,
  clampRightPanelWidth,
  closePanelInMapIfOpen,
  createDefaultThreadRightPanelState,
  getThreadRightPanelState,
  getViewportMode,
  getWidthForRightPanelTab,
  migrateDefaultThreadPanel,
  normalizeRightPanelTab,
  panelKeyFor,
  persistThreadPanels,
  resolveActiveThreadId,
  resolveFileOpenTarget,
  resolveFocusedPaneUpdate,
  upsertThreadPanelLRU,
} from "./navigation/threadPanel";

export { SURFACE_LABELS, resolveTargetString, parseInitialDeepLink } from "./navigation/routeResolver";
export {
  DEFAULT_THREAD_PANEL_KEY,
  registerActiveThreadResolver,
  resolveActiveThreadId,
  normalizeRightPanelTab,
  parseWorkspaceFileRef,
  createDefaultThreadRightPanelState,
  getViewportMode,
  clampRightPanelWidth,
  getActiveWorkbenchThreadId,
  getThreadRightPanelState,
  getWidthForRightPanelTab,
} from "./navigation/threadPanel";
export { computeDiffStats, type DiffStats } from "../components/workbench/helpers";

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
  focusedPane: FocusedChatPane;
  paletteOpen: boolean;
  quickCmdOpen: boolean;
  quickCmdMode: "ask" | "capture";
  homeVoiceOpen: boolean;
  themePreference: ThemePreference;
  resolvedTheme: ResolvedTheme;
}

function withActiveThreadMirrors(
  state: NavigationState,
  activeThreadId?: string | null
): NavigationState {
  const panel = getThreadRightPanelState(state, resolveActiveThreadId(activeThreadId));
  return {
    ...state,
    inspectorOpen: panel.open,
    rightPanelTab: panel.activeTab,
    rightPanelMaximized: panel.open && panel.maximized,
    rightPanelWidth: getWidthForRightPanelTab(state, panel.activeTab),
  };
}

function createInitialNavigationState(): NavigationState {
  const vp = getViewportMode();
  const link = parseInitialDeepLink();
  const themePref = readStoredThemePreference();
  return {
    activeSurface: link.surface,
    previousSurface: link.surface === "settings" ? "chat" : link.surface,
    ...deriveInitialSubTabs(link),
    focusedSecretName: null,
    studioSelectedAgentId: link.agentId ?? null,
    memoryInitialPath: link.kbPath ?? null,
    memoryPathNonce: link.kbPath ? 1 : 0,
    initialDeepLink: link,
    isMobile: vp.isMobile,
    isCompact: vp.isCompact,
    sidebarOpen: !vp.isMobile,
    ...bootstrapInitialThreadPanels({
      openBrowser: link.openBrowser,
      threadId: link.threadId,
      workbenchWidthKey: WORKBENCH_WIDTH_STORAGE_KEY,
      browserWidthKey: BROWSER_WIDTH_STORAGE_KEY,
    }),
    splitMode: false,
    focusedPane: "primary",
    paletteOpen: false,
    quickCmdOpen: false,
    quickCmdMode: "ask",
    homeVoiceOpen: false,
    themePreference: themePref,
    resolvedTheme: resolveTheme(themePref),
  };
}

export const navigationStore = createStore<NavigationState>(createInitialNavigationState());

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
    const current =
      prev.rightPanelByThread[key] ?? createDefaultThreadRightPanelState(prev.rightPanelTab);
    const nextPanel = updater(current, prev);
    const nextMap = upsertThreadPanelLRU(prev.rightPanelByThread, key, nextPanel);
    persistThreadPanels(nextMap);
    const extra = extraNavPatch ? extraNavPatch(prev, nextPanel) : {};
    return withActiveThreadMirrors({ ...prev, ...extra, rightPanelByThread: nextMap });
  });
}

export const navigationActions = {
  syncActiveThreadContext(threadId: string | null) {
    navigationStore.setState((prev) => {
      const migrated = migrateDefaultThreadPanel(prev.rightPanelByThread, threadId);
      if (migrated) {
        persistThreadPanels(migrated);
        return withActiveThreadMirrors({ ...prev, rightPanelByThread: migrated }, threadId);
      }
      return withActiveThreadMirrors(prev, threadId);
    });
  },

  openSurface(surface: SurfaceId, opts?: OpenSurfaceOptions) {
    navigationStore.setState((prev) =>
      withActiveThreadMirrors(applySurfaceTransition(prev, surface, opts))
    );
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
          browserTabId: opts?.browserTabId !== undefined ? opts.browserTabId : cur.browserTabId,
        };
      },
      (prev) => ({
        ...(opts?.navigateToChat ? { activeSurface: "chat" as SurfaceId } : {}),
        ...(prev.isMobile ? { sidebarOpen: false } : {}),
      })
    );
    if (tab) persistDefaultRightPanelTab(normalizeRightPanelTab(tab));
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

  toggleThreadRightPanel(threadId: string | null | undefined, tab?: LegacyRightPanelTab) {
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

  toggleThreadRightPanelMaximized(threadId?: string | null, defaultTab?: LegacyRightPanelTab) {
    const resolvedTid = resolveActiveThreadId(threadId);
    updateThreadPanel(
      resolvedTid,
      (cur) =>
        cur.open
          ? { ...cur, maximized: !cur.maximized }
          : {
              ...cur,
              open: true,
              activeTab: defaultTab ? normalizeRightPanelTab(defaultTab) : cur.activeTab,
              maximized: true,
            },
      (prev, nextPanel) => (prev.isMobile && nextPanel.open ? { sidebarOpen: false } : {})
    );
  },

  setThreadRightPanelTab(threadId: string | null | undefined, tab: LegacyRightPanelTab) {
    const normalized = normalizeRightPanelTab(tab);
    updateThreadPanel(threadId, (cur) => ({
      ...cur,
      activeTab: normalized,
      workAutoOpenDismissed: normalized === "work" ? false : cur.workAutoOpenDismissed,
    }));
    persistDefaultRightPanelTab(normalized);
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

  openThreadFileInRightPanel(
    threadId: string | null | undefined,
    filePath: string,
    line?: number | null,
    opts?: { viewerMode?: "file" | "diff"; navigateToChat?: boolean }
  ): boolean {
    const target = resolveFileOpenTarget(filePath, line);
    if (!target) return false;
    updateThreadPanel(
      threadId,
      (cur) => ({
        ...cur,
        open: true,
        activeTab: "files",
        filesSubMode: opts?.viewerMode === "diff" ? "changes" : cur.filesSubMode,
        relDir: target.parentDir,
        selectedFilePath: target.cleanedPath,
        highlightLine: target.resolvedLine,
        viewerMode: opts?.viewerMode ?? "file",
      }),
      (prev) => ({
        ...(opts?.navigateToChat ? { activeSurface: "chat" as SurfaceId } : {}),
        ...(prev.isMobile ? { sidebarOpen: false } : {}),
      })
    );
    persistDefaultRightPanelTab("files");
    return true;
  },

  setScheduleSubTab(subTab: ScheduleSubTab) {
    navigationStore.setState({ scheduleSubTab: subTab });
  },

  setRightPanelTab(tab: LegacyRightPanelTab, threadId?: string | null) {
    navigationActions.setThreadRightPanelTab(threadId, tab);
  },

  setRightPanelWidthForTab(tab: RightPanelTab, width: number, persist = false) {
    const prev = navigationStore.getState();
    const clamped = clampRightPanelWidth(width, { tab, sidebarOpen: prev.sidebarOpen });
    const modeKey = tab === "browser" ? "browser" : "workbench";
    navigationStore.setState((cur) =>
      withActiveThreadMirrors({
        ...cur,
        rightPanelWidthByMode: { ...cur.rightPanelWidthByMode, [modeKey]: clamped },
      })
    );
    if (persist) persistStoredWidth(modeKey, clamped);
  },

  setRightPanelWidth(width: number, persist = false) {
    navigationActions.setRightPanelWidthForTab(
      navigationStore.getState().rightPanelTab,
      width,
      persist
    );
  },

  toggleSidebar() {
    navigationStore.setState((prev) => {
      const nextSidebarOpen = !prev.sidebarOpen;
      let rightPanelByThread = prev.rightPanelByThread;
      if (prev.isMobile && nextSidebarOpen) {
        const closed = closePanelInMapIfOpen(prev.rightPanelByThread, resolveActiveThreadId());
        if (closed) {
          persistThreadPanels(closed);
          rightPanelByThread = closed;
        }
      }
      return withActiveThreadMirrors({ ...prev, sidebarOpen: nextSidebarOpen, rightPanelByThread });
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

  setFocusedPane(pane: FocusedChatPane, secondaryThreadId?: string | null) {
    navigationStore.setState((prev) => {
      const { normalized, targetThreadId, noOp } = resolveFocusedPaneUpdate(
        prev,
        pane,
        secondaryThreadId
      );
      if (noOp) return prev;
      return withActiveThreadMirrors({ ...prev, focusedPane: normalized }, targetThreadId);
    });
  },

  setSplitMode(splitMode: boolean) {
    navigationStore.setState((prev) => {
      const nextSplit = prev.isMobile ? false : splitMode;
      const nextFocused: FocusedChatPane = nextSplit ? prev.focusedPane : "primary";
      return withActiveThreadMirrors({
        ...prev,
        splitMode: nextSplit,
        focusedPane: nextFocused,
        ...(nextSplit ? { activeSurface: "chat" } : {}),
      });
    });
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
    navigationStore.setState({ themePreference: pref, resolvedTheme: resolveTheme(pref) });
  },

  toggleTheme() {
    const next: ThemePreference =
      navigationStore.getState().resolvedTheme === "dark" ? "light" : "dark";
    navigationActions.setTheme(next);
  },

  syncResolvedTheme() {
    navigationStore.setState({
      resolvedTheme: resolveTheme(navigationStore.getState().themePreference),
    });
  },

  syncViewport(isMobile: boolean, isCompact: boolean) {
    navigationStore.setState((prev) => {
      let nextMap = prev.rightPanelByThread;
      if (isMobile || (!isMobile && isCompact)) {
        const closed = closePanelInMapIfOpen(prev.rightPanelByThread, resolveActiveThreadId());
        if (closed) {
          persistThreadPanels(closed);
          nextMap = closed;
        }
      }
      return withActiveThreadMirrors({
        ...prev,
        isMobile,
        isCompact,
        rightPanelByThread: nextMap,
        ...(isMobile
          ? { sidebarOpen: false, splitMode: false, focusedPane: "primary" as FocusedChatPane }
          : {}),
      });
    });
  },
};

export function openThreadFileInRightPanel(
  threadId: string | null | undefined,
  filePath: string,
  line?: number | null,
  opts?: { viewerMode?: "file" | "diff"; navigateToChat?: boolean }
): boolean {
  return navigationActions.openThreadFileInRightPanel(threadId, filePath, line, opts);
}

export function useNavigationStore<S = NavigationState>(
  selector?: (state: NavigationState) => S
): S {
  return useStore(navigationStore, selector);
}
