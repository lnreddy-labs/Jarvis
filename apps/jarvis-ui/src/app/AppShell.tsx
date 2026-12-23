import React, { useMemo } from "react";
import { CommandPalette } from "../components/CommandPalette";
import { QuickCommandBar } from "../components/QuickCommandBar";
import { RightPanel } from "../components/RightPanel";
import { ThemeToggleButton } from "../components/ThemeToggleButton";
import { ToastHost } from "../components/ToastHost";
import { activityActions, useActivityStore } from "../state/activityStore";
import { chatActions, useChatStore } from "../state/chatStore";
import { useConnectionStore } from "../state/connectionStore";
import { homeActions } from "../state/homeStore";
import {
  navigationActions,
  SURFACE_LABELS,
  useNavigationStore,
} from "../state/navigationStore";
import { useWorkforceStore, workforceActions } from "../state/workforceStore";
import { Sidebar } from "./Sidebar";
import { SurfaceRouter } from "./SurfaceRouter";

export const AppShell: React.FC = () => {
  const {
    activeSurface,
    isMobile,
    isCompact,
    sidebarOpen,
    inspectorOpen,
    rightPanelTab,
    rightPanelWidth,
    rightPanelMaximized,
    paletteOpen,
    quickCmdOpen,
    quickCmdMode,
    themePreference,
    resolvedTheme,
  } = useNavigationStore();

  const { connected, harnessStatus, voiceRevision } = useConnectionStore();
  const { threads, selectedThreadId, messages } = useChatStore();
  const agents = useWorkforceStore((s) => s.agents);
  const {
    approvals,
    rules,
    runs,
    events,
    subagents,
    selectedSubagentId,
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

  const isRightPanelMaximized = inspectorOpen && rightPanelMaximized;
  const showDrawerScrim =
    (isMobile && (sidebarOpen || (inspectorOpen && !rightPanelMaximized))) ||
    (isCompact && !isMobile && inspectorOpen && !rightPanelMaximized);

  const handleStartRightResize = (e: React.MouseEvent) => {
    e.preventDefault();
    const startX = e.clientX;
    const startWidth = rightPanelWidth;
    const getMaxWidth = () => Math.max(720, Math.floor(window.innerWidth * 0.78));
    const onMove = (ev: MouseEvent) => {
      const delta = startX - ev.clientX;
      navigationActions.setRightPanelWidth(
        Math.max(320, Math.min(getMaxWidth(), startWidth + delta)),
        false
      );
    };
    const onUp = (ev: MouseEvent) => {
      const delta = startX - ev.clientX;
      navigationActions.setRightPanelWidth(
        Math.max(320, Math.min(getMaxWidth(), startWidth + delta)),
        true
      );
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

  return (
    <div
      className={`shell ${sidebarOpen ? "" : "sidebar-collapsed"} ${
        inspectorOpen ? "" : "inspector-collapsed"
      } ${isRightPanelMaximized ? "right-panel-maximized" : ""} ${
        isCompact ? "is-compact" : ""
      } ${isMobile ? "is-mobile" : ""}`}
      style={{ "--right-panel-width": `${rightPanelWidth}px` } as React.CSSProperties}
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
            <ThemeToggleButton
              resolvedTheme={resolvedTheme}
              themePreference={themePreference}
              onToggle={navigationActions.toggleTheme}
              className="mobile-icon-btn"
              size={17}
            />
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
            <button
              type="button"
              className={`mobile-icon-btn ${inspectorOpen ? "active" : ""}`}
              aria-label="Toggle workspace inspector"
              onClick={navigationActions.toggleInspector}
            >
              <svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
                <rect x="3" y="3" width="18" height="18" rx="2" />
                <line x1="15" y1="3" x2="15" y2="21" />
              </svg>
            </button>
          </div>
        </header>
      )}

      {showDrawerScrim && (
        <div
          className="drawer-scrim"
          aria-hidden="true"
          onClick={() => {
            if (isMobile) navigationActions.setSidebarOpen(false);
            navigationActions.setInspectorOpen(false);
          }}
        />
      )}

      {sidebarOpen && <Sidebar />}

      <main
        className="center-column"
        style={isRightPanelMaximized ? { display: "none" } : undefined}
      >
        {activeSurface !== "chat" && !isMobile && (
          <header className="view-topbar">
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
            <div className="chat-header-right">
              <button
                type="button"
                className="header-ghost-btn"
                onClick={() => navigationActions.openSurface("chat")}
              >
                Open Chat
              </button>
              <ThemeToggleButton
                resolvedTheme={resolvedTheme}
                themePreference={themePreference}
                onToggle={navigationActions.toggleTheme}
                className="header-icon-btn"
                size={15}
              />
              <button
                type="button"
                className={`header-ghost-btn ${inspectorOpen ? "active" : ""}`}
                title="Toggle Workspace Inspector (Cmd/Ctrl + \)"
                onClick={navigationActions.toggleInspector}
              >
                <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
                  <rect x="3" y="3" width="18" height="18" rx="2" />
                  <line x1="15" y1="3" x2="15" y2="21" />
                </svg>
                <span>Inspector</span>
              </button>
            </div>
          </header>
        )}

        <div className="workspace-body">
          <SurfaceRouter />
        </div>
      </main>

      {inspectorOpen && (
        <RightPanel
          activeTab={rightPanelTab}
          onSelectTab={navigationActions.setRightPanelTab}
          onClose={() => navigationActions.setInspectorOpen(false)}
          width={rightPanelWidth}
          onStartResize={handleStartRightResize}
          maximized={rightPanelMaximized}
          onToggleMaximize={navigationActions.toggleInspectorMaximized}
          thread={selectedThread}
          threads={threads}
          messages={messages}
          defaultWorkingDirectory={harnessStatus?.default_working_directory ?? ""}
          approvals={approvals}
          rules={rules}
          runs={runs}
          events={events}
          subagents={subagents}
          selectedSubagentId={selectedSubagentId}
          subagentStreamingById={subagentStreamingById}
          subagentReasoningById={subagentReasoningById}
          onSelectSubagent={activityActions.setSelectedSubagentId}
          onExpandSubagentMonitor={(id) => {
            activityActions.setSelectedSubagentId(id);
            navigationActions.openSurface("activity", { subTab: "subagents" });
            navigationActions.setInspectorOpen(false);
          }}
          onDecideApproval={activityActions.decideApproval}
          onOpenApprovals={() => {
            navigationActions.openSurface("activity", { subTab: "approvals" });
            navigationActions.setInspectorOpen(false);
          }}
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
      )}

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
        onToggleInspector={navigationActions.toggleInspector}
        onToggleSplitView={chatActions.toggleSplitView}
        themePreference={themePreference}
        resolvedTheme={resolvedTheme}
        onSetTheme={navigationActions.setTheme}
        onToggleTheme={navigationActions.toggleTheme}
      />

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

      <ToastHost />
    </div>
  );
};
