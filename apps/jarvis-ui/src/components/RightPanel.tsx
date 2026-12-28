import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { isImageAttachment, resolveAttachmentUrl } from "../lib/attachments";
import { jarvisClient, type ApprovalDecisionPayload } from "../lib/client";
import {
  browserActions,
  selectThreadBrowserView,
  useBrowserStore,
} from "../state/browserStore";
import { useNavigationStore } from "../state/navigationStore";
import {
  LinkedWorkRail,
  computeLinkedWorkForThread,
} from "../surfaces/chat/LinkedWorkRail";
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
  WorkspaceDiffResponse,
  WorkspaceFileResponse,
  WorkspaceTreeResponse,
} from "../types/jarvis";
import { ApprovalQueue } from "./ApprovalQueue";
import { EventStream } from "./EventStream";
import { LiveBrowserPanel } from "./LiveBrowserPanel";
import { SubagentMonitor } from "./SubagentMonitor";
import "./RightPanelOverrides.css";

interface RightPanelProps {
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

function getBasename(p?: string | null): string {
  if (!p) return "Workspace";
  const cleaned = p.trim().replace(/[\\/]+$/, "");
  const parts = cleaned.split(/[\\/]/).filter(Boolean);
  return parts.length > 0 ? parts[parts.length - 1] : cleaned || "Workspace";
}

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

function gitStatusTone(status?: string | null): string {
  switch (status) {
    case "M":
      return "git-m";
    case "A":
    case "U":
      return "git-a";
    case "D":
      return "git-d";
    case "R":
      return "git-r";
    default:
      return "";
  }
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
  const threadId = thread?.id ?? null;
  const workingDir = thread?.working_directory || defaultWorkingDirectory || "";
  const workspaceLabel = getBasename(workingDir);

  const effectiveTab: RightPanelTab = panelState.activeTab;
  const {
    filesSubMode,
    relDir,
    fileFilter,
    selectedFilePath,
    viewerMode,
    selectedSubagentId,
    showRawEvents,
    browserTabId,
    browserDrawerTab,
    browserTabScope,
  } = panelState;

  // ---------------- BROWSER STATE (THREAD-SCOPED) ----------------
  const browser = useBrowserStore();
  const rightPanelByThread = useNavigationStore((s) => s.rightPanelByThread);
  const rightPanelTab = useNavigationStore((s) => s.rightPanelTab);
  const threadBrowser = useMemo(
    () =>
      selectThreadBrowserView(
        browser,
        { rightPanelByThread, rightPanelTab },
        threadId
      ),
    [browser, rightPanelByThread, rightPanelTab, threadId]
  );
  const [previewLightbox, setPreviewLightbox] = useState<ImageAttachment | null>(null);

  const capturedScreenshots = useMemo<ImageAttachment[]>(() => {
    const out: ImageAttachment[] = [];
    for (const m of messages) {
      if (m.attachments && m.attachments.length > 0) {
        for (const att of m.attachments) {
          if (!isImageAttachment(att)) continue;
          const resolvedSrc = resolveAttachmentUrl(att);
          if (!resolvedSrc) continue;
          out.push({
            ...att,
            data_url: resolvedSrc,
            label: att.label || att.name || "Screenshot",
          });
        }
      }
    }
    return out.reverse();
  }, [messages]);

  // Clear lightbox when switching threads so Thread A's image doesn't remain open over Thread B
  useEffect(() => {
    setPreviewLightbox(null);
  }, [threadId]);

  // ---------------- FILES & DIFF STATE (WITH RACE PROTECTION) ----------------
  const [treeData, setTreeData] = useState<WorkspaceTreeResponse | null>(null);
  const [treeLoading, setTreeLoading] = useState(false);
  const [treeError, setTreeError] = useState<string | null>(null);

  const [fileData, setFileData] = useState<WorkspaceFileResponse | null>(null);
  const [diffData, setDiffData] = useState<WorkspaceDiffResponse | null>(null);
  const [viewerLoading, setViewerLoading] = useState(false);
  const [viewerError, setViewerError] = useState<string | null>(null);
  const [copiedPath, setCopiedPath] = useState(false);

  const treeReqSeqRef = useRef(0);
  const viewerReqSeqRef = useRef(0);
  const prevThreadContextRef = useRef<{ threadId: string | null; workingDir: string }>({
    threadId,
    workingDir,
  });

  // Reset file viewer caches when thread or workspace root changes;
  // if only workingDir changed on the *same* thread, also clear stored relDir/selectedFilePath.
  useEffect(() => {
    const prev = prevThreadContextRef.current;
    const sameThreadDifferentDir =
      prev.threadId === threadId && prev.workingDir !== workingDir;
    prevThreadContextRef.current = { threadId, workingDir };

    treeReqSeqRef.current += 1;
    viewerReqSeqRef.current += 1;
    setTreeData(null);
    setTreeError(null);
    setFileData(null);
    setDiffData(null);
    setViewerError(null);

    if (sameThreadDifferentDir) {
      onPatchPanelState({
        relDir: "",
        selectedFilePath: null,
        fileFilter: "",
      });
    }
  }, [threadId, workingDir, onPatchPanelState]);

  const loadTree = useCallback(
    async (dirPath: string) => {
      const seq = ++treeReqSeqRef.current;
      setTreeLoading(true);
      setTreeError(null);
      try {
        const res = await jarvisClient.getWorkspaceTree(workingDir || null, dirPath);
        if (seq !== treeReqSeqRef.current) return;
        setTreeData(res);
      } catch (err) {
        if (seq !== treeReqSeqRef.current) return;
        setTreeError(err instanceof Error ? err.message : String(err));
      } finally {
        if (seq === treeReqSeqRef.current) {
          setTreeLoading(false);
        }
      }
    },
    [workingDir]
  );

  const loadFileOrDiff = useCallback(
    async (relPath: string, mode: "file" | "diff") => {
      const seq = ++viewerReqSeqRef.current;
      setViewerLoading(true);
      setViewerError(null);
      try {
        if (mode === "diff") {
          const d = await jarvisClient.getWorkspaceDiff(workingDir || null, relPath);
          if (seq !== viewerReqSeqRef.current) return;
          setDiffData(d);
        } else {
          const f = await jarvisClient.getWorkspaceFile(workingDir || null, relPath);
          if (seq !== viewerReqSeqRef.current) return;
          setFileData(f);
        }
      } catch (err) {
        if (seq !== viewerReqSeqRef.current) return;
        setViewerError(err instanceof Error ? err.message : String(err));
      } finally {
        if (seq === viewerReqSeqRef.current) {
          setViewerLoading(false);
        }
      }
    },
    [workingDir]
  );

  useEffect(() => {
    if (effectiveTab === "files" || !treeData) {
      void loadTree(relDir);
    }
  }, [effectiveTab, relDir, loadTree]);

  // Restore selected file/diff content when switching back to a thread or opening Files tab
  useEffect(() => {
    if (effectiveTab !== "files" || !selectedFilePath) return;
    const needDiff = viewerMode === "diff" && diffData?.path !== selectedFilePath;
    const needFile = viewerMode === "file" && fileData?.path !== selectedFilePath;
    if (needDiff || needFile) {
      void loadFileOrDiff(selectedFilePath, viewerMode);
    }
  }, [effectiveTab, selectedFilePath, viewerMode, diffData?.path, fileData?.path, loadFileOrDiff]);

  // Auto-refresh git changes & open file/diff when a run in this thread finishes
  const latestThreadRun = useMemo(
    () => (threadId ? runs.find((r) => r.thread_id === threadId) ?? null : null),
    [runs, threadId]
  );
  const latestRunSignature = latestThreadRun
    ? `${latestThreadRun.id}:${latestThreadRun.status}`
    : "";
  const prevRunSigRef = useRef(latestRunSignature);
  useEffect(() => {
    if (prevRunSigRef.current === latestRunSignature) return;
    prevRunSigRef.current = latestRunSignature;
    if (
      latestThreadRun &&
      (latestThreadRun.status === "completed" || latestThreadRun.status === "failed") &&
      effectiveTab === "files"
    ) {
      void loadTree(relDir);
      if (selectedFilePath) {
        void loadFileOrDiff(selectedFilePath, viewerMode);
      }
    }
  }, [latestRunSignature, latestThreadRun, effectiveTab, relDir, selectedFilePath, viewerMode, loadTree, loadFileOrDiff]);

  const openFile = async (relPath: string, preferDiff = false) => {
    const mode: "file" | "diff" = preferDiff ? "diff" : "file";
    onPatchPanelState({ selectedFilePath: relPath, viewerMode: mode });
    setFileData(null);
    setDiffData(null);
    await loadFileOrDiff(relPath, mode);
  };

  const switchViewerMode = async (mode: "file" | "diff") => {
    if (!selectedFilePath || viewerMode === mode) return;
    onPatchPanelState({ viewerMode: mode });
    await loadFileOrDiff(selectedFilePath, mode);
  };

  const handleCopySelectedPath = async () => {
    if (!selectedFilePath) return;
    try {
      await navigator.clipboard.writeText(selectedFilePath);
      setCopiedPath(true);
      window.setTimeout(() => setCopiedPath(false), 1400);
    } catch {
      // ignore
    }
  };

  // ---------------- THREAD-SCOPED WORK & TELEMETRY DATA ----------------
  const pendingApprovals = useMemo(
    () => approvals.filter((a) => a.status === "pending"),
    [approvals]
  );
  const pendingClarifications = useMemo(
    () => clarifications.filter((c) => c.status === "pending"),
    [clarifications]
  );

  const linkedWork = useMemo(
    () =>
      computeLinkedWorkForThread({
        thread,
        missions,
        swarms,
        subagents,
        runs,
        pendingApprovals,
        pendingClarifications,
      }),
    [thread, missions, swarms, subagents, runs, pendingApprovals, pendingClarifications]
  );

  const linkedWorkerThreadIds = useMemo(() => {
    const ids = new Set<string>();
    for (const m of linkedWork.missions) {
      if (m.mission.coordinator_thread_id) ids.add(m.mission.coordinator_thread_id);
      for (const w of m.swarm?.workers ?? []) {
        if (w.thread_id) ids.add(w.thread_id);
      }
    }
    for (const s of linkedWork.standaloneSwarms) {
      for (const w of s.swarm.workers) {
        if (w.thread_id) ids.add(w.thread_id);
      }
    }
    return Array.from(ids);
  }, [linkedWork]);

  const threadRuns = useMemo(
    () => (threadId ? runs.filter((r) => r.thread_id === threadId) : []).slice(0, 12),
    [runs, threadId]
  );

  const threadEventsCount = useMemo(() => {
    if (!threadId) return 0;
    const scopeSet = new Set<string>([threadId, ...linkedWorkerThreadIds]);
    return events.filter((e) => Boolean(e.thread_id && scopeSet.has(e.thread_id))).length;
  }, [events, threadId, linkedWorkerThreadIds]);

  const threadDirectPendingApprovals = useMemo(
    () =>
      pendingApprovals.filter(
        (a) =>
          Boolean(threadId) &&
          (a.thread_id === threadId || a.parent_thread_id === threadId)
      ),
    [pendingApprovals, threadId]
  );

  const activeWorkBadgeCount = useMemo(() => {
    const activeRuns = threadRuns.filter((r) =>
      ["running", "waiting_approval", "waiting_input", "waiting_auth"].includes(r.status)
    ).length;
    return linkedWork.activeWorkCount + activeRuns;
  }, [linkedWork.activeWorkCount, threadRuns]);

  const pendingWorkInputCount =
    linkedWork.pendingInputCount + threadDirectPendingApprovals.length;

  // Strictly validate subagent drill-down against THIS thread's subagents (fixes cross-thread leak!)
  const activeSubagentObj =
    selectedSubagentId && linkedWork.subagents.some((s) => s.id === selectedSubagentId)
      ? selectedSubagentId
      : null;

  const changedCount = treeData?.changed_files.length ?? 0;

  const breadcrumbs = useMemo(() => {
    if (!relDir) return [];
    const parts = relDir.split("/").filter(Boolean);
    return parts.map((part, idx) => ({
      label: part,
      path: parts.slice(0, idx + 1).join("/"),
    }));
  }, [relDir]);

  const filteredEntries = useMemo(() => {
    const list = treeData?.entries ?? [];
    const q = fileFilter.trim().toLowerCase();
    if (!q) return list;
    return list.filter((e) => e.name.toLowerCase().includes(q));
  }, [treeData, fileFilter]);

  const filteredChanges = useMemo(() => {
    const list = treeData?.changed_files ?? [];
    const q = fileFilter.trim().toLowerCase();
    if (!q) return list;
    return list.filter((c) => c.path.toLowerCase().includes(q));
  }, [treeData, fileFilter]);

  const selectedFileHasChanges = Boolean(
    selectedFilePath && treeData?.changed_files.some((c) => c.path === selectedFilePath)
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

      {/* 46px Unified Thread-Scoped Workbench Header */}
      <div className="rp-header">
        <div className="rp-tabs" role="tablist" aria-label="Thread workspace views">
          <button
            type="button"
            role="tab"
            aria-selected={effectiveTab === "browser"}
            className={`rp-tab ${effectiveTab === "browser" ? "active" : ""}`}
            onClick={() => onSelectTab("browser")}
          >
            <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round">
              <circle cx="12" cy="12" r="10" />
              <line x1="2" y1="12" x2="22" y2="12" />
              <path d="M12 2a15.3 15.3 0 0 1 4 10 15.3 15.3 0 0 1-4 10 15.3 15.3 0 0 1-4-10 15.3 15.3 0 0 1 4-10z" />
            </svg>
            <span>Browser</span>
            {threadBrowser.needsHumanControl ? (
              <span className="rp-tab-dot is-warn" title="Browser input needed" />
            ) : threadBrowser.isAgentBrowsing ? (
              <span className="rp-tab-dot is-live" title="Jarvis is browsing" />
            ) : threadBrowser.threadTabCount > 0 ? (
              <span className="rp-tab-badge">{threadBrowser.threadTabCount}</span>
            ) : null}
          </button>

          <button
            type="button"
            role="tab"
            aria-selected={effectiveTab === "files"}
            className={`rp-tab ${effectiveTab === "files" ? "active" : ""}`}
            onClick={() => onSelectTab("files")}
          >
            <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round">
              <path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z" />
            </svg>
            <span>Files</span>
            {changedCount > 0 && <span className="rp-tab-badge">{changedCount}</span>}
          </button>

          <button
            type="button"
            role="tab"
            aria-selected={effectiveTab === "work"}
            className={`rp-tab ${effectiveTab === "work" ? "active" : ""}`}
            onClick={() => onSelectTab("work")}
          >
            <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round">
              <polyline points="22 12 18 12 15 21 9 3 6 12 2 12" />
            </svg>
            <span>Work</span>
            {pendingWorkInputCount > 0 ? (
              <span className="rp-tab-badge rp-tab-badge-warn">{pendingWorkInputCount}</span>
            ) : activeWorkBadgeCount > 0 ? (
              <span className="rp-tab-badge rp-tab-badge-live">{activeWorkBadgeCount}</span>
            ) : linkedWork.totalWorkCount > 0 ? (
              <span className="rp-tab-badge">{linkedWork.totalWorkCount}</span>
            ) : null}
          </button>
        </div>

        <div className="rp-header-actions">
          {onToggleMaximize && (
            <button
              type="button"
              className={`rp-header-btn ${maximized ? "active" : ""}`}
              title={
                maximized
                  ? "Restore split view (Ctrl+Shift+\\)"
                  : "Maximize panel (Ctrl+Shift+\\)"
              }
              aria-label={maximized ? "Restore right panel" : "Maximize right panel"}
              onClick={onToggleMaximize}
            >
              {maximized ? (
                <svg
                  width="13"
                  height="13"
                  viewBox="0 0 24 24"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="2"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                >
                  <polyline points="4 14 10 14 10 20" />
                  <polyline points="20 10 14 10 14 4" />
                  <line x1="14" y1="10" x2="21" y2="3" />
                  <line x1="3" y1="21" x2="10" y2="14" />
                </svg>
              ) : (
                <svg
                  width="13"
                  height="13"
                  viewBox="0 0 24 24"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="2"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                >
                  <polyline points="15 3 21 3 21 9" />
                  <polyline points="9 21 3 21 3 15" />
                  <line x1="21" y1="3" x2="14" y2="10" />
                  <line x1="3" y1="21" x2="10" y2="14" />
                </svg>
              )}
            </button>
          )}
          <button
            type="button"
            className="rp-close-btn"
            title="Close panel (Cmd/Ctrl + \)"
            aria-label="Close panel"
            onClick={onClose}
          >
            <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
              <line x1="18" y1="6" x2="6" y2="18" />
              <line x1="6" y1="6" x2="18" y2="18" />
            </svg>
          </button>
        </div>
      </div>

      {/* ==================== TAB 1: THREAD-SCOPED LIVE BROWSER ==================== */}
      {effectiveTab === "browser" && (
        <div className="rp-body rp-browser-body">
          <LiveBrowserPanel
            threadId={threadId}
            threadTitle={thread?.title ?? null}
            threads={threads}
            preferredTabId={browserTabId}
            onActiveTabChange={(nextTabId) =>
              onPatchPanelState({ browserTabId: nextTabId })
            }
            drawerTab={browserDrawerTab}
            onDrawerTabChange={(nextDrawer) =>
              onPatchPanelState({ browserDrawerTab: nextDrawer })
            }
            tabScope={browserTabScope}
            onTabScopeChange={(nextScope) =>
              onPatchPanelState({ browserTabScope: nextScope })
            }
            onSelectThread={onOpenThread}
            embeddedInWorkbench
            capturedScreenshots={capturedScreenshots}
            onSendToChat={onSendToChat}
            onAttachScreenshotToChat={(attachment, prompt) =>
              browserActions.stageScreenshotForChat(attachment, prompt, threadId)
            }
            onOpenLightbox={setPreviewLightbox}
            isMaximized={maximized}
            onToggleMaximize={onToggleMaximize}
            onClose={onClose}
          />
        </div>
      )}

      {/* ==================== TAB 2: FILES & GIT CHANGES ==================== */}
      {effectiveTab === "files" && (
        <div className="rp-body">
          <div className="rp-subbar">
            <div className="rp-ws-meta">
              <span className="rp-ws-name truncate" title={workingDir}>
                {workspaceLabel}
              </span>
              {treeData?.git_branch && (
                <span className="rp-branch-pill" title={`Git branch: ${treeData.git_branch}`}>
                  ⎇ {treeData.git_branch}
                </span>
              )}
            </div>

            <div className="rp-subbar-right">
              <div className="rp-seg">
                <button
                  type="button"
                  className={`rp-seg-btn ${filesSubMode === "explorer" ? "active" : ""}`}
                  onClick={() =>
                    onPatchPanelState({ filesSubMode: "explorer", selectedFilePath: null })
                  }
                >
                  Tree
                </button>
                <button
                  type="button"
                  className={`rp-seg-btn ${filesSubMode === "changes" ? "active" : ""}`}
                  onClick={() =>
                    onPatchPanelState({ filesSubMode: "changes", selectedFilePath: null })
                  }
                >
                  Changes{changedCount > 0 ? ` (${changedCount})` : ""}
                </button>
              </div>
              <button
                type="button"
                className="rp-mini-icon-btn"
                title="Refresh workspace files"
                aria-label="Refresh files"
                onClick={() => {
                  void loadTree(relDir);
                  if (selectedFilePath) {
                    void loadFileOrDiff(selectedFilePath, viewerMode);
                  }
                }}
              >
                <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
                  <polyline points="23 4 23 10 17 10" />
                  <path d="M20.49 15a9 9 0 1 1-2.12-9.36L23 10" />
                </svg>
              </button>
            </div>
          </div>

          {selectedFilePath ? (
            <div className="rp-viewer">
              <div className="rp-viewer-bar">
                <button
                  type="button"
                  className="rp-back-btn"
                  onClick={() => onPatchPanelState({ selectedFilePath: null })}
                >
                  ← Back
                </button>
                <span className="rp-viewer-path truncate" title={selectedFilePath}>
                  {selectedFilePath}
                </span>
                <div className="rp-viewer-actions">
                  {selectedFileHasChanges && (
                    <div className="rp-seg">
                      <button
                        type="button"
                        className={`rp-seg-btn ${viewerMode === "diff" ? "active" : ""}`}
                        onClick={() => void switchViewerMode("diff")}
                      >
                        Diff
                      </button>
                      <button
                        type="button"
                        className={`rp-seg-btn ${viewerMode === "file" ? "active" : ""}`}
                        onClick={() => void switchViewerMode("file")}
                      >
                        File
                      </button>
                    </div>
                  )}
                  <button
                    type="button"
                    className="rp-mini-btn"
                    title="Copy relative path"
                    onClick={() => void handleCopySelectedPath()}
                  >
                    {copiedPath ? "Copied" : "Copy"}
                  </button>
                  <button
                    type="button"
                    className="rp-mini-btn rp-mini-btn-accent"
                    title="Ask Jarvis about this file"
                    onClick={() =>
                      onSendToChat(
                        `Inspect \`${selectedFilePath}\` and explain what it does or flag any issues.`
                      )
                    }
                  >
                    Ask
                  </button>
                </div>
              </div>

              <div className="rp-viewer-content">
                {viewerLoading ? (
                  <div className="rp-empty-state">Loading…</div>
                ) : viewerError ? (
                  <div className="rp-error-box">{viewerError}</div>
                ) : viewerMode === "diff" ? (
                  diffData?.diff?.trim() ? (
                    <pre className="rp-diff-pre">
                      {diffData.diff.split("\n").map((line, i) => {
                        const cls =
                          line.startsWith("+++") || line.startsWith("---")
                            ? "diff-meta"
                            : line.startsWith("@@")
                              ? "diff-hunk"
                              : line.startsWith("+")
                                ? "diff-add"
                                : line.startsWith("-")
                                  ? "diff-del"
                                  : "diff-ctx";
                        return (
                          <div key={i} className={`rp-diff-line ${cls}`}>
                            {line || " "}
                          </div>
                        );
                      })}
                    </pre>
                  ) : (
                    <div className="rp-empty-state">No git diff available for this file.</div>
                  )
                ) : fileData?.is_binary ? (
                  <div className="rp-empty-state">
                    Binary file ({formatBytes(fileData.size)}) — preview not available.
                  </div>
                ) : fileData ? (
                  <>
                    {fileData.truncated && (
                      <div className="rp-viewer-notice">
                        Showing first 256 KB of {formatBytes(fileData.size)}.
                      </div>
                    )}
                    <pre className="rp-code-pre">
                      {fileData.content.split("\n").map((line, idx) => (
                        <div key={idx} className="rp-code-line">
                          <span className="rp-line-no">{idx + 1}</span>
                          <span className="rp-line-txt">{line || " "}</span>
                        </div>
                      ))}
                    </pre>
                  </>
                ) : null}
              </div>
            </div>
          ) : (
            <div className="rp-files-list-wrap">
              {filesSubMode === "explorer" && (
                <div className="rp-breadcrumbs">
                  <button
                    type="button"
                    className={`rp-crumb ${!relDir ? "current" : ""}`}
                    onClick={() => onPatchPanelState({ relDir: "" })}
                  >
                    {workspaceLabel}
                  </button>
                  {breadcrumbs.map((b, idx) => (
                    <React.Fragment key={b.path}>
                      <span className="rp-crumb-sep">/</span>
                      <button
                        type="button"
                        className={`rp-crumb ${idx === breadcrumbs.length - 1 ? "current" : ""}`}
                        onClick={() => onPatchPanelState({ relDir: b.path })}
                      >
                        {b.label}
                      </button>
                    </React.Fragment>
                  ))}
                </div>
              )}

              <div className="rp-filter-row">
                <input
                  type="text"
                  className="rp-filter-input"
                  value={fileFilter}
                  onChange={(e) => onPatchPanelState({ fileFilter: e.target.value })}
                  placeholder={
                    filesSubMode === "explorer"
                      ? "Filter current folder..."
                      : "Filter changed files..."
                  }
                />
              </div>

              {treeError && <div className="rp-error-box">{treeError}</div>}

              <div className="rp-scroll-list">
                {treeLoading && !treeData ? (
                  <div className="rp-empty-state">Reading workspace…</div>
                ) : filesSubMode === "changes" ? (
                  filteredChanges.length === 0 ? (
                    <div className="rp-empty-state">
                      {treeData?.is_git_repo
                        ? "Working tree is clean — no uncommitted changes."
                        : "Not a git repository."}
                    </div>
                  ) : (
                    filteredChanges.map((cf) => (
                      <button
                        key={cf.path}
                        type="button"
                        className="rp-file-row"
                        onClick={() => void openFile(cf.path, true)}
                        title={cf.path}
                      >
                        <span className={`rp-git-badge ${gitStatusTone(cf.status)}`}>
                          {cf.status}
                        </span>
                        <span className="rp-file-name truncate">{cf.path}</span>
                      </button>
                    ))
                  )
                ) : (
                  <>
                    {relDir && (
                      <button
                        type="button"
                        className="rp-file-row"
                        onClick={() => {
                          const parent = relDir.split("/").slice(0, -1).join("/");
                          onPatchPanelState({ relDir: parent });
                        }}
                      >
                        <span className="rp-file-icon">↩</span>
                        <span className="rp-file-name muted">..</span>
                      </button>
                    )}
                    {filteredEntries.map((entry) => (
                      <button
                        key={entry.rel_path}
                        type="button"
                        className="rp-file-row"
                        onClick={() => {
                          if (entry.is_dir) {
                            onPatchPanelState({ fileFilter: "", relDir: entry.rel_path });
                          } else {
                            void openFile(entry.rel_path, false);
                          }
                        }}
                      >
                        <span className="rp-file-icon" aria-hidden="true">
                          {entry.is_dir ? (
                            <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round">
                              <path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z" />
                            </svg>
                          ) : (
                            <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
                              <path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z" />
                              <polyline points="14 2 14 8 20 8" />
                            </svg>
                          )}
                        </span>
                        <span className={`rp-file-name truncate ${entry.is_dir ? "is-dir" : ""}`}>
                          {entry.name}
                        </span>
                        <span className="rp-file-trailing">
                          {entry.git_status && (
                            <span className={`rp-git-badge ${gitStatusTone(entry.git_status)}`}>
                              {entry.git_status}
                            </span>
                          )}
                          {!entry.is_dir && (
                            <span className="rp-file-size">{formatBytes(entry.size)}</span>
                          )}
                        </span>
                      </button>
                    ))}
                    {filteredEntries.length === 0 && (
                      <div className="rp-empty-state">No matching files in this directory.</div>
                    )}
                  </>
                )}
              </div>
            </div>
          )}
        </div>
      )}

      {/* ==================== TAB 3: THREAD WORK, RUNS & TELEMETRY ==================== */}
      {effectiveTab === "work" && (
        <div className="rp-body rp-tasks-wrap">
          {activeSubagentObj ? (
            <div className="rp-subagent-drill">
              <div className="rp-subbar">
                <button
                  type="button"
                  className="rp-back-btn"
                  onClick={() => {
                    onPatchPanelState({ selectedSubagentId: null });
                    onSelectSubagent(null);
                  }}
                >
                  ← Thread work
                </button>
                <button
                  type="button"
                  className="rp-mini-btn"
                  onClick={() => onExpandSubagentMonitor(activeSubagentObj)}
                >
                  Full monitor ↗
                </button>
              </div>
              <div className="rp-scroll-list">
                <SubagentMonitor
                  mode="drawer"
                  subagents={linkedWork.subagents}
                  threads={threads}
                  activeThreadId={threadId}
                  selectedSubagentId={activeSubagentObj}
                  streamingById={subagentStreamingById}
                  reasoningById={subagentReasoningById}
                  onSelectSubagent={(id) => {
                    onPatchPanelState({ selectedSubagentId: id });
                    onSelectSubagent(id);
                  }}
                  onOpenThread={onOpenThread}
                  onExpandFullMonitor={onExpandSubagentMonitor}
                />
              </div>
            </div>
          ) : (
            <div className="rp-scroll-list rp-tasks-sections">
              {/* Direct thread pending approvals pointer */}
              {threadDirectPendingApprovals.length > 0 && (
                <div className="rp-task-section">
                  <div className="rp-task-section-head">
                    <span>Pending Approvals ({threadDirectPendingApprovals.length})</span>
                    {onOpenApprovals && (
                      <button
                        type="button"
                        className="rp-link-btn"
                        onClick={onOpenApprovals}
                      >
                        Review in Activity →
                      </button>
                    )}
                  </div>
                  {onOpenApprovals ? (
                    <div className="rp-empty-inline">
                      Waiting on <code>{threadDirectPendingApprovals[0].tool_name}</code> — approve
                      inline in Chat or open Activity.
                    </div>
                  ) : (
                    <ApprovalQueue
                      approvals={threadDirectPendingApprovals}
                      rules={rules}
                      onDecide={onDecideApproval}
                      onRevokeRule={onRevokeRule}
                      onOpenThread={onOpenThread}
                    />
                  )}
                </div>
              )}

              {/* Unified Linked Missions, Swarms, Subagents & Child Inputs */}
              <LinkedWorkRail
                open
                embedded
                isMobile={isMobile}
                summary={linkedWork}
                onClose={onClose}
                onOpenMission={onOpenMission}
                onOpenSwarmBoard={onOpenSwarmBoard}
                onInspectSubagent={(subId) => {
                  onPatchPanelState({ selectedSubagentId: subId });
                  onSelectSubagent(subId);
                }}
                onOpenThread={onOpenThread}
                onStopMission={onStopMission}
                onStopSwarm={onStopSwarm}
                onDecideApproval={onDecideApproval}
                onAnswerClarification={onAnswerClarification}
              />

              {/* Active & Recent Thread Runs */}
              <div className="rp-task-section">
                <div className="rp-task-section-head">
                  <span>Thread Runs ({threadRuns.length})</span>
                </div>
                {threadRuns.length === 0 ? (
                  <div className="rp-empty-inline">No execution runs in this thread yet.</div>
                ) : (
                  <div className="rp-task-list">
                    {threadRuns.map((run) => {
                      const isActive = [
                        "running",
                        "waiting_approval",
                        "waiting_input",
                        "waiting_auth",
                      ].includes(run.status);
                      const dotClass = isActive
                        ? run.status === "running"
                          ? "state-running"
                          : "state-warn"
                        : run.status === "failed"
                          ? "state-err"
                          : "state-ok";
                      return (
                        <div key={run.id} className="rp-run-row">
                          <span className={`state-dot ${dotClass}`} />
                          <div className="rp-task-card-body">
                            <span className="rp-task-card-title">
                              {run.status.replace(/_/g, " ")} · {run.trigger_source}
                            </span>
                            <span className="rp-task-card-sub">
                              {run.steps_taken} steps ·{" "}
                              {new Date(run.started_at).toLocaleTimeString([], {
                                hour: "2-digit",
                                minute: "2-digit",
                              })}
                            </span>
                          </div>
                          {isActive ? (
                            <button
                              type="button"
                              className="rp-mini-btn rp-mini-btn-danger"
                              onClick={() => void onCancelRun(run.id, run.thread_id)}
                            >
                              Stop
                            </button>
                          ) : (
                            <button
                              type="button"
                              className="rp-mini-btn"
                              onClick={() => void onReplayRun(run.id)}
                            >
                              Replay
                            </button>
                          )}
                        </div>
                      );
                    })}
                  </div>
                )}
              </div>

              {/* Collapsible Thread-Scoped Debug Event Log */}
              <div className="rp-task-section">
                <button
                  type="button"
                  className="rp-collapse-head"
                  onClick={() => onPatchPanelState({ showRawEvents: !showRawEvents })}
                >
                  <span>{showRawEvents ? "▾" : "▸"} Thread Event Telemetry</span>
                  <span className="muted">{threadEventsCount}</span>
                </button>
                {showRawEvents && (
                  <EventStream
                    events={events}
                    runs={runs}
                    activeThreadId={threadId}
                    activeAgentId={thread?.agent_id ?? null}
                    linkedThreadIds={linkedWorkerThreadIds}
                    onReplayRun={onReplayRun}
                  />
                )}
              </div>
            </div>
          )}
        </div>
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
