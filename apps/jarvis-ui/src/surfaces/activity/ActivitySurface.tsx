import React, { useEffect, useMemo } from "react";
import { ApprovalQueue } from "../../components/ApprovalQueue";
import { ClarificationCard } from "../../components/ClarificationCard";
import { SubagentMonitor } from "../../components/SubagentMonitor";
import { TraceGraph } from "../../components/TraceGraph";
import { UsageDashboard } from "../../components/UsageDashboard";
import { activityActions, useActivityStore } from "../../state/activityStore";
import { chatActions, useChatStore } from "../../state/chatStore";
import {
  connectionActions,
  selectAvailableModels,
  useConnectionStore,
} from "../../state/connectionStore";
import { missionsActions, useMissionsStore } from "../../state/missionsStore";
import { navigationActions, useNavigationStore } from "../../state/navigationStore";
import { useWorkforceStore } from "../../state/workforceStore";
import type { ActivitySubTab } from "../../types/jarvis";

export const ActivitySurface: React.FC = () => {
  const subTab = useNavigationStore((s) => s.activitySubTab);
  const {
    approvals,
    clarifications,
    rules,
    subagents,
    selectedSubagentId,
    subagentStreamingById,
    subagentReasoningById,
    traces,
    replayingRunId,
    policyAuditEvents,
  } = useActivityStore();
  const { threads, selectedThreadId } = useChatStore();
  const { agents } = useWorkforceStore();
  const { accountQuota, providersStatus, harnessStatus } = useConnectionStore();
  const swarmRevision = useMissionsStore((s) => s.swarmRevision);

  const pendingApprovals = useMemo(
    () => approvals.filter((a) => a.status === "pending"),
    [approvals]
  );
  const pendingClarifications = useMemo(
    () => clarifications.filter((c) => c.status === "pending"),
    [clarifications]
  );
  const totalPendingGates = pendingApprovals.length + pendingClarifications.length;

  const availableModels = useMemo(
    () => selectAvailableModels(providersStatus),
    [providersStatus]
  );

  useEffect(() => {
    if (subTab === "traces") {
      void activityActions.refreshTraces();
    } else if (subTab === "approvals") {
      void Promise.all([
        activityActions.refreshApprovals(),
        activityActions.refreshClarifications(),
        activityActions.refreshRules(),
      ]);
    } else if (subTab === "subagents") {
      void activityActions.refreshSubagents();
    }
  }, [subTab]);

  const setSubTab = (next: ActivitySubTab) => {
    navigationActions.openSurface("activity", { subTab: next });
  };

  return (
    <div className="sf-surface">
      <div className="sf-subbar">
        <div className="sf-subtabs" role="tablist" aria-label="Activity sections">
          <button
            type="button"
            role="tab"
            aria-selected={subTab === "approvals"}
            className={`sf-subtab ${subTab === "approvals" ? "active" : ""}`}
            onClick={() => setSubTab("approvals")}
          >
            <span>Approvals &amp; Clarifications</span>
            {totalPendingGates > 0 && (
              <span className="sb-nav-pill sb-nav-pill-warn">{totalPendingGates}</span>
            )}
          </button>

          <button
            type="button"
            role="tab"
            aria-selected={subTab === "traces"}
            className={`sf-subtab ${subTab === "traces" ? "active" : ""}`}
            onClick={() => setSubTab("traces")}
          >
            Workflow Traces
          </button>

          <button
            type="button"
            role="tab"
            aria-selected={subTab === "subagents"}
            className={`sf-subtab ${subTab === "subagents" ? "active" : ""}`}
            onClick={() => setSubTab("subagents")}
          >
            Subagents ({subagents.length})
          </button>

          <button
            type="button"
            role="tab"
            aria-selected={subTab === "usage"}
            className={`sf-subtab ${subTab === "usage" ? "active" : ""}`}
            onClick={() => setSubTab("usage")}
          >
            Usage &amp; Quota
          </button>
        </div>
      </div>

      <div className="sf-body">
        {subTab === "approvals" && (
          <div className="sf-scroll-page">
            {pendingClarifications.length > 0 && (
              <section className="sf-card-block">
                <div className="section-label">
                  PENDING CLARIFICATIONS ({pendingClarifications.length})
                </div>
                <div className="stack">
                  {pendingClarifications.map((c) => (
                    <ClarificationCard
                      key={c.id}
                      item={c}
                      onAnswer={async (id, payload) => {
                        await activityActions.answerClarification(id, payload);
                      }}
                    />
                  ))}
                </div>
              </section>
            )}

            <ApprovalQueue
              approvals={approvals}
              rules={rules}
              fullPage
              onDecide={activityActions.decideApproval}
              onRevokeRule={activityActions.revokeRule}
              onOpenThread={(tid) => chatActions.selectThread(tid, true)}
            />

            {policyAuditEvents.length > 0 && (
              <section className="sf-card-block">
                <div className="section-label">
                  RECENT POLICY DECISIONS ({policyAuditEvents.length})
                </div>
                <div className="sf-event-timeline">
                  {policyAuditEvents.slice(0, 15).map((ev, idx) => {
                    const outcome =
                      typeof ev.decision === "string"
                        ? ev.decision
                        : ((ev.decision as { outcome?: string } | undefined)?.outcome ?? "allow");
                    return (
                      <div key={ev.id ?? idx} className="sf-event-row sf-policy-row">
                        <span
                          className={`sf-mini-tag ${
                            outcome === "deny"
                              ? "sf-tag-err"
                              : outcome === "require_approval"
                                ? "sf-tag-warn"
                                : outcome === "allow"
                                  ? "sf-tag-live"
                                  : ""
                          }`}
                        >
                          {outcome}
                        </span>
                        <span className="mono-id sf-policy-tool truncate" title={ev.tool_name}>
                          {ev.tool_name}
                        </span>
                        <span className="muted sf-policy-agent">{ev.agent_id}</span>
                        {ev.reason && (
                          <span className="muted sf-policy-reason truncate" title={ev.reason}>
                            · {ev.reason}
                          </span>
                        )}
                      </div>
                    );
                  })}
                </div>
              </section>
            )}
          </div>
        )}

        {subTab === "traces" && (
          <TraceGraph
            traces={traces}
            replayingRunId={replayingRunId}
            onReplayRun={async (runId) => {
              const replayed = await activityActions.replayRun(runId);
              chatActions.selectThread(replayed.thread_id, true);
            }}
            onOpenThread={(tid) => chatActions.selectThread(tid, true)}
            onRefresh={activityActions.refreshTraces}
          />
        )}

        {subTab === "subagents" && (
          <SubagentMonitor
            mode="page"
            subagents={subagents}
            threads={threads}
            activeThreadId={selectedThreadId}
            selectedSubagentId={selectedSubagentId}
            streamingById={subagentStreamingById}
            reasoningById={subagentReasoningById}
            agents={agents}
            availableModels={availableModels}
            defaultWorkingDirectory={harnessStatus?.default_working_directory ?? ""}
            swarmRevision={swarmRevision}
            initialView="subagents"
            onSelectSubagent={activityActions.setSelectedSubagentId}
            onOpenThread={(tid) => chatActions.selectThread(tid, true)}
            approvals={approvals}
            onDecideApproval={activityActions.decideApproval}
          />
        )}

        {subTab === "usage" && (
          <UsageDashboard
            quota={accountQuota}
            onQuotaUpdated={connectionActions.setAccountQuota}
            onOpenThread={(tid) => chatActions.selectThread(tid, true)}
            onOpenMission={(mid) => {
              missionsActions.setSelectedMissionId(mid);
              navigationActions.openSurface("missions", { subTab: "active" });
            }}
            onOpenSettings={() =>
              navigationActions.openSurface("settings", { subTab: "models" })
            }
          />
        )}
      </div>
    </div>
  );
};
