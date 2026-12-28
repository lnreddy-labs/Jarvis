import React from "react";
import { browserActions } from "../../state/browserStore";
import type {
  McpIntegration,
  ThreadAgentMode,
  ThreadPermissionMode,
} from "../../types/jarvis";
import { GlobeIcon } from "./BrowserEvidence";
import type { BrowserHeaderState, PlusMenuView } from "./types";
import {
  AGENT_MODE_OPTIONS,
  MAX_ATTACHMENTS,
  PERMISSION_MODE_OPTIONS,
} from "./utils";

export interface ComposerPlusMenuProps {
  open: boolean;
  plusView: PlusMenuView;
  onToggleOpen: () => void;
  onSetPlusView: (view: PlusMenuView) => void;
  onClose: () => void;
  hasComposerCustomizations: boolean;
  hasWarnComposerCustomizations: boolean;
  isBusy: boolean;
  pendingAttachmentsCount: number;
  onTriggerFilePicker: () => void;
  enabledMcpCount: number;
  enabledMcpSet: Set<string>;
  integrations: McpIntegration[];
  harnessLabel: string;
  harnessToolsCount: number;
  dryRunMode: boolean;
  onToggleDryRun: () => void;
  agentMode: ThreadAgentMode;
  onChangeAgentMode: (mode: ThreadAgentMode) => Promise<void>;
  permissionMode: ThreadPermissionMode;
  onChangePermissionMode: (mode: ThreadPermissionMode) => Promise<void>;
  onToggleMcpServer: (serverId: string) => Promise<void>;
  canUpdateThread: boolean;
  savingWorkspace: boolean;
  browserHeader: BrowserHeaderState;
  swarmMode: boolean;
  onToggleSwarmMode: () => void;
  onPromoteToMission?: () => void;
  messagesCount: number;
}

