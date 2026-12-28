import React, { Suspense, lazy, useRef } from "react";
import { ACCEPT_ATTRIBUTE, type ComposerAttachment } from "../../lib/attachments";
import type { VoiceStatusResponse } from "../../lib/voice";
import { browserActions } from "../../state/browserStore";
import type {
  AgentSummary,
  ApprovalRecord,
  McpIntegration,
  ProvidersStatusResponse,
  RunRecord,
  ThreadAgentMode,
  ThreadPermissionMode,
  ThreadRecord,
  ThreadUsageResponse,
} from "../../types/jarvis";
import { AttachmentChips } from "../AttachmentChips";
import { ProviderSwitcher } from "../ProviderSwitcher";
import { ThreadUsagePill } from "../ThreadUsagePill";
import {
  WorkspaceMentionPopover,
  type AtMentionMatch,
  type WorkspaceMentionSelection,
} from "../WorkspaceMentionPopover";

const VoiceModeOverlay = lazy(() =>
  import("../VoiceModeOverlay").then((m) => ({ default: m.VoiceModeOverlay }))
);
import { ComposerPlusMenu } from "./ComposerPlusMenu";
import type {
  BrowserHeaderState,
  ComposerPopover,
  PlusMenuView,
  QueuedDraft,
} from "./types";

export interface ChatComposerProps {
  thread: ThreadRecord;
  isSecondaryPane: boolean;
  browserHeader: BrowserHeaderState;
  voiceModeActive: boolean;
  onToggleVoiceMode: () => void;
  onCloseVoiceMode: () => void;
  voiceStatus: VoiceStatusResponse | null;
  onVoiceSendMessage: (spokenText: string) => Promise<void>;
  onDictationTranscript: (spokenText: string) => void;
  streamingText: string | null;
  latestAssistantMessage: { id: string; content: string } | null;
  pendingApproval: ApprovalRecord | null;
  onVoiceApprovalDecision: (approvalId: string, approved: boolean) => Promise<void>;
  onCancelRun?: (runId: string, threadId?: string) => Promise<void>;
  onPromoteToMission?: () => void;
  currentQueue: QueuedDraft[];
  streamingDisplayName: string;
  assistantDisplayName: string;
  onEditQueuedDraft: (itemId: string) => void;
  onRemoveQueuedDraft: (itemId: string) => void;
  onSubmit: (e: React.FormEvent) => Promise<void>;
  mentionMatch: AtMentionMatch | null;
  onCloseMention: () => void;
  effectiveWorkingDir: string;
  agents: AgentSummary[];
  onSelectWorkspaceMention: (selection: WorkspaceMentionSelection) => void;
  selectedTargetAgent: AgentSummary | null;
  onClearSelectedTargetAgent: () => void;
  swarmMode: boolean;
  onClearSwarmMode: () => void;
  onToggleSwarmMode: () => void;
  dryRunMode: boolean;
  onClearDryRunMode: () => void;
  onToggleDryRun: () => void;
  pendingAttachments: ComposerAttachment[];
  onRemovePendingAttachment: (id: string) => void;
  attachmentError: string | null;
  onClearAttachmentError: () => void;
  hasUploadingAttachments: boolean;
  onFileChange: (e: React.ChangeEvent<HTMLInputElement>) => Promise<void>;
  draft: string;
  onDraftChange: (value: string, selectionStart: number | null) => void;
  onSyncMentionState: (value: string, cursorPos: number | null) => void;
  onKeyDown: (e: React.KeyboardEvent<HTMLTextAreaElement>) => void;
  onPaste: (e: React.ClipboardEvent<HTMLTextAreaElement>) => Promise<void>;
  textareaRef: React.RefObject<HTMLTextAreaElement>;
  composerControlsRef: React.RefObject<HTMLDivElement>;
  openPopover: ComposerPopover;
  plusView: PlusMenuView;
  onTogglePlusPopover: () => void;
  onToggleUsagePopover: () => void;
  onSetPlusView: (view: PlusMenuView) => void;
  onClosePopover: () => void;
  hasComposerCustomizations: boolean;
  hasWarnComposerCustomizations: boolean;
  isBusy: boolean;
  sending: boolean;
  activeRun: RunRecord | null;
  cancelling: boolean;
  stopArmed: boolean;
  enabledMcpCount: number;
  enabledMcpSet: Set<string>;
  integrations: McpIntegration[];
  harnessLabel: string;
  harnessToolsCount: number;
  agentMode: ThreadAgentMode;
  onChangeAgentMode: (mode: ThreadAgentMode) => Promise<void>;
  permissionMode: ThreadPermissionMode;
  onChangePermissionMode: (mode: ThreadPermissionMode) => Promise<void>;
  onToggleMcpServer: (serverId: string) => Promise<void>;
  canUpdateThread: boolean;
  savingWorkspace: boolean;
  messagesCount: number;
  connected: boolean;
  providerName: string;
  providersStatus: ProvidersStatusResponse | null;
  switchingProvider: boolean;
  refreshingProviders: boolean;
  onSelectProvider?: (provider: string, model?: string) => Promise<void>;
  onRefreshProviders?: () => Promise<void>;
  threadUsage: ThreadUsageResponse | null;
}

