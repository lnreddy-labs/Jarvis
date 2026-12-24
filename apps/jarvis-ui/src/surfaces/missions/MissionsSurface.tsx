import React, { useCallback, useEffect, useMemo, useState } from "react";
import { AutomationsView } from "../../components/AutomationsView";
import { ClarificationCard } from "../../components/ClarificationCard";
import { SwarmBoard } from "../../components/SwarmBoard";
import {
  formatBudgetPresetOption,
  resolveLiveBudgetPresets,
} from "../../lib/budgetPresets";
import { emitToast } from "../../lib/toast";
import { activityActions, useActivityStore } from "../../state/activityStore";
import { chatActions, chatStore } from "../../state/chatStore";
import { selectAvailableModels, useConnectionStore } from "../../state/connectionStore";
import {
  isActiveMissionStatus,
  isAttentionMissionStatus,
  missionsActions,
  useMissionsStore,
} from "../../state/missionsStore";
import { navigationActions, useNavigationStore } from "../../state/navigationStore";
import {
  selectBudgetsEnabled,
  settingsActions,
  useSettingsStore,
} from "../../state/settingsStore";
import { useWorkforceStore } from "../../state/workforceStore";
import type {
  BudgetProfile,
  MissionBudget,
  MissionMode,
  MissionRecord,
  MissionsSubTab,
  SwarmRecord,
} from "../../types/jarvis";
import { DeliverablesGallery } from "./DeliverablesGallery";
import { MissionBudgetMeter, MissionStatusBadge } from "./MissionBudgetMeter";
import "./CalmMissions.css";

type MissionFilter = "all" | "active" | "attention" | "done";
type MissionDetailTab = "overview" | "board" | "deliverables";

function computeExtendedBudget(mission: MissionRecord): MissionBudget {
  const b = mission.budget;
  const u = mission.usage;
  return {
    ...b,
    profile: "custom",
    max_tokens: b.max_tokens
      ? Math.max(Math.round(b.max_tokens * 1.5), u.total_tokens + 150_000)
      : undefined,
    max_tool_calls: b.max_tool_calls
      ? Math.max(Math.round(b.max_tool_calls * 1.5), u.tool_calls + 25)
      : undefined,
    max_wall_clock_secs: b.max_wall_clock_secs
      ? Math.max(
          Math.round(b.max_wall_clock_secs * 1.5),
          Math.ceil(u.elapsed_active_ms / 1000) + 300
        )
      : undefined,
  };
}

