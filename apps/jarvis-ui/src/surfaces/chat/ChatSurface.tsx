import React, { useMemo, useState } from "react";
import { ThreadChat } from "../../components/ThreadChat";
import { emitToast } from "../../lib/toast";
import { activityActions, isActiveRunStatus, useActivityStore } from "../../state/activityStore";
import { chatActions, useChatStore } from "../../state/chatStore";
import { connectionActions, useConnectionStore } from "../../state/connectionStore";
import {
  findMissionForThread,
  findSwarmForThread,
  isActiveMissionStatus,
  missionsActions,
  useMissionsStore,
} from "../../state/missionsStore";
import { navigationActions, useNavigationStore } from "../../state/navigationStore";
import { selectBudgetsEnabled, useSettingsStore } from "../../state/settingsStore";
import { useWorkforceStore, workforceActions } from "../../state/workforceStore";
import { MissionBudgetMeter, MissionStatusBadge } from "../missions/MissionBudgetMeter";
import { LinkedWorkRail, computeLinkedWorkForThread } from "./LinkedWorkRail";
import { PromoteToMissionModal } from "./PromoteToMissionModal";

export const ChatSurface: React.FC = () => {
  const {
    threads,
    selectedThreadId,
    secondaryThreadId,
    messages,
    secondaryMessages,
    threadUsageById,
    streamingByThread,
    reasoningByThread,
    sendingThreadId,
    cancellingRunId,
  } = useChatStore();

  const {
    isMobile,
    splitMode,
    sidebarOpen,
    inspectorOpen,
    resolvedTheme,
    themePreference,
  } = useNavigationStore();

  const {
    connected,
    providerName,
    providersStatus,
    switchingProvider,
    refreshingProviders,
    harnessStatus,
    voiceRevision,
  } = useConnectionStore();

  const { agents, integrations, preferredName } = useWorkforceStore();
  const { approvals, clarifications, runs, a2aTasks, events, subagents } = useActivityStore();
  const { missions, swarms } = useMissionsStore();
  const budgetsEnabled = useSettingsStore(selectBudgetsEnabled);

  const [promoteOpen, setPromoteOpen] = useState(false);
  const [manualRailByThread, setManualRailByThread] = useState<
    Record<string, "open" | "closed">
  >({});

  const selectedThread = threads.find((t) => t.id === selectedThreadId) ?? null;
  const secondaryThread = threads.find((t) => t.id === secondaryThreadId) ?? null;

  const pendingApprovals = useMemo(
    () => approvals.filter((a) => a.status === "pending"),
    [approvals]
  );
  const pendingClarifications = useMemo(
    () => clarifications.filter((c) => c.status === "pending"),
    [clarifications]
  );

  const primaryPending = pendingApprovals.filter(
    (a) => a.thread_id === selectedThreadId || a.parent_thread_id === selectedThreadId
  );
  const secondaryPending = pendingApprovals.filter(
    (a) => a.thread_id === secondaryThreadId || a.parent_thread_id === secondaryThreadId
  );
  const primaryClarifications = pendingClarifications.filter(
    (c) => c.thread_id === selectedThreadId || c.parent_thread_id === selectedThreadId
  );
  const secondaryClarifications = pendingClarifications.filter(
    (c) => c.thread_id === secondaryThreadId || c.parent_thread_id === secondaryThreadId
  );

  const primaryActiveRun =
    runs.find((r) => r.thread_id === selectedThreadId && isActiveRunStatus(r.status)) ?? null;
  const secondaryActiveRun =
    runs.find((r) => r.thread_id === secondaryThreadId && isActiveRunStatus(r.status)) ?? null;

  const linkedMission = useMemo(
    () => findMissionForThread(missions, swarms, selectedThread?.id),
    [missions, swarms, selectedThread?.id]
  );

  const linkedWork = useMemo(
    () =>
      computeLinkedWorkForThread({
        thread: selectedThread,
        missions,
        swarms,
        subagents,
        runs,
        pendingApprovals,
        pendingClarifications,
      }),
    [
      selectedThread,
      missions,
      swarms,
      subagents,
      runs,
      pendingApprovals,
      pendingClarifications,
    ]
  );

  const railThreadKey = selectedThreadId ?? "__default__";
  const railManualChoice = manualRailByThread[railThreadKey];
  const shouldAutoOpenRail =
    !isMobile &&
    !splitMode &&
    (linkedWork.activeWorkCount > 0 ||
      linkedWork.pendingInputCount > 0 ||
      linkedWork.missions.some((m) => m.needsInput));
  const railOpen = railManualChoice ? railManualChoice === "open" : shouldAutoOpenRail;

  const handleToggleLinkedWork = () => {
    setManualRailByThread((prev) => ({
      ...prev,
      [railThreadKey]: railOpen ? "closed" : "open",
    }));
  };

  const handleCloseLinkedWork = () => {
    setManualRailByThread((prev) => ({
      ...prev,
      [railThreadKey]: "closed",
    }));
  };

  const handleOpenMission = (missionId: string) => {
    missionsActions.setSelectedMissionId(missionId);
    navigationActions.openSurface("missions", { subTab: "active" });
  };

  const handleStopMission = async (missionId: string) => {
    try {
      await missionsActions.cancelMission(missionId, { reason: "Stopped from Chat" });
      emitToast({ kind: "info", title: "Mission stopped" });
    } catch {
      // handled by store/toast
    }
  };

  const suggestedGoal = useMemo(() => {
    const lastUser = [...messages].reverse().find((m) => m.role === "user");
    if (lastUser?.content?.trim()) return lastUser.content.trim().slice(0, 600);
    return selectedThread?.title && selectedThread.title !== "New thread"
      ? selectedThread.title
      : "";
  }, [messages, selectedThread?.title]);

  const handleInspectSubagent = (subId: string) => {
    activityActions.setSelectedSubagentId(subId);
    if (isMobile) {
      navigationActions.openSurface("activity", { subTab: "subagents" });
    } else {
      navigationActions.setRightPanelTab("tasks");
      navigationActions.setInspectorOpen(true);
    }
  };

  const handleOpenSwarmBoard = (swarmId?: string) => {
    missionsActions.setSelectedSwarmId(swarmId ?? null);
    if (swarmId) {
      const m = missions.find((x) => x.swarm_id === swarmId);
      if (m) missionsActions.setSelectedMissionId(m.id);
    }
    navigationActions.openSurface("missions", { subTab: "active" });
  };

  const handleOpenSubagentMonitor = () => {
    navigationActions.openSurface("activity", { subTab: "subagents" });
  };

  return (
    <div className="sf-chat-wrap">
      {/* Contextual Mission Banner or 1-Click Promote Strip */}
      {selectedThread && (
        <div
          className={`sf-chat-mission-bar ${
            linkedMission &&
            (linkedMission.status === "paused_budget" ||
              linkedMission.status === "interrupted" ||
              linkedMission.status === "waiting_approval")
              ? "is-attention"
              : ""
          }`}
        >
          {linkedMission ? (
            <>
              <div className="sf-chat-mission-left">
                <MissionStatusBadge status={linkedMission.status} />
                <span className="sf-chat-mission-title truncate" title={linkedMission.title}>
                  {linkedMission.title}
                </span>
                <span className="sf-mini-tag">
                  {linkedMission.mode === "swarm" ? "Swarm" : "Single"}
                </span>
              </div>
              {budgetsEnabled && (
                <div className="sf-chat-mission-meter">
                  <MissionBudgetMeter
                    budget={linkedMission.budget}
                    usage={linkedMission.usage}
                    breach={linkedMission.budget_breach}
                    compact
                  />
                </div>
              )}
              <div className="sf-btn-group">
                {linkedMission.status === "paused_budget" ||
                linkedMission.status === "interrupted" ? (
                  <button
                    type="button"
                    className="btn-primary btn-xs"
                    onClick={() => {
                      missionsActions.setSelectedMissionId(linkedMission.id);
                      navigationActions.openSurface("missions", { subTab: "active" });
                    }}
                  >
                    Resolve Pause →
                  </button>
                ) : isActiveMissionStatus(linkedMission.status) ? (
                  <button
                    type="button"
                    className="btn-ghost btn-xs"
                    onClick={() =>
                      void missionsActions
                        .cancelMission(linkedMission.id, { reason: "Stopped from Chat" })
                        .then(() => emitToast({ kind: "info", title: "Mission stopped" }))
                        .catch(() => {})
                    }
                  >
                    Stop
                  </button>
                ) : null}
                <button
                  type="button"
                  className="btn-secondary btn-xs"
                  onClick={() => {
                    missionsActions.setSelectedMissionId(linkedMission.id);
                    navigationActions.openSurface("missions", { subTab: "active" });
                  }}
                >
                  Open Mission ↗
                </button>
              </div>
            </>
          ) : (
            <div className="sf-chat-promote-row">
              <span className="sf-chat-promote-hint truncate">
                Need bounded async execution, deliverables, or a multi-worker swarm?
              </span>
              <button
                type="button"
                className="btn-secondary btn-xs sf-promote-btn"
                onClick={() => setPromoteOpen(true)}
              >
                <svg
                  width="12"
                  height="12"
                  viewBox="0 0 24 24"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="2"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                  aria-hidden="true"
                >
                  <circle cx="12" cy="12" r="9" />
                  <circle cx="12" cy="12" r="5" />
                  <circle cx="12" cy="12" r="1.5" />
                </svg>
                <span>Promote to Mission</span>
              </button>
            </div>
          )}
        </div>
      )}

      <div className={`sf-chat-command-body ${railOpen ? "rail-open" : ""}`}>
        <div className={`threads-stage ${splitMode && !isMobile ? "split-active" : ""}`}>
          <ThreadChat
            thread={selectedThread}
            messages={messages}
            threadUsage={selectedThread ? threadUsageById[selectedThread.id] ?? null : null}
            pendingApprovals={primaryPending}
            pendingClarifications={primaryClarifications}
            streamingText={selectedThreadId ? streamingByThread[selectedThreadId] ?? null : null}
            reasoningText={selectedThreadId ? reasoningByThread[selectedThreadId] ?? null : null}
            sending={Boolean(sendingThreadId && sendingThreadId === selectedThread?.id)}
            activeRun={primaryActiveRun}
            liveTasks={a2aTasks}
            liveEvents={events}
            subagents={
              selectedThread ? subagents.filter((s) => s.thread_id === selectedThread.id) : []
            }
            onInspectSubagent={handleInspectSubagent}
            onOpenSubagentMonitor={handleOpenSubagentMonitor}
            linkedSwarm={findSwarmForThread(swarms, selectedThread?.id)}
            onOpenSwarmBoard={handleOpenSwarmBoard}
            onStopSwarm={missionsActions.stopSwarm}
            harnessStatus={harnessStatus}
            integrations={integrations}
            agents={agents}
            cancelling={Boolean(
              cancellingRunId &&
                (cancellingRunId === primaryActiveRun?.id ||
                  cancellingRunId === selectedThread?.id)
            )}
            onCancelRun={chatActions.cancelRun}
            onOpenThread={(tid) => chatActions.selectThread(tid, true)}
            onSendMessage={chatActions.sendMessage}
            onTriggerAgent={chatActions.triggerAgent}
            onDecideApproval={activityActions.decideApproval}
            onAnswerClarification={async (id, payload) => {
              await activityActions.answerClarification(id, payload);
              chatActions.refreshVisibleThreads(selectedThreadId);
            }}
            onNewChat={async (agentId) => {
              await chatActions.newChat(agentId);
            }}
            onUpdateThread={chatActions.updateThread}
            allThreads={threads}
            onChangeThread={(tid) => chatActions.setSelectedThreadId(tid)}
            splitMode={splitMode}
            onToggleSplit={isMobile ? undefined : chatActions.toggleSplitView}
            sidebarOpen={sidebarOpen}
            onToggleSidebar={isMobile ? undefined : navigationActions.toggleSidebar}
            inspectorOpen={inspectorOpen}
            onToggleInspector={isMobile ? undefined : navigationActions.toggleInspector}
            resolvedTheme={resolvedTheme}
            themePreference={themePreference}
            onToggleTheme={isMobile ? undefined : navigationActions.toggleTheme}
            connected={connected}
            providerName={providerName}
            providersStatus={providersStatus}
            switchingProvider={switchingProvider}
            refreshingProviders={refreshingProviders}
            onSelectProvider={connectionActions.selectProvider}
            onRefreshProviders={() => connectionActions.refreshProviders(true)}
            preferredName={preferredName}
            onSavePreferredName={workforceActions.savePreferredName}
            voiceRevision={voiceRevision}
            onSaveToWiki={chatActions.saveToWiki}
            onOpenWikiLink={(target) => navigationActions.openMemoryPage(target)}
            linkedWorkCount={linkedWork.totalWorkCount}
            linkedWorkActiveCount={linkedWork.activeWorkCount}
            linkedWorkPendingInputCount={linkedWork.pendingInputCount}
            linkedWorkOpen={railOpen}
            onToggleLinkedWork={handleToggleLinkedWork}
          />

          {splitMode && !isMobile && (
            <ThreadChat
              thread={secondaryThread}
              messages={secondaryMessages}
              threadUsage={secondaryThread ? threadUsageById[secondaryThread.id] ?? null : null}
              pendingApprovals={secondaryPending}
              pendingClarifications={secondaryClarifications}
              streamingText={
                secondaryThreadId ? streamingByThread[secondaryThreadId] ?? null : null
              }
              reasoningText={
                secondaryThreadId ? reasoningByThread[secondaryThreadId] ?? null : null
              }
              sending={Boolean(sendingThreadId && sendingThreadId === secondaryThread?.id)}
              activeRun={secondaryActiveRun}
              liveTasks={a2aTasks}
              liveEvents={events}
              subagents={
                secondaryThread ? subagents.filter((s) => s.thread_id === secondaryThread.id) : []
              }
              onInspectSubagent={(subId) => {
                activityActions.setSelectedSubagentId(subId);
                navigationActions.setRightPanelTab("tasks");
                navigationActions.setInspectorOpen(true);
              }}
              onOpenSubagentMonitor={handleOpenSubagentMonitor}
              linkedSwarm={findSwarmForThread(swarms, secondaryThread?.id)}
              onOpenSwarmBoard={handleOpenSwarmBoard}
              onStopSwarm={missionsActions.stopSwarm}
              harnessStatus={harnessStatus}
              integrations={integrations}
              agents={agents}
              cancelling={Boolean(secondaryActiveRun && cancellingRunId === secondaryActiveRun.id)}
              onCancelRun={chatActions.cancelRun}
              onOpenThread={(tid) => chatActions.selectThread(tid, true)}
              onSendMessage={chatActions.sendMessage}
              onTriggerAgent={chatActions.triggerAgent}
              onDecideApproval={activityActions.decideApproval}
              onAnswerClarification={async (id, payload) => {
                await activityActions.answerClarification(id, payload);
                chatActions.refreshVisibleThreads(secondaryThreadId);
              }}
              onUpdateThread={chatActions.updateThread}
              isSecondaryPane
              allThreads={threads}
              onChangeThread={(tid) => chatActions.setSecondaryThreadId(tid)}
              onCloseSplit={() => navigationActions.setSplitMode(false)}
              connected={connected}
              providerName={providerName}
              providersStatus={providersStatus}
              switchingProvider={switchingProvider}
              refreshingProviders={refreshingProviders}
              onSelectProvider={connectionActions.selectProvider}
              onRefreshProviders={() => connectionActions.refreshProviders(true)}
              preferredName={preferredName}
              onSavePreferredName={workforceActions.savePreferredName}
              voiceRevision={voiceRevision}
              onSaveToWiki={chatActions.saveToWiki}
              onOpenWikiLink={(target) => navigationActions.openMemoryPage(target)}
            />
          )}
        </div>

        <LinkedWorkRail
          open={railOpen}
          isMobile={isMobile}
          summary={linkedWork}
          onClose={handleCloseLinkedWork}
          onOpenMission={handleOpenMission}
          onOpenSwarmBoard={handleOpenSwarmBoard}
          onInspectSubagent={handleInspectSubagent}
          onOpenThread={(tid) => chatActions.selectThread(tid, true)}
          onStopMission={handleStopMission}
          onStopSwarm={missionsActions.stopSwarm}
          onDecideApproval={activityActions.decideApproval}
          onAnswerClarification={async (id, payload) => {
            await activityActions.answerClarification(id, payload);
            chatActions.refreshVisibleThreads(selectedThreadId);
          }}
          onPromoteToMission={selectedThread ? () => setPromoteOpen(true) : undefined}
        />
      </div>

      {promoteOpen && selectedThread && (
        <PromoteToMissionModal
          thread={selectedThread}
          suggestedGoal={suggestedGoal}
          onClose={() => setPromoteOpen(false)}
        />
      )}
    </div>
  );
};
