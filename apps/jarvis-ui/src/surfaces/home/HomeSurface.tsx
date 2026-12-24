import React, { useCallback, useMemo } from "react";
import { DeliverableActions } from "../../components/DeliverableActions";
import { TodayView } from "../../components/TodayView";
import { emitToast } from "../../lib/toast";
import { activityActions, useActivityStore } from "../../state/activityStore";
import { chatActions, chatStore, isMainStreamThread } from "../../state/chatStore";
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
import "../../app/CalmShell.css";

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

  const handleAskJarvis = useCallback(async (prompt: string) => {
    const trimmed = prompt.trim();
    if (!trimmed) return;
    const state = chatStore.getState();
    let targetId =
      state.mainStreamThreadId ??
      state.threads.find((t) => isMainStreamThread(t, state.mainStreamThreadId))?.id ??
      null;
    if (!targetId || !state.threads.some((t) => t.id === targetId)) {
      const ensured = await chatActions.ensureMainStreamThread(false);
      targetId = ensured?.id ?? targetId;
    }
    if (targetId) {
      chatActions.selectThread(targetId, true);
      await chatActions.sendMessage(targetId, trimmed, false);
    } else {
      await chatActions.quickAskNewThread(trimmed);
    }
  }, []);

  const activeMissionsSlot =
    highlightedMissions.length > 0 ? (
      <section className="calm-home-card">
        <div className="today-section-head">
          <h2 className="today-section-title">Active missions</h2>
          <button
            type="button"
            className="sf-section-link"
            onClick={() => navigationActions.openSurface("missions", { subTab: "active" })}
          >
            All missions →
          </button>
        </div>
        <div className="calm-home-missions-grid">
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
      </section>
    ) : null;

  const deliverablesSlot =
    recentDeliverables.length > 0 ? (
      <section className="calm-home-card">
        <div className="today-section-head">
          <h2 className="today-section-title">Recent deliverables</h2>
          <button
            type="button"
            className="sf-section-link"
            onClick={() => navigationActions.openSurface("missions", { subTab: "deliverables" })}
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
      </section>
    ) : null;

  return (
    <div className="sf-home-wrap calm-home-wrap">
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
          navigationActions.openSurface("schedule", { subTab: "automations" })
        }
        onOpenQuickCommand={(mode) => navigationActions.openQuickCommand(mode ?? "ask")}
        onDecideApproval={activityActions.decideApproval}
        onOpenApprovals={() =>
          navigationActions.openSurface("activity", { subTab: "approvals" })
        }
        livePendingApprovals={livePendingApprovals}
        onTriggerAgent={chatActions.triggerAgent}
        onAskJarvis={handleAskJarvis}
        voiceOpen={homeVoiceOpen}
        onToggleVoice={() => navigationActions.setHomeVoiceOpen(!homeVoiceOpen)}
        activeMissionsCount={highlightedMissions.length}
        activeMissionsSlot={activeMissionsSlot}
        deliverablesSlot={deliverablesSlot}
      />

      <HomeVoiceDock
        active={homeVoiceOpen}
        onClose={() => navigationActions.setHomeVoiceOpen(false)}
      />
    </div>
  );
};
