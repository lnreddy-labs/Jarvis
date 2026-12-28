import React from "react";
import { SwarmBoardFeed } from "./swarm/SwarmBoardFeed";
import { AddWorkerModal, LaunchSwarmModal } from "./swarm/SwarmCreationModals";
import { SwarmGraphStage } from "./swarm/SwarmGraphStage";
import { SwarmApprovalsBanner, SwarmRosterRail, SwarmRosterStrip } from "./swarm/SwarmRoster";
import { SwarmThreadStage } from "./swarm/SwarmThreadStage";
import { SwarmEmptyState, SwarmToolbar } from "./swarm/SwarmToolbar";
import type { SwarmBoardProps } from "./swarm/types";
import { useSwarmBoardController } from "./swarm/useSwarmBoardController";
import { WorktreeDiffModal } from "./swarm/WorktreeDiffModal";
import "./SwarmBoard.css";

export {
  AssistantHexBadge,
  CollapsiblePromptBubble,
  ThreadThinkingBlock,
} from "./swarm/SwarmPrimitives";
export type { SwarmBoardProps } from "./swarm/types";

export const SwarmBoard: React.FC<SwarmBoardProps> = ({
  agents,
  availableModels = [],
  defaultWorkingDirectory = "",
  swarmRevision = 0,
  initialSwarmId = null,
  selectionNonce = 0,
  embedded = false,
  lockedSwarmId = null,
  onOpenThread,
  onSwarmsLoaded,
  approvals = [],
  onDecideApproval,
  onOpenApprovals,
}) => {
  const ctrl = useSwarmBoardController({
    agents,
    swarmRevision,
    initialSwarmId,
    selectionNonce,
    embedded,
    lockedSwarmId,
    onSwarmsLoaded,
    approvals,
    onDecideApproval,
  });

  const { activeSwarm, activeStageThread } = ctrl;

  return (
    <div className={`swarm-board ${ctrl.isEmbedded ? "is-embedded" : ""}`}>
      {/* Toolbar: Standalone selector + actions OR quiet single-line embedded status bar */}
      <SwarmToolbar
        isEmbedded={ctrl.isEmbedded}
        swarms={ctrl.swarms}
        selectedSwarmId={ctrl.selectedSwarmId}
        activeSwarm={activeSwarm}
        activeSwarmNormStatus={ctrl.activeSwarmNormStatus}
        kpis={ctrl.kpis}
        hasActiveOrBlockedWorker={ctrl.hasActiveOrBlockedWorker}
        stoppingSwarm={ctrl.stoppingSwarm}
        updatingStatus={ctrl.updatingStatus}
        loadingDetail={ctrl.loadingDetail}
        confirmDelete={ctrl.confirmDelete}
        deleting={ctrl.deleting}
        onSelectSwarm={ctrl.handleSelectSwarm}
        onOpenLaunchModal={ctrl.handleOpenLaunchModal}
        onStopSwarm={() => void ctrl.handleStopSwarm()}
        onUpdateSwarmStatus={(nextStatus) => void ctrl.handleUpdateSwarmStatus(nextStatus)}
        onRefreshSwarm={(swarmId) => void ctrl.refreshActiveSwarm(swarmId, false)}
        onRequestDelete={() => ctrl.setConfirmDelete(true)}
        onConfirmDelete={() => void ctrl.handleDeleteSwarm()}
        onCancelDelete={() => ctrl.setConfirmDelete(false)}
      />

      {ctrl.error && (
        <div className="swarm-error-banner" role="alert">
          <span>{ctrl.error}</span>
          <button type="button" className="btn-ghost btn-xs" onClick={() => ctrl.setError(null)}>
            Dismiss
          </button>
        </div>
      )}

      {/* Main Content: Loading, Empty Hero, or Mission Control Stage */}
      {ctrl.isLoading || !activeSwarm ? (
        <SwarmEmptyState
          isLoading={ctrl.isLoading}
          isEmbedded={ctrl.isEmbedded}
          onOpenLaunchModal={ctrl.handleOpenLaunchModal}
        />
      ) : (
        <div className={`swarm-layout ${ctrl.isEmbedded ? "is-embedded" : ""}`}>
          {/* Standalone Left Rail (hidden when embedded inside Missions to keep 2 clean panes) */}
          {!ctrl.isEmbedded && (
            <SwarmRosterRail
              activeSwarm={activeSwarm}
              activeSwarmNormStatus={ctrl.activeSwarmNormStatus}
              folderBasename={ctrl.folderBasename}
              goalExpanded={ctrl.goalExpanded}
              stageView={ctrl.stageView}
              kpis={ctrl.kpis}
              pendingApprovalThreadIds={ctrl.pendingApprovalThreadIds}
              removingWorkerId={ctrl.removingWorkerId}
              onToggleGoalExpanded={() => ctrl.setGoalExpanded((prev) => !prev)}
              onSelectStageView={ctrl.setStageView}
              onOpenThread={onOpenThread}
              onOpenAddWorker={() => {
                ctrl.setError(null);
                ctrl.setAddWorkerOpen(true);
              }}
              onRemoveWorker={(worker) => void ctrl.handleRemoveWorker(worker)}
            />
          )}

          {/* WIDE MAIN STAGE: 100% width in embedded mode, Mode A = Shared Board, Mode B = Graph, Mode C = Thread */}
          <section className="swarm-stage" aria-label="Swarm Main Stage">
            {/* Compact Horizontal Roster Strip (replaces nested left sidebar in embedded mode) */}
            {ctrl.isEmbedded && (
              <SwarmRosterStrip
                activeSwarm={activeSwarm}
                activeSwarmNormStatus={ctrl.activeSwarmNormStatus}
                stageView={ctrl.stageView}
                kpis={ctrl.kpis}
                pendingApprovalThreadIds={ctrl.pendingApprovalThreadIds}
                onSelectStageView={ctrl.setStageView}
                onOpenAddWorker={() => {
                  ctrl.setError(null);
                  ctrl.setAddWorkerOpen(true);
                }}
              />
            )}

            <SwarmApprovalsBanner
              pendingApprovals={ctrl.swarmPendingApprovals}
              rosterNameByThreadId={ctrl.rosterNameByThreadId}
              decidingApprovalId={ctrl.decidingApprovalId}
              onMentionClick={ctrl.handleMentionClick}
              onOpenApprovals={onOpenApprovals}
              onDecideApproval={(approval, payload) =>
                void ctrl.handleSwarmApprovalDecision(approval, payload)
              }
            />

            {ctrl.toastMessage && (
              <div className="swarm-inline-toast" role="status" aria-live="polite">
                <span className="swarm-inline-toast-dot" aria-hidden="true" />
                <span>{ctrl.toastMessage}</span>
                <button
                  type="button"
                  className="swarm-inline-toast-close"
                  onClick={() => ctrl.setToastMessage(null)}
                  aria-label="Dismiss notification"
                >
                  ✕
                </button>
              </div>
            )}

            {ctrl.stageView.kind === "graph" ? (
              <SwarmGraphStage
                activeSwarm={activeSwarm}
                messages={ctrl.messages}
                isEmbedded={ctrl.isEmbedded}
                loadingDetail={ctrl.loadingDetail}
                onSelectStageView={ctrl.setStageView}
                onMentionClick={ctrl.handleMentionClick}
                onRefreshSwarm={(swarmId) => void ctrl.refreshActiveSwarm(swarmId, false)}
              />
            ) : ctrl.stageView.kind === "board" || !activeStageThread ? (
              <SwarmBoardFeed
                activeSwarm={activeSwarm}
                messages={ctrl.messages}
                isEmbedded={ctrl.isEmbedded}
                loadingDetail={ctrl.loadingDetail}
                hasOlderMessages={ctrl.hasOlderMessages}
                loadingOlderMessages={ctrl.loadingOlderMessages}
                composerText={ctrl.composerText}
                sendingMsg={ctrl.sendingMsg}
                composerRef={ctrl.composerRef}
                onComposerTextChange={ctrl.setComposerText}
                onInsertMention={ctrl.insertMentionIntoComposer}
                onPostSteerMessage={ctrl.handlePostSteerMessage}
                onMentionClick={ctrl.handleMentionClick}
                onRefreshSwarm={(swarmId) => void ctrl.refreshActiveSwarm(swarmId, false)}
                onLoadOlderMessages={ctrl.handleLoadOlderMessages}
              />
            ) : (
              <SwarmThreadStage
                activeSwarm={activeSwarm}
                activeStageThread={activeStageThread}
                availableModels={availableModels}
                threadMessages={ctrl.threadMessages}
                threadLoading={ctrl.threadLoading}
                threadSteerText={ctrl.threadSteerText}
                sendingThreadSteer={ctrl.sendingThreadSteer}
                switchingModelWorkerId={ctrl.switchingModelWorkerId}
                retryingWorkerId={ctrl.retryingWorkerId}
                stoppingWorkerId={ctrl.stoppingWorkerId}
                onBackToBoard={() => ctrl.setStageView({ kind: "board" })}
                onSwitchWorkerModel={(worker, nextModel) =>
                  void ctrl.handleSwitchWorkerModel(worker, nextModel)
                }
                onOpenDiffModal={(worker) => ctrl.setDiffModalWorker(worker)}
                onRetryWorker={(worker) => void ctrl.handleRetryWorker(worker)}
                onStopWorker={(worker) => void ctrl.handleStopWorker(worker)}
                onRefreshThread={() => {
                  void ctrl.refreshActiveSwarm(activeSwarm.id, true);
                  if (activeStageThread.threadId) {
                    void ctrl.refreshThreadMessages(activeStageThread.threadId, false);
                  }
                }}
                onOpenThread={onOpenThread}
                onThreadSteerTextChange={ctrl.setThreadSteerText}
                onQuickSteerSubmit={(e) => void ctrl.handleQuickSteerActiveTarget(e)}
              />
            )}
          </section>
        </div>
      )}

      {/* Worktree Diff & Merge Modal */}
      {ctrl.diffModalWorker && activeSwarm && (
        <WorktreeDiffModal
          key={ctrl.diffModalWorker.id}
          swarmId={activeSwarm.id}
          worker={ctrl.diffModalWorker}
          onClose={() => ctrl.setDiffModalWorker(null)}
          onAfterMergeAttempt={(swarmId) => void ctrl.refreshActiveSwarm(swarmId, true)}
          onShowToast={ctrl.showToast}
          onAskResolveConflicts={ctrl.handleAskResolveConflicts}
        />
      )}

      {/* Compact Recruit Worker Modal */}
      {ctrl.addWorkerOpen && activeSwarm && (
        <AddWorkerModal
          activeSwarm={activeSwarm}
          agentOptions={ctrl.agentOptions}
          availableModels={availableModels}
          onClose={() => ctrl.setAddWorkerOpen(false)}
          onError={ctrl.setError}
          onWorkerAdded={ctrl.handleWorkerAdded}
        />
      )}

      {/* Launch New Swarm Modal */}
      {ctrl.launchModal.open && (
        <LaunchSwarmModal
          key={ctrl.launchModal.nonce}
          initialPreset={ctrl.launchModal.preset}
          defaultWorkingDirectory={defaultWorkingDirectory}
          agentOptions={ctrl.agentOptions}
          availableModels={availableModels}
          onClose={ctrl.handleCloseLaunchModal}
          onError={ctrl.setError}
          onSwarmCreated={ctrl.handleSwarmCreated}
        />
      )}
    </div>
  );
};
