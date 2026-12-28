import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { isImageAttachment, resolveAttachmentUrl } from "../lib/attachments";
import { jarvisClient, type ApprovalDecisionPayload } from "../lib/client";
import {
  browserActions,
  selectThreadBrowserView,
  useBrowserStore,
} from "../state/browserStore";
import { chatActions, useChatStore } from "../state/chatStore";
import {
  computeDiffStats,
  getActiveWorkbenchThreadId,
  getThreadRightPanelState,
  navigationActions,
  parseWorkspaceFileRef,
  useNavigationStore,
} from "../state/navigationStore";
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
    () =>
      isSecondaryBound
        ? threads.find((t) => t.id === threadId) ?? thread
        : thread,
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

  const workingDir = activeThread?.working_directory || defaultWorkingDirectory || "";
  const workspaceLabel = getBasename(workingDir);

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

  // ---------------- BROWSER STATE (THREAD-SCOPED) ----------------
  const browser = useBrowserStore();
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
    for (const m of activeMessages) {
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
  }, [activeMessages]);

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
  const [copiedDiff, setCopiedDiff] = useState(false);

  // Quick-Search (`Ctrl/Cmd+P`) across loaded workspace entries & git changed files
  type QuickSearchItem = {
    rel_path: string;
    name: string;
    is_dir: boolean;
    git_status?: string | null;
    size?: number;
    line?: number | null;
    directOpen?: boolean;
  };
  const [quickSearchOpen, setQuickSearchOpen] = useState(false);
  const [quickSearchQuery, setQuickSearchQuery] = useState("");
  const [quickSearchIdx, setQuickSearchIdx] = useState(0);
  const [knownEntriesByPath, setKnownEntriesByPath] = useState<Record<string, QuickSearchItem>>({});
  const quickSearchInputRef = useRef<HTMLInputElement>(null);
  const viewerContentRef = useRef<HTMLDivElement>(null);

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
    const dirChanged = prev.workingDir !== workingDir;
    prevThreadContextRef.current = { threadId, workingDir };

    treeReqSeqRef.current += 1;
    viewerReqSeqRef.current += 1;
    setTreeData(null);
    setTreeError(null);
    setFileData(null);
    setDiffData(null);
    setViewerError(null);
    setQuickSearchOpen(false);
    setQuickSearchQuery("");
    if (dirChanged) {
      setKnownEntriesByPath({});
    }

    if (sameThreadDifferentDir) {
      handlePatchState({
        relDir: "",
        selectedFilePath: null,
        highlightLine: null,
        fileFilter: "",
      });
    }
  }, [threadId, workingDir, handlePatchState]);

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

  // Merge loaded tree entries and workspace-wide changed files into quick-search cache
  useEffect(() => {
    if (!treeData) return;
    setKnownEntriesByPath((prev) => {
      const next = { ...prev };
      for (const entry of treeData.entries) {
        next[entry.rel_path] = {
          rel_path: entry.rel_path,
          name: entry.name,
          is_dir: entry.is_dir,
          git_status: entry.git_status ?? null,
          size: entry.size,
        };
      }
      for (const cf of treeData.changed_files) {
        const existing = next[cf.path];
        next[cf.path] = {
          rel_path: cf.path,
          name: existing?.name || getBasename(cf.path),
          is_dir: false,
          git_status: cf.status,
          size: existing?.size,
        };
      }
      return next;
    });
  }, [treeData]);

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

  // Scroll highlighted line smoothly into view once the target file finishes loading
  useEffect(() => {
    if (
      effectiveTab !== "files" ||
      viewerMode !== "file" ||
      !fileData ||
      !selectedFilePath ||
      fileData.path !== selectedFilePath ||
      !highlightLine
    ) {
      return;
    }
    const raf = window.requestAnimationFrame(() => {
      const container = viewerContentRef.current;
      if (!container) return;
      const targetEl = container.querySelector<HTMLElement>(`[data-line="${highlightLine}"]`);
      targetEl?.scrollIntoView?.({ block: "center", behavior: "smooth" });
    });
    return () => window.cancelAnimationFrame(raf);
  }, [effectiveTab, viewerMode, fileData, selectedFilePath, highlightLine]);

  // Ctrl/Cmd+P opens Files Quick-Search when the Files tab is active
  useEffect(() => {
    if (effectiveTab !== "files") return;
    const onKeyDown = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && !e.shiftKey && !e.altKey && e.key.toLowerCase() === "p") {
        e.preventDefault();
        setQuickSearchOpen(true);
        setQuickSearchIdx(0);
        window.requestAnimationFrame(() => {
          quickSearchInputRef.current?.focus();
          quickSearchInputRef.current?.select();
        });
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [effectiveTab]);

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

  const openFile = useCallback(
    async (relPath: string, preferDiff = false, line: number | null = null) => {
      const mode: "file" | "diff" = preferDiff ? "diff" : "file";
      const lastSlash = relPath.lastIndexOf("/");
      const parentDir = lastSlash > 0 ? relPath.slice(0, lastSlash) : "";
      handlePatchState({
        selectedFilePath: relPath,
        highlightLine: line,
        viewerMode: mode,
        ...(parentDir !== relDir ? { relDir: parentDir } : {}),
      });
      setFileData(null);
      setDiffData(null);
      await loadFileOrDiff(relPath, mode);
    },
    [handlePatchState, loadFileOrDiff, relDir]
  );

  const switchViewerMode = async (mode: "file" | "diff") => {
    if (!selectedFilePath || viewerMode === mode) return;
    handlePatchState({ viewerMode: mode });
    await loadFileOrDiff(selectedFilePath, mode);
  };

  const handleCopySelectedPath = async () => {
    if (!selectedFilePath) return;
    const text =
      highlightLine && viewerMode === "file"
        ? `${selectedFilePath}:${highlightLine}`
        : selectedFilePath;
    try {
      await navigator.clipboard.writeText(text);
      setCopiedPath(true);
      window.setTimeout(() => setCopiedPath(false), 1400);
    } catch {
      // ignore
    }
  };

  const handleCopyDiff = async () => {
    if (!diffData?.diff) return;
    try {
      await navigator.clipboard.writeText(diffData.diff);
      setCopiedDiff(true);
      window.setTimeout(() => setCopiedDiff(false), 1400);
    } catch {
      // ignore
    }
  };

  const diffStats = useMemo(() => computeDiffStats(diffData?.diff), [diffData?.diff]);

  const quickSearchResults = useMemo<QuickSearchItem[]>(() => {
    const raw = quickSearchQuery.trim();
    const parsedDirect = raw ? parseWorkspaceFileRef(raw) : null;
    const lineMatch = raw.match(/^(.*?):(\d+)$/);
    const queryPathPart = (parsedDirect?.path ?? (lineMatch ? lineMatch[1] : raw))
      .trim()
      .toLowerCase();
    const queryLine =
      parsedDirect?.line ??
      (lineMatch && Number(lineMatch[2]) > 0 ? Number(lineMatch[2]) : null);

    const allItems = Object.values(knownEntriesByPath);
    const matched = queryPathPart
      ? allItems.filter(
          (item) =>
            item.rel_path.toLowerCase().includes(queryPathPart) ||
            item.name.toLowerCase().includes(queryPathPart)
        )
      : allItems;

    matched.sort((a, b) => {
      if (queryPathPart) {
        const aExact = a.name.toLowerCase() === queryPathPart ? 0 : 1;
        const bExact = b.name.toLowerCase() === queryPathPart ? 0 : 1;
        if (aExact !== bExact) return aExact - bExact;
        const aStarts = a.name.toLowerCase().startsWith(queryPathPart) ? 0 : 1;
        const bStarts = b.name.toLowerCase().startsWith(queryPathPart) ? 0 : 1;
        if (aStarts !== bStarts) return aStarts - bStarts;
      }
      const aChanged = a.git_status ? 0 : 1;
      const bChanged = b.git_status ? 0 : 1;
      if (aChanged !== bChanged) return aChanged - bChanged;
      if (a.is_dir !== b.is_dir) return a.is_dir ? 1 : -1;
      if (a.rel_path.length !== b.rel_path.length) return a.rel_path.length - b.rel_path.length;
      return a.rel_path.localeCompare(b.rel_path);
    });

    const top = matched.slice(0, 24).map((item) => ({
      ...item,
      line: item.is_dir ? null : queryLine,
    }));

    if (
      parsedDirect &&
      !top.some((item) => item.rel_path.toLowerCase() === parsedDirect.path.toLowerCase())
    ) {
      top.push({
        rel_path: parsedDirect.path,
        name: getBasename(parsedDirect.path),
        is_dir: false,
        line: parsedDirect.line,
        directOpen: true,
      });
    }

    return top;
  }, [quickSearchQuery, knownEntriesByPath]);

  useEffect(() => {
    setQuickSearchIdx((idx) => {
      if (quickSearchResults.length === 0) return 0;
      return Math.max(0, Math.min(idx, quickSearchResults.length - 1));
    });
  }, [quickSearchResults.length]);

  const handleSelectQuickSearchItem = useCallback(
    (item: QuickSearchItem) => {
      setQuickSearchOpen(false);
      setQuickSearchQuery("");
      if (item.is_dir) {
        handlePatchState({
          filesSubMode: "explorer",
          relDir: item.rel_path,
          selectedFilePath: null,
          highlightLine: null,
          fileFilter: "",
        });
      } else {
        void openFile(item.rel_path, false, item.line ?? null);
      }
    },
    [handlePatchState, openFile]
  );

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
        thread: activeThread,
        missions,
        swarms,
        subagents,
        runs,
        pendingApprovals,
        pendingClarifications,
      }),
    [activeThread, missions, swarms, subagents, runs, pendingApprovals, pendingClarifications]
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
            onClick={() => handleSelectTab("browser")}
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
            onClick={() => handleSelectTab("files")}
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
            onClick={() => handleSelectTab("work")}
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
            onClick={handleClosePanel}
          >
            <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
              <line x1="18" y1="6" x2="6" y2="18" />
              <line x1="6" y1="6" x2="18" y2="18" />
            </svg>
          </button>
        </div>
      </div>

      {/* Compact Thread Context Chip — shows active bound thread & split pane */}
      {activeThread && (
        <div
          className={`rp-context-bar ${isSecondaryBound ? "is-secondary" : ""}`}
          title={
            workingDir
              ? `Workbench bound to ${activeThread.title || "thread"} (${workingDir})`
              : `Workbench bound to ${activeThread.title || "thread"}`
          }
        >
          <div className="rp-context-chip">
            <span className="rp-context-dot" aria-hidden="true" />
            {isSplitActive && (
              <span className={`rp-pane-badge ${isSecondaryBound ? "is-secondary" : ""}`}>
                {isSecondaryBound ? "Pane 2" : "Pane 1"}
              </span>
            )}
            <span className="rp-context-title truncate">
              {activeThread.title || "Untitled thread"}
            </span>
          </div>
          {isSplitActive && secondaryThreadId && (
            <button
              type="button"
              className="rp-context-switch-btn"
              title={
                isSecondaryBound
                  ? "Bind workbench to primary pane (Pane 1)"
                  : "Bind workbench to secondary pane (Pane 2)"
              }
              onClick={() =>
                navigationActions.setFocusedPane(
                  isSecondaryBound ? "primary" : "secondary",
                  secondaryThreadId
                )
              }
            >
              ⇄ {isSecondaryBound ? "Pane 1" : "Pane 2"}
            </button>
          )}
        </div>
      )}

      {/* ==================== TAB 1: THREAD-SCOPED LIVE BROWSER ==================== */}
      {effectiveTab === "browser" && (
        <div className="rp-body rp-browser-body">
          <LiveBrowserPanel
            threadId={threadId}
            threadTitle={activeThread?.title ?? null}
            threads={threads}
            preferredTabId={browserTabId}
            onActiveTabChange={(nextTabId) =>
              handlePatchState({ browserTabId: nextTabId })
            }
            drawerTab={browserDrawerTab}
            onDrawerTabChange={(nextDrawer) =>
              handlePatchState({ browserDrawerTab: nextDrawer })
            }
            tabScope={browserTabScope}
            onTabScopeChange={(nextScope) =>
              handlePatchState({ browserTabScope: nextScope })
            }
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
                    handlePatchState({
                      filesSubMode: "explorer",
                      selectedFilePath: null,
                      highlightLine: null,
                    })
                  }
                >
                  Tree
                </button>
                <button
                  type="button"
                  className={`rp-seg-btn ${filesSubMode === "changes" ? "active" : ""}`}
                  onClick={() =>
                    handlePatchState({
                      filesSubMode: "changes",
                      selectedFilePath: null,
                      highlightLine: null,
                    })
                  }
                >
                  Changes{changedCount > 0 ? ` (${changedCount})` : ""}
                </button>
              </div>
              <button
                type="button"
                className={`rp-mini-icon-btn ${quickSearchOpen ? "active" : ""}`}
                title="Quick Open file (Ctrl/Cmd + P)"
                aria-label="Quick Open file"
                aria-expanded={quickSearchOpen}
                onClick={() => {
                  setQuickSearchOpen((prev) => {
                    const next = !prev;
                    if (next) {
                      setQuickSearchIdx(0);
                      window.requestAnimationFrame(() => {
                        quickSearchInputRef.current?.focus();
                      });
                    }
                    return next;
                  });
                }}
              >
                <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
                  <circle cx="11" cy="11" r="8" />
                  <line x1="21" y1="21" x2="16.65" y2="16.65" />
                </svg>
              </button>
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

          {quickSearchOpen && (
            <div className="rp-quick-search" role="region" aria-label="Quick Open file">
              <div className="rp-quick-search-input-row">
                <input
                  ref={quickSearchInputRef}
                  type="text"
                  className="rp-filter-input rp-quick-search-input"
                  value={quickSearchQuery}
                  onChange={(e) => {
                    setQuickSearchQuery(e.target.value);
                    setQuickSearchIdx(0);
                  }}
                  onKeyDown={(e) => {
                    if (e.key === "Escape") {
                      e.preventDefault();
                      setQuickSearchOpen(false);
                      return;
                    }
                    if (e.key === "ArrowDown") {
                      e.preventDefault();
                      if (quickSearchResults.length > 0) {
                        setQuickSearchIdx((i) => (i + 1) % quickSearchResults.length);
                      }
                      return;
                    }
                    if (e.key === "ArrowUp") {
                      e.preventDefault();
                      if (quickSearchResults.length > 0) {
                        setQuickSearchIdx(
                          (i) => (i - 1 + quickSearchResults.length) % quickSearchResults.length
                        );
                      }
                      return;
                    }
                    if (e.key === "Enter") {
                      e.preventDefault();
                      const chosen = quickSearchResults[quickSearchIdx] ?? quickSearchResults[0];
                      if (chosen) {
                        handleSelectQuickSearchItem(chosen);
                      }
                    }
                  }}
                  placeholder="Jump to file or path:line… (Enter to open, Esc to close)"
                />
                <button
                  type="button"
                  className="rp-quick-search-close"
                  aria-label="Close quick open"
                  onClick={() => setQuickSearchOpen(false)}
                >
                  ✕
                </button>
              </div>
              <div className="rp-quick-search-list" role="listbox">
                {quickSearchResults.length === 0 ? (
                  <div className="rp-quick-search-empty">
                    No matching loaded files. Type a relative path (e.g. <code>src/app.ts:42</code>) to jump directly.
                  </div>
                ) : (
                  quickSearchResults.map((item, idx) => (
                    <button
                      key={`${item.directOpen ? "direct:" : ""}${item.rel_path}`}
                      type="button"
                      role="option"
                      aria-selected={idx === quickSearchIdx}
                      className={`rp-quick-search-item ${idx === quickSearchIdx ? "is-selected" : ""}`}
                      onMouseEnter={() => setQuickSearchIdx(idx)}
                      onClick={() => handleSelectQuickSearchItem(item)}
                    >
                      <span className="rp-quick-search-name truncate">
                        {item.directOpen ? `Open ${item.rel_path}` : item.name}
                        {item.line ? `:${item.line}` : ""}
                      </span>
                      <span className="rp-quick-search-meta">
                        {!item.directOpen && item.rel_path !== item.name && (
                          <span className="rp-quick-search-path truncate">{item.rel_path}</span>
                        )}
                        {item.git_status && (
                          <span className={`rp-git-badge ${gitStatusTone(item.git_status)}`}>
                            {item.git_status}
                          </span>
                        )}
                      </span>
                    </button>
                  ))
                )}
              </div>
            </div>
          )}

          {selectedFilePath ? (
            <div className="rp-viewer">
              <div className="rp-viewer-bar">
                <button
                  type="button"
                  className="rp-back-btn"
                  onClick={() =>
                    handlePatchState({ selectedFilePath: null, highlightLine: null })
                  }
                >
                  ← Back
                </button>
                <span className="rp-viewer-path truncate" title={selectedFilePath}>
                  {selectedFilePath}
                </span>
                {viewerMode === "file" && highlightLine && (
                  <button
                    type="button"
                    className="rp-line-pill"
                    title="Scroll to highlighted line"
                    onClick={() => {
                      const targetEl = viewerContentRef.current?.querySelector<HTMLElement>(
                        `[data-line="${highlightLine}"]`
                      );
                      targetEl?.scrollIntoView?.({ block: "center", behavior: "smooth" });
                    }}
                  >
                    L{highlightLine}
                  </button>
                )}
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
                    title={
                      highlightLine && viewerMode === "file"
                        ? `Copy ${selectedFilePath}:${highlightLine}`
                        : "Copy relative path"
                    }
                    onClick={() => void handleCopySelectedPath()}
                  >
                    {copiedPath ? "Copied" : "Copy path"}
                  </button>
                  <button
                    type="button"
                    className="rp-mini-btn rp-mini-btn-accent"
                    title="Ask Jarvis about this file"
                    onClick={() => {
                      const refLabel =
                        highlightLine && viewerMode === "file"
                          ? `${selectedFilePath}:${highlightLine}`
                          : selectedFilePath;
                      handleSendPrompt(
                        `Inspect \`${refLabel}\` and explain what it does or flag any issues.`
                      );
                    }}
                  >
                    Ask
                  </button>
                </div>
              </div>

              {viewerMode === "diff" && diffData?.diff?.trim() && !viewerLoading && !viewerError && (
                <div className="rp-diff-summary">
                  <div className="rp-diff-stats">
                    <span className="rp-diff-stat is-add" title="Added lines">
                      +{diffStats.additions}
                    </span>
                    <span className="rp-diff-stat is-del" title="Removed lines">
                      -{diffStats.deletions}
                    </span>
                    {diffStats.hunks > 0 && (
                      <span className="rp-diff-hunks">
                        {diffStats.hunks} {diffStats.hunks === 1 ? "hunk" : "hunks"}
                      </span>
                    )}
                  </div>
                  <button
                    type="button"
                    className="rp-mini-btn"
                    title="Copy unified diff"
                    onClick={() => void handleCopyDiff()}
                  >
                    {copiedDiff ? "Copied diff" : "Copy diff"}
                  </button>
                </div>
              )}

              <div ref={viewerContentRef} className="rp-viewer-content">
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
                      {fileData.content.split("\n").map((line, idx) => {
                        const lineNo = idx + 1;
                        const isHighlighted = highlightLine === lineNo;
                        return (
                          <div
                            key={idx}
                            data-line={lineNo}
                            className={`rp-code-line ${isHighlighted ? "is-highlighted" : ""}`}
                          >
                            <button
                              type="button"
                              className="rp-line-no"
                              title={`Highlight line ${lineNo}`}
                              onClick={() =>
                                handlePatchState({
                                  highlightLine: isHighlighted ? null : lineNo,
                                })
                              }
                            >
                              {lineNo}
                            </button>
                            <span className="rp-line-txt">{line || " "}</span>
                          </div>
                        );
                      })}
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
                    onClick={() => handlePatchState({ relDir: "" })}
                  >
                    {workspaceLabel}
                  </button>
                  {breadcrumbs.map((b, idx) => (
                    <React.Fragment key={b.path}>
                      <span className="rp-crumb-sep">/</span>
                      <button
                        type="button"
                        className={`rp-crumb ${idx === breadcrumbs.length - 1 ? "current" : ""}`}
                        onClick={() => handlePatchState({ relDir: b.path })}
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
                  onChange={(e) => handlePatchState({ fileFilter: e.target.value })}
                  onKeyDown={(e) => {
                    if (e.key !== "Enter") return;
                    if (filesSubMode === "changes") {
                      const first = filteredChanges[0];
                      if (first) {
                        e.preventDefault();
                        void openFile(first.path, true);
                      }
                    } else {
                      const first = filteredEntries[0];
                      if (first) {
                        e.preventDefault();
                        if (first.is_dir) {
                          handlePatchState({ fileFilter: "", relDir: first.rel_path });
                        } else {
                          void openFile(first.rel_path, false);
                        }
                      }
                    }
                  }}
                  placeholder={
                    filesSubMode === "explorer"
                      ? "Filter current folder… (Ctrl+P for Quick Open)"
                      : "Filter changed files… (Ctrl+P for Quick Open)"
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
                          handlePatchState({ relDir: parent });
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
                            handlePatchState({ fileFilter: "", relDir: entry.rel_path });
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
                    handlePatchState({ selectedSubagentId: null });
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
                    handlePatchState({ selectedSubagentId: id });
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
                onClose={handleClosePanel}
                onOpenMission={onOpenMission}
                onOpenSwarmBoard={onOpenSwarmBoard}
                onInspectSubagent={(subId) => {
                  handlePatchState({ selectedSubagentId: subId });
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
                  onClick={() => handlePatchState({ showRawEvents: !showRawEvents })}
                >
                  <span>{showRawEvents ? "▾" : "▸"} Thread Event Telemetry</span>
                  <span className="muted">{threadEventsCount}</span>
                </button>
                {showRawEvents && (
                  <EventStream
                    events={events}
                    runs={runs}
                    activeThreadId={threadId}
                    activeAgentId={activeThread?.agent_id ?? null}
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
