import React, { Suspense, useCallback, useEffect, useMemo, useState } from "react";
import { isImageAttachment, resolveAttachmentUrl } from "../lib/attachments";
import type { ApprovalDecisionPayload } from "../lib/client";
import {
  browserActions,
  selectThreadBrowserView,
  useBrowserStore,
} from "../state/browserStore";
import { chatActions, useChatStore } from "../state/chatStore";
import {
  getActiveWorkbenchThreadId,
  getThreadRightPanelState,
  navigationActions,
  useNavigationStore,
} from "../state/navigationStore";
import type {
  ApprovalRecord,
  BusEvent,
  ClarificationRecord,
  ImageAttachment,
  MessageRecord,
  MissionRecord,
  RightPanelTab,
  RunRecord,
  StandingRule,
  SubagentRunRecord,
  SwarmRecord,
  ThreadRecord,
  ThreadRightPanelState,
} from "../types/jarvis";
import { RightPanelFilesTab } from "./workbench/RightPanelFilesTab";
import { RightPanelHeader } from "./workbench/RightPanelHeader";
import { deriveThreadWorkMetrics, RightPanelWorkTab } from "./workbench/RightPanelWorkTab";
import "./RightPanelOverrides.css";

export { computeDiffStats, type DiffStats } from "./workbench/helpers";

const LazyLiveBrowserPanel = React.lazy(() =>
  import("./LiveBrowserPanel").then((m) => ({ default: m.LiveBrowserPanel }))
);

export interface RightPanelProps {
  panelState: ThreadRightPanelState;
  onSelectTab: (tab: RightPanelTab) => void;
  onPatchPanelState: (patch: Partial<ThreadRightPanelState>) => void;
  onClose: () => void;
  onStartResize: (e: React.MouseEvent) => void;
  maximized?: boolean;
  onToggleMaximize?: () => void;
  isMobile?: boolean;
  thread: ThreadRecord | null;
  threads: ThreadRecord[];
  messages: MessageRecord[];
  defaultWorkingDirectory: string;
  approvals: ApprovalRecord[];
  clarifications: ClarificationRecord[];
  rules: StandingRule[];
  runs: RunRecord[];
  events: BusEvent[];
  subagents: SubagentRunRecord[];
  missions: MissionRecord[];
  swarms: SwarmRecord[];
  subagentStreamingById: Record<string, string>;
  subagentReasoningById: Record<string, string>;
  onSelectSubagent: (id: string | null) => void;
  onExpandSubagentMonitor: (id: string) => void;
  onDecideApproval: (approvalId: string, payload: ApprovalDecisionPayload) => Promise<void>;
  onAnswerClarification: (
    clarificationId: string,
    payload: { answer?: string; remember?: boolean; dismissed?: boolean }
  ) => Promise<void>;
  onOpenApprovals?: () => void;
  onOpenMission: (missionId: string) => void;
  onOpenSwarmBoard: (swarmId?: string) => void;
  onStopMission: (missionId: string) => Promise<void>;
  onStopSwarm: (swarmId: string) => Promise<void>;
  onRevokeRule: (ruleId: string) => Promise<void>;
  onOpenThread: (threadId: string) => void;
  onCancelRun: (runId: string, threadId?: string) => Promise<void>;
  onReplayRun: (runId: string) => Promise<void>;
  onSendToChat: (prompt: string) => void;
}

