import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { jarvisClient } from "../../lib/client";
import type {
  RunRecord,
  ThreadRightPanelState,
  WorkspaceDiffResponse,
  WorkspaceFileResponse,
  WorkspaceTreeResponse,
} from "../../types/jarvis";
import { FileQuickSearchModal } from "./FileQuickSearchModal";
import {
  buildBreadcrumbs,
  filterQuickSearchItems,
  formatBytes,
  getBasename,
  getParentRelDir,
  gitStatusTone,
  type QuickSearchItem,
} from "./helpers";
import { RightPanelDiffViewer } from "./RightPanelDiffViewer";
import { RightPanelFileViewer } from "./RightPanelFileViewer";

export interface RightPanelFilesTabProps {
  active: boolean;
  threadId: string | null;
  workingDir: string;
  filesSubMode: "explorer" | "changes";
  relDir: string;
  fileFilter: string;
  selectedFilePath: string | null;
  highlightLine: number | null;
  viewerMode: "file" | "diff";
  runs: RunRecord[];
  onPatchState: (patch: Partial<ThreadRightPanelState>) => void;
  onSendPrompt: (prompt: string) => void;
  onChangedCountChange: (count: number) => void;
}

export const RightPanelFilesTab: React.FC<RightPanelFilesTabProps> = ({
  active,
  threadId,
  workingDir,
  filesSubMode,
  relDir,
  fileFilter,
  selectedFilePath,
  highlightLine,
  viewerMode,
  runs,
  onPatchState,
  onSendPrompt,
  onChangedCountChange,
}) => {
  const workspaceLabel = getBasename(workingDir);

  const [treeData, setTreeData] = useState<WorkspaceTreeResponse | null>(null);
  const [treeLoading, setTreeLoading] = useState(false);
  const [treeError, setTreeError] = useState<string | null>(null);

  const [fileData, setFileData] = useState<WorkspaceFileResponse | null>(null);
  const [diffData, setDiffData] = useState<WorkspaceDiffResponse | null>(null);
  const [viewerLoading, setViewerLoading] = useState(false);
  const [viewerError, setViewerError] = useState<string | null>(null);
  const [copiedPath, setCopiedPath] = useState(false);

  const [quickSearchOpen, setQuickSearchOpen] = useState(false);
  const [quickSearchQuery, setQuickSearchQuery] = useState("");
  const [quickSearchIdx, setQuickSearchIdx] = useState(0);
  const [knownEntriesByPath, setKnownEntriesByPath] = useState<Record<string, QuickSearchItem>>(
    {}
  );
  const quickSearchInputRef = useRef<HTMLInputElement>(null);
  const viewerContentRef = useRef<HTMLDivElement>(null);

  const treeReqSeqRef = useRef(0);
  const viewerReqSeqRef = useRef(0);
  const prevThreadContextRef = useRef<{ threadId: string | null; workingDir: string }>({
    threadId,
    workingDir,
  });

  // Notify parent of changed files count for the Files tab badge
  const changedCount = treeData?.changed_files.length ?? 0;
  useEffect(() => {
    onChangedCountChange(changedCount);
  }, [changedCount, onChangedCountChange]);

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
      onPatchState({
        relDir: "",
        selectedFilePath: null,
        highlightLine: null,
        fileFilter: "",
      });
    }
  }, [threadId, workingDir, onPatchState]);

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
    if (active || !treeData) {
      void loadTree(relDir);
    }
  }, [active, relDir, loadTree]);

  // Restore selected file/diff content when switching back to a thread or opening Files tab
  useEffect(() => {
    if (!active || !selectedFilePath) return;
    const needDiff = viewerMode === "diff" && diffData?.path !== selectedFilePath;
    const needFile = viewerMode === "file" && fileData?.path !== selectedFilePath;
    if (needDiff || needFile) {
      void loadFileOrDiff(selectedFilePath, viewerMode);
    }
  }, [active, selectedFilePath, viewerMode, diffData?.path, fileData?.path, loadFileOrDiff]);

  // Ctrl/Cmd+P opens Files Quick-Search when the Files tab is active
  useEffect(() => {
    if (!active) return;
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
  }, [active]);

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
      active
    ) {
      void loadTree(relDir);
      if (selectedFilePath) {
        void loadFileOrDiff(selectedFilePath, viewerMode);
      }
    }
  }, [
    latestRunSignature,
    latestThreadRun,
    active,
    relDir,
    selectedFilePath,
    viewerMode,
    loadTree,
    loadFileOrDiff,
  ]);

  const openFile = useCallback(
    async (relPath: string, preferDiff = false, line: number | null = null) => {
      const mode: "file" | "diff" = preferDiff ? "diff" : "file";
      const parentDir = getParentRelDir(relPath);
      onPatchState({
        selectedFilePath: relPath,
        highlightLine: line,
        viewerMode: mode,
        ...(parentDir !== relDir ? { relDir: parentDir } : {}),
      });
      setFileData(null);
      setDiffData(null);
      await loadFileOrDiff(relPath, mode);
    },
    [onPatchState, loadFileOrDiff, relDir]
  );

  const switchViewerMode = async (mode: "file" | "diff") => {
    if (!selectedFilePath || viewerMode === mode) return;
    onPatchState({ viewerMode: mode });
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

  const quickSearchResults = useMemo(
    () => filterQuickSearchItems(quickSearchQuery, knownEntriesByPath),
    [quickSearchQuery, knownEntriesByPath]
  );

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
        onPatchState({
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
    [onPatchState, openFile]
  );

  const breadcrumbs = useMemo(() => buildBreadcrumbs(relDir), [relDir]);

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

  if (!active) {
    return null;
  }

  return (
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
                onPatchState({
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
                onPatchState({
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
              <polyline points="23 4 23 10 17 10" />
              <path d="M20.49 15a9 9 0 1 1-2.12-9.36L23 10" />
            </svg>
          </button>
        </div>
      </div>

      {quickSearchOpen && (
        <FileQuickSearchModal
          inputRef={quickSearchInputRef}
          query={quickSearchQuery}
          selectedIdx={quickSearchIdx}
          results={quickSearchResults}
          onQueryChange={setQuickSearchQuery}
          onSelectedIdxChange={setQuickSearchIdx}
          onSelectItem={handleSelectQuickSearchItem}
          onClose={() => setQuickSearchOpen(false)}
        />
      )}

      {selectedFilePath ? (
        <div className="rp-viewer">
          <div className="rp-viewer-bar">
            <button
              type="button"
              className="rp-back-btn"
              onClick={() => onPatchState({ selectedFilePath: null, highlightLine: null })}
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
                  onSendPrompt(
                    `Inspect \`${refLabel}\` and explain what it does or flag any issues.`
                  );
                }}
              >
                Ask
              </button>
            </div>
          </div>

          {viewerMode === "diff" ? (
            <RightPanelDiffViewer
              diffData={diffData}
              loading={viewerLoading}
              error={viewerError}
              contentRef={viewerContentRef}
            />
          ) : (
            <RightPanelFileViewer
              active={active}
              selectedFilePath={selectedFilePath}
              fileData={fileData}
              highlightLine={highlightLine}
              loading={viewerLoading}
              error={viewerError}
              contentRef={viewerContentRef}
              onToggleHighlightLine={(lineNo) => onPatchState({ highlightLine: lineNo })}
            />
          )}
        </div>
      ) : (
        <div className="rp-files-list-wrap">
          {filesSubMode === "explorer" && (
            <div className="rp-breadcrumbs">
              <button
                type="button"
                className={`rp-crumb ${!relDir ? "current" : ""}`}
                onClick={() => onPatchState({ relDir: "" })}
              >
                {workspaceLabel}
              </button>
              {breadcrumbs.map((b, idx) => (
                <React.Fragment key={b.path}>
                  <span className="rp-crumb-sep">/</span>
                  <button
                    type="button"
                    className={`rp-crumb ${idx === breadcrumbs.length - 1 ? "current" : ""}`}
                    onClick={() => onPatchState({ relDir: b.path })}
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
              onChange={(e) => onPatchState({ fileFilter: e.target.value })}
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
                      onPatchState({ fileFilter: "", relDir: first.rel_path });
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
                    <span className={`rp-git-badge ${gitStatusTone(cf.status)}`}>{cf.status}</span>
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
                      onPatchState({ relDir: parent });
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
                        onPatchState({ fileFilter: "", relDir: entry.rel_path });
                      } else {
                        void openFile(entry.rel_path, false);
                      }
                    }}
                  >
                    <span className="rp-file-icon" aria-hidden="true">
                      {entry.is_dir ? (
                        <svg
                          width="13"
                          height="13"
                          viewBox="0 0 24 24"
                          fill="none"
                          stroke="currentColor"
                          strokeWidth="1.9"
                          strokeLinecap="round"
                          strokeLinejoin="round"
                        >
                          <path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z" />
                        </svg>
                      ) : (
                        <svg
                          width="13"
                          height="13"
                          viewBox="0 0 24 24"
                          fill="none"
                          stroke="currentColor"
                          strokeWidth="1.8"
                          strokeLinecap="round"
                          strokeLinejoin="round"
                        >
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
  );
};
