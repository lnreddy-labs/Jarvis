import React from "react";

export interface BrowserBannersProps {
  running: boolean;
  isOtherThreadTab: boolean;
  otherThreadTitle: string | null;
  activeTabOwnerThreadId: string | null;
  onNewTab: () => void;
  onAttachActiveTabToThread: () => void;
  onSelectThread?: (threadId: string) => void;
  isHumanInControl: boolean;
  isOtherThreadHandoff: boolean;
  handoffThreadTitle: string | null;
  handoffReason: string | null;
  handoffOwnerThreadId: string | null;
  handoffNote: string;
  onHandoffNoteChange: (val: string) => void;
  controlBusy: boolean;
  onHandBackSubmit: (e?: React.FormEvent) => void;
  error: string | null;
  activeTabId: string | null;
  onManualReconnect: () => void;
  onDismissError: () => void;
}

export const BrowserBanners: React.FC<BrowserBannersProps> = ({
  running,
  isOtherThreadTab,
  otherThreadTitle,
  activeTabOwnerThreadId,
  onNewTab,
  onAttachActiveTabToThread,
  onSelectThread,
  isHumanInControl,
  isOtherThreadHandoff,
  handoffThreadTitle,
  handoffReason,
  handoffOwnerThreadId,
  handoffNote,
  onHandoffNoteChange,
  controlBusy,
  onHandBackSubmit,
  error,
  activeTabId,
  onManualReconnect,
  onDismissError,
}) => {
  return (
    <>
      {/* Subtle Context Strip when viewing a tab owned by another thread */}
      {running && isOtherThreadTab && (
        <div className="lb-thread-context-strip" role="status">
          <span className="lb-thread-context-text truncate">
            Viewing tab from <strong>{otherThreadTitle}</strong>
          </span>
          <div className="lb-thread-context-actions">
            <button
              type="button"
              className="lb-thread-context-btn"
              onClick={onNewTab}
              title="Open a fresh tab dedicated to this thread"
            >
              + New tab
            </button>
            <button
              type="button"
              className="lb-thread-context-btn"
              onClick={onAttachActiveTabToThread}
              title="Attach this tab to the current thread"
            >
              Attach here
            </button>
            {activeTabOwnerThreadId && onSelectThread && (
              <button
                type="button"
                className="lb-thread-context-btn is-link"
                onClick={() => onSelectThread(activeTabOwnerThreadId)}
              >
                Open thread →
              </button>
            )}
          </div>
        </div>
      )}

      {/* Amber "You're in control" Banner (right below OmniBar when human has control) */}
      {isHumanInControl && (
        <div className="lb-handoff-banner" role="status">
          <div className="lb-handoff-top">
            <div className="lb-handoff-info">
              <span className="lb-handoff-title">
                <span className="lb-dot warn" />
                <span>You&apos;re in control</span>
              </span>
              {isOtherThreadHandoff && handoffThreadTitle && (
                <span className="lb-handoff-reason">
                  (requested by <strong>{handoffThreadTitle}</strong>)
                </span>
              )}
              {handoffReason && (
                <span className="lb-handoff-reason">— {handoffReason}</span>
              )}
            </div>
            {isOtherThreadHandoff && handoffOwnerThreadId && onSelectThread && (
              <button
                type="button"
                className="lb-thread-context-btn is-link"
                onClick={() => onSelectThread(handoffOwnerThreadId)}
              >
                Go to thread →
              </button>
            )}
          </div>
          <form className="lb-handoff-form" onSubmit={(e) => onHandBackSubmit(e)}>
            <input
              type="text"
              className="lb-handoff-input"
              value={handoffNote}
              onChange={(e) => onHandoffNoteChange(e.target.value)}
              placeholder="Optional note for Jarvis…"
              aria-label="Optional note for Jarvis when handing back control"
            />
            <button
              type="submit"
              className="lb-handback-btn"
              disabled={controlBusy}
            >
              {controlBusy ? "Handing back…" : "Hand Back to Jarvis"}
            </button>
          </form>
        </div>
      )}

      {error && (
        <div className="lb-error-strip">
          <span>{error}</span>
          <div className="lb-error-actions">
            {running && activeTabId && (
              <button
                type="button"
                className="lb-thread-context-btn"
                onClick={onManualReconnect}
              >
                Reconnect
              </button>
            )}
            <button
              type="button"
              className="lb-error-dismiss"
              aria-label="Dismiss error"
              onClick={onDismissError}
            >
              ×
            </button>
          </div>
        </div>
      )}
    </>
  );
};
