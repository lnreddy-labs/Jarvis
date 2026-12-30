import React, { useEffect } from "react";
import type { WorkspaceFileResponse } from "../../types/jarvis";
import { formatBytes, isImageFilePath } from "./helpers";

export interface RightPanelFileViewerProps {
  active: boolean;
  selectedFilePath: string;
  fileData: WorkspaceFileResponse | null;
  highlightLine: number | null;
  loading: boolean;
  error: string | null;
  contentRef: React.RefObject<HTMLDivElement>;
  onToggleHighlightLine: (lineNo: number | null) => void;
}

export const RightPanelFileViewer: React.FC<RightPanelFileViewerProps> = ({
  active,
  selectedFilePath,
  fileData,
  highlightLine,
  loading,
  error,
  contentRef,
  onToggleHighlightLine,
}) => {
  // Scroll highlighted line smoothly into view once the target file finishes loading
  useEffect(() => {
    if (
      !active ||
      !fileData ||
      !selectedFilePath ||
      fileData.path !== selectedFilePath ||
      !highlightLine
    ) {
      return;
    }
    const raf = window.requestAnimationFrame(() => {
      const container = contentRef.current;
      if (!container) return;
      const targetEl = container.querySelector<HTMLElement>(`[data-line="${highlightLine}"]`);
      targetEl?.scrollIntoView?.({ block: "center", behavior: "smooth" });
    });
    return () => window.cancelAnimationFrame(raf);
  }, [active, fileData, selectedFilePath, highlightLine, contentRef]);

  const inlineImageDataUrl =
    fileData?.is_binary &&
    isImageFilePath(fileData.path) &&
    fileData.content?.startsWith("data:image/")
      ? fileData.content
      : null;

  return (
    <div ref={contentRef} className="rp-viewer-content">
      {loading ? (
        <div className="rp-empty-state">Loading…</div>
      ) : error ? (
        <div className="rp-error-box">{error}</div>
      ) : inlineImageDataUrl ? (
        <div className="rp-empty-state">
          <img
            src={inlineImageDataUrl}
            alt={fileData?.name || selectedFilePath}
            className="lightbox-img"
          />
        </div>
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
                    onClick={() => onToggleHighlightLine(isHighlighted ? null : lineNo)}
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
  );
};
