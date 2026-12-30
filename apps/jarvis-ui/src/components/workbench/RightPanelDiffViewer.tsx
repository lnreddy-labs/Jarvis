import React, { useMemo, useState } from "react";
import type { WorkspaceDiffResponse } from "../../types/jarvis";
import { computeDiffStats } from "./helpers";

export interface RightPanelDiffViewerProps {
  diffData: WorkspaceDiffResponse | null;
  loading: boolean;
  error: string | null;
  contentRef: React.RefObject<HTMLDivElement>;
}

export const RightPanelDiffViewer: React.FC<RightPanelDiffViewerProps> = ({
  diffData,
  loading,
  error,
  contentRef,
}) => {
  const [copiedDiff, setCopiedDiff] = useState(false);

  const diffStats = useMemo(() => computeDiffStats(diffData?.diff), [diffData?.diff]);
  const hasDiff = Boolean(diffData?.diff?.trim());

  const handleCopyDiff = async () => {
    if (!diffData?.diff) return;
    try {
      await navigator.clipboard.writeText(diffData.diff);
      setCopiedDiff(true);
      window.setTimeout(() => setCopiedDiff(false), 1400);
    } catch {
      // ignore clipboard errors
    }
  };

  return (
    <>
      {hasDiff && !loading && !error && (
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

      <div ref={contentRef} className="rp-viewer-content">
        {loading ? (
          <div className="rp-empty-state">Loading…</div>
        ) : error ? (
          <div className="rp-error-box">{error}</div>
        ) : hasDiff && diffData ? (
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
        )}
      </div>
    </>
  );
};
