import React from "react";
import type { BrowserDevToolsDrawerTab, ImageAttachment } from "../../types/jarvis";
import type { ConsoleEntry, NetworkEntry } from "./types";
import { shortUrlPath } from "./utils";

export interface BrowserDevToolsDrawerProps {
  drawerTab: Exclude<BrowserDevToolsDrawerTab, "none">;
  onSelectDrawerTab: (tab: BrowserDevToolsDrawerTab) => void;
  viewportDims: { width: number; height: number };
  consoleLogs: ConsoleEntry[];
  filteredConsole: ConsoleEntry[];
  consoleFilter: "all" | "error" | "warn";
  onConsoleFilterChange: (filter: "all" | "error" | "warn") => void;
  errorCount: number;
  warnCount: number;
  onSendConsoleErrors: () => void;
  onClearConsole: () => void;
  networkEntries: NetworkEntry[];
  filteredNetwork: NetworkEntry[];
  networkFilter: "all" | "xhr" | "failed";
  onNetworkFilterChange: (filter: "all" | "xhr" | "failed") => void;
  failedNetCount: number;
  onSendFailedNetwork: () => void;
  onClearNetwork: () => void;
  allCaptures: ImageAttachment[];
  localSnapshotsCount: number;
  onClearLocalSnapshots: () => void;
  onOpenLightbox: (shot: ImageAttachment) => void;
}

