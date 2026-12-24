import React, { useMemo } from "react";
import { DeliverableActions } from "../../components/DeliverableActions";
import { TodayView } from "../../components/TodayView";
import { emitToast } from "../../lib/toast";
import { activityActions, useActivityStore } from "../../state/activityStore";
import { chatActions } from "../../state/chatStore";
import { useHomeStore } from "../../state/homeStore";
import {
  isActiveMissionStatus,
  isAttentionMissionStatus,
  missionsActions,
  useMissionsStore,
} from "../../state/missionsStore";
import { navigationActions, useNavigationStore } from "../../state/navigationStore";
import { selectBudgetsEnabled, useSettingsStore } from "../../state/settingsStore";
import { useWorkforceStore } from "../../state/workforceStore";
import { MissionBudgetMeter, MissionStatusBadge } from "../missions/MissionBudgetMeter";
import { HomeVoiceDock } from "./HomeVoiceDock";

export const HomeSurface: React.FC = () => {
  const preferredName = useWorkforceStore((s) => s.preferredName);
  const todayRevision = useHomeStore((s) => s.todayRevision);
  const homeVoiceOpen = useNavigationStore((s) => s.homeVoiceOpen);
  const { missions, deliverables } = useMissionsStore();
  const budgetsEnabled = useSettingsStore(selectBudgetsEnabled);
  const approvals = useActivityStore((s) => s.approvals);
  const livePendingApprovals = useMemo(
    () => approvals.filter((a) => a.status === "pending"),
    [approvals]
  );

  const highlightedMissions = useMemo(
    () =>
      missions
        .filter((m) => isActiveMissionStatus(m.status) || isAttentionMissionStatus(m.status))
        .slice(0, 4),
    [missions]
  );

  const recentDeliverables = useMemo(() => deliverables.slice(0, 4), [deliverables]);

  return (
    <div className="sf-home-wrap">
      {/* Quick Voice & Active Missions Command Strip */}
      <div className="sf-home-command-strip">
        <div className="sf-home-command-actions">
          <button
            type="button"
            className={`btn-secondary btn-xs sf-home-voice-btn ${homeVoiceOpen ? "active" : ""}`}
            onClick={() => navigationActions.setHomeVoiceOpen(!homeVoiceOpen)}
          >
            <svg
              width="13"
              height="13"
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              strokeWidth="2"
              strokeLinecap="round"
              strokeLinejoin="round"
              aria-hidden="true"
            >
              <rect x="9" y="2" width="6" height="11" rx="3" />
              <path d="M5 10a7 7 0 0 0 14 0" />
              <line x1="12" y1="19" x2="12" y2="22" />
            </svg>
            <span>{homeVoiceOpen ? "Close Voice" : "Talk to Jarvis"}</span>
          </button>
          <button
            type="button"
            className="btn-ghost btn-xs"
            onClick={() => navigationActions.openSurface("chat")}
          >
            Open Chat
          </button>
          <button
            type="button"
            className="btn-ghost btn-xs"
            onClick={() => navigationActions.openSurface("missions", { subTab: "active" })}
          >
            All Missions ({missions.length})
          </button>
        </div>

        {(highlightedMissions.length > 0 || recentDeliverables.length > 0) && (
          <div className="sf-home-highlights">
            {highlightedMissions.length > 0 && (
              <div className="sf-home-panel">
                <div className="sf-section-row">
                  <span className="section-label">
                    ACTIVE &amp; PAUSED MISSIONS
                  </span>
                  <button
                    type="button"
                    className="sf-section-link"
                    onClick={() => navigationActions.openSurface("missions", { subTab: "active" })}
                  >
                    Missions →
                  </button>
                </div>
                <div className="sf-home-cards">
                  {highlightedMissions.map((m) => (
                    <div key={m.id} className="sf-home-mission-card">
                      <div className="sf-list-card-top">
                        <button
                          type="button"
                          className="sf-link-title truncate"
                          title={m.title}
                          onClick={() => {
                            missionsActions.setSelectedMissionId(m.id);
                            navigationActions.openSurface("missions", { subTab: "active" });
                          }}
                        >
                          {m.title}
                        </button>
                        <MissionStatusBadge status={m.status} />
                      </div>
                      {budgetsEnabled && (
                        <MissionBudgetMeter
                          budget={m.budget}
                          usage={m.usage}
                          breach={m.budget_breach}
                          compact
                        />
                      )}
                      {(m.status === "paused_budget" || m.status === "interrupted") && (
                        <div className="sf-btn-group sf-home-mission-actions">
                          <button
                            type="button"
                            className="btn-primary btn-xs"
                            onClick={() => {
                              missionsActions.setSelectedMissionId(m.id);
                              navigationActions.openSurface("missions", { subTab: "active" });
                            }}
                          >
                            {m.status === "paused_budget" && budgetsEnabled
                              ? "Extend & Resume →"
                              : "Resume →"}
                          </button>
                        </div>
                      )}
                    </div>
                  ))}
                </div>
              </div>
            )}

            {recentDeliverables.length > 0 && (
              <div className="sf-home-panel">
                <div className="sf-section-row">
                  <span className="section-label">
                    RECENT DELIVERABLES
                  </span>
                  <button
                    type="button"
                    className="sf-section-link"
                    onClick={() =>
                      navigationActions.openSurface("missions", { subTab: "deliverables" })
                    }
                  >
                    Gallery →
                  </button>
                </div>
                <div className="sf-home-deliv-list">
                  {recentDeliverables.map((d) => (
                    <div key={d.id} className="sf-home-deliv-row">
                      <button
                        type="button"
                        className="sf-link-title truncate"
                        title={d.title}
                        onClick={() => {
                          missionsActions.setSelectedMissionId(d.mission_id);
                          navigationActions.openSurface("missions", { subTab: "deliverables" });
                        }}
                      >
                        {d.title}
                      </button>
                      {d.content ? (
                        <DeliverableActions
                          content={d.content}
                          title={d.title}
                          onSaveToWiki={async () => {
                            await missionsActions.saveDeliverableToWiki(d.id);
                            emitToast({ kind: "ok", title: "Saved to Wiki", detail: d.title });
                          }}
                        />
                      ) : (
                        <span className="sf-mini-tag">{d.kind.replace(/_/g, " ")}</span>
                      )}
                    </div>
                  ))}
                </div>
              </div>
            )}
          </div>
        )}
      </div>

      <TodayView
        preferredName={preferredName}
        todayRevision={todayRevision}
        onOpenThread={(tid) => chatActions.selectThread(tid, true)}
        onOpenSwarmBoard={(swarmId) => {
          missionsActions.setSelectedSwarmId(swarmId ?? null);
          navigationActions.openSurface("missions", { subTab: "active" });
        }}
        onOpenMemoryPage={(path) => navigationActions.openMemoryPage(path)}
        onOpenAutomations={() =>
          navigationActions.openSurface("missions", { subTab: "schedules" })
        }
        onOpenQuickCommand={(mode) => navigationActions.openQuickCommand(mode ?? "ask")}
        onDecideApproval={activityActions.decideApproval}
        onOpenApprovals={() =>
          navigationActions.openSurface("activity", { subTab: "approvals" })
        }
        livePendingApprovals={livePendingApprovals}
        onTriggerAgent={chatActions.triggerAgent}
      />

      <HomeVoiceDock
        active={homeVoiceOpen}
        onClose={() => navigationActions.setHomeVoiceOpen(false)}
      />
    </div>
  );
};
