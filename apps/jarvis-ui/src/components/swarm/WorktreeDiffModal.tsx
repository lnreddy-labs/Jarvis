import React, { useCallback, useEffect, useMemo, useState } from "react";
import { jarvisClient } from "../../lib/client";
import type {
  MergeSwarmWorktreeResponse,
  SwarmWorkerRecord,
  SwarmWorktreeDiffResponse,
} from "../../types/jarvis";
import { RefreshIcon } from "./SwarmPrimitives";
import { classifyDiffLine } from "./types";

export interface WorktreeDiffModalProps {
  swarmId: string;
  worker: SwarmWorkerRecord;
  onClose: () => void;
  onAfterMergeAttempt: (swarmId: string) => void;
  onShowToast: (message: string) => void;
}

export const WorktreeDiffModal: React.FC<WorktreeDiffModalProps> = ({
  swarmId,
  worker,
  onClose,
  onAfterMergeAttempt,
  onShowToast,
}) => {
  const [diffLoading, setDiffLoading] = useState(false);
  const [diffError, setDiffError] = useState<string | null>(null);
  const [diffData, setDiffData] = useState<SwarmWorktreeDiffResponse | null>(null);
  const [mergeCommitMessage, setMergeCommitMessage] = useState("");
  const [mergeCleanupWorktree, setMergeCleanupWorktree] = useState(false);
  const [mergingWorktree, setMergingWorktree] = useState(false);
  const [mergeResult, setMergeResult] = useState<MergeSwarmWorktreeResponse | null>(null);

  const fetchWorkerDiff = useCallback(async (targetSwarmId: string, workerId: string) => {
    setDiffLoading(true);
    setDiffError(null);
    try {
      const resp = await jarvisClient.getSwarmWorkerDiff(targetSwarmId, workerId);
      setDiffData(resp);
    } catch (err) {
      setDiffError(err instanceof Error ? err.message : "Failed to load worktree diff");
      setDiffData(null);
    } finally {
      setDiffLoading(false);
    }
  }, []);

  useEffect(() => {
    setDiffData(null);
    setDiffError(null);
    setMergeCommitMessage("");
    setMergeCleanupWorktree(false);
    setMergeResult(null);
    void fetchWorkerDiff(swarmId, worker.id);
  }, [swarmId, worker.id, fetchWorkerDiff]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !mergingWorktree) {
        onClose();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [mergingWorktree, onClose]);

  const diffLines = useMemo(() => {
    if (!diffData?.diff) return [];
    return diffData.diff.replace(/\r\n/g, "\n").split("\n");
  }, [diffData?.diff]);

  const handleMergeWorktree = async (e: React.FormEvent) => {
    e.preventDefault();
    if (mergingWorktree) return;
    setMergingWorktree(true);
    setDiffError(null);
    setMergeResult(null);
    try {
      const res = await jarvisClient.mergeSwarmWorkerWorktree(swarmId, worker.id, {
        commit_message: mergeCommitMessage.trim() || null,
        cleanup_worktree: mergeCleanupWorktree,
      });
      setMergeResult(res);
      onAfterMergeAttempt(swarmId);
      if (res.merged) {
        const shortSha = res.commit_sha ? res.commit_sha.slice(0, 8) : null;
        onShowToast(
          shortSha
            ? `Merged @${worker.roster_name} (${shortSha})`
            : `Merged @${worker.roster_name} into main workspace`
        );
        if (!mergeCleanupWorktree) {
          void fetchWorkerDiff(swarmId, worker.id);
        } else {
          setDiffData((prev) =>
            prev ? { ...prev, has_changes: false, changed_files: [], stat: "", diff: "" } : prev
          );
        }
      }
    } catch (err) {
      setDiffError(err instanceof Error ? err.message : "Failed to merge worktree");
    } finally {
      setMergingWorktree(false);
    }
  };

  return (
    <div
      className="swarm-modal-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label={`Worktree Diff and Merge for @${worker.roster_name}`}
      onClick={(e) => {
        if (e.target === e.currentTarget && !mergingWorktree) {
          onClose();
        }
      }}
    >
      <div className="swarm-modal swarm-modal-diff">
        <div className="swarm-modal-head">
          <div className="swarm-diff-modal-title-wrap">
            <div className="swarm-diff-modal-title-row">
              <h3 className="swarm-modal-title">
                Worktree Diff &amp; Merge — <code>@{worker.roster_name}</code>
              </h3>
              {diffData && (
                <span className="swarm-pane-count">
                  {diffData.changed_files.length}{" "}
                  {diffData.changed_files.length === 1 ? "file" : "files"}
                </span>
              )}
            </div>
            <p
              className="swarm-modal-sub swarm-diff-path truncate"
              title={diffData?.worktree_path || worker.worktree_path || undefined}
            >
              {diffData?.worktree_path || worker.worktree_path}
            </p>
          </div>
          <div className="swarm-diff-head-actions">
            <button
              type="button"
              className="swarm-icon-btn"
              disabled={diffLoading || mergingWorktree}
              onClick={() => void fetchWorkerDiff(swarmId, worker.id)}
              title="Refresh worktree diff"
              aria-label="Refresh worktree diff"
            >
              <RefreshIcon spinning={diffLoading} />
            </button>
            <button
              type="button"
              className="btn-ghost btn-xs"
              disabled={mergingWorktree}
              onClick={onClose}
            >
              ✕
            </button>
          </div>
        </div>

        <div className="swarm-modal-body swarm-diff-modal-body">
          {diffError && (
            <div className="swarm-error-banner" role="alert">
              <span>{diffError}</span>
            </div>
          )}

          {mergeResult && (
            <div
              className={`swarm-merge-feedback ${
                mergeResult.merged ? "is-success" : "is-conflict"
              }`}
              role="status"
            >
              <div className="swarm-merge-feedback-head">
                <strong>
                  {mergeResult.merged
                    ? mergeResult.commit_sha
                      ? `Merged commit ${mergeResult.commit_sha.slice(0, 10)}`
                      : "Merged into Main Workspace"
                    : "Merge Blocked by Conflicts"}
                </strong>
              </div>
              {mergeResult.summary && (
                <p className="swarm-merge-feedback-summary">{mergeResult.summary}</p>
              )}
              {mergeResult.conflicts.length > 0 && (
                <ul className="swarm-conflict-list">
                  {mergeResult.conflicts.map((file) => (
                    <li key={file}>
                      <code>{file}</code>
                    </li>
                  ))}
                </ul>
              )}
            </div>
          )}

          {diffLoading && !diffData ? (
            <div className="swarm-diff-empty">Inspecting worktree changes…</div>
          ) : diffData ? (
            <>
              {diffData.changed_files.length > 0 && (
                <div className="swarm-diff-section">
                  <div className="swarm-diff-section-label">
                    Changed Files ({diffData.changed_files.length})
                  </div>
                  <div className="swarm-diff-files-row">
                    {diffData.changed_files.map((file) => (
                      <span key={file} className="swarm-diff-file-chip" title={file}>
                        {file}
                      </span>
                    ))}
                  </div>
                </div>
              )}

              {diffData.stat.trim().length > 0 && (
                <div className="swarm-diff-section">
                  <div className="swarm-diff-section-label">Summary</div>
                  <pre className="swarm-diff-stat">{diffData.stat.trim()}</pre>
                </div>
              )}

              {diffData.has_changes || diffLines.length > 0 ? (
                <div className="swarm-diff-section swarm-diff-viewer-section">
                  <div className="swarm-diff-section-label">Unified Diff</div>
                  <div className="swarm-diff-viewer" role="region" aria-label="Unified diff">
                    {diffLines.map((line, idx) => (
                      <div key={idx} className={`swarm-diff-line is-${classifyDiffLine(line)}`}>
                        {line || " "}
                      </div>
                    ))}
                  </div>
                </div>
              ) : (
                <div className="swarm-diff-empty">
                  No uncommitted or unmerged changes in this worktree.
                </div>
              )}

              {diffData.has_changes && (
                <form
                  id="swarm-merge-worktree-form"
                  className="swarm-merge-controls"
                  onSubmit={(e) => void handleMergeWorktree(e)}
                >
                  <div className="swarm-form-field">
                    <label className="swarm-form-label" htmlFor="swarm-merge-commit-msg">
                      <span>Commit message (optional)</span>
                    </label>
                    <input
                      id="swarm-merge-commit-msg"
                      type="text"
                      className="swarm-input"
                      value={mergeCommitMessage}
                      onChange={(e) => setMergeCommitMessage(e.target.value)}
                      placeholder={`Merge @${worker.roster_name} worktree changes`}
                      disabled={mergingWorktree}
                    />
                  </div>
                  <label className="swarm-toggle-row swarm-merge-cleanup-row">
                    <input
                      type="checkbox"
                      checked={mergeCleanupWorktree}
                      onChange={(e) => setMergeCleanupWorktree(e.target.checked)}
                      disabled={mergingWorktree}
                    />
                    <div>
                      <div className="swarm-toggle-title">Remove worktree after merge</div>
                      <div className="swarm-toggle-desc">
                        Clean up the isolated git worktree directory once merged.
                      </div>
                    </div>
                  </label>
                </form>
              )}
            </>
          ) : null}
        </div>

        <div className="swarm-modal-foot">
          <button
            type="button"
            className="btn-ghost"
            disabled={mergingWorktree}
            onClick={onClose}
          >
            Close
          </button>
          {diffData?.has_changes && (
            <button
              type="submit"
              form="swarm-merge-worktree-form"
              className="btn-primary"
              disabled={mergingWorktree || diffLoading}
            >
              {mergingWorktree ? "Merging…" : "Merge into Main Workspace"}
            </button>
          )}
        </div>
      </div>
    </div>
  );
};