export const RightPanel: React.FC<RightPanelProps> = ({
  panelState,
  onSelectTab,
  onPatchPanelState,
  onClose,
  onStartResize,
  maximized = false,
  onToggleMaximize,
  isMobile = false,
  thread,
  threads,
  messages,
  defaultWorkingDirectory,
  approvals,
  clarifications,
  rules,
  runs,
  events,
  subagents,
  missions,
  swarms,
  subagentStreamingById,
  subagentReasoningById,
  onSelectSubagent,
  onExpandSubagentMonitor,
  onDecideApproval,
  onAnswerClarification,
  onOpenApprovals,
  onOpenMission,
  onOpenSwarmBoard,
  onStopMission,
  onStopSwarm,
  onRevokeRule,
  onOpenThread,
  onCancelRun,
  onReplayRun,
  onSendToChat,
}) => {
  // ---------------- SPLIT-VIEW ACTIVE PANE BINDING ----------------
  const splitMode = useNavigationStore((s) => s.splitMode);
  const focusedPane = useNavigationStore((s) => s.focusedPane);
  const rightPanelByThread = useNavigationStore((s) => s.rightPanelByThread);
  const rightPanelTab = useNavigationStore((s) => s.rightPanelTab);
  const { selectedThreadId, secondaryThreadId, secondaryMessages } = useChatStore();

  const isSplitActive = splitMode && !isMobile && Boolean(secondaryThreadId);
  const threadId = getActiveWorkbenchThreadId(
    { splitMode, focusedPane, isMobile },
    thread?.id ?? selectedThreadId,
    secondaryThreadId
  );
  const isSecondaryBound = Boolean(
    isSplitActive && secondaryThreadId && threadId === secondaryThreadId
  );

  const activeThread = useMemo(
    () => (isSecondaryBound ? threads.find((t) => t.id === threadId) ?? thread : thread),
    [isSecondaryBound, threads, threadId, thread]
  );
  const activeMessages = isSecondaryBound ? secondaryMessages : messages;
  const activePanelState = useMemo(
    () =>
      isSecondaryBound
        ? getThreadRightPanelState({ rightPanelByThread, rightPanelTab }, threadId)
        : panelState,
    [isSecondaryBound, rightPanelByThread, rightPanelTab, threadId, panelState]
  );

  const handleSelectTab = useCallback(
    (tab: RightPanelTab) => {
      if (isSecondaryBound && threadId) {
        navigationActions.setThreadRightPanelTab(threadId, tab);
      } else {
        onSelectTab(tab);
      }
    },
    [isSecondaryBound, threadId, onSelectTab]
  );

  const handlePatchState = useCallback(
    (patch: Partial<ThreadRightPanelState>) => {
      if (isSecondaryBound && threadId) {
        navigationActions.patchThreadRightPanelState(threadId, patch);
      } else {
        onPatchPanelState(patch);
      }
    },
    [isSecondaryBound, threadId, onPatchPanelState]
  );

  const handleClosePanel = useCallback(() => {
    if (isSecondaryBound && threadId) {
      navigationActions.closeThreadRightPanel(threadId);
    }
    onClose();
  }, [isSecondaryBound, threadId, onClose]);

  const handleSendPrompt = useCallback(
    (prompt: string) => {
      if (isSecondaryBound && threadId) {
        navigationActions.openSurface("chat");
        void chatActions.sendMessage(threadId, prompt, false);
      } else {
        onSendToChat(prompt);
      }
    },
    [isSecondaryBound, threadId, onSendToChat]
  );

  const handleSwitchPane = useCallback(() => {
    if (!secondaryThreadId) return;
    navigationActions.setFocusedPane(
      isSecondaryBound ? "primary" : "secondary",
      secondaryThreadId
    );
  }, [isSecondaryBound, secondaryThreadId]);

  const workingDir = activeThread?.working_directory || defaultWorkingDirectory || "";
  const effectiveTab: RightPanelTab = activePanelState.activeTab;
  const {
    filesSubMode,
    relDir,
    fileFilter,
    selectedFilePath,
    highlightLine = null,
    viewerMode,
    selectedSubagentId,
    showRawEvents,
    browserTabId,
    browserDrawerTab,
    browserTabScope,
  } = activePanelState;

  const [changedCount, setChangedCount] = useState(0);

  // ---------------- BROWSER STATE (THREAD-SCOPED) ----------------
  const browser = useBrowserStore();
  const threadBrowser = useMemo(
    () => selectThreadBrowserView(browser, { rightPanelByThread, rightPanelTab }, threadId),
    [browser, rightPanelByThread, rightPanelTab, threadId]
  );
  const [previewLightbox, setPreviewLightbox] = useState<ImageAttachment | null>(null);

  const capturedScreenshots = useMemo<ImageAttachment[]>(() => {
    const out: ImageAttachment[] = [];
    for (const m of activeMessages) {
      for (const att of m.attachments ?? []) {
        if (!isImageAttachment(att)) continue;
        const resolvedSrc = resolveAttachmentUrl(att);
        if (!resolvedSrc) continue;
        out.push({ ...att, data_url: resolvedSrc, label: att.label || att.name || "Screenshot" });
      }
    }
    return out.reverse();
  }, [activeMessages]);

  // Clear lightbox when switching threads so Thread A's image doesn't remain open over Thread B
  useEffect(() => {
    setPreviewLightbox(null);
  }, [threadId]);

  // ---------------- THREAD-SCOPED WORK & TELEMETRY DATA ----------------
  const workMetrics = useMemo(
    () =>
      deriveThreadWorkMetrics({
        threadId,
        activeThread,
        selectedSubagentId,
        approvals,
        clarifications,
        runs,
        events,
        subagents,
        missions,
        swarms,
      }),
    [
      threadId,
      activeThread,
      selectedSubagentId,
      approvals,
      clarifications,
      runs,
      events,
      subagents,
      missions,
      swarms,
    ]
  );

  const browserToneClass =
    effectiveTab === "browser"
      ? threadBrowser.needsHumanControl
        ? "rp-tone-handoff"
        : threadBrowser.controlOwner === "human" && threadBrowser.running
          ? "rp-tone-human"
          : threadBrowser.isAgentBrowsing
            ? "rp-tone-driving"
            : ""
      : "";

  return (
    <aside
      className={`right-panel rp-panel ${maximized ? "rp-maximized" : ""} ${browserToneClass}`}
      aria-label="Thread Workspace Panel"
    >
      <div
        className="rp-resize-handle"
        title={
          maximized
            ? "Double-click to restore split view"
            : "Drag to resize · Double-click to maximize"
        }
        onMouseDown={maximized ? undefined : onStartResize}
        onDoubleClick={() => onToggleMaximize?.()}
      />

      <RightPanelHeader
        effectiveTab={effectiveTab}
        maximized={maximized}
        onSelectTab={handleSelectTab}
        onToggleMaximize={onToggleMaximize}
        onClose={handleClosePanel}
        browserNeedsHumanControl={threadBrowser.needsHumanControl}
        browserIsAgentBrowsing={threadBrowser.isAgentBrowsing}
        browserThreadTabCount={threadBrowser.threadTabCount}
        changedFilesCount={changedCount}
        pendingWorkInputCount={workMetrics.pendingWorkInputCount}
        activeWorkBadgeCount={workMetrics.activeWorkBadgeCount}
        totalWorkCount={workMetrics.linkedWork.totalWorkCount}
        activeThread={activeThread}
        workingDir={workingDir}
        isSplitActive={isSplitActive}
        isSecondaryBound={isSecondaryBound}
        secondaryThreadId={secondaryThreadId}
        onSwitchPane={handleSwitchPane}
      />

      {/* ==================== TAB 1: THREAD-SCOPED LIVE BROWSER (LAZY) ==================== */}
      {effectiveTab === "browser" && (
        <div className="rp-body rp-browser-body">
          <Suspense fallback={<div className="rp-empty-state">Loading live browser…</div>}>
            <LazyLiveBrowserPanel
              threadId={threadId}
              threadTitle={activeThread?.title ?? null}
              threads={threads}
              preferredTabId={browserTabId}
              onActiveTabChange={(nextTabId) => handlePatchState({ browserTabId: nextTabId })}
              drawerTab={browserDrawerTab}
              onDrawerTabChange={(nextDrawer) =>
                handlePatchState({ browserDrawerTab: nextDrawer })
              }
              tabScope={browserTabScope}
              onTabScopeChange={(nextScope) => handlePatchState({ browserTabScope: nextScope })}
              onSelectThread={onOpenThread}
              embeddedInWorkbench
              capturedScreenshots={capturedScreenshots}
              onSendToChat={handleSendPrompt}
              onAttachScreenshotToChat={(attachment, prompt) =>
                browserActions.stageScreenshotForChat(attachment, prompt, threadId)
              }
              onOpenLightbox={setPreviewLightbox}
              isMaximized={maximized}
              onToggleMaximize={onToggleMaximize}
              onClose={handleClosePanel}
            />
          </Suspense>
        </div>
      )}

      {/* ==================== TAB 2: FILES & GIT CHANGES ==================== */}
      <RightPanelFilesTab
        active={effectiveTab === "files"}
        threadId={threadId}
        workingDir={workingDir}
        filesSubMode={filesSubMode}
        relDir={relDir}
        fileFilter={fileFilter}
        selectedFilePath={selectedFilePath}
        highlightLine={highlightLine}
        viewerMode={viewerMode}
        runs={runs}
        onPatchState={handlePatchState}
        onSendPrompt={handleSendPrompt}
        onChangedCountChange={setChangedCount}
      />

      {/* ==================== TAB 3: THREAD WORK, RUNS & TELEMETRY ==================== */}
      {effectiveTab === "work" && (
        <RightPanelWorkTab
          threadId={threadId}
          activeThread={activeThread}
          threads={threads}
          isMobile={isMobile}
          linkedWork={workMetrics.linkedWork}
          linkedWorkerThreadIds={workMetrics.linkedWorkerThreadIds}
          threadRuns={workMetrics.threadRuns}
          threadEventsCount={workMetrics.threadEventsCount}
          threadDirectPendingApprovals={workMetrics.threadDirectPendingApprovals}
          activeSubagentObj={workMetrics.activeSubagentObj}
          showRawEvents={showRawEvents}
          rules={rules}
          runs={runs}
          events={events}
          subagentStreamingById={subagentStreamingById}
          subagentReasoningById={subagentReasoningById}
          onPatchState={handlePatchState}
          onClose={handleClosePanel}
          onSelectSubagent={onSelectSubagent}
          onExpandSubagentMonitor={onExpandSubagentMonitor}
          onDecideApproval={onDecideApproval}
          onAnswerClarification={onAnswerClarification}
          onOpenApprovals={onOpenApprovals}
          onOpenMission={onOpenMission}
          onOpenSwarmBoard={onOpenSwarmBoard}
          onStopMission={onStopMission}
          onStopSwarm={onStopSwarm}
          onRevokeRule={onRevokeRule}
          onOpenThread={onOpenThread}
          onCancelRun={onCancelRun}
          onReplayRun={onReplayRun}
        />
      )}

      {previewLightbox && (
        <div
          className="lightbox-backdrop"
          role="dialog"
          aria-modal="true"
          onClick={() => setPreviewLightbox(null)}
        >
          <div className="lightbox-content" onClick={(e) => e.stopPropagation()}>
            <div className="lightbox-header">
              <span>{previewLightbox.label || previewLightbox.name || "Screenshot"}</span>
              <button
                type="button"
                className="btn-ghost btn-xs"
                onClick={() => setPreviewLightbox(null)}
              >
                Close
              </button>
            </div>
            <img
              src={resolveAttachmentUrl(previewLightbox)}
              alt={previewLightbox.label || previewLightbox.name || "Full screenshot"}
              className="lightbox-img"
            />
          </div>
        </div>
      )}
    </aside>
  );
};
