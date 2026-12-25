import React, { useCallback, useEffect, useMemo, useState } from "react";
import { DeliverableActions } from "../../components/DeliverableActions";
import { TodayView } from "../../components/TodayView";
import { jarvisClient } from "../../lib/client";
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
import type { ContinuityMemory } from "../../types/jarvis";
import { MissionBudgetMeter, MissionStatusBadge } from "../missions/MissionBudgetMeter";
import { HomeVoiceDock } from "./HomeVoiceDock";
import "../../components/ContinuityPanel.css";
import "../../app/CalmShell.css";

function openLoopTone(loop: ContinuityMemory): "err" | "warn" | "accent" {
  if (loop.due_at) {
    const ts = Date.parse(loop.due_at);
    if (!Number.isNaN(ts)) {
      if (ts < Date.now()) return "err";
      if (ts - Date.now() <= 24 * 3_600_000) return "warn";
    }
  }
  return loop.pinned ? "warn" : "accent";
}

function formatOpenLoopDue(dueAt?: string | null): string | null {
  if (!dueAt) return null;
  const ts = Date.parse(dueAt);
  if (Number.isNaN(ts)) return null;
  if (ts < Date.now()) return "Overdue";
  const diffHr = (ts - Date.now()) / 3_600_000;
  if (diffHr <= 24) {
    return `Due ${new Date(ts).toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" })}`;
  }
  return `Due ${new Date(ts).toLocaleDateString(undefined, { month: "short", day: "numeric" })}`;
}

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

  const [openLoops, setOpenLoops] = useState<ContinuityMemory[]>([]);
  const [resolvingLoopIds, setResolvingLoopIds] = useState<Set<string>>(() => new Set());

  useEffect(() => {
    let cancelled = false;
    jarvisClient
      .listContinuityOpenLoops({ include_resolved: false })
      .then((res) => {
        if (cancelled) return;
        const active = (res.open_loops ?? [])
          .filter((loop) => loop.status === "active")
          .slice(0, 5);
        setOpenLoops(active);
      })
      .catch(() => {
        if (!cancelled) setOpenLoops([]);
      });
    return () => {
      cancelled = true;
    };
  }, [todayRevision]);

  const handleResolveOpenLoop = useCallback(async (loop: ContinuityMemory) => {
    setResolvingLoopIds((prev) => new Set(prev).add(loop.id));
    try {
      await jarvisClient.resolveContinuityOpenLoop(loop.id);
      setOpenLoops((prev) => prev.filter((item) => item.id !== loop.id));
      emitToast({
        kind: "ok",
        title: "Open loop resolved",
        detail: loop.title,
      });
    } catch (err) {
      emitToast({
        kind: "err",
        title: "Could not resolve open loop",
        detail: err instanceof Error ? err.message : undefined,
      });
    } finally {
      setResolvingLoopIds((prev) => {
        const next = new Set(prev);
        next.delete(loop.id);
        return next;
      });
    }
  }, []);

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

  const handleAskAboutOpenLoop = useCallback(
    (loop: ContinuityMemory) => {
      const detail = loop.content.trim();
      const summary = detail.length > 220 ? `${detail.slice(0, 217).trimEnd()}…` : detail;
      const prompt = summary
        ? `Let's follow up on this open loop: "${loop.title}" (${summary}). Help me move it forward or close it out.`
        : `Let's follow up on this open loop: "${loop.title}". Help me move it forward or close it out.`;
      void handleAskJarvis(prompt);
    },
    [handleAskJarvis]
  );

  const openLoopsSlot =
    openLoops.length > 0 ? (
      <section className="calm-home-card">
        <div className="today-section-head">
          <h2 className="today-section-title">Unfinished business · Open loops</h2>
          <button
            type="button"
            className="sf-section-link"
            onClick={() => navigationActions.openMemoryPage("__continuity__")}
          >
            Continuity →
          </button>
        </div>
        <ul className="calm-open-loops-list">
          {openLoops.map((loop) => {
            const busy = resolvingLoopIds.has(loop.id);
            const tone = openLoopTone(loop);
            const dueLabel = formatOpenLoopDue(loop.due_at);
            return (
              <li key={loop.id} className="calm-open-loop-row">
                <div className="calm-open-loop-main">
                  <span
                    className={`calm-open-loop-dot ${tone !== "accent" ? `tone-${tone}` : ""}`}
                    aria-hidden="true"
                  />
                  <div className="calm-open-loop-copy">
                    <span className="calm-open-loop-title">{loop.title}</span>
                    <div className="calm-open-loop-meta">
                      {dueLabel && (
                        <span
                          className={`ct-badge ${
                            tone === "err"
                              ? "ct-badge-due-err"
                              : tone === "warn"
                                ? "ct-badge-due-warn"
                                : ""
                          }`}
                        >
                          {dueLabel}
                        </span>
                      )}
                      {loop.zone !== "global" && (
                        <span className={`ct-badge ct-badge-zone-${loop.zone}`}>{loop.zone}</span>
                      )}
                      {loop.content && (
                        <span className="calm-open-loop-snippet">{loop.content}</span>
                      )}
                    </div>
                  </div>
                </div>
                <div className="calm-open-loop-actions">
                  <button
                    type="button"
                    className="btn-ghost btn-xs"
                    disabled={busy}
                    onClick={() => void handleResolveOpenLoop(loop)}
                  >
                    {busy ? "Resolving…" : "Resolve"}
                  </button>
                  <button
                    type="button"
                    className="btn-secondary btn-xs"
                    disabled={busy}
                    onClick={() => handleAskAboutOpenLoop(loop)}
                  >
                    Ask Jarvis
                  </button>
                </div>
              </li>
            );
          })}
        </ul>
      </section>
    ) : null;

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

  const topHomeSlots =
    openLoopsSlot || activeMissionsSlot ? (
      <>
        {openLoopsSlot}
        {activeMissionsSlot}
      </>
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
        activeMissionsSlot={topHomeSlots}
        deliverablesSlot={deliverablesSlot}
      />

      <HomeVoiceDock
        active={homeVoiceOpen}
        onClose={() => navigationActions.setHomeVoiceOpen(false)}
      />
    </div>
  );
};
