import React, { useEffect, useMemo, useState } from "react";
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
import "./CalmActivity.css";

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

  const [lastInspectTab, setLastInspectTab] = useState<"traces" | "subagents">(
    subTab === "subagents" ? "subagents" : "traces"
  );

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
    if (subTab === "traces" || subTab === "subagents") {
      setLastInspectTab(subTab);
      void Promise.all([
        activityActions.refreshTraces(),
        activityActions.refreshSubagents(),
      ]);
    } else if (subTab === "approvals") {
      void Promise.all([
        activityActions.refreshApprovals(),
        activityActions.refreshClarifications(),
        activityActions.refreshRules(),
      ]);
    }
  }, [subTab]);

  const setSubTab = (next: ActivitySubTab) => {
    navigationActions.openSurface("activity", { subTab: next });
  };

  const isTracesOrSubagents = subTab === "traces" || subTab === "subagents";

  return (
    <div className="sf-surface">
      <div className="sf-subbar act-subbar">
        <div className="sf-subtabs" role="tablist" aria-label="Activity sections">
          <button
            type="button"
            role="tab"
            aria-selected={subTab === "approvals"}
            className={`sf-subtab ${subTab === "approvals" ? "active" : ""}`}
            onClick={() => setSubTab("approvals")}
          >
            <span>Inbox</span>
            {totalPendingGates > 0 && (
              <span className="sb-nav-pill sb-nav-pill-warn">{totalPendingGates}</span>
            )}
          </button>

          <button
            type="button"
            role="tab"
            aria-selected={isTracesOrSubagents}
            className={`sf-subtab ${isTracesOrSubagents ? "active" : ""}`}
            onClick={() => setSubTab(lastInspectTab)}
          >
            Traces &amp; Subagents
          </button>

          <button
            type="button"
            role="tab"
            aria-selected={subTab === "usage"}
            className={`sf-subtab ${subTab === "usage" ? "active" : ""}`}
            onClick={() => setSubTab("usage")}
          >
            Usage
          </button>
        </div>

        {isTracesOrSubagents && (
          <div
            className="act-inner-switch"
            role="group"
            aria-label="Inspect traces or subagents"
          >
            <button
              type="button"
              className={`act-inner-switch-btn ${subTab === "traces" ? "active" : ""}`}
              onClick={() => setSubTab("traces")}
            >
              Workflow Traces
            </button>
            <button
              type="button"
              className={`act-inner-switch-btn ${subTab === "subagents" ? "active" : ""}`}
              onClick={() => setSubTab("subagents")}
            >
              <span>Subagents</span>
              {subagents.length > 0 && (
                <span className="act-inner-count">{subagents.length}</span>
              )}
            </button>
          </div>
        )}
      </div>

      <div className="sf-body">
        {subTab === "approvals" && (
          <div className="sf-scroll-page act-inbox-page">
            {pendingClarifications.length > 0 && (
              <section className="act-section">
                <div className="act-section-head">
                  <span className="act-section-title">
                    Waiting for your input ({pendingClarifications.length})
                  </span>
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
              pendingClarificationsCount={pendingClarifications.length}
              onDecide={activityActions.decideApproval}
              onRevokeRule={activityActions.revokeRule}
              onOpenThread={(tid) => chatActions.selectThread(tid, true)}
            />

            {policyAuditEvents.length > 0 && (
              <section className="act-section">
                <div className="act-section-head">
                  <span className="act-section-title">
                    Recent policy decisions ({policyAuditEvents.length})
                  </span>
                </div>
                <div className="act-compact-list">
                  {policyAuditEvents.slice(0, 15).map((ev, idx) => {
                    const rawEv = ev as unknown as {
                      outcome?: string;
                      decision?: string | { outcome?: string; kind?: string };
                    };
                    const outcome =
                      (typeof rawEv.outcome === "string" && rawEv.outcome) ||
                      (typeof rawEv.decision === "string"
                        ? rawEv.decision
                        : rawEv.decision?.outcome ?? rawEv.decision?.kind ?? "allow");
                    const outcomeClass =
                      outcome === "deny"
                        ? "is-deny"
                        : outcome === "require_approval"
                          ? "is-warn"
                          : "is-allow";
                    return (
                      <div key={ev.id ?? idx} className="act-policy-row">
                        <span className={`act-policy-outcome ${outcomeClass}`}>{outcome}</span>
                        <span className="act-decision-sep" aria-hidden="true">
                          ·
                        </span>
                        <span className="act-decision-tool" title={ev.tool_name}>
                          {ev.tool_name}
                        </span>
                        <span className="act-decision-sep" aria-hidden="true">
                          ·
                        </span>
                        <span className="act-decision-agent">{ev.agent_id}</span>
                        {ev.reason && (
                          <span className="muted truncate" title={ev.reason}>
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
