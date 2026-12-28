import React, { Suspense, lazy, useCallback, useEffect, useMemo } from "react";
import { BrowserPiP } from "../components/BrowserPiP";
import { ToastHost } from "../components/ToastHost";

const CommandPalette = lazy(() =>
  import("../components/CommandPalette").then((m) => ({ default: m.CommandPalette }))
);
const QuickCommandBar = lazy(() =>
  import("../components/QuickCommandBar").then((m) => ({ default: m.QuickCommandBar }))
);
const RightPanel = lazy(() =>
  import("../components/RightPanel").then((m) => ({ default: m.RightPanel }))
);
import { emitToast } from "../lib/toast";
import { activityActions, useActivityStore } from "../state/activityStore";
import { browserActions } from "../state/browserStore";
import { chatActions, useChatStore } from "../state/chatStore";
import { useConnectionStore } from "../state/connectionStore";
import { homeActions } from "../state/homeStore";
import { missionsActions, useMissionsStore } from "../state/missionsStore";
import {
  clampRightPanelWidth,
  getActiveWorkbenchThreadId,
  getThreadRightPanelState,
  getWidthForRightPanelTab,
  navigationActions,
  SURFACE_LABELS,
  useNavigationStore,
} from "../state/navigationStore";
import { useWorkforceStore, workforceActions } from "../state/workforceStore";
import type { ThreadRightPanelState } from "../types/jarvis";
import { Sidebar } from "./Sidebar";
import { SurfaceRouter } from "./SurfaceRouter";
import "./CalmShell.css";

