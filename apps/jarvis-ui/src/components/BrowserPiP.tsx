import React, { useMemo } from "react";
import {
  browserActions,
  selectBackgroundBrowserPiP,
  useBrowserStore,
} from "../state/browserStore";
import { chatActions, useChatStore } from "../state/chatStore";
import { useNavigationStore } from "../state/navigationStore";
import "./BrowserStage.css";

export const BrowserPiP: React.FC = () => {
  const activeSurface = useNavigationStore((s) => s.activeSurface);
  const rightPanelByThread = useNavigationStore((s) => s.rightPanelByThread);
  const rightPanelTab = useNavigationStore((s) => s.rightPanelTab);
  const browser = useBrowserStore();
  const { threads, selectedThreadId } = useChatStore();

  const pip = useMemo(
    () =>
      selectBackgroundBrowserPiP(
        browser,
        { activeSurface, rightPanelByThread, rightPanelTab },
        selectedThreadId
      ),
    [browser, activeSurface, rightPanelByThread, rightPanelTab, selectedThreadId]
  );

  const targetThread = useMemo(
    () =>
      pip.targetThreadId
        ? threads.find((t) => t.id === pip.targetThreadId) ?? null
        : null,
    [threads, pip.targetThreadId]
  );

  if (!pip.visible) return null;

  const heading = pip.activeDomain || "Live Browser";
  const threadLabel = targetThread?.title?.trim() || null;

  const handlePrimaryAction = () => {
    if (pip.targetThreadId) {
      chatActions.selectThread(pip.targetThreadId, true);
      browserActions.openStage({
        threadId: pip.targetThreadId,
        tabId: pip.targetTabId,
        navigateToChat: true,
      });
    } else {
      browserActions.openStage({ navigateToChat: true });
    }
  };

  return (
    <div
      className={`browser-pip ${pip.isHandoff ? "is-handoff" : "is-live"}`}
      role="status"
      aria-live={pip.isHandoff ? "assertive" : "polite"}
      aria-label={pip.isHandoff ? "Browser input needed" : "Jarvis live browser activity"}
    >
      <div className="browser-pip-indicator" aria-hidden="true">
        <span className={`browser-pip-dot ${pip.isHandoff ? "amber" : "green"}`} />
      </div>

      <div className="browser-pip-copy">
        <div className="browser-pip-title-row">
          <span className="browser-pip-domain truncate">{heading}</span>
          <span className={`browser-pip-tag ${pip.isHandoff ? "amber" : "green"}`}>
            {pip.isHandoff ? "Input needed" : "Live"}
          </span>
        </div>
        <div
          className="browser-pip-caption truncate"
          title={threadLabel ? `${threadLabel} · ${pip.caption}` : pip.caption}
        >
          {threadLabel ? (
            <>
              <span className="browser-pip-thread">{threadLabel}</span>
              <span className="browser-pip-sep"> · </span>
              <span>{pip.caption}</span>
            </>
          ) : (
            pip.caption
          )}
        </div>
      </div>

      <div className="browser-pip-actions">
        <button
          type="button"
          className={`browser-pip-cta ${pip.isHandoff ? "is-amber" : ""}`}
          onClick={handlePrimaryAction}
        >
          {pip.isHandoff ? "Take Control" : "Watch"}
        </button>
        <button
          type="button"
          className="browser-pip-dismiss"
          title="Dismiss preview"
          aria-label="Dismiss browser preview"
          onClick={() => browserActions.dismissPiP(pip.pipKey)}
        >
          ×
        </button>
      </div>
    </div>
  );
};