export const MissionsSurface: React.FC = () => {
  const subTab = useNavigationStore((s) => s.missionsSubTab);
  const {
    missions,
    missionDetailById,
    selectedMissionId,
    deliverables,
    swarms,
    selectedSwarmId,
    swarmRevision,
    automations,
    loadingDeliverables,
  } = useMissionsStore();
  const agents = useWorkforceStore((s) => s.agents);
  const integrations = useWorkforceStore((s) => s.integrations);
  const { providersStatus, harnessStatus } = useConnectionStore();
  const approvals = useActivityStore((s) => s.approvals);
  const settings = useSettingsStore((s) => s.settings);
  const budgetsEnabled = useSettingsStore(selectBudgetsEnabled);
  const livePresets = useMemo(() => resolveLiveBudgetPresets(settings), [settings]);

  const [filter, setFilter] = useState<MissionFilter>("all");
  const [search, setSearch] = useState("");
  const [detailTab, setDetailTab] = useState<MissionDetailTab>("overview");
  const [goalExpanded, setGoalExpanded] = useState(false);
  const [busyAction, setBusyAction] = useState<string | null>(null);

  // New Mission modal state
  const [createOpen, setCreateOpen] = useState(false);
  const [newTitle, setNewTitle] = useState("");
  const [newGoal, setNewGoal] = useState("");
  const [newMode, setNewMode] = useState<MissionMode>("single");
  const [newOwner, setNewOwner] = useState("jarvis");
  const [newPreset, setNewPreset] = useState<BudgetProfile>("standard");
  const [customTokens, setCustomTokens] = useState("500000");
  const [customTools, setCustomTools] = useState("60");
  const [customWall, setCustomWall] = useState("900");
  const [creating, setCreating] = useState(false);

  // Inline budget override state
  const [editingBudget, setEditingBudget] = useState(false);
  const [editTokens, setEditTokens] = useState("");
  const [editTools, setEditTools] = useState("");
  const [editWall, setEditWall] = useState("");

  const availableModels = useMemo(
    () => selectAvailableModels(providersStatus),
    [providersStatus]
  );
  const defaultWorkingDirectory = harnessStatus?.default_working_directory ?? "";

  useEffect(() => {
    void missionsActions.refreshMissions();
    void missionsActions.refreshSwarms();
    void missionsActions.refreshAutomations();
    if (!settings) {
      void settingsActions.loadSettings();
    }
  }, []);

  useEffect(() => {
    if (subTab === "deliverables") {
      void missionsActions.refreshDeliverables();
    }
  }, [subTab]);

  const hasSelectedMissionDetail = selectedMissionId
    ? Boolean(missionDetailById[selectedMissionId])
    : true;

  useEffect(() => {
    if (selectedMissionId && !hasSelectedMissionDetail) {
      void missionsActions.loadMissionDetail(selectedMissionId);
    }
  }, [selectedMissionId, hasSelectedMissionDetail]);

  const attentionCount = useMemo(
    () => missions.filter((m) => isAttentionMissionStatus(m.status)).length,
    [missions]
  );

  const filteredMissions = useMemo(() => {
    const q = search.trim().toLowerCase();
    return missions.filter((m) => {
      if (filter === "active" && !isActiveMissionStatus(m.status)) return false;
      if (filter === "attention" && !isAttentionMissionStatus(m.status)) return false;
      if (
        filter === "done" &&
        m.status !== "completed" &&
        m.status !== "failed" &&
        m.status !== "canceled"
      ) {
        return false;
      }
      if (!q) return true;
      return (
        m.title.toLowerCase().includes(q) ||
        m.goal.toLowerCase().includes(q) ||
        m.owner_agent_id.toLowerCase().includes(q)
      );
    });
  }, [missions, filter, search]);

  const activeMission =
    filteredMissions.find((m) => m.id === selectedMissionId) ??
    filteredMissions[0] ??
    null;
  const activeDetail = activeMission ? missionDetailById[activeMission.id] ?? null : null;

  // Always derive pending approvals from live `activityStore.approvals` so approved items
  // clear instantaneously even if `activeDetail` holds an older REST snapshot.
  const liveMissionApprovals = useMemo(() => {
    if (!activeMission) return [];
    const threadIds = new Set<string>();
    if (activeMission.coordinator_thread_id) threadIds.add(activeMission.coordinator_thread_id);
    if (activeDetail) {
      for (const run of activeDetail.runs) {
        if (run.thread_id) threadIds.add(run.thread_id);
      }
      for (const step of activeDetail.steps) {
        if (step.thread_id) threadIds.add(step.thread_id);
      }
      if (activeDetail.swarm?.swarm) {
        if (activeDetail.swarm.swarm.coordinator_thread_id) {
          threadIds.add(activeDetail.swarm.swarm.coordinator_thread_id);
        }
        for (const w of activeDetail.swarm.swarm.workers) {
          if (w.thread_id) threadIds.add(w.thread_id);
        }
      }
    }
    const detailApprovalIds = new Set(
      (activeDetail?.pending_approvals ?? []).map((a) => a.id)
    );
    return approvals.filter(
      (a) =>
        a.status === "pending" &&
        (a.mission_id === activeMission.id ||
          threadIds.has(a.thread_id) ||
          detailApprovalIds.has(a.id))
    );
  }, [activeMission, activeDetail, approvals]);

  useEffect(() => {
    if (!activeMission) return;
    setEditingBudget(false);
    setGoalExpanded(false);
    setEditTokens(String(activeMission.budget.max_tokens ?? 500_000));
    setEditTools(String(activeMission.budget.max_tool_calls ?? 60));
    setEditWall(String(activeMission.budget.max_wall_clock_secs ?? 900));
    if (activeMission.mode === "swarm" && activeMission.swarm_id) {
      if (selectedSwarmId !== activeMission.swarm_id) {
        missionsActions.setSelectedSwarmId(activeMission.swarm_id);
      }
      setDetailTab("board");
    } else {
      setDetailTab("overview");
    }
    // Only reset tab/editor state when switching to a different mission
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [activeMission?.id]);

  const handleSetSubTab = (next: MissionsSubTab) => {
    navigationActions.openSurface("missions", { subTab: next });
  };

  const handleCreateMission = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!newGoal.trim() || creating) return;
    setCreating(true);
    try {
      const budget: MissionBudget =
        newPreset === "custom"
          ? {
              profile: "custom",
              max_tokens: Number(customTokens) || 500_000,
              max_tool_calls: Number(customTools) || 60,
              max_wall_clock_secs: Number(customWall) || 900,
              max_workers: newMode === "swarm" ? 3 : 1,
              warn_threshold_pct: 80,
            }
          : livePresets[newPreset];
      const res = await missionsActions.createMission({
        title: newTitle.trim() || undefined,
        goal: newGoal.trim(),
        mode: newMode,
        owner_agent_id: newOwner || "jarvis",
        working_directory: defaultWorkingDirectory || undefined,
        budget,
        auto_start: true,
      });
      setCreateOpen(false);
      setNewTitle("");
      setNewGoal("");
      emitToast({
        kind: "ok",
        title: "Mission launched",
        detail: res.mission.title,
      });
    } catch (err) {
      emitToast({
        kind: "err",
        title: "Failed to launch mission",
        detail: err instanceof Error ? err.message : undefined,
      });
    } finally {
      setCreating(false);
    }
  };

  const runMissionAction = async (key: string, fn: () => Promise<void>, okMsg?: string) => {
    setBusyAction(key);
    try {
      await fn();
      if (okMsg) emitToast({ kind: "ok", title: okMsg });
    } catch (err) {
      emitToast({
        kind: "err",
        title: "Mission action failed",
        detail: err instanceof Error ? err.message : undefined,
      });
    } finally {
      setBusyAction(null);
    }
  };

  const handleSwarmsLoaded = useCallback((nextSwarms: SwarmRecord[]) => {
    missionsActions.setSwarms(nextSwarms);
    chatActions.syncThreadsWithSelectionFallback(chatStore.getState().threads, nextSwarms);
  }, []);

  const showLegacySwarmFallback = missions.length === 0 && swarms.length > 0;
  const missionsCount = missions.length || swarms.length;
  const activeStepCount = activeDetail?.steps.length ?? activeMission?.step_count ?? 0;
  const activeDeliverableCount =
    activeDetail?.deliverables.length ?? activeMission?.deliverable_count ?? 0;
  const isBoardStage = detailTab === "board" && activeMission?.mode === "swarm";

  return (
    <div className="sf-surface cm-missions-surface">
      <div className="sf-subbar">
        <div className="cm-top-tabs" role="tablist" aria-label="Missions views">
          <button
            type="button"
            role="tab"
            aria-selected={subTab === "active"}
            className={`cm-top-tab ${subTab === "active" ? "active" : ""}`}
            onClick={() => handleSetSubTab("active")}
          >
            <span>Missions</span>
            {missionsCount > 0 && <span className="cm-top-tab-count">{missionsCount}</span>}
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={subTab === "deliverables"}
            className={`cm-top-tab ${subTab === "deliverables" ? "active" : ""}`}
            onClick={() => handleSetSubTab("deliverables")}
          >
            <span>Deliverables</span>
            {deliverables.length > 0 && (
              <span className="cm-top-tab-count">{deliverables.length}</span>
            )}
          </button>
        </div>

        <div className="cm-subbar-right">
          <button
            type="button"
            className={`cm-quiet-link ${subTab === "schedules" ? "active" : ""}`}
            onClick={() => handleSetSubTab("schedules")}
            title="View recurring schedules and automations"
          >
            <span>Schedules</span>
            {automations.length > 0 && (
              <span className="cm-top-tab-count">{automations.length}</span>
            )}
          </button>

          {subTab === "active" && (
            <button
              type="button"
              className="btn-primary btn-xs"
              onClick={() => setCreateOpen(true)}
            >
              + New Mission
            </button>
          )}
        </div>
      </div>

      <div className="sf-body">
        {subTab === "schedules" && (
          <AutomationsView
            automations={automations}
            integrations={integrations}
            harnessStatus={harnessStatus}
            providersStatus={providersStatus}
            onRefresh={async () => {
              await Promise.all([
                missionsActions.refreshAutomations(),
                missionsActions.refreshMissions(),
              ]);
            }}
            onOpenThread={(tid) => chatActions.selectThread(tid, true)}
            onOpenInStudio={(agentId) =>
              navigationActions.openSurface("workforce", {
                subTab: "specialists",
                agentId,
              })
            }
          />
        )}

        {subTab === "deliverables" && (
          <DeliverablesGallery
            deliverables={deliverables}
            loading={loadingDeliverables}
            onRefresh={() => void missionsActions.refreshDeliverables()}
            onOpenMission={(mid) => {
              missionsActions.setSelectedMissionId(mid);
              handleSetSubTab("active");
            }}
          />
        )}

        {subTab === "active" && showLegacySwarmFallback && (
          <SwarmBoard
            agents={agents}
            availableModels={availableModels}
            defaultWorkingDirectory={defaultWorkingDirectory}
            swarmRevision={swarmRevision}
            initialSwarmId={selectedSwarmId}
            onOpenThread={(tid) => chatActions.selectThread(tid, true)}
            onSwarmsLoaded={handleSwarmsLoaded}
            approvals={approvals}
            onDecideApproval={activityActions.decideApproval}
            onOpenApprovals={() =>
              navigationActions.openSurface("activity", { subTab: "approvals" })
            }
          />
        )}

        {subTab === "active" && !showLegacySwarmFallback && (
          <div className="sf-master-detail cm-master-detail">
            <aside className="sf-list-pane cm-list-pane">
              <div className="sf-filter-row">
                <input
                  type="text"
                  className="sf-input cm-search-input"
                  placeholder="Search missions…"
                  value={search}
                  onChange={(e) => setSearch(e.target.value)}
                />
              </div>

              <div className="cm-filter-segmented" role="tablist" aria-label="Filter missions">
                {(
                  [
                    ["all", "All"],
                    ["active", "Active"],
                    ["attention", "Input"],
                    ["done", "Done"],
                  ] as Array<[MissionFilter, string]>
                ).map(([id, label]) => (
                  <button
                    key={id}
                    type="button"
                    role="tab"
                    aria-selected={filter === id}
                    className={`cm-filter-seg ${filter === id ? "active" : ""}`}
                    onClick={() => setFilter(id)}
                  >
                    <span>{label}</span>
                    {id === "attention" && attentionCount > 0 && (
                      <span className="cm-filter-dot" aria-hidden="true" />
                    )}
                  </button>
                ))}
              </div>

              <div className="sf-list-scroll">
                {filteredMissions.length === 0 ? (
                  <div className="sf-empty-state">
                    {missions.length === 0 ? (
                      <>
                        No missions yet. Click <strong>+ New Mission</strong> or promote any Chat
                        thread to launch bounded async work.
                      </>
                    ) : (
                      "No missions match this filter."
                    )}
                  </div>
                ) : (
                  filteredMissions.map((m) => {
                    const selected = activeMission?.id === m.id;
                    return (
                      <button
                        key={m.id}
                        type="button"
                        className={`sf-list-card cm-list-card ${selected ? "active" : ""}`}
                        onClick={() => missionsActions.setSelectedMissionId(m.id)}
                      >
                        <div className="sf-list-card-top">
                          <span className="sf-list-card-title truncate" title={m.title}>
                            {m.title}
                          </span>
                          <span className="cm-list-card-mode">
                            {m.mode === "swarm" ? "Swarm" : "Single"}
                          </span>
                        </div>
                        <div className="sf-list-card-row">
                          <MissionStatusBadge status={m.status} />
                          <span
                            className="sf-list-card-meta truncate"
                            title={m.owner_agent_id}
                          >
                            {m.deliverable_count > 0
                              ? `${m.deliverable_count} deliv · `
                              : ""}
                            {m.owner_agent_id}
                          </span>
                        </div>
                        {budgetsEnabled && (
                          <MissionBudgetMeter
                            budget={m.budget}
                            usage={m.usage}
                            breach={m.budget_breach}
                            compact
                          />
                        )}
                      </button>
                    );
                  })
                )}
              </div>
            </aside>

            <section className="sf-detail-pane cm-detail-pane">
              {!activeMission ? (
                <div className="sf-empty-state">
                  Select a mission to inspect progress, live safety budgets, workers, and
                  deliverables.
                </div>
              ) : (
                <div className={`sf-detail-inner cm-detail-inner ${isBoardStage ? "is-board-view" : ""}`}>
                  <header className="cm-detail-head">
                    <div className="cm-detail-head-top">
                      <div className="cm-detail-head-main">
                        <div className="cm-title-row">
                          <h3>{activeMission.title}</h3>
                          <MissionStatusBadge status={activeMission.status} />
                          <span className="cm-mode-meta">
                            {activeMission.mode === "swarm" ? "Swarm" : "Single"} ·{" "}
                            {activeMission.owner_agent_id}
                          </span>
                        </div>
                        <button
                          type="button"
                          className="cm-goal-btn"
                          onClick={() => setGoalExpanded((v) => !v)}
                          title={goalExpanded ? "Click to collapse goal" : "Click to expand goal"}
                        >
                          <p className={`cm-goal-text ${goalExpanded ? "is-expanded" : ""}`}>
                            {activeMission.goal}
                          </p>
                        </button>
                      </div>

                      <div className="sf-btn-group">
                        {activeMission.coordinator_thread_id && (
                          <button
                            type="button"
                            className="btn-ghost btn-xs"
                            onClick={() =>
                              chatActions.selectThread(activeMission.coordinator_thread_id!, true)
                            }
                          >
                            Open Chat ↗
                          </button>
                        )}
                        {isActiveMissionStatus(activeMission.status) && (
                          <button
                            type="button"
                            className="btn-secondary btn-xs"
                            disabled={busyAction !== null}
                            onClick={() =>
                              void runMissionAction(
                                "cancel",
                                () =>
                                  missionsActions
                                    .cancelMission(activeMission.id, { reason: "Stopped by user" })
                                    .then(() => undefined),
                                "Mission canceled"
                              )
                            }
                          >
                            Stop
                          </button>
                        )}
                        <button
                          type="button"
                          className="btn-ghost btn-xs"
                          disabled={busyAction !== null}
                          onClick={() =>
                            void runMissionAction(
                              "delete",
                              () => missionsActions.deleteMission(activeMission.id),
                              "Mission deleted"
                            )
                          }
                        >
                          Delete
                        </button>
                      </div>
                    </div>

                    {/* Compact 1-Line Inline Safety Budget Meter inside Header (hidden when !budgetsEnabled) */}
                    {budgetsEnabled && (
                      <>
                        <MissionBudgetMeter
                          budget={activeMission.budget}
                          usage={activeMission.usage}
                          breach={activeMission.budget_breach}
                          inline
                          action={
                            <button
                              type="button"
                              className={`cm-budget-adjust-btn ${editingBudget ? "is-open" : ""}`}
                              onClick={() => setEditingBudget((v) => !v)}
                              aria-expanded={editingBudget}
                            >
                              {editingBudget ? "Close" : "Adjust"}
                            </button>
                          }
                        />
                        {editingBudget && (
                          <div className="cm-budget-editor">
                            <label>
                              Max tokens
                              <input
                                type="number"
                                className="sf-input"
                                value={editTokens}
                                onChange={(e) => setEditTokens(e.target.value)}
                              />
                            </label>
                            <label>
                              Max tools
                              <input
                                type="number"
                                className="sf-input"
                                value={editTools}
                                onChange={(e) => setEditTools(e.target.value)}
                              />
                            </label>
                            <label>
                              Max active secs
                              <input
                                type="number"
                                className="sf-input"
                                value={editWall}
                                onChange={(e) => setEditWall(e.target.value)}
                              />
                            </label>
                            <button
                              type="button"
                              className="btn-primary btn-xs"
                              disabled={busyAction !== null}
                              onClick={() =>
                                void runMissionAction(
                                  "budget",
                                  async () => {
                                    await missionsActions.updateMissionBudget(activeMission.id, {
                                      ...activeMission.budget,
                                      profile: "custom",
                                      max_tokens: Number(editTokens) || undefined,
                                      max_tool_calls: Number(editTools) || undefined,
                                      max_wall_clock_secs: Number(editWall) || undefined,
                                    });
                                    setEditingBudget(false);
                                  },
                                  "Mission budget updated"
                                )
                              }
                            >
                              Save
                            </button>
                          </div>
                        )}
                      </>
                    )}
                  </header>

                  {/* Budget-Paused Recovery Banner */}
                  {activeMission.status === "paused_budget" && (
                    <div className="sf-alert-banner sf-alert-warn" role="alert">
                      <div className="sf-banner-copy">
                        <strong>Budget cap reached</strong>
                        <p>
                          {activeMission.budget_breach
                            ? `${activeMission.budget_breach.dimension.replace(/_/g, " ")}: ${Math.round(
                                activeMission.budget_breach.observed
                              ).toLocaleString()} / ${Math.round(
                                activeMission.budget_breach.limit
                              ).toLocaleString()}.`
                            : activeMission.pause_reason || "Mission paused cleanly by safety watchdog."}
                        </p>
                      </div>
                      <div className="sf-btn-group">
                        <button
                          type="button"
                          className="btn-primary btn-xs"
                          disabled={busyAction !== null}
                          onClick={() =>
                            void runMissionAction(
                              "extend",
                              () =>
                                missionsActions
                                  .resumeMission(activeMission.id, {
                                    budget_override: computeExtendedBudget(activeMission),
                                    retry_interrupted_steps: true,
                                  })
                                  .then(() => undefined),
                              "Budget extended (+50%) and mission resumed"
                            )
                          }
                        >
                          +50% Budget &amp; Resume
                        </button>
                        <button
                          type="button"
                          className="btn-secondary btn-xs"
                          disabled={busyAction !== null}
                          onClick={() =>
                            void runMissionAction(
                              "complete",
                              () =>
                                missionsActions
                                  .completeMission(activeMission.id, { accept_partial: true })
                                  .then(() => undefined),
                              "Mission completed with partial output"
                            )
                          }
                        >
                          Complete Partial
                        </button>
                        <button
                          type="button"
                          className="btn-ghost btn-xs"
                          disabled={busyAction !== null}
                          onClick={() =>
                            void runMissionAction(
                              "fail",
                              () =>
                                missionsActions
                                  .failMission(activeMission.id, {
                                    reason: "Stopped after budget pause",
                                  })
                                  .then(() => undefined),
                              "Mission marked failed"
                            )
                          }
                        >
                          Mark Failed
                        </button>
                      </div>
                    </div>
                  )}

                  {/* Interrupted Recovery Banner (daemon restart) */}
                  {activeMission.status === "interrupted" && (
                    <div className="sf-alert-banner sf-alert-warn" role="alert">
                      <div className="sf-banner-copy">
                        <strong>Mission interrupted by daemon restart</strong>
                        <p>
                          {activeMission.pause_reason ||
                            "In-flight work was safely halted when jarvisd restarted. Resume to continue or mark failed."}
                        </p>
                      </div>
                      <div className="sf-btn-group">
                        <button
                          type="button"
                          className="btn-primary btn-xs"
                          disabled={busyAction !== null}
                          onClick={() =>
                            void runMissionAction(
                              "resume",
                              () =>
                                missionsActions
                                  .resumeMission(activeMission.id, {
                                    retry_interrupted_steps: true,
                                  })
                                  .then(() => undefined),
                              "Mission resumed"
                            )
                          }
                        >
                          Resume Mission
                        </button>
                        <button
                          type="button"
                          className="btn-ghost btn-xs"
                          disabled={busyAction !== null}
                          onClick={() =>
                            void runMissionAction(
                              "fail",
                              () =>
                                missionsActions
                                  .failMission(activeMission.id, {
                                    reason: "Marked failed after restart",
                                  })
                                  .then(() => undefined),
                              "Mission marked failed"
                            )
                          }
                        >
                          Mark Failed
                        </button>
                      </div>
                    </div>
                  )}

                  {/* Clean Detail View Tabs */}
                  <div className="cm-detail-tabs" role="tablist">
                    <button
                      type="button"
                      role="tab"
                      aria-selected={detailTab === "overview"}
                      className={`cm-detail-tab ${detailTab === "overview" ? "active" : ""}`}
                      onClick={() => setDetailTab("overview")}
                    >
                      <span>Overview</span>
                      {activeStepCount > 0 && (
                        <span className="cm-detail-tab-count">{activeStepCount}</span>
                      )}
                    </button>
                    {activeMission.mode === "swarm" && (
                      <button
                        type="button"
                        role="tab"
                        aria-selected={detailTab === "board"}
                        className={`cm-detail-tab ${detailTab === "board" ? "active" : ""}`}
                        onClick={() => setDetailTab("board")}
                      >
                        Swarm Board
                      </button>
                    )}
                    <button
                      type="button"
                      role="tab"
                      aria-selected={detailTab === "deliverables"}
                      className={`cm-detail-tab ${detailTab === "deliverables" ? "active" : ""} ${
                        activeDeliverableCount === 0 && detailTab !== "deliverables"
                          ? "is-muted"
                          : ""
                      }`}
                      onClick={() => setDetailTab("deliverables")}
                    >
                      <span>Deliverables</span>
                      {activeDeliverableCount > 0 && (
                        <span className="cm-detail-tab-count">{activeDeliverableCount}</span>
                      )}
                    </button>
                  </div>

                  <div
                    className={`cm-detail-stage ${
                      detailTab === "overview" ? "is-overview" : ""
                    }`}
                  >
                    {detailTab === "board" && activeMission.mode === "swarm" && (
                      <SwarmBoard
                        embedded
                        lockedSwarmId={
                          activeMission.swarm_id ??
                          activeDetail?.swarm?.swarm.id ??
                          selectedSwarmId
                        }
                        agents={agents}
                        availableModels={availableModels}
                        defaultWorkingDirectory={
                          activeMission.working_directory || defaultWorkingDirectory
                        }
                        swarmRevision={swarmRevision}
                        initialSwarmId={
                          activeMission.swarm_id ??
                          activeDetail?.swarm?.swarm.id ??
                          selectedSwarmId
                        }
                        onOpenThread={(tid) => chatActions.selectThread(tid, true)}
                        approvals={approvals}
                        onDecideApproval={activityActions.decideApproval}
                      />
                    )}

                    {detailTab === "deliverables" && (
                      <DeliverablesGallery
                        deliverables={activeDetail?.deliverables ?? []}
                        onRefresh={() => void missionsActions.loadMissionDetail(activeMission.id)}
                      />
                    )}

                    {detailTab === "overview" && (
                      <div className="sf-overview-stack">
                        {liveMissionApprovals.length > 0 && (
                          <div className="sf-banner sf-banner-warn" role="status">
                            <div className="sf-banner-copy">
                              <strong>
                                Waiting on approval ({liveMissionApprovals.length}):{" "}
                                <code>{liveMissionApprovals[0].tool_name}</code>
                              </strong>
                              <span>
                                {liveMissionApprovals[0].reason ||
                                  "Review pending approval in Activity to resume this mission."}
                              </span>
                            </div>
                            <div className="sf-btn-group">
                              <button
                                type="button"
                                className="btn-primary btn-xs"
                                onClick={() =>
                                  navigationActions.openSurface("activity", {
                                    subTab: "approvals",
                                  })
                                }
                              >
                                Review in Activity →
                              </button>
                            </div>
                          </div>
                        )}

                        {activeDetail && activeDetail.pending_clarifications.length > 0 && (
                          <div className="sf-card-block">
                            <div className="section-label">WAITING FOR INPUT</div>
                            <div className="stack">
                              {activeDetail.pending_clarifications.map((c) => (
                                <ClarificationCard
                                  key={c.id}
                                  item={c}
                                  onAnswer={async (id, payload) => {
                                    await activityActions.answerClarification(id, payload);
                                  }}
                                />
                              ))}
                            </div>
                          </div>
                        )}

                        <div className="sf-card-block">
                          <div className="section-label">
                            STEPS ({activeDetail?.steps.length ?? 0})
                          </div>
                          {!activeDetail || activeDetail.steps.length === 0 ? (
                            <div className="empty-hint">No recorded mission steps yet.</div>
                          ) : (
                            <div className="sf-step-list">
                              {activeDetail.steps.map((step) => (
                                <div key={step.id} className="sf-step-row">
                                  <div className="sf-step-main">
                                    <div className="sf-title-row">
                                      <strong className="sf-step-title">{step.title}</strong>
                                      <MissionStatusBadge status={step.status} />
                                      <span className="sf-mini-tag">{step.step_kind}</span>
                                      {step.archetype && (
                                        <span className="sf-mini-tag">{step.archetype}</span>
                                      )}
                                    </div>
                                    <div className="sf-list-card-meta">
                                      <span>{step.roster_name || step.agent_id}</span>
                                      <span>·</span>
                                      <span>{step.tool_calls_count} tools</span>
                                      {step.summary && (
                                        <>
                                          <span>·</span>
                                          <span
                                            className="sf-step-summary truncate"
                                            title={step.summary}
                                          >
                                            {step.summary}
                                          </span>
                                        </>
                                      )}
                                    </div>
                                  </div>
                                  {step.thread_id && (
                                    <button
                                      type="button"
                                      className="btn-ghost btn-xs"
                                      onClick={() =>
                                        chatActions.selectThread(step.thread_id!, true)
                                      }
                                    >
                                      Thread ↗
                                    </button>
                                  )}
                                </div>
                              ))}
                            </div>
                          )}
                        </div>

                        {activeDetail && activeDetail.events.length > 0 && (
                          <div className="sf-card-block">
                            <div className="section-label">
                              LIFECYCLE TIMELINE ({activeDetail.events.length})
                            </div>
                            <div className="sf-event-timeline">
                              {activeDetail.events.slice(-20).reverse().map((ev) => (
                                <div key={ev.id} className="sf-event-row">
                                  <span className="sf-mini-tag">{ev.kind}</span>
                                  <span className="sf-event-summary">{ev.summary}</span>
                                  <span className="sf-event-time">
                                    {new Date(ev.created_at).toLocaleTimeString()}
                                  </span>
                                </div>
                              ))}
                            </div>
                          </div>
                        )}
                      </div>
                    )}
                  </div>
                </div>
              )}
            </section>
          </div>
        )}
      </div>

      {/* Create Mission Modal */}
      {createOpen && (
        <div
          className="sf-modal-backdrop"
          role="dialog"
          aria-modal="true"
          aria-label="New Mission"
          onClick={(e) => e.target === e.currentTarget && setCreateOpen(false)}
        >
          <form className="sf-modal-card" onSubmit={(e) => void handleCreateMission(e)}>
            <div className="sf-modal-head">
              <h3>Launch New Mission</h3>
              <button
                type="button"
                className="sf-modal-close"
                aria-label="Close"
                onClick={() => setCreateOpen(false)}
              >
                ×
              </button>
            </div>

            <label className="sf-field">
              <span>Goal</span>
              <textarea
                className="sf-textarea"
                rows={3}
                required
                placeholder="Describe the objective, expected deliverable, and any constraints…"
                value={newGoal}
                onChange={(e) => setNewGoal(e.target.value)}
              />
            </label>

            <div className="sf-field-grid">
              <label className="sf-field">
                <span>Title (optional)</span>
                <input
                  type="text"
                  className="sf-input"
                  placeholder="Auto-derived from goal if blank"
                  value={newTitle}
                  onChange={(e) => setNewTitle(e.target.value)}
                />
              </label>

              <label className="sf-field">
                <span>Execution Mode</span>
                <select
                  className="sf-select"
                  value={newMode}
                  onChange={(e) => setNewMode(e.target.value as MissionMode)}
                >
                  <option value="single">Single Specialist</option>
                  <option value="swarm">Multi-Worker Swarm</option>
                </select>
              </label>

              <label className="sf-field">
                <span>Owner Specialist</span>
                <select
                  className="sf-select"
                  value={newOwner}
                  onChange={(e) => setNewOwner(e.target.value)}
                >
                  <option value="jarvis">Jarvis (Coordinator)</option>
                  {agents
                    .filter((a) => a.id !== "jarvis" && !a.archived)
                    .map((a) => (
                      <option key={a.id} value={a.id}>
                        {a.name} (@{a.id})
                      </option>
                    ))}
                </select>
              </label>

              {budgetsEnabled && (
                <label className="sf-field">
                  <span>Budget Profile</span>
                  <select
                    className="sf-select"
                    value={newPreset}
                    onChange={(e) => setNewPreset(e.target.value as BudgetProfile)}
                  >
                    <option value="quick">
                      {formatBudgetPresetOption("quick", livePresets.quick)}
                    </option>
                    <option value="standard">
                      {formatBudgetPresetOption("standard", livePresets.standard)}
                    </option>
                    <option value="deep">
                      {formatBudgetPresetOption("deep", livePresets.deep)}
                    </option>
                    <option value="custom">Custom limits…</option>
                  </select>
                </label>
              )}
            </div>

            {budgetsEnabled && newPreset === "custom" && (
              <div className="sf-field-grid-3">
                <label className="sf-field">
                  <span>Max Tokens</span>
                  <input
                    type="number"
                    className="sf-input"
                    value={customTokens}
                    onChange={(e) => setCustomTokens(e.target.value)}
                  />
                </label>
                <label className="sf-field">
                  <span>Max Tool Calls</span>
                  <input
                    type="number"
                    className="sf-input"
                    value={customTools}
                    onChange={(e) => setCustomTools(e.target.value)}
                  />
                </label>
                <label className="sf-field">
                  <span>Max Active Wall-Clock (secs)</span>
                  <input
                    type="number"
                    className="sf-input"
                    value={customWall}
                    onChange={(e) => setCustomWall(e.target.value)}
                  />
                </label>
              </div>
            )}

            <div className="sf-modal-foot">
              <button
                type="button"
                className="btn-ghost"
                onClick={() => setCreateOpen(false)}
              >
                Cancel
              </button>
              <button type="submit" className="btn-primary" disabled={creating || !newGoal.trim()}>
                {creating ? "Launching…" : "Launch Mission"}
              </button>
            </div>
          </form>
        </div>
      )}
    </div>
  );
};
