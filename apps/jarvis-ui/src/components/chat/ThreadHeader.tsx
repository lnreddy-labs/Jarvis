import React, { useEffect, useRef, useState } from "react";
import { jarvisClient } from "../../lib/client";
import type {
  AgentSummary,
  ApprovalRecord,
  RunRecord,
  ThreadRecord,
  ThreadWorkspacePatch,
} from "../../types/jarvis";
import { BrowserHeaderTrigger } from "./BrowserEvidence";
import type { BrowserHeaderState } from "./types";

export interface EmptyThreadHeaderProps {
  isSecondaryPane: boolean;
  sidebarOpen: boolean;
  onToggleSidebar?: () => void;
  browserHeader: BrowserHeaderState;
}

export const EmptyThreadHeader: React.FC<EmptyThreadHeaderProps> = ({
  isSecondaryPane,
  sidebarOpen,
  onToggleSidebar,
  browserHeader,
}) => (
  <header className="mc-header calm-chat-header">
    <div className="mc-header-left">
      {!isSecondaryPane && !sidebarOpen && onToggleSidebar && (
        <button
          type="button"
          className="header-icon-btn"
          title="Show sidebar (Cmd/Ctrl + B)"
          aria-label="Show sidebar"
          onClick={onToggleSidebar}
        >
          <svg
            width="16"
            height="16"
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.8"
            strokeLinecap="round"
            strokeLinejoin="round"
          >
            <rect x="3" y="3" width="18" height="18" rx="2" />
            <line x1="9" y1="3" x2="9" y2="21" />
          </svg>
        </button>
      )}
      <span className="mc-title">Jarvis</span>
    </div>
    <div className="mc-header-right">
      {!isSecondaryPane && <BrowserHeaderTrigger {...browserHeader} />}
    </div>
  </header>
);

export interface ThreadHeaderProps {
  thread: ThreadRecord;
  displayThreadTitle: string;
  effectiveWorkingDir: string;
  workingDirBasename: string;
  isCustomFolder: boolean;
  isAutomationThread: boolean;
  threadAgent?: AgentSummary;
  pendingApprovals: ApprovalRecord[];
  activeRun: RunRecord | null;
  sending: boolean;
  isBusy: boolean;
  dryRunMode: boolean;
  cleanComms: boolean;
  onToggleCleanComms: () => void;
  messagesCount: number;
  savingWorkspace: boolean;
  onUpdateWorkspace?: (patch: ThreadWorkspacePatch) => Promise<void>;
  onTriggerAgent: (agentId: string, dryRun?: boolean) => Promise<void>;
  onPromoteToMission?: () => void;
  splitMode: boolean;
  isSecondaryPane: boolean;
  allThreads: ThreadRecord[];
  onChangeThread?: (threadId: string) => void;
  onToggleSplit?: () => void;
  onCloseSplit?: () => void;
  sidebarOpen: boolean;
  onToggleSidebar?: () => void;
  inspectorOpen: boolean;
  onToggleInspector?: () => void;
  linkedWorkCount: number;
  linkedWorkActiveCount: number;
  linkedWorkPendingInputCount: number;
  linkedWorkOpen: boolean;
  onToggleLinkedWork?: () => void;
  browserHeader: BrowserHeaderState;
  headerMenuOpen: boolean;
  onToggleHeaderMenu: () => void;
  onCloseHeaderMenu: () => void;
}