export const AppShell: React.FC = () => {
  const {
    activeSurface,
    isMobile,
    isCompact,
    splitMode,
    focusedPane,
    sidebarOpen,
    rightPanelByThread,
    rightPanelTab,
    rightPanelWidthByMode,
    paletteOpen,
    quickCmdOpen,
    quickCmdMode,
    themePreference,
    resolvedTheme,
  } = useNavigationStore();

  const { connected, harnessStatus, voiceRevision } = useConnectionStore();
  const { threads, selectedThreadId, secondaryThreadId, messages } = useChatStore();
  const { missions, swarms } = useMissionsStore();
  const agents = useWorkforceStore((s) => s.agents);
  const {
    approvals,
    clarifications,
    rules,
    runs,
    events,
    subagents,
    subagentStreamingById,
    subagentReasoningById,
  } = useActivityStore();

  const selectedThread = useMemo(
    () => threads.find((t) => t.id === selectedThreadId) ?? null,
    [threads, selectedThreadId]
  );
  const pendingApprovals = useMemo(
    () => approvals.filter((a) => a.status === "pending"),
    [approvals]
  );

  // Thread-scoped unified Right Workbench state (follows focused split pane on the Chat surface)
  const workbenchThreadId = getActiveWorkbenchThreadId(
    { splitMode, focusedPane, isMobile },
    selectedThreadId,
    secondaryThreadId
  );
  const threadPanel = useMemo(
    () => getThreadRightPanelState({ rightPanelByThread, rightPanelTab }, workbenchThreadId),
    [rightPanelByThread, rightPanelTab, workbenchThreadId]
  );

  const isSettingsFocus = activeSurface === "settings" && !isMobile;
  const showRightPanel = activeSurface === "chat" && threadPanel.open;
  const isBrowserTabActive = showRightPanel && threadPanel.activeTab === "browser";
  const isRightPanelMaximized = showRightPanel && threadPanel.maximized;
  const activeRightWidth = useMemo(
    () =>
      getWidthForRightPanelTab(
        { rightPanelWidthByMode, sidebarOpen },
        threadPanel.activeTab
      ),
    [rightPanelWidthByMode, sidebarOpen, threadPanel.activeTab]
  );

  const showDrawerScrim =
    (isMobile && (sidebarOpen || (showRightPanel && !isRightPanelMaximized))) ||
    (isCompact && !isMobile && showRightPanel && !isRightPanelMaximized);

  // Global Ctrl/Cmd + Shift + B shortcut for Live Browser tab in the active workbench thread
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.shiftKey && e.key.toLowerCase() === "b") {
        e.preventDefault();
        e.stopImmediatePropagation();
        if (activeSurface !== "chat") {
          navigationActions.openBrowserInspector(workbenchThreadId, { navigateToChat: true });
        } else {
          browserActions.toggleStage(workbenchThreadId);
        }
        return;
      }
      if (e.key === "Escape" && (isMobile || isCompact) && showRightPanel) {
        navigationActions.closeThreadRightPanel(workbenchThreadId);
      }
    };
    window.addEventListener("keydown", onKeyDown, { capture: true });
    return () => window.removeEventListener("keydown", onKeyDown, { capture: true });
  }, [activeSurface, isMobile, isCompact, showRightPanel, workbenchThreadId]);

  const handleStartRightResize = (e: React.MouseEvent) => {
    e.preventDefault();
    const startX = e.clientX;
    const startWidth = activeRightWidth;
    const resizingTab = threadPanel.activeTab;
    const onMove = (ev: MouseEvent) => {
      const delta = startX - ev.clientX;
      const clamped = clampRightPanelWidth(startWidth + delta, {
        tab: resizingTab,
        sidebarOpen,
      });
      navigationActions.setRightPanelWidthForTab(resizingTab, clamped, false);
    };
    const onUp = (ev: MouseEvent) => {
      const delta = startX - ev.clientX;
      const clamped = clampRightPanelWidth(startWidth + delta, {
        tab: resizingTab,
        sidebarOpen,
      });
      navigationActions.setRightPanelWidthForTab(resizingTab, clamped, true);
      document.removeEventListener("mousemove", onMove);
      document.removeEventListener("mouseup", onUp);
      document.body.style.cursor = "";
      document.body.style.userSelect = "";
    };
    document.body.style.cursor = "col-resize";
    document.body.style.userSelect = "none";
    document.addEventListener("mousemove", onMove);
    document.addEventListener("mouseup", onUp);
  };

  const handlePatchPanelState = useCallback(
    (patch: Partial<ThreadRightPanelState>) => {
      navigationActions.patchThreadRightPanelState(workbenchThreadId, patch);
    },
    [workbenchThreadId]
  );

  const handleOpenMission = useCallback((missionId: string) => {
    missionsActions.setSelectedMissionId(missionId);
    navigationActions.openSurface("missions", { subTab: "active" });
  }, []);

  const handleOpenSwarmBoard = useCallback(
    (swarmId?: string) => {
      missionsActions.setSelectedSwarmId(swarmId ?? null);
      if (swarmId) {
        const m = missions.find((x) => x.swarm_id === swarmId);
        if (m) missionsActions.setSelectedMissionId(m.id);
      }
      navigationActions.openSurface("missions", { subTab: "active" });
    },
    [missions]
  );

  const handleStopMission = useCallback(async (missionId: string) => {
    try {
      await missionsActions.cancelMission(missionId, { reason: "Stopped from Workspace Panel" });
      emitToast({ kind: "info", title: "Mission stopped" });
    } catch {
      // handled by store/toast
    }
  }, []);

  return (
    <div
      className={`shell ${sidebarOpen && !isSettingsFocus ? "" : "sidebar-collapsed"} ${
        isSettingsFocus ? "settings-focus-mode" : ""
      } ${showRightPanel ? "" : "inspector-collapsed"} ${
        isBrowserTabActive ? "browser-stage-open" : ""
      } ${isRightPanelMaximized ? "right-panel-maximized" : ""} ${
        isBrowserTabActive && isRightPanelMaximized ? "browser-stage-maximized" : ""
      } ${isCompact ? "is-compact" : ""} ${isMobile ? "is-mobile" : ""}`}
      style={{ "--right-panel-width": `${activeRightWidth}px` } as React.CSSProperties}
    >
      {isMobile && (
        <header className="mobile-topbar">
          <button
            type="button"
            className="mobile-icon-btn"
            aria-label="Open navigation"
            onClick={navigationActions.toggleSidebar}
          >
            <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
              <line x1="3" y1="6" x2="21" y2="6" />
              <line x1="3" y1="12" x2="21" y2="12" />
              <line x1="3" y1="18" x2="21" y2="18" />
            </svg>
          </button>

          <div className="mobile-topbar-center">
            <span className={`dot ${connected ? "online" : "offline"}`} />
            <span className="mobile-topbar-title">
              {activeSurface === "chat" && selectedThread
                ? selectedThread.title
                : SURFACE_LABELS[activeSurface]}
            </span>
          </div>

          <div className="inline-actions">
            <button
              type="button"
              className="mobile-icon-btn"
              aria-label="Command Palette"
              onClick={() => navigationActions.setPaletteOpen(true)}
            >
              <svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
                <circle cx="11" cy="11" r="8" />
                <line x1="21" y1="21" x2="16.65" y2="16.65" />
              </svg>
            </button>
            {activeSurface === "chat" && (
              <button
                type="button"
                className={`mobile-icon-btn ${showRightPanel ? "active" : ""}`}
                aria-label="Toggle thread workspace panel"
                onClick={() => navigationActions.toggleThreadRightPanel(selectedThreadId)}
              >
                <svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
                  <rect x="3" y="3" width="18" height="18" rx="2" />
                  <line x1="15" y1="3" x2="15" y2="21" />
                </svg>
              </button>
            )}
          </div>
        </header>
      )}

      {showDrawerScrim && (
        <div
          className="drawer-scrim"
          aria-hidden="true"
          onClick={() => {
            if (isMobile) navigationActions.setSidebarOpen(false);
            navigationActions.closeThreadRightPanel(workbenchThreadId);
          }}
        />
      )}

      {sidebarOpen && !isSettingsFocus && <Sidebar />}

      <main
        className="center-column"
        style={isRightPanelMaximized ? { display: "none" } : undefined}
      >
        {activeSurface === "home" && !isMobile && !sidebarOpen && (
          <button
            type="button"
            className="header-icon-btn calm-floating-sidebar-btn"
            title="Show sidebar (Cmd/Ctrl + B)"
            aria-label="Show sidebar"
            onClick={navigationActions.toggleSidebar}
          >
            <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
              <rect x="3" y="3" width="18" height="18" rx="2" />
              <line x1="9" y1="3" x2="9" y2="21" />
            </svg>
          </button>
        )}

        {activeSurface !== "chat" &&
          activeSurface !== "home" &&
          activeSurface !== "settings" &&
          !isMobile && (
            <header className="view-topbar calm-view-topbar">
              <div className="chat-header-left">
                {!sidebarOpen && (
                  <button
                    type="button"
                    className="header-icon-btn"
                    title="Show sidebar (Cmd/Ctrl + B)"
                    aria-label="Show sidebar"
                    onClick={navigationActions.toggleSidebar}
                  >
                    <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
                      <rect x="3" y="3" width="18" height="18" rx="2" />
                      <line x1="9" y1="3" x2="9" y2="21" />
                    </svg>
                  </button>
                )}
                <span className="chat-header-title-text">{SURFACE_LABELS[activeSurface]}</span>
              </div>
            </header>
          )}

        <div className="workspace-body">
          <SurfaceRouter />
        </div>
      </main>

      {showRightPanel && (
        <Suspense
          fallback={
            <aside
              className={`right-panel rp-panel ${isRightPanelMaximized ? "rp-maximized" : ""}`}
              aria-label="Loading thread workspace panel"
            />
          }
        >
          <RightPanel
            panelState={threadPanel}
            onSelectTab={(tab) => navigationActions.setThreadRightPanelTab(workbenchThreadId, tab)}
            onPatchPanelState={handlePatchPanelState}
            onClose={() => navigationActions.closeThreadRightPanel(workbenchThreadId)}
            onStartResize={handleStartRightResize}
            maximized={isRightPanelMaximized}
            onToggleMaximize={() =>
              navigationActions.toggleThreadRightPanelMaximized(workbenchThreadId)
            }
            isMobile={isMobile}
            thread={selectedThread}
            threads={threads}
            messages={messages}
            defaultWorkingDirectory={harnessStatus?.default_working_directory ?? ""}
            approvals={approvals}
            clarifications={clarifications}
            rules={rules}
            runs={runs}
            events={events}
            subagents={subagents}
            missions={missions}
            swarms={swarms}
            subagentStreamingById={subagentStreamingById}
            subagentReasoningById={subagentReasoningById}
            onSelectSubagent={activityActions.setSelectedSubagentId}
            onExpandSubagentMonitor={(id) => {
              activityActions.setSelectedSubagentId(id);
              navigationActions.openSurface("activity", { subTab: "subagents" });
            }}
            onDecideApproval={activityActions.decideApproval}
            onAnswerClarification={async (id, payload) => {
              await activityActions.answerClarification(id, payload);
              chatActions.refreshVisibleThreads(selectedThreadId);
            }}
            onOpenApprovals={() => {
              navigationActions.openSurface("activity", { subTab: "approvals" });
            }}
            onOpenMission={handleOpenMission}
            onOpenSwarmBoard={handleOpenSwarmBoard}
            onStopMission={handleStopMission}
            onStopSwarm={missionsActions.stopSwarm}
            onRevokeRule={activityActions.revokeRule}
            onOpenThread={(tid) => chatActions.selectThread(tid, true)}
            onCancelRun={chatActions.cancelRun}
            onReplayRun={async (runId) => {
              const replayed = await activityActions.replayRun(runId);
              chatActions.selectThread(replayed.thread_id, true);
            }}
            onSendToChat={(promptText) => {
              if (!selectedThreadId) return;
              navigationActions.openSurface("chat");
              void chatActions.sendMessage(selectedThreadId, promptText, false);
            }}
          />
        </Suspense>
      )}

      <BrowserPiP />

      {paletteOpen && (
        <Suspense fallback={null}>
          <CommandPalette
            open={paletteOpen}
            onClose={() => navigationActions.setPaletteOpen(false)}
            agents={agents}
            threads={threads}
            pendingApprovals={pendingApprovals}
            onNavigate={(tab) => navigationActions.openLegacyTab(tab)}
            onSelectThread={(tid) => chatActions.selectThread(tid, true)}
            onTriggerAgent={(agentId, dryRun) => void chatActions.triggerAgent(agentId, dryRun)}
            onApproveNext={(id) => void activityActions.decideApproval(id, { approved: true })}
            onOpenSettings={() => navigationActions.openSurface("settings")}
            onToggleInspector={() => navigationActions.toggleThreadRightPanel(selectedThreadId)}
            onToggleSplitView={chatActions.toggleSplitView}
            themePreference={themePreference}
            resolvedTheme={resolvedTheme}
            onSetTheme={navigationActions.setTheme}
            onToggleTheme={navigationActions.toggleTheme}
          />
        </Suspense>
      )}

      {quickCmdOpen && (
        <Suspense fallback={null}>
          <QuickCommandBar
            open={quickCmdOpen}
            initialMode={quickCmdMode}
            agents={agents}
            activeThreadId={selectedThread?.id}
            voiceRevision={voiceRevision}
            onClose={navigationActions.closeQuickCommand}
            onAskNewThread={chatActions.quickAskNewThread}
            onNavigate={(tab) => {
              if (tab === "settings") navigationActions.openSurface("settings");
              else navigationActions.openLegacyTab(tab);
            }}
            onTriggerAgent={chatActions.triggerAgent}
            onCapturedToWiki={() => {
              workforceActions.bumpKbRevision();
              homeActions.bumpTodayRevision();
            }}
          />
        </Suspense>
      )}

      <ToastHost />
    </div>
  );
};
