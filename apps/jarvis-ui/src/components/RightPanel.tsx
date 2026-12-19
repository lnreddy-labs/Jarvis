import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { jarvisClient, type ApprovalDecisionPayload } from "../lib/client";
import type {
  ApprovalRecord,
  BusEvent,
  ImageAttachment,
  MessageRecord,
  RightPanelTab,
  RunRecord,
  StandingRule,
  SubagentRunRecord,
  ThreadRecord,
  WorkspaceDiffResponse,
  WorkspaceExecResponse,
  WorkspaceFileResponse,
  WorkspaceTreeResponse,
} from "../types/jarvis";
import { ApprovalQueue } from "./ApprovalQueue";
import { EventStream } from "./EventStream";
import { SubagentMonitor } from "./SubagentMonitor";

interface RightPanelProps {
  activeTab: RightPanelTab;
  onSelectTab: (tab: RightPanelTab) => void;
  onClose: () => void;
  width: number;
  onStartResize: (e: React.MouseEvent) => void;
  thread: ThreadRecord | null;
  threads: ThreadRecord[];
  messages: MessageRecord[];
  defaultWorkingDirectory: string;
  approvals: ApprovalRecord[];
  rules: StandingRule[];
  runs: RunRecord[];
  events: BusEvent[];
  subagents: SubagentRunRecord[];
  selectedSubagentId: string | null;
  subagentStreamingById: Record<string, string>;
  subagentReasoningById: Record<string, string>;
  onSelectSubagent: (id: string | null) => void;
  onExpandSubagentMonitor: (id: string) => void;
  onDecideApproval: (approvalId: string, payload: ApprovalDecisionPayload) => Promise<void>;
  onRevokeRule: (ruleId: string) => Promise<void>;
  onOpenThread: (threadId: string) => void;
  onCancelRun: (runId: string, threadId?: string) => Promise<void>;
  onReplayRun: (runId: string) => Promise<void>;
  onSendToChat: (prompt: string) => void;
}