export const ThreadHeader: React.FC<ThreadHeaderProps> = ({
  thread,
  displayThreadTitle,
  effectiveWorkingDir,
  workingDirBasename,
  isCustomFolder,
  isAutomationThread,
  threadAgent,
  pendingApprovals,
  activeRun,
  sending,
  isBusy,
  dryRunMode,
  cleanComms,
  onToggleCleanComms,
  messagesCount,
  savingWorkspace,
  onUpdateWorkspace,
  onTriggerAgent,
  onPromoteToMission,
  splitMode,
  isSecondaryPane,
  allThreads,
  onChangeThread,
  onToggleSplit,
  onCloseSplit,
  sidebarOpen,
  onToggleSidebar,
  inspectorOpen,
  onToggleInspector,
  linkedWorkCount,
  linkedWorkActiveCount,
  linkedWorkPendingInputCount,
  linkedWorkOpen,
  onToggleLinkedWork,
  browserHeader,
  headerMenuOpen,
  onToggleHeaderMenu,
  onCloseHeaderMenu,
}) => {
  const [editingTitle, setEditingTitle] = useState(false);
  const [titleDraft, setTitleDraft] = useState("");
  const [editingDir, setEditingDir] = useState(false);
  const [dirDraft, setDirDraft] = useState("");
  const [pickingDir, setPickingDir] = useState(false);

  const titleInputRef = useRef<HTMLInputElement>(null);
  const dirInputRef = useRef<HTMLInputElement>(null);
  const headerMenuRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    setEditingDir(false);
    setEditingTitle(false);
  }, [thread.id]);

  useEffect(() => {
    if (editingDir) {
      dirInputRef.current?.focus();
      dirInputRef.current?.select();
    }
  }, [editingDir]);

  useEffect(() => {
    if (editingTitle) {
      titleInputRef.current?.focus();
      titleInputRef.current?.select();
    }
  }, [editingTitle]);

  // Close header overflow menu on outside click or Escape
  useEffect(() => {
    if (!headerMenuOpen) return;
    const onPointerDown = (e: MouseEvent) => {
      if (
        headerMenuRef.current &&
        !headerMenuRef.current.contains(e.target as Node)
      ) {
        onCloseHeaderMenu();
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") onCloseHeaderMenu();
    };
    document.addEventListener("mousedown", onPointerDown);
    window.addEventListener("keydown", onKeyDown);
    return () => {
      document.removeEventListener("mousedown", onPointerDown);
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [headerMenuOpen, onCloseHeaderMenu]);

  const startEditingTitle = () => {
    if (!onUpdateWorkspace) return;
    setTitleDraft(thread.title);
    setEditingTitle(true);
  };

  const commitTitle = async () => {
    setEditingTitle(false);
    if (!onUpdateWorkspace) return;
    const next = titleDraft.trim();
    if (!next || next === thread.title) return;
    await onUpdateWorkspace({ title: next });
  };

  const startEditingDir = () => {
    if (!onUpdateWorkspace) return;
    setDirDraft(effectiveWorkingDir);
    setEditingDir(true);
  };

  const handleBrowseWorkingDir = async () => {
    if (!onUpdateWorkspace || pickingDir) return;
    setPickingDir(true);
    try {
      const res = await jarvisClient.pickWorkspaceFolder(
        dirDraft.trim() || effectiveWorkingDir || null,
        "Select Working Directory"
      );
      if (!res.canceled && res.path) {
        setDirDraft(res.path);
        setEditingDir(false);
        await onUpdateWorkspace({ working_directory: res.path });
      }
    } catch {
      // Fall back to inline text input if OS dialog is unavailable
      setDirDraft(effectiveWorkingDir);
      setEditingDir(true);
    } finally {
      setPickingDir(false);
    }
  };

  const commitWorkingDir = async () => {
    setEditingDir(false);
    if (!onUpdateWorkspace) return;
    const nextDir = dirDraft.trim();
    const currentDir = (thread.working_directory ?? "").trim();
    if (!nextDir || nextDir === currentDir) return;
    await onUpdateWorkspace({ working_directory: nextDir });
  };

  const showWorkHeaderButton =
    !isSecondaryPane &&
    Boolean(onToggleLinkedWork) &&
    (linkedWorkCount > 0 || linkedWorkPendingInputCount > 0);

  return (
      <header className="mc-header calm-chat-header">
        <div className="mc-header-left">
          {!isSecondaryPane && !sidebarOpen && onToggleSidebar && (
            <button
              type="button"
              className="header-icon-btn"
              title="Show sidebar (Cmd/Ctrl + B)"
              aria-label="Show sidebar"
              onClick={onToggleSidebar}
            >
              <svg
                width="16"
                height="16"
                viewBox="0 0 24 24"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.8"
                strokeLinecap="round"
                strokeLinejoin="round"
              >
                <rect x="3" y="3" width="18" height="18" rx="2" />
                <line x1="9" y1="3" x2="9" y2="21" />
              </svg>
            </button>
          )}

          {isSecondaryPane && allThreads.length > 0 && onChangeThread ? (
            <select
              className="thread-title-select"
              value={thread.id}
              onChange={(e) => onChangeThread(e.target.value)}
              aria-label="Select secondary split session"
            >
              {allThreads.map((t) => (
                <option key={t.id} value={t.id}>
                  {t.title}
                </option>
              ))}
            </select>
          ) : editingTitle ? (
            <input
              ref={titleInputRef}
              type="text"
              className="mc-title-input"
              value={titleDraft}
              aria-label="Rename thread"
              onChange={(e) => setTitleDraft(e.target.value)}
              onBlur={() => void commitTitle()}
              onKeyDown={(e) => {
                if (e.key === "Enter") {
                  e.preventDefault();
                  void commitTitle();
                } else if (e.key === "Escape") {
                  e.preventDefault();
                  setEditingTitle(false);
                }
              }}
            />
          ) : (
            <button
              type="button"
              className="mc-title-btn"
              title="Click to rename thread"
              onClick={startEditingTitle}
            >
              <span className="mc-title truncate">{displayThreadTitle}</span>
            </button>
          )}

          {editingDir ? (
            <div className="mc-dir-editor">
              <svg
                width="12"
                height="12"
                viewBox="0 0 24 24"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.9"
                strokeLinecap="round"
                strokeLinejoin="round"
                aria-hidden="true"
              >
                <path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z" />
              </svg>
              <input
                ref={dirInputRef}
                type="text"
                className="mc-dir-input"
                value={dirDraft}
                placeholder="D:\Path\To\Workspace"
                aria-label="Working directory path"
                onChange={(e) => setDirDraft(e.target.value)}
                onBlur={() => void commitWorkingDir()}
                onKeyDown={(e) => {
                  if (e.key === "Enter") {
                    e.preventDefault();
                    void commitWorkingDir();
                  } else if (e.key === "Escape") {
                    e.preventDefault();
                    setEditingDir(false);
                  }
                }}
              />
              <button
                type="button"
                className="mc-dir-browse-btn"
                title="Browse for folder…"
                disabled={pickingDir}
                onMouseDown={(e) => e.preventDefault()}
                onClick={() => void handleBrowseWorkingDir()}
              >
                {pickingDir ? "…" : "Browse…"}
              </button>
            </div>
          ) : isCustomFolder ? (
            <button
              type="button"
              className="calm-folder-tag"
              title={
                effectiveWorkingDir
                  ? `Workspace: ${effectiveWorkingDir} (click to change)`
                  : "Click to set working directory"
              }
              disabled={!onUpdateWorkspace || savingWorkspace}
              onClick={startEditingDir}
            >
              <svg
                width="11"
                height="11"
                viewBox="0 0 24 24"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.9"
                strokeLinecap="round"
                strokeLinejoin="round"
                aria-hidden="true"
              >
                <path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z" />
              </svg>
              <span className="truncate">{workingDirBasename}</span>
            </button>
          ) : null}

          {isAutomationThread && (
            <span
              className="mc-specialist-pill"
              title={
                threadAgent?.description
                  ? `${threadAgent.name} (@${thread.agent_id}) — ${threadAgent.description}`
                  : `Specialist agent: @${thread.agent_id}`
              }
            >
              <span className="mc-specialist-pill-dot" aria-hidden="true" />
              <span className="mc-specialist-pill-handle">@{thread.agent_id}</span>
              <span className="mc-specialist-pill-sep" aria-hidden="true">·</span>
              <span className="mc-specialist-pill-role">Specialist</span>
            </span>
          )}

          {pendingApprovals.length > 0 && (
            <span className="header-warn-pill">
              {pendingApprovals.length} approval{pendingApprovals.length > 1 ? "s" : ""}
            </span>
          )}
        </div>

        <div className="mc-header-right">
          {!activeRun && !sending && isAutomationThread ? (
            <button
              key="header-run-btn"
              type="button"
              className="header-ghost-btn"
              disabled={isBusy}
              onClick={() => void onTriggerAgent(thread.agent_id, dryRunMode)}
              title={
                dryRunMode
                  ? "Re-run automation in dry-run mode"
                  : "Re-run automation in a fresh thread"
              }
            >
              Re-run
            </button>
          ) : null}

          {showWorkHeaderButton && (
            <button
              type="button"
              className={`calm-work-pill ${linkedWorkOpen ? "is-active" : ""} ${
                linkedWorkPendingInputCount > 0 ? "has-input" : ""
              }`}
              aria-pressed={linkedWorkOpen}
              title="Toggle Linked Work rail (Missions, Swarms & Subagents)"
              onClick={onToggleLinkedWork}
            >
              {linkedWorkActiveCount > 0 && (
                <span className="mc-work-live-dot" aria-hidden="true" />
              )}
              <span>Work</span>
              {linkedWorkCount > 0 && (
                <span className="mc-work-count">{linkedWorkCount}</span>
              )}
              {linkedWorkPendingInputCount > 0 && (
                <span className="mc-work-input-badge">
                  {linkedWorkPendingInputCount} Input
                </span>
              )}
            </button>
          )}

          {isSecondaryPane && onCloseSplit && (
            <button
              type="button"
              className="mc-icon-btn"
              title="Close secondary pane"
              aria-label="Close secondary pane"
              onClick={onCloseSplit}
            >
              <svg
                width="15"
                height="15"
                viewBox="0 0 24 24"
                fill="none"
                stroke="currentColor"
                strokeWidth="2"
                strokeLinecap="round"
                strokeLinejoin="round"
              >
                <line x1="18" y1="6" x2="6" y2="18" />
                <line x1="6" y1="6" x2="18" y2="18" />
              </svg>
            </button>
          )}

          {!isSecondaryPane && <BrowserHeaderTrigger {...browserHeader} />}

          {!isSecondaryPane && onToggleInspector && (
            <button
              type="button"
              className={`header-icon-btn ${inspectorOpen && !browserHeader.stageOpen ? "active" : ""}`}
              title={
                inspectorOpen
                  ? "Close Workspace Panel (Cmd/Ctrl + \\)"
                  : "Open Workspace Panel — Browser, Files & Work (Cmd/Ctrl + \\)"
              }
              aria-label={inspectorOpen ? "Close Workspace Panel" : "Open Workspace Panel"}
              aria-pressed={inspectorOpen}
              onClick={onToggleInspector}
            >
              <svg
                width="15"
                height="15"
                viewBox="0 0 24 24"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.8"
                strokeLinecap="round"
                strokeLinejoin="round"
                aria-hidden="true"
              >
                <rect x="3" y="3" width="18" height="18" rx="2" />
                <line x1="15" y1="3" x2="15" y2="21" />
              </svg>
            </button>
          )}

          <div className="calm-overflow-wrap" ref={headerMenuRef}>
            <button
              type="button"
              className={`calm-overflow-btn ${headerMenuOpen ? "open" : ""}`}
              aria-label="Thread options"
              aria-haspopup="menu"
              aria-expanded={headerMenuOpen}
              title="Thread options"
              onClick={onToggleHeaderMenu}
            >
              <svg width="16" height="16" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true">
                <circle cx="5" cy="12" r="1.75" />
                <circle cx="12" cy="12" r="1.75" />
                <circle cx="19" cy="12" r="1.75" />
              </svg>
            </button>

            {headerMenuOpen && (
              <div className="calm-overflow-menu" role="menu" aria-label="Thread options">
                <button
                  type="button"
                  role="menuitemcheckbox"
                  aria-checked={!cleanComms}
                  className={`calm-menu-item ${!cleanComms ? "is-active" : ""}`}
                  onClick={() => {
                    onToggleCleanComms();
                    onCloseHeaderMenu();
                  }}
                >
                  <span className="calm-menu-item-left">
                    <span className="calm-menu-item-icon" aria-hidden="true">
                      <svg
                        width="14"
                        height="14"
                        viewBox="0 0 24 24"
                        fill="none"
                        stroke="currentColor"
                        strokeWidth="1.9"
                        strokeLinecap="round"
                        strokeLinejoin="round"
                      >
                        <line x1="8" y1="6" x2="21" y2="6" />
                        <line x1="8" y1="12" x2="21" y2="12" />
                        <line x1="8" y1="18" x2="21" y2="18" />
                        <line x1="3" y1="6" x2="3.01" y2="6" />
                        <line x1="3" y1="12" x2="3.01" y2="12" />
                        <line x1="3" y1="18" x2="3.01" y2="18" />
                      </svg>
                    </span>
                    <span>Show raw tool steps</span>
                  </span>
                  {!cleanComms && <span className="calm-menu-check" aria-hidden="true">✓</span>}
                </button>

                {onPromoteToMission && (
                  <button
                    type="button"
                    role="menuitem"
                    className="calm-menu-item"
                    disabled={messagesCount === 0}
                    title={
                      messagesCount === 0
                        ? "Send a message first to promote this thread to a Mission"
                        : "Promote this thread into a bounded async Mission"
                    }
                    onClick={() => {
                      onCloseHeaderMenu();
                      onPromoteToMission();
                    }}
                  >
                    <span className="calm-menu-item-left">
                      <span className="calm-menu-item-icon" aria-hidden="true">
                        <svg
                          width="14"
                          height="14"
                          viewBox="0 0 24 24"
                          fill="none"
                          stroke="currentColor"
                          strokeWidth="1.9"
                          strokeLinecap="round"
                          strokeLinejoin="round"
                        >
                          <circle cx="12" cy="12" r="9" />
                          <circle cx="12" cy="12" r="5" />
                          <circle cx="12" cy="12" r="1.5" />
                        </svg>
                      </span>
                      <span>Promote to Mission</span>
                    </span>
                    <span className="calm-menu-item-right" aria-hidden="true">↗</span>
                  </button>
                )}

                {onUpdateWorkspace && (
                  <button
                    type="button"
                    role="menuitem"
                    className="calm-menu-item"
                    disabled={savingWorkspace}
                    title={
                      effectiveWorkingDir
                        ? `Current folder: ${effectiveWorkingDir}`
                        : "Change working directory"
                    }
                    onClick={() => {
                      onCloseHeaderMenu();
                      startEditingDir();
                    }}
                  >
                    <span className="calm-menu-item-left">
                      <span className="calm-menu-item-icon" aria-hidden="true">
                        <svg
                          width="14"
                          height="14"
                          viewBox="0 0 24 24"
                          fill="none"
                          stroke="currentColor"
                          strokeWidth="1.9"
                          strokeLinecap="round"
                          strokeLinejoin="round"
                        >
                          <path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z" />
                        </svg>
                      </span>
                      <span>Workspace folder</span>
                    </span>
                    <span className="calm-menu-item-right truncate">{workingDirBasename}</span>
                  </button>
                )}

                {!isSecondaryPane && (onToggleSplit || onToggleInspector) && (
                  <div className="calm-menu-sep" role="separator" />
                )}

                {!isSecondaryPane && onToggleSplit && (
                  <button
                    type="button"
                    role="menuitemcheckbox"
                    aria-checked={splitMode}
                    className={`calm-menu-item ${splitMode ? "is-active" : ""}`}
                    onClick={() => {
                      onCloseHeaderMenu();
                      onToggleSplit();
                    }}
                  >
                    <span className="calm-menu-item-left">
                      <span className="calm-menu-item-icon" aria-hidden="true">
                        <svg
                          width="14"
                          height="14"
                          viewBox="0 0 24 24"
                          fill="none"
                          stroke="currentColor"
                          strokeWidth="1.9"
                          strokeLinecap="round"
                          strokeLinejoin="round"
                        >
                          <rect x="3" y="3" width="18" height="18" rx="2" />
                          <line x1="12" y1="3" x2="12" y2="21" />
                        </svg>
                      </span>
                      <span>Split View</span>
                    </span>
                    {splitMode && <span className="calm-menu-check" aria-hidden="true">✓</span>}
                  </button>
                )}

                {!isSecondaryPane && onToggleInspector && (
                  <button
                    type="button"
                    role="menuitemcheckbox"
                    aria-checked={inspectorOpen}
                    className={`calm-menu-item ${inspectorOpen ? "is-active" : ""}`}
                    onClick={() => {
                      onCloseHeaderMenu();
                      onToggleInspector();
                    }}
                  >
                    <span className="calm-menu-item-left">
                      <span className="calm-menu-item-icon" aria-hidden="true">
                        <svg
                          width="14"
                          height="14"
                          viewBox="0 0 24 24"
                          fill="none"
                          stroke="currentColor"
                          strokeWidth="1.9"
                          strokeLinecap="round"
                          strokeLinejoin="round"
                        >
                          <rect x="3" y="3" width="18" height="18" rx="2" />
                          <line x1="15" y1="3" x2="15" y2="21" />
                        </svg>
                      </span>
                      <span>Workspace Panel</span>
                    </span>
                    {inspectorOpen && <span className="calm-menu-check" aria-hidden="true">✓</span>}
                  </button>
                )}
              </div>
            )}
          </div>
        </div>
      </header>
  );
};