export const ComposerPlusMenu: React.FC<ComposerPlusMenuProps> = ({
  open,
  plusView,
  onToggleOpen,
  onSetPlusView,
  onClose,
  hasComposerCustomizations,
  hasWarnComposerCustomizations,
  isBusy,
  pendingAttachmentsCount,
  onTriggerFilePicker,
  enabledMcpCount,
  enabledMcpSet,
  integrations,
  harnessLabel,
  harnessToolsCount,
  dryRunMode,
  onToggleDryRun,
  agentMode,
  onChangeAgentMode,
  permissionMode,
  onChangePermissionMode,
  onToggleMcpServer,
  canUpdateThread,
  savingWorkspace,
  browserHeader,
  swarmMode,
  onToggleSwarmMode,
  onPromoteToMission,
  messagesCount,
}) => {
  const currentModeMeta =
    AGENT_MODE_OPTIONS.find((o) => o.value === agentMode) ?? AGENT_MODE_OPTIONS[0];
  const currentPermMeta =
    PERMISSION_MODE_OPTIONS.find((o) => o.value === permissionMode) ??
    PERMISSION_MODE_OPTIONS[0];

  return (
    <div className="mc-pop-wrap">
      <button
        type="button"
        className={`calm-plus-btn ${open ? "open" : ""}`}
        aria-label="Attachments, tools, and session options"
        aria-haspopup="menu"
        aria-expanded={open}
        title="Attach, tools, mode, permissions & swarm"
        onClick={onToggleOpen}
      >
        <svg
          width="16"
          height="16"
          viewBox="0 0 24 24"
          fill="none"
          stroke="currentColor"
          strokeWidth="2.1"
          strokeLinecap="round"
          strokeLinejoin="round"
          aria-hidden="true"
        >
          <line x1="12" y1="5" x2="12" y2="19" />
          <line x1="5" y1="12" x2="19" y2="12" />
        </svg>
        {hasComposerCustomizations && (
          <span
            className={`calm-plus-dot ${hasWarnComposerCustomizations ? "is-warn" : ""}`}
            aria-hidden="true"
          />
        )}
      </button>

      {open && (
        <div
          className="calm-plus-popover"
          role="menu"
          aria-label="Composer options"
        >
          {plusView === "root" && (
            <>
              <button
                type="button"
                role="menuitem"
                className="calm-menu-item"
                disabled={isBusy || pendingAttachmentsCount >= MAX_ATTACHMENTS}
                onClick={() => {
                  onClose();
                  onTriggerFilePicker();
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
                      <path d="M21.44 11.05l-9.19 9.19a6 6 0 0 1-8.49-8.49l9.19-9.19a4 4 0 0 1 5.66 5.66l-9.2 9.19a2 2 0 0 1-2.83-2.83l8.49-8.48" />
                    </svg>
                  </span>
                  <span>Attach files or images</span>
                </span>
                {pendingAttachmentsCount > 0 && (
                  <span className="calm-menu-item-right">
                    <span className="calm-menu-value is-accent">
                      {pendingAttachmentsCount} queued
                    </span>
                  </span>
                )}
              </button>

              <div className="calm-menu-sep" role="separator" />

              <button
                type="button"
                role="menuitem"
                className="calm-menu-item"
                onClick={() => onSetPlusView("tools")}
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
                      <rect x="3" y="3" width="7" height="7" rx="1" />
                      <rect x="14" y="3" width="7" height="7" rx="1" />
                      <rect x="14" y="14" width="7" height="7" rx="1" />
                      <rect x="3" y="14" width="7" height="7" rx="1" />
                    </svg>
                  </span>
                  <span>Tools & MCPs</span>
                </span>
                <span className="calm-menu-item-right">
                  <span
                    className={`calm-menu-value ${
                      dryRunMode
                        ? "is-warn"
                        : enabledMcpCount > 0
                          ? "is-accent"
                          : ""
                    }`}
                  >
                    {enabledMcpCount > 0 ? `${enabledMcpCount} active` : "Default"}
                  </span>
                  <span className="calm-menu-chevron" aria-hidden="true">›</span>
                </span>
              </button>

              <button
                type="button"
                role="menuitem"
                className="calm-menu-item"
                disabled={!canUpdateThread || savingWorkspace}
                onClick={() => onSetPlusView("mode")}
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
                      {agentMode === "plan" ? (
                        <>
                          <path d="M9 5H7a2 2 0 0 0-2 2v12a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V7a2 2 0 0 0-2-2h-2" />
                          <rect x="9" y="3" width="6" height="4" rx="1" />
                        </>
                      ) : agentMode === "autopilot" ? (
                        <polygon points="13 2 3 14 12 14 11 22 21 10 12 10 13 2" />
                      ) : (
                        <path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z" />
                      )}
                    </svg>
                  </span>
                  <span>Mode</span>
                </span>
                <span className="calm-menu-item-right">
                  <span
                    className={`calm-menu-value ${
                      agentMode === "autopilot"
                        ? "is-warn"
                        : agentMode !== "interactive"
                          ? "is-accent"
                          : ""
                    }`}
                  >
                    {currentModeMeta.label}
                  </span>
                  <span className="calm-menu-chevron" aria-hidden="true">›</span>
                </span>
              </button>

              <button
                type="button"
                role="menuitem"
                className="calm-menu-item"
                disabled={!canUpdateThread || savingWorkspace}
                onClick={() => onSetPlusView("permissions")}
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
                      <path d="M12 22s8-4 8-10V5l-8-3-8 3v7c0 6 8 10 8 10z" />
                    </svg>
                  </span>
                  <span>Permissions</span>
                </span>
                <span className="calm-menu-item-right">
                  <span
                    className={`calm-menu-value ${
                      permissionMode === "allow-all"
                        ? "is-warn"
                        : permissionMode !== "manual"
                          ? "is-accent"
                          : ""
                    }`}
                  >
                    {currentPermMeta.label}
                  </span>
                  <span className="calm-menu-chevron" aria-hidden="true">›</span>
                </span>
              </button>

              <div className="calm-menu-sep" role="separator" />

              <button
                type="button"
                role="menuitem"
                className={`calm-menu-item ${browserHeader.stageOpen ? "is-active" : ""}`}
                onClick={() => {
                  onClose();
                  if (browserHeader.needsHumanControl && !browserHeader.stageOpen) {
                    browserActions.openStage({ threadId: browserHeader.threadId });
                  } else {
                    browserActions.toggleStage(browserHeader.threadId);
                  }
                }}
              >
                <span className="calm-menu-item-left">
                  <span className="calm-menu-item-icon" aria-hidden="true">
                    <GlobeIcon size={14} />
                  </span>
                  <span>Live Browser</span>
                </span>
                <span className="calm-menu-item-right">
                  {browserHeader.needsHumanControl ? (
                    <>
                      <span
                        className="calm-menu-status-dot is-warn"
                        aria-hidden="true"
                      />
                      <span className="calm-menu-value is-warn">Needs input</span>
                    </>
                  ) : browserHeader.isAgentBrowsing ? (
                    <>
                      <span
                        className="calm-menu-status-dot is-live"
                        aria-hidden="true"
                      />
                      <span className="calm-menu-value is-live">Live</span>
                    </>
                  ) : browserHeader.stageOpen ? (
                    <span className="calm-menu-check" aria-hidden="true">✓</span>
                  ) : browserHeader.running ? (
                    <>
                      <span
                        className="calm-menu-status-dot is-live"
                        aria-hidden="true"
                      />
                      <span className="calm-menu-value">Running</span>
                    </>
                  ) : null}
                </span>
              </button>

              <button
                type="button"
                role="menuitemcheckbox"
                aria-checked={swarmMode}
                className={`calm-menu-item ${swarmMode ? "is-active" : ""}`}
                disabled={isBusy}
                onClick={() => {
                  onClose();
                  onToggleSwarmMode();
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
                      <circle cx="12" cy="5" r="2.5" />
                      <circle cx="5" cy="18" r="2.5" />
                      <circle cx="19" cy="18" r="2.5" />
                      <line x1="10.8" y1="7.2" x2="6.2" y2="15.8" />
                      <line x1="13.2" y1="7.2" x2="17.8" y2="15.8" />
                      <line x1="7.5" y1="18" x2="16.5" y2="18" />
                    </svg>
                  </span>
                  <span>Launch Swarm</span>
                </span>
                <span className="calm-menu-item-right">
                  {swarmMode ? (
                    <span className="calm-menu-check" aria-hidden="true">✓</span>
                  ) : (
                    <span className="calm-menu-value">/swarm</span>
                  )}
                </span>
              </button>

              {onPromoteToMission && messagesCount > 0 && (
                <button
                  type="button"
                  role="menuitem"
                  className="calm-menu-item"
                  onClick={() => {
                    onClose();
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
            </>
          )}

          {plusView === "tools" && (
            <>
              <div className="calm-pop-back-head">
                <button
                  type="button"
                  className="calm-pop-back-btn"
                  onClick={() => onSetPlusView("root")}
                >
                  <span aria-hidden="true">←</span>
                  <span>Tools & MCPs</span>
                </button>
                <span className="calm-pop-back-meta">
                  {harnessLabel} · {harnessToolsCount}
                </span>
              </div>

              <div className="calm-pop-scroll">
                {integrations.length > 0 && (
                  <div className="mc-pop-section">
                    <div className="mc-pop-section-label">MCP Servers</div>
                    {integrations.map((server) => {
                      const isEnabled = enabledMcpSet.has(server.id);
                      return (
                        <button
                          key={server.id}
                          type="button"
                          role="menuitemcheckbox"
                          aria-checked={isEnabled}
                          disabled={!canUpdateThread || savingWorkspace}
                          className={`mc-pop-toggle-row ${isEnabled ? "on" : ""}`}
                          onClick={() => void onToggleMcpServer(server.id)}
                        >
                          <div className="mc-pop-toggle-info">
                            <span className="mc-pop-toggle-name">{server.name}</span>
                            {server.description && (
                              <span className="mc-pop-opt-desc truncate">
                                {server.description}
                              </span>
                            )}
                          </div>
                          <span className={`mc-mini-switch ${isEnabled ? "on" : ""}`} />
                        </button>
                      );
                    })}
                  </div>
                )}

                <div className="mc-pop-section">
                  <button
                    type="button"
                    role="menuitemcheckbox"
                    aria-checked={dryRunMode}
                    className={`mc-pop-toggle-row ${dryRunMode ? "on" : ""}`}
                    onClick={onToggleDryRun}
                  >
                    <div className="mc-pop-toggle-info">
                      <span className="mc-pop-toggle-name">Dry run mode</span>
                      <span className="mc-pop-opt-desc">
                        Simulate mutating tools with zero side effects
                      </span>
                    </div>
                    <span className={`mc-mini-switch ${dryRunMode ? "on" : ""}`} />
                  </button>
                </div>
              </div>
            </>
          )}

          {plusView === "mode" && (
            <>
              <div className="calm-pop-back-head">
                <button
                  type="button"
                  className="calm-pop-back-btn"
                  onClick={() => onSetPlusView("root")}
                >
                  <span aria-hidden="true">←</span>
                  <span>Agent mode</span>
                </button>
              </div>

              {AGENT_MODE_OPTIONS.map((opt) => (
                <button
                  key={opt.value}
                  type="button"
                  role="menuitemradio"
                  aria-checked={agentMode === opt.value}
                  className={`mc-pop-option ${agentMode === opt.value ? "selected" : ""}`}
                  onClick={() => void onChangeAgentMode(opt.value)}
                >
                  <div className="mc-pop-opt-head">
                    <span>{opt.label}</span>
                    {agentMode === opt.value && <span className="mc-check">✓</span>}
                  </div>
                  <span className="mc-pop-opt-desc">{opt.desc}</span>
                </button>
              ))}
            </>
          )}

          {plusView === "permissions" && (
            <>
              <div className="calm-pop-back-head">
                <button
                  type="button"
                  className="calm-pop-back-btn"
                  onClick={() => onSetPlusView("root")}
                >
                  <span aria-hidden="true">←</span>
                  <span>Tool permissions</span>
                </button>
              </div>

              {PERMISSION_MODE_OPTIONS.map((opt) => (
                <button
                  key={opt.value}
                  type="button"
                  role="menuitemradio"
                  aria-checked={permissionMode === opt.value}
                  className={`mc-pop-option ${permissionMode === opt.value ? "selected" : ""}`}
                  onClick={() => void onChangePermissionMode(opt.value)}
                >
                  <div className="mc-pop-opt-head">
                    <span>{opt.label}</span>
                    {permissionMode === opt.value && <span className="mc-check">✓</span>}
                  </div>
                  <span className="mc-pop-opt-desc">{opt.desc}</span>
                </button>
              ))}
            </>
          )}
        </div>
      )}
    </div>
  );
};