export const ChatComposer: React.FC<ChatComposerProps> = ({
  thread,
  isSecondaryPane,
  browserHeader,
  voiceModeActive,
  onToggleVoiceMode,
  onCloseVoiceMode,
  voiceStatus,
  onVoiceSendMessage,
  onDictationTranscript,
  streamingText,
  latestAssistantMessage,
  pendingApproval,
  onVoiceApprovalDecision,
  onCancelRun,
  onPromoteToMission,
  currentQueue,
  streamingDisplayName,
  assistantDisplayName,
  onEditQueuedDraft,
  onRemoveQueuedDraft,
  onSubmit,
  mentionMatch,
  onCloseMention,
  effectiveWorkingDir,
  agents,
  onSelectWorkspaceMention,
  selectedTargetAgent,
  onClearSelectedTargetAgent,
  swarmMode,
  onClearSwarmMode,
  onToggleSwarmMode,
  dryRunMode,
  onClearDryRunMode,
  onToggleDryRun,
  pendingAttachments,
  onRemovePendingAttachment,
  attachmentError,
  onClearAttachmentError,
  hasUploadingAttachments,
  onFileChange,
  draft,
  onDraftChange,
  onSyncMentionState,
  onKeyDown,
  onPaste,
  textareaRef,
  composerControlsRef,
  openPopover,
  plusView,
  onTogglePlusPopover,
  onToggleUsagePopover,
  onSetPlusView,
  onClosePopover,
  hasComposerCustomizations,
  hasWarnComposerCustomizations,
  isBusy,
  sending,
  activeRun,
  cancelling,
  stopArmed,
  enabledMcpCount,
  enabledMcpSet,
  integrations,
  harnessLabel,
  harnessToolsCount,
  agentMode,
  onChangeAgentMode,
  permissionMode,
  onChangePermissionMode,
  onToggleMcpServer,
  canUpdateThread,
  savingWorkspace,
  messagesCount,
  connected,
  providerName,
  providersStatus,
  switchingProvider,
  refreshingProviders,
  onSelectProvider,
  onRefreshProviders,
  threadUsage,
}) => {
  const fileInputRef = useRef<HTMLInputElement>(null);

  return (
    <div className="composer-dock mc-composer-dock">
      {!isSecondaryPane && browserHeader.needsHumanControl && !browserHeader.stageOpen && (
        <div className="calm-browser-handoff-dock" role="status">
          <span className="calm-browser-dot is-amber" aria-hidden="true" />
          <span className="calm-browser-handoff-dock-text truncate">
            {browserHeader.handoffReason ||
              "Jarvis is waiting for you in the integrated browser"}
          </span>
          <button
            type="button"
            className="calm-browser-handoff-dock-btn is-primary"
            onClick={() => browserActions.openStage({ threadId: browserHeader.threadId })}
          >
            Open Live Browser
          </button>
          <button
            type="button"
            className="calm-browser-handoff-dock-btn"
            onClick={() => void browserActions.handBack()}
          >
            Hand Back
          </button>
        </div>
      )}
      {voiceModeActive && (
        <div style={{ width: "100%", maxWidth: "780px", margin: "0 auto" }}>
          <Suspense fallback={null}>
            <VoiceModeOverlay
              active={voiceModeActive}
              threadId={thread.id}
              onClose={onCloseVoiceMode}
              onSendMessage={onVoiceSendMessage}
              onInsertDraft={onDictationTranscript}
              isBusy={isBusy}
              streamingText={streamingText}
              lastAssistantMessage={latestAssistantMessage}
              pendingApproval={pendingApproval}
              onDecideApproval={onVoiceApprovalDecision}
              onCancelRun={
                onCancelRun
                  ? () => onCancelRun(activeRun?.id ?? "", thread.id)
                  : undefined
              }
              onPromoteToMission={
                onPromoteToMission
                  ? async () => {
                      onPromoteToMission();
                    }
                  : undefined
              }
              voiceStatus={voiceStatus}
            />
          </Suspense>
        </div>
      )}

      {currentQueue.length > 0 && (
        <div
          className="calm-queue-strip"
          aria-live="polite"
          aria-label="Queued follow-up messages"
        >
          <div className="calm-queue-header">
            <span className="calm-queue-dot" aria-hidden="true" />
            <span className="calm-queue-label">
              Queued ({currentQueue.length}) · sends automatically when {streamingDisplayName}{" "}
              finishes
            </span>
          </div>
          <div className="calm-queue-list">
            {currentQueue.map((item) => (
              <div key={item.id} className="calm-queue-item">
                <span className="calm-queue-text" title={item.content}>
                  {item.targetAgentId ? `@${item.targetAgentId} ` : ""}
                  {item.content}
                </span>
                <div className="calm-queue-actions">
                  <button
                    type="button"
                    className="calm-queue-btn"
                    onClick={() => onEditQueuedDraft(item.id)}
                  >
                    Edit
                  </button>
                  <button
                    type="button"
                    className="calm-queue-btn is-remove"
                    aria-label="Remove queued follow-up"
                    title="Remove queued follow-up"
                    onClick={() => onRemoveQueuedDraft(item.id)}
                  >
                    ×
                  </button>
                </div>
              </div>
            ))}
          </div>
        </div>
      )}

      <form
        className="composer-card mc-composer-card calm-composer-card"
        style={{ position: "relative" }}
        onSubmit={onSubmit}
      >
        <WorkspaceMentionPopover
          open={Boolean(mentionMatch && !isBusy)}
          query={mentionMatch?.query ?? ""}
          workingDirectory={effectiveWorkingDir}
          agents={agents}
          onSelect={onSelectWorkspaceMention}
          onClose={onCloseMention}
        />

        {(selectedTargetAgent || swarmMode || dryRunMode) && (
          <div className="mc-target-agent-bar">
            {selectedTargetAgent && (
              <span
                className="mc-target-agent-pill"
                title={
                  selectedTargetAgent.description ||
                  `Next message routes to @${selectedTargetAgent.id}`
                }
              >
                <span className="mc-target-agent-dot" aria-hidden="true" />
                <span className="mc-target-agent-label">Routing to</span>
                <span className="mc-target-agent-handle">@{selectedTargetAgent.id}</span>
                {selectedTargetAgent.name &&
                  selectedTargetAgent.name.trim().toLowerCase() !==
                    selectedTargetAgent.id.trim().toLowerCase() && (
                    <span className="mc-target-agent-name">· {selectedTargetAgent.name}</span>
                  )}
                <button
                  type="button"
                  className="mc-target-agent-clear"
                  title={`Clear @${selectedTargetAgent.id} routing`}
                  aria-label={`Remove routing to @${selectedTargetAgent.id}`}
                  disabled={isBusy}
                  onClick={() => {
                    onClearSelectedTargetAgent();
                    textareaRef.current?.focus();
                  }}
                >
                  ×
                </button>
              </span>
            )}
            {swarmMode && (
              <span
                className="mc-swarm-mode-pill"
                title="Your next prompt will launch a coordinated multi-agent Swarm"
              >
                <span className="mc-swarm-mode-dot" aria-hidden="true" />
                <span className="mc-swarm-mode-label">Swarm Mode</span>
                <span className="mc-swarm-mode-desc">· Splits work across parallel agents</span>
                <button
                  type="button"
                  className="mc-target-agent-clear"
                  title="Turn off Swarm Mode"
                  aria-label="Turn off Swarm Mode"
                  disabled={isBusy}
                  onClick={() => {
                    onClearSwarmMode();
                    textareaRef.current?.focus();
                  }}
                >
                  ×
                </button>
              </span>
            )}
            {dryRunMode && (
              <span
                className="calm-dry-chip"
                title="Dry run enabled — mutating tools are simulated"
              >
                <span>Dry run</span>
                <button
                  type="button"
                  className="mc-target-agent-clear"
                  title="Disable dry run mode"
                  aria-label="Disable dry run mode"
                  onClick={onClearDryRunMode}
                >
                  ×
                </button>
              </span>
            )}
          </div>
        )}

        <AttachmentChips
          attachments={pendingAttachments}
          onRemove={onRemovePendingAttachment}
          error={attachmentError}
          onClearError={onClearAttachmentError}
          disabled={isBusy}
        />

        <textarea
          ref={textareaRef}
          rows={1}
          className="composer-textarea mc-textarea"
          placeholder={
            voiceModeActive
              ? "Voice active — speak or type…"
              : activeRun?.status === "waiting_approval"
                ? "Waiting for approval above — or queue a follow-up…"
                : activeRun?.status === "waiting_input"
                  ? "Waiting for your answer above — or queue a follow-up…"
                  : isBusy
                    ? `Queue a follow-up while ${streamingDisplayName} works…`
                    : swarmMode
                      ? "Describe a goal to launch a Swarm…"
                      : selectedTargetAgent
                        ? `Message @${selectedTargetAgent.id}…`
                        : `Message ${assistantDisplayName}…`
          }
          value={draft}
          onChange={(e) => onDraftChange(e.target.value, e.target.selectionStart)}
          onClick={(e) => {
            const el = e.currentTarget;
            onSyncMentionState(el.value, el.selectionStart);
          }}
          onKeyUp={(e) => {
            if (["ArrowUp", "ArrowDown", "Enter", "Tab", "Escape"].includes(e.key)) return;
            const el = e.currentTarget;
            onSyncMentionState(el.value, el.selectionStart);
          }}
          onKeyDown={onKeyDown}
          onPaste={onPaste}
        />

        <div className="composer-footer calm-composer-footer" ref={composerControlsRef}>
          <div className="calm-controls-left">
            {/* Control #1: Single `+` Popover Trigger */}
            <ComposerPlusMenu
              open={openPopover === "plus"}
              plusView={plusView}
              onToggleOpen={onTogglePlusPopover}
              onSetPlusView={onSetPlusView}
              onClose={onClosePopover}
              hasComposerCustomizations={hasComposerCustomizations}
              hasWarnComposerCustomizations={hasWarnComposerCustomizations}
              isBusy={isBusy}
              pendingAttachmentsCount={pendingAttachments.length}
              onTriggerFilePicker={() => fileInputRef.current?.click()}
              enabledMcpCount={enabledMcpCount}
              enabledMcpSet={enabledMcpSet}
              integrations={integrations}
              harnessLabel={harnessLabel}
              harnessToolsCount={harnessToolsCount}
              dryRunMode={dryRunMode}
              onToggleDryRun={onToggleDryRun}
              agentMode={agentMode}
              onChangeAgentMode={onChangeAgentMode}
              permissionMode={permissionMode}
              onChangePermissionMode={onChangePermissionMode}
              onToggleMcpServer={onToggleMcpServer}
              canUpdateThread={canUpdateThread}
              savingWorkspace={savingWorkspace}
              browserHeader={browserHeader}
              swarmMode={swarmMode}
              onToggleSwarmMode={onToggleSwarmMode}
              onPromoteToMission={onPromoteToMission}
              messagesCount={messagesCount}
            />

            {/* Control #2: Single Compact Model Pill */}
            {onSelectProvider && (
              <ProviderSwitcher
                connected={connected}
                fallbackProviderName={providerName}
                providersStatus={providersStatus}
                switching={switchingProvider}
                refreshing={refreshingProviders}
                placement="up"
                onSelectProvider={onSelectProvider}
                onRefreshProviders={onRefreshProviders}
              />
            )}
          </div>

          <div className="calm-controls-right">
            <ThreadUsagePill
              usage={threadUsage}
              open={openPopover === "usage"}
              onToggle={onToggleUsagePopover}
            />

            <input
              ref={fileInputRef}
              type="file"
              accept={ACCEPT_ATTRIBUTE}
              multiple
              className="sr-only-input"
              onChange={onFileChange}
            />

            {/* Control #3: Single Unified Voice Trigger */}
            <button
              type="button"
              className={`calm-voice-btn ${voiceModeActive ? "active" : ""}`}
              title={
                voiceModeActive
                  ? "Close Voice & Dictation"
                  : "Voice & Dictation (Turn-Based or Live)"
              }
              aria-label={voiceModeActive ? "Close Voice Mode" : "Open Voice Mode"}
              aria-pressed={voiceModeActive}
              onClick={onToggleVoiceMode}
            >
              {voiceModeActive ? (
                <svg
                  width="16"
                  height="16"
                  viewBox="0 0 24 24"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="2"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                  aria-hidden="true"
                >
                  <line x1="4" y1="10" x2="4" y2="14" />
                  <line x1="8" y1="6" x2="8" y2="18" />
                  <line x1="12" y1="3" x2="12" y2="21" />
                  <line x1="16" y1="7" x2="16" y2="17" />
                  <line x1="20" y1="10" x2="20" y2="14" />
                </svg>
              ) : (
                <svg
                  width="16"
                  height="16"
                  viewBox="0 0 24 24"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="1.9"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                  aria-hidden="true"
                >
                  <path d="M12 2a3 3 0 0 0-3 3v7a3 3 0 0 0 6 0V5a3 3 0 0 0-3-3Z" />
                  <path d="M19 10v2a7 7 0 0 1-14 0v-2" />
                  <line x1="12" y1="19" x2="12" y2="22" />
                </svg>
              )}
            </button>

            {/* Control #4: Queue (when typing while busy) + Send / Stop Button */}
            {(activeRun || sending) && onCancelRun ? (
              <>
                {(draft.trim() || pendingAttachments.some((a) => !a.error)) && (
                  <button
                    key="composer-queue-btn"
                    type="submit"
                    className="calm-queue-submit-btn"
                    disabled={hasUploadingAttachments}
                    title="Queue follow-up to send automatically when current run finishes (Enter)"
                    aria-label="Queue follow-up message"
                  >
                    Queue
                  </button>
                )}
                <button
                  key="composer-stop-btn"
                  type="button"
                  className="composer-circle-btn composer-stop-btn"
                  disabled={cancelling || !stopArmed}
                  onClick={() => void onCancelRun(activeRun?.id ?? "", thread.id)}
                  title={cancelling ? "Stopping..." : "Stop active run"}
                  aria-label="Stop active run"
                >
                  <svg width="12" height="12" viewBox="0 0 24 24" fill="currentColor">
                    <rect x="5" y="5" width="14" height="14" rx="2" />
                  </svg>
                </button>
              </>
            ) : (
              <button
                key="composer-send-btn"
                type="submit"
                className={`composer-circle-btn composer-send-btn ${swarmMode ? "is-swarm" : ""}`}
                disabled={
                  isBusy ||
                  hasUploadingAttachments ||
                  (!draft.trim() && pendingAttachments.filter((a) => !a.error).length === 0)
                }
                title={
                  hasUploadingAttachments
                    ? "Waiting for attachment upload to finish…"
                    : swarmMode
                      ? "Launch Swarm"
                      : "Send message (Enter)"
                }
                aria-label={swarmMode ? "Launch Swarm" : "Send message"}
              >
                <svg
                  width="15"
                  height="15"
                  viewBox="0 0 24 24"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="2.4"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                >
                  <line x1="12" y1="19" x2="12" y2="5" />
                  <polyline points="5 12 12 5 19 12" />
                </svg>
              </button>
            )}
          </div>
        </div>
      </form>
    </div>
  );
};
