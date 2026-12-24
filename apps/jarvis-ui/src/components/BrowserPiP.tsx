import React from "react";
import { browserActions, useBrowserStore } from "../state/browserStore";
import { useNavigationStore } from "../state/navigationStore";
import "./BrowserStage.css";

export const BrowserPiP: React.FC = () => {
  const activeSurface = useNavigationStore((s) => s.activeSurface);
  const {
    stageOpen,
    pipDismissed,
    isAgentBrowsing,
    needsHumanControl,
    activeDomain,
    liveActionLabel,
    liveActionAgent,
    handoffReason,
  } = useBrowserStore();

  const visible =
    activeSurface !== "chat" &&
    !stageOpen &&
    !pipDismissed &&
    (isAgentBrowsing || needsHumanControl);

  if (!visible) return null;

  const isHandoff = needsHumanControl;
  const heading = activeDomain || "Live Browser";
  const caption = isHandoff
    ? handoffReason || "Waiting for your input in the browser"
    : liveActionLabel || `${liveActionAgent || "Jarvis"} is browsing…`;

  const handlePrimaryAction = () => {
    if (isHandoff) {
      browserActions.openStage();
    } else {
      browserActions.openStage();
    }
  };

  return (
    <div
      className={`browser-pip ${isHandoff ? "is-handoff" : "is-live"}`}
      role="status"
      aria-live={isHandoff ? "assertive" : "polite"}
      aria-label={isHandoff ? "Browser input needed" : "Jarvis live browser activity"}
    >
      <div className="browser-pip-indicator" aria-hidden="true">
        <span className={`browser-pip-dot ${isHandoff ? "amber" : "green"}`} />
      </div>

      <div className="browser-pip-copy">
        <div className="browser-pip-title-row">
          <span className="browser-pip-domain truncate">{heading}</span>
          <span className={`browser-pip-tag ${isHandoff ? "amber" : "green"}`}>
            {isHandoff ? "Input needed" : "Live"}
          </span>
        </div>
        <div className="browser-pip-caption truncate" title={caption}>
          {caption}
        </div>
      </div>

      <div className="browser-pip-actions">
        <button
          type="button"
          className={`browser-pip-cta ${isHandoff ? "is-amber" : ""}`}
          onClick={handlePrimaryAction}
        >
          {isHandoff ? "Take Control" : "Watch"}
        </button>
        <button
          type="button"
          className="browser-pip-dismiss"
          title="Dismiss preview"
          aria-label="Dismiss browser preview"
          onClick={browserActions.dismissPiP}
        >
          ×
        </button>
      </div>
    </div>
  );
};