interface TerminalEntry {
  id: string;
  command: string;
  cwd: string;
  running: boolean;
  result?: WorkspaceExecResponse;
  error?: string;
  startedAt: number;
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

function normalizeBrowserUrl(input: string): string {
  const trimmed = input.trim();
  if (!trimmed) return "";
  if (/^https?:\/\//i.test(trimmed)) return trimmed;
  if (/^(localhost|127\.0\.0\.1|0\.0\.0\.0|\[::1\])(:\d+)?(\/|$)/i.test(trimmed)) {
    return `http://${trimmed}`;
  }
  return `https://${trimmed}`;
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
  activeTab,
  onSelectTab,
  onClose,
  width,
  onStartResize,
  thread,
  threads,
  messages,
  defaultWorkingDirectory,
  approvals,
  rules,
  runs,
  events,
  subagents,
  selectedSubagentId,
  subagentStreamingById,
  subagentReasoningById,
  onSelectSubagent,
  onExpandSubagentMonitor,
  onDecideApproval,
  onRevokeRule,
  onOpenThread,
  onCancelRun,
  onReplayRun,
  onSendToChat,
}) => {
  const workingDir = thread?.working_directory || defaultWorkingDirectory || "";
  const workspaceLabel = getBasename(workingDir);

  // ---------------- FILES & DIFF STATE ----------------
  const [filesSubMode, setFilesSubMode] = useState<"explorer" | "changes">("explorer");
  const [relDir, setRelDir] = useState("");
  const [fileFilter, setFileFilter] = useState("");
  const [treeData, setTreeData] = useState<WorkspaceTreeResponse | null>(null);
  const [treeLoading, setTreeLoading] = useState(false);
  const [treeError, setTreeError] = useState<string | null>(null);

  const [selectedFilePath, setSelectedFilePath] = useState<string | null>(null);
  const [viewerMode, setViewerMode] = useState<"file" | "diff">("file");
  const [fileData, setFileData] = useState<WorkspaceFileResponse | null>(null);
  const [diffData, setDiffData] = useState<WorkspaceDiffResponse | null>(null);
  const [viewerLoading, setViewerLoading] = useState(false);
  const [viewerError, setViewerError] = useState<string | null>(null);
  const [copiedPath, setCopiedPath] = useState(false);

  // ---------------- TERMINAL STATE ----------------
  const [termCwd, setTermCwd] = useState<string>(workingDir);
  const [termEntries, setTermEntries] = useState<TerminalEntry[]>([]);
  const [termInput, setTermInput] = useState("");
  const [termHistory, setTermHistory] = useState<string[]>([]);
  const [historyIdx, setHistoryIdx] = useState<number>(-1);
  const [termRunning, setTermRunning] = useState(false);
  const termBottomRef = useRef<HTMLDivElement>(null);

  // ---------------- BROWSER STATE ----------------
  const [browserSubMode, setBrowserSubMode] = useState<"live" | "captures">("live");
  const [urlInput, setUrlInput] = useState("");
  const [activeUrl, setActiveUrl] = useState("");
  const [iframeKey, setIframeKey] = useState(0);
  const [previewLightbox, setPreviewLightbox] = useState<ImageAttachment | null>(null);

  // ---------------- TASKS STATE ----------------
  const [showRawEvents, setShowRawEvents] = useState(false);

  // Reset directory navigation when workspace root changes
  useEffect(() => {
    setRelDir("");
    setTermCwd(workingDir);
    setSelectedFilePath(null);
    setFileData(null);
    setDiffData(null);
  }, [workingDir]);

  const loadTree = useCallback(
    async (dirPath: string) => {
      setTreeLoading(true);
      setTreeError(null);
      try {
        const res = await jarvisClient.getWorkspaceTree(workingDir || null, dirPath);
        setTreeData(res);
      } catch (err) {
        setTreeError(err instanceof Error ? err.message : String(err));
      } finally {
        setTreeLoading(false);
      }
    },
    [workingDir]
  );

  useEffect(() => {
    if (activeTab === "files" || !treeData) {
      void loadTree(relDir);
    }
  }, [activeTab, relDir, loadTree]);

  const openFile = async (relPath: string, preferDiff = false) => {
    setSelectedFilePath(relPath);
    setViewerMode(preferDiff ? "diff" : "file");
    setViewerLoading(true);
    setViewerError(null);
    setFileData(null);
    setDiffData(null);
    try {
      if (preferDiff) {
        const d = await jarvisClient.getWorkspaceDiff(workingDir || null, relPath);
        setDiffData(d);
      } else {
        const f = await jarvisClient.getWorkspaceFile(workingDir || null, relPath);
        setFileData(f);
      }
    } catch (err) {
      setViewerError(err instanceof Error ? err.message : String(err));
    } finally {
      setViewerLoading(false);
    }
  };

  const switchViewerMode = async (mode: "file" | "diff") => {
    if (!selectedFilePath || viewerMode === mode) return;
    setViewerMode(mode);
    setViewerLoading(true);
    setViewerError(null);
    try {
      if (mode === "diff") {
        const d = await jarvisClient.getWorkspaceDiff(workingDir || null, selectedFilePath);
        setDiffData(d);
      } else {
        const f = await jarvisClient.getWorkspaceFile(workingDir || null, selectedFilePath);
        setFileData(f);
      }
    } catch (err) {
      setViewerError(err instanceof Error ? err.message : String(err));
    } finally {
      setViewerLoading(false);
    }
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

  // Terminal execution
  const runTerminalCommand = async (rawCommand: string) => {
    const cmd = rawCommand.trim();
    if (!cmd || termRunning) return;
    const effectiveCwd = termCwd || workingDir || ".";
    const entryId = `${Date.now()}-${Math.random().toString(36).slice(2, 7)}`;
    setTermInput("");
    setHistoryIdx(-1);
    setTermHistory((prev) => [cmd, ...prev.filter((c) => c !== cmd)].slice(0, 40));
    setTermRunning(true);
    setTermEntries((prev) => [
      ...prev,
      { id: entryId, command: cmd, cwd: effectiveCwd, running: true, startedAt: Date.now() },
    ]);

    try {
      const res = await jarvisClient.execWorkspaceCommand(effectiveCwd || null, cmd, 45);
      if (res.cwd) setTermCwd(res.cwd);
      setTermEntries((prev) =>
        prev.map((e) => (e.id === entryId ? { ...e, running: false, cwd: res.cwd, result: res } : e))
      );
      // Refresh git/files quietly in case command modified files
      if (treeData) void loadTree(relDir);
    } catch (err) {
      setTermEntries((prev) =>
        prev.map((e) =>
          e.id === entryId
            ? { ...e, running: false, error: err instanceof Error ? err.message : String(err) }
            : e
        )
      );
    } finally {
      setTermRunning(false);
    }
  };

  useEffect(() => {
    if (activeTab === "terminal") {
      termBottomRef.current?.scrollIntoView({ behavior: "smooth" });
    }
  }, [termEntries, activeTab]);

  // Browser captures from thread messages
  const capturedScreenshots = useMemo<ImageAttachment[]>(() => {
    const out: ImageAttachment[] = [];
    for (const m of messages) {
      if (m.attachments && m.attachments.length > 0) {
        for (const att of m.attachments) {
          out.push(att);
        }
      }
    }
    return out.reverse();
  }, [messages]);

  const navigateBrowser = (rawUrl: string) => {
    const normalized = normalizeBrowserUrl(rawUrl);
    if (!normalized) return;
    setUrlInput(normalized);
    setActiveUrl(normalized);
    setBrowserSubMode("live");
    setIframeKey((k) => k + 1);
  };

  // Session-scoped tasks data
  const threadSubagents = useMemo(
    () => (thread ? subagents.filter((s) => s.thread_id === thread.id) : subagents),
    [subagents, thread]
  );

  const threadRuns = useMemo(
    () => (thread ? runs.filter((r) => r.thread_id === thread.id) : runs).slice(0, 12),
    [runs, thread]
  );

  const threadPendingApprovals = useMemo(
    () =>
      approvals.filter(
        (a) =>
          a.status === "pending" &&
          (!thread || a.thread_id === thread.id || a.parent_thread_id === thread.id)
      ),
    [approvals, thread]
  );

  const runningTasksCount = useMemo(() => {
    const runningSubs = threadSubagents.filter((s) => s.status.toLowerCase() === "running").length;
    const activeRuns = threadRuns.filter((r) =>
      ["running", "waiting_approval", "waiting_input", "waiting_auth"].includes(r.status)
    ).length;
    return runningSubs + activeRuns + threadPendingApprovals.length;
  }, [threadSubagents, threadRuns, threadPendingApprovals]);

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

  const activeSubagentObj =
    selectedSubagentId && subagents.some((s) => s.id === selectedSubagentId)
      ? selectedSubagentId
      : null;

  return (
    <aside
      className="right-panel rp-panel"
      style={{ width: `${width}px` }}
      aria-label="Workspace Context Panel"
    >
      <div
        className="rp-resize-handle"
        title="Drag to resize panel"
        onMouseDown={onStartResize}
      />

      {/* 46px Unified Tab Bar */}
      <div className="rp-header">
        <div className="rp-tabs" role="tablist" aria-label="Context panel views">
          <button
            type="button"
            role="tab"
            aria-selected={activeTab === "files"}
            className={`rp-tab ${activeTab === "files" ? "active" : ""}`}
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
            aria-selected={activeTab === "terminal"}
            className={`rp-tab ${activeTab === "terminal" ? "active" : ""}`}
            onClick={() => onSelectTab("terminal")}
          >
            <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round">
              <polyline points="4 17 10 11 4 5" />
              <line x1="12" y1="19" x2="20" y2="19" />
            </svg>
            <span>Terminal</span>
          </button>

          <button
            type="button"
            role="tab"
            aria-selected={activeTab === "browser"}
            className={`rp-tab ${activeTab === "browser" ? "active" : ""}`}
            onClick={() => onSelectTab("browser")}
          >
            <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round">
              <circle cx="12" cy="12" r="10" />
              <line x1="2" y1="12" x2="22" y2="12" />
              <path d="M12 2a15.3 15.3 0 0 1 4 10 15.3 15.3 0 0 1-4 10 15.3 15.3 0 0 1-4-10 15.3 15.3 0 0 1 4-10z" />
            </svg>
            <span>Browser</span>
          </button>

          <button
            type="button"
            role="tab"
            aria-selected={activeTab === "tasks"}
            className={`rp-tab ${activeTab === "tasks" ? "active" : ""}`}
            onClick={() => onSelectTab("tasks")}
          >
            <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round">
              <polyline points="22 12 18 12 15 21 9 3 6 12 2 12" />
            </svg>
            <span>Tasks</span>
            {runningTasksCount > 0 && (
              <span className="rp-tab-badge rp-tab-badge-live">{runningTasksCount}</span>
            )}
          </button>
        </div>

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

      {/* ==================== TAB 1: FILES & GIT CHANGES ==================== */}
      {activeTab === "files" && (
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
                  onClick={() => {
                    setFilesSubMode("explorer");
                    setSelectedFilePath(null);
                  }}
                >
                  Tree
                </button>
                <button
                  type="button"
                  className={`rp-seg-btn ${filesSubMode === "changes" ? "active" : ""}`}
                  onClick={() => {
                    setFilesSubMode("changes");
                    setSelectedFilePath(null);
                  }}
                >
                  Changes{changedCount > 0 ? ` (${changedCount})` : ""}
                </button>
              </div>
              <button
                type="button"
                className="rp-mini-icon-btn"
                title="Refresh workspace files"
                aria-label="Refresh files"
                onClick={() => void loadTree(relDir)}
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
                  onClick={() => setSelectedFilePath(null)}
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
                      onSendToChat(`Inspect \`${selectedFilePath}\` and explain what it does or flag any issues.`)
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
                        const cls = line.startsWith("+++") || line.startsWith("---")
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
                    onClick={() => setRelDir("")}
                  >
                    {workspaceLabel}
                  </button>
                  {breadcrumbs.map((b, idx) => (
                    <React.Fragment key={b.path}>
                      <span className="rp-crumb-sep">/</span>
                      <button
                        type="button"
                        className={`rp-crumb ${idx === breadcrumbs.length - 1 ? "current" : ""}`}
                        onClick={() => setRelDir(b.path)}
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
                  onChange={(e) => setFileFilter(e.target.value)}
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
                          setRelDir(parent);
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
                            setFileFilter("");
                            setRelDir(entry.rel_path);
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

      {/* ==================== TAB 2: SESSION TERMINAL ==================== */}
      {activeTab === "terminal" && (
        <div className="rp-body rp-terminal-wrap">
          <div className="rp-subbar">
            <span className="rp-term-cwd truncate" title={termCwd || workingDir}>
              PS {getBasename(termCwd || workingDir)}
            </span>
            <div className="rp-subbar-right">
              <button
                type="button"
                className="rp-mini-btn"
                disabled={termRunning}
                onClick={() => void runTerminalCommand("git status -sb")}
              >
                git status
              </button>
              <button
                type="button"
                className="rp-mini-btn"
                disabled={termRunning}
                onClick={() => void runTerminalCommand("git log -n 5 --oneline")}
              >
                git log
              </button>
              {termEntries.length > 0 && (
                <button
                  type="button"
                  className="rp-mini-btn"
                  onClick={() => setTermEntries([])}
                >
                  Clear
                </button>
              )}
            </div>
          </div>

          <div className="rp-term-output">
            {termEntries.length === 0 ? (
              <div className="rp-empty-state">
                Run commands directly inside <code>{workingDir || "workspace"}</code>. Use ↑/↓ for history or click <strong>Send to chat</strong> on any output.
              </div>
            ) : (
              termEntries.map((entry) => (
                <div key={entry.id} className="rp-term-block">
                  <div className="rp-term-cmd-row">
                    <span className="rp-term-prompt">&gt;</span>
                    <code className="rp-term-cmd">{entry.command}</code>
                    <div className="rp-term-cmd-meta">
                      {entry.running ? (
                        <span className="rp-term-pill running">running…</span>
                      ) : entry.result ? (
                        <>
                          <span
                            className={`rp-term-pill ${
                              entry.result.exit_code === 0 ? "ok" : "err"
                            }`}
                          >
                            exit {entry.result.exit_code}
                          </span>
                          <span className="rp-term-dur">{entry.result.duration_ms}ms</span>
                          <button
                            type="button"
                            className="rp-mini-btn"
                            title="Send command output to active chat"
                            onClick={() => {
                              const combined = [entry.result?.stdout, entry.result?.stderr]
                                .filter(Boolean)
                                .join("\n")
                                .trim()
                                .slice(0, 4000);
                              onSendToChat(
                                `Here is the output of \`${entry.command}\` (exit ${entry.result?.exit_code}):\n\`\`\`\n${combined || "(no output)"}\n\`\`\`\nPlease analyze this.`
                              );
                            }}
                          >
                            → Chat
                          </button>
                        </>
                      ) : null}
                    </div>
                  </div>
                  {entry.error && <pre className="rp-term-stderr">{entry.error}</pre>}
                  {entry.result?.stdout && (
                    <pre className="rp-term-stdout">{entry.result.stdout}</pre>
                  )}
                  {entry.result?.stderr && (
                    <pre className="rp-term-stderr">{entry.result.stderr}</pre>
                  )}
                  {entry.result && !entry.result.stdout && !entry.result.stderr && (
                    <div className="rp-term-empty-out">(no output)</div>
                  )}
                </div>
              ))
            )}
            <div ref={termBottomRef} />
          </div>

          <form
            className="rp-term-form"
            onSubmit={(e) => {
              e.preventDefault();
              void runTerminalCommand(termInput);
            }}
          >
            <span className="rp-term-prompt">PS&gt;</span>
            <input
              type="text"
              className="rp-term-input"
              value={termInput}
              disabled={termRunning}
              placeholder="Run PowerShell command in workspace..."
              onChange={(e) => setTermInput(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "ArrowUp" && termHistory.length > 0) {
                  e.preventDefault();
                  const nextIdx = Math.min(historyIdx + 1, termHistory.length - 1);
                  setHistoryIdx(nextIdx);
                  setTermInput(termHistory[nextIdx]);
                } else if (e.key === "ArrowDown") {
                  e.preventDefault();
                  if (historyIdx <= 0) {
                    setHistoryIdx(-1);
                    setTermInput("");
                  } else {
                    const nextIdx = historyIdx - 1;
                    setHistoryIdx(nextIdx);
                    setTermInput(termHistory[nextIdx]);
                  }
                }
              }}
            />
            <button
              type="submit"
              className="rp-mini-btn rp-mini-btn-accent"
              disabled={termRunning || !termInput.trim()}
            >
              Run
            </button>
          </form>
        </div>
      )}

      {/* ==================== TAB 3: BROWSER & PLAYWRIGHT ==================== */}
      {activeTab === "browser" && (
        <div className="rp-body rp-browser-wrap">
          <form
            className="rp-browser-bar"
            onSubmit={(e) => {
              e.preventDefault();
              navigateBrowser(urlInput);
            }}
          >
            <button
              type="button"
              className="rp-mini-icon-btn"
              title="Reload frame"
              disabled={!activeUrl}
              onClick={() => setIframeKey((k) => k + 1)}
            >
              <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
                <polyline points="23 4 23 10 17 10" />
                <path d="M20.49 15a9 9 0 1 1-2.12-9.36L23 10" />
              </svg>
            </button>
            <input
              type="text"
              className="rp-url-input"
              value={urlInput}
              onChange={(e) => setUrlInput(e.target.value)}
              placeholder="localhost:3000 or https://..."
              aria-label="Browser URL"
            />
            <button type="submit" className="rp-mini-btn">
              Go
            </button>
            {activeUrl && (
              <button
                type="button"
                className="rp-mini-btn rp-mini-btn-accent"
                title="Ask Jarvis to inspect this URL via Playwright"
                onClick={() =>
                  onSendToChat(
                    `Use Playwright to open ${activeUrl}, capture a screenshot, and summarize what you see.`
                  )
                }
              >
                Inspect
              </button>
            )}
          </form>

          {capturedScreenshots.length > 0 && (
            <div className="rp-subbar">
              <div className="rp-seg">
                <button
                  type="button"
                  className={`rp-seg-btn ${browserSubMode === "live" ? "active" : ""}`}
                  onClick={() => setBrowserSubMode("live")}
                >
                  Live Frame
                </button>
                <button
                  type="button"
                  className={`rp-seg-btn ${browserSubMode === "captures" ? "active" : ""}`}
                  onClick={() => setBrowserSubMode("captures")}
                >
                  Captures ({capturedScreenshots.length})
                </button>
              </div>
              {activeUrl && (
                <a
                  href={activeUrl}
                  target="_blank"
                  rel="noreferrer"
                  className="rp-mini-btn"
                  style={{ textDecoration: "none" }}
                >
                  External ↗
                </a>
              )}
            </div>
          )}

          {browserSubMode === "captures" && capturedScreenshots.length > 0 ? (
            <div className="rp-scroll-list rp-captures-grid">
              {capturedScreenshots.map((shot) => (
                <button
                  key={shot.id}
                  type="button"
                  className="rp-capture-card"
                  onClick={() => setPreviewLightbox(shot)}
                >
                  <img src={shot.data_url} alt={shot.label || "Captured screenshot"} />
                  <span className="truncate">{shot.label || "Playwright capture"}</span>
                </button>
              ))}
            </div>
          ) : activeUrl ? (
            <div className="rp-iframe-stage">
              <iframe
                key={`${activeUrl}-${iframeKey}`}
                src={activeUrl}
                title="Jarvis Browser Preview"
                className="rp-iframe"
                sandbox="allow-same-origin allow-scripts allow-forms allow-popups"
              />
              <div className="rp-iframe-hint">
                <span>Site blocked framing?</span>
                <button
                  type="button"
                  className="rp-link-btn"
                  onClick={() =>
                    onSendToChat(
                      `Open ${activeUrl} with Playwright, take a screenshot, and inspect the page.`
                    )
                  }
                >
                  Capture with Playwright
                </button>
              </div>
            </div>
          ) : (
            <div className="rp-browser-empty">
              <div className="rp-browser-empty-title">Preview local apps & web portals</div>
              <p className="muted" style={{ margin: 0, textAlign: "center" }}>
                Enter any localhost dev server or URL above, or ask Jarvis to browse via Playwright.
              </p>
              <div className="rp-preset-urls">
                {[
                  "http://localhost:3000",
                  "http://localhost:5173",
                  "http://localhost:8080",
                  "http://localhost:1420",
                ].map((preset) => (
                  <button
                    key={preset}
                    type="button"
                    className="rp-mini-btn"
                    onClick={() => navigateBrowser(preset)}
                  >
                    {preset.replace("http://", "")}
                  </button>
                ))}
              </div>
            </div>
          )}
        </div>
      )}

      {/* ==================== TAB 4: SESSION BACKGROUND TASKS ==================== */}
      {activeTab === "tasks" && (
        <div className="rp-body rp-tasks-wrap">
          {activeSubagentObj ? (
            <div className="rp-subagent-drill">
              <div className="rp-subbar">
                <button
                  type="button"
                  className="rp-back-btn"
                  onClick={() => onSelectSubagent(null)}
                >
                  ← Session tasks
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
                  subagents={subagents}
                  threads={threads}
                  activeThreadId={thread?.id ?? null}
                  selectedSubagentId={activeSubagentObj}
                  streamingById={subagentStreamingById}
                  reasoningById={subagentReasoningById}
                  onSelectSubagent={onSelectSubagent}
                  onOpenThread={onOpenThread}
                  onExpandFullMonitor={onExpandSubagentMonitor}
                />
              </div>
            </div>
          ) : (
            <div className="rp-scroll-list rp-tasks-sections">
              {/* Pending Approvals */}
              {threadPendingApprovals.length > 0 && (
                <div className="rp-task-section">
                  <div className="rp-task-section-head">
                    <span>Pending Approvals ({threadPendingApprovals.length})</span>
                  </div>
                  <ApprovalQueue
                    approvals={threadPendingApprovals}
                    rules={rules}
                    onDecide={onDecideApproval}
                    onRevokeRule={onRevokeRule}
                    onOpenThread={onOpenThread}
                  />
                </div>
              )}

              {/* Background Subagents in Current Session */}
              <div className="rp-task-section">
                <div className="rp-task-section-head">
                  <span>Subagents ({threadSubagents.length})</span>
                  {threadSubagents.length > 0 && (
                    <button
                      type="button"
                      className="rp-link-btn"
                      onClick={() => onExpandSubagentMonitor(threadSubagents[0].id)}
                    >
                      Open Monitor
                    </button>
                  )}
                </div>
                {threadSubagents.length === 0 ? (
                  <div className="rp-empty-inline">
                    No subagents spawned in this session yet.
                  </div>
                ) : (
                  <div className="rp-task-list">
                    {threadSubagents.map((sub) => {
                      const norm = sub.status.toLowerCase();
                      const dotClass =
                        norm === "running"
                          ? "state-running"
                          : norm === "failed"
                            ? "state-err"
                            : "state-ok";
                      return (
                        <button
                          key={sub.id}
                          type="button"
                          className="rp-task-card"
                          onClick={() => onSelectSubagent(sub.id)}
                        >
                          <span className={`state-dot ${dotClass}`} />
                          <div className="rp-task-card-body">
                            <span className="rp-task-card-title truncate">
                              {sub.display_name || sub.name}
                            </span>
                            <span className="rp-task-card-sub truncate">
                              {sub.status} · {sub.total_tool_calls} tools
                            </span>
                          </div>
                          <span className="rp-task-arrow">›</span>
                        </button>
                      );
                    })}
                  </div>
                )}
              </div>

              {/* Active & Recent Session Runs */}
              <div className="rp-task-section">
                <div className="rp-task-section-head">
                  <span>Session Runs ({threadRuns.length})</span>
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

              {/* Collapsible Debug Event Log */}
              <div className="rp-task-section">
                <button
                  type="button"
                  className="rp-collapse-head"
                  onClick={() => setShowRawEvents((prev) => !prev)}
                >
                  <span>{showRawEvents ? "▾" : "▸"} Raw Event Telemetry</span>
                  <span className="muted">{events.length}</span>
                </button>
                {showRawEvents && (
                  <EventStream
                    events={events}
                    runs={runs}
                    activeThreadId={thread?.id ?? null}
                    activeAgentId={thread?.agent_id ?? null}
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
              <span>{previewLightbox.label || "Screenshot"}</span>
              <button
                type="button"
                className="btn-ghost btn-xs"
                onClick={() => setPreviewLightbox(null)}
              >
                Close
              </button>
            </div>
            <img
              src={previewLightbox.data_url}
              alt={previewLightbox.label || "Full screenshot"}
              className="lightbox-img"
            />
          </div>
        </div>
      )}
    </aside>
  );
};