export const BrowserDevToolsDrawer: React.FC<BrowserDevToolsDrawerProps> = ({
  drawerTab,
  onSelectDrawerTab,
  viewportDims,
  consoleLogs,
  filteredConsole,
  consoleFilter,
  onConsoleFilterChange,
  errorCount,
  warnCount,
  onSendConsoleErrors,
  onClearConsole,
  networkEntries,
  filteredNetwork,
  networkFilter,
  onNetworkFilterChange,
  failedNetCount,
  onSendFailedNetwork,
  onClearNetwork,
  allCaptures,
  localSnapshotsCount,
  onClearLocalSnapshots,
  onOpenLightbox,
}) => {
  return (
    <div className="lb-drawer-shell">
      <div className="lb-drawer-bar">
        <div className="lb-drawer-tabs">
          <button
            type="button"
            className={`lb-drawer-tab ${drawerTab === "console" ? "active" : ""}`}
            onClick={() => onSelectDrawerTab("console")}
          >
            <span>Console</span>
            {errorCount > 0 ? (
              <span className="lb-count-badge err">{errorCount}</span>
            ) : warnCount > 0 ? (
              <span className="lb-count-badge warn">{warnCount}</span>
            ) : null}
          </button>
          <button
            type="button"
            className={`lb-drawer-tab ${drawerTab === "network" ? "active" : ""}`}
            onClick={() => onSelectDrawerTab("network")}
          >
            <span>Network</span>
            {failedNetCount > 0 ? (
              <span className="lb-count-badge err">{failedNetCount}</span>
            ) : networkEntries.length > 0 ? (
              <span className="lb-count-badge">{networkEntries.length}</span>
            ) : null}
          </button>
          <button
            type="button"
            className={`lb-drawer-tab ${drawerTab === "captures" ? "active" : ""}`}
            onClick={() => onSelectDrawerTab("captures")}
          >
            <span>Captures</span>
            {allCaptures.length > 0 && (
              <span className="lb-count-badge">{allCaptures.length}</span>
            )}
          </button>
        </div>

        <div className="lb-drawer-right">
          <span className="lb-vp-dim-label">
            {viewportDims.width}×{viewportDims.height}
          </span>
          <button
            type="button"
            className="lb-drawer-close"
            title="Close DevTools drawer"
            aria-label="Close DevTools drawer"
            onClick={() => onSelectDrawerTab("none")}
          >
            ×
          </button>
        </div>
      </div>

      {drawerTab === "console" && (
        <>
          <div className="rp-dt-header">
            <div className="rp-seg">
              {(["all", "error", "warn"] as const).map((f) => (
                <button
                  key={f}
                  type="button"
                  className={`rp-seg-btn ${consoleFilter === f ? "active" : ""}`}
                  onClick={() => onConsoleFilterChange(f)}
                >
                  {f === "all"
                    ? `All (${consoleLogs.length})`
                    : f === "error"
                      ? `Errors (${errorCount})`
                      : `Warns (${warnCount})`}
                </button>
              ))}
            </div>
            <div className="rp-dt-actions">
              {consoleLogs.length > 0 && (
                <button
                  type="button"
                  className="rp-mini-btn rp-mini-btn-accent"
                  onClick={onSendConsoleErrors}
                  title="Send console errors & warnings to Jarvis chat"
                >
                  Ask Jarvis
                </button>
              )}
              <button
                type="button"
                className="rp-link-btn"
                onClick={onClearConsole}
              >
                Clear
              </button>
            </div>
          </div>
          <div className="rp-dt-list">
            {filteredConsole.length === 0 ? (
              <div className="rp-dt-empty">No console entries yet.</div>
            ) : (
              filteredConsole.map((entry) => (
                <div key={entry.id} className={`rp-dt-row rp-console-${entry.level}`}>
                  <span className="rp-dt-lvl">{entry.level}</span>
                  <span className="rp-dt-msg">{entry.text}</span>
                  {entry.url && (
                    <span className="rp-dt-src truncate">
                      {shortUrlPath(entry.url)}
                      {entry.line != null ? `:${entry.line}` : ""}
                    </span>
                  )}
                </div>
              ))
            )}
          </div>
        </>
      )}

      {drawerTab === "network" && (
        <>
          <div className="rp-dt-header">
            <div className="rp-seg">
              {(["all", "xhr", "failed"] as const).map((f) => (
                <button
                  key={f}
                  type="button"
                  className={`rp-seg-btn ${networkFilter === f ? "active" : ""}`}
                  onClick={() => onNetworkFilterChange(f)}
                >
                  {f === "all"
                    ? `All (${networkEntries.length})`
                    : f === "xhr"
                      ? "Fetch/XHR"
                      : `Failed (${failedNetCount})`}
                </button>
              ))}
            </div>
            <div className="rp-dt-actions">
              {failedNetCount > 0 && (
                <button
                  type="button"
                  className="rp-mini-btn rp-mini-btn-accent"
                  onClick={onSendFailedNetwork}
                  title="Send failed network requests to Jarvis chat"
                >
                  Debug Failed
                </button>
              )}
              <button
                type="button"
                className="rp-link-btn"
                onClick={onClearNetwork}
              >
                Clear
              </button>
            </div>
          </div>
          <div className="rp-dt-list">
            {filteredNetwork.length === 0 ? (
              <div className="rp-dt-empty">No network requests recorded yet.</div>
            ) : (
              filteredNetwork.map((req) => (
                <div
                  key={req.requestId}
                  className={`rp-dt-row rp-net-row ${req.failed ? "failed" : ""}`}
                  title={req.url}
                >
                  <span className="rp-net-method">{req.method}</span>
                  <span
                    className={`rp-net-status ${
                      req.failed
                        ? "err"
                        : req.status && req.status >= 300
                          ? "warn"
                          : req.status
                            ? "ok"
                            : "pending"
                    }`}
                  >
                    {req.status ?? (req.failed ? "ERR" : "…")}
                  </span>
                  <span className="rp-net-url truncate">{shortUrlPath(req.url)}</span>
                  <span className="rp-net-type">
                    {req.durationMs != null ? `${req.durationMs}ms` : req.resourceType}
                  </span>
                </div>
              ))
            )}
          </div>
        </>
      )}

      {drawerTab === "captures" && (
        <>
          <div className="rp-dt-header">
            <span className="muted" style={{ fontSize: 11 }}>
              Snapshots &amp; Playwright captures ({allCaptures.length})
            </span>
            {localSnapshotsCount > 0 && (
              <button
                type="button"
                className="rp-link-btn"
                onClick={onClearLocalSnapshots}
              >
                Clear snaps
              </button>
            )}
          </div>
          <div className="rp-dt-list rp-captures-strip">
            {allCaptures.length === 0 ? (
              <div className="rp-dt-empty">Click Snap above to capture a screenshot.</div>
            ) : (
              allCaptures.map((shot) => (
                <button
                  key={shot.id}
                  type="button"
                  className="rp-capture-thumb"
                  onClick={() => onOpenLightbox(shot)}
                  title={shot.label || "Snapshot"}
                >
                  <img src={shot.data_url} alt={shot.label || "Capture"} />
                  <span className="truncate">{shot.label || "Snapshot"}</span>
                </button>
              ))
            )}
          </div>
        </>
      )}
    </div>
  );
};
