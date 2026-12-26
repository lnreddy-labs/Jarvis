import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { jarvisClient } from "../lib/client";
import { emitToast } from "../lib/toast";
import type {
  AutomationRecord,
  AutomationRunSummary,
  BusEvent,
  EventRecipesResponse,
} from "../types/jarvis";
import { AutomationDetailPane } from "./automations/AutomationDetailPane";
import { AutomationEditorModal } from "./automations/AutomationEditorModal";
import { AutomationListPane } from "./automations/AutomationListPane";
import { AutomationRunHistoryView } from "./automations/AutomationRunHistoryView";
import { AutomationsFilterBar, AutomationsHeader } from "./automations/AutomationsHeader";
import {
  applyGeneratedAgentToDraft,
  buildTriggersFromDraft,
  buildUpsertPayloadFromDraft,
  createEmptyDraft,
  draftFromAutomation,
  validateEditorDraft,
} from "./automations/draftHelpers";
import {
  concreteTestTopic,
  defaultOnceParts,
  extractInboxSource,
  findOnceTrigger,
  isOnceAutomation,
  isWaitingRunStatus,
  primaryScheduleSummary,
  primaryTriggerCategory,
  resolveWebhookSamplePayload,
  statusPillMeta,
} from "./automations/scheduleHelpers";
import type {
  AggregatedAutomationRun,
  AutomationsBanner,
  AutomationsViewProps,
  DetailTab,
  EditorDraft,
  FilterMode,
  RunHistoryStatusFilter,
  TopViewMode,
  ViewTab,
} from "./automations/types";
import "./AutomationsView.css";

export type { AutomationsViewProps } from "./automations/types";

export const AutomationsView: React.FC<AutomationsViewProps> = ({
  automations,
  integrations,
  harnessStatus,
  providersStatus,
  onRefresh,
  onOpenThread,
  onOpenInStudio,
}) => {
  const [viewMode, setViewMode] = useState<TopViewMode>("automations");
  const [filterMode, setFilterMode] = useState<FilterMode>("all");
  const [viewTab, setViewTab] = useState<ViewTab>("active");
  const [archivingId, setArchivingId] = useState<string | null>(null);
  const [search, setSearch] = useState("");
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [detailTab, setDetailTab] = useState<DetailTab>("overview");
  const lastAutoSelectedIdRef = useRef<string | null>(null);
  const [historyStatusFilter, setHistoryStatusFilter] = useState<RunHistoryStatusFilter>("all");
  const [historyAutomationFilter, setHistoryAutomationFilter] = useState<string>("all");
  const [historySearch, setHistorySearch] = useState("");
  const [nowMs, setNowMs] = useState(() => Date.now());
  const [togglingId, setTogglingId] = useState<string | null>(null);
  const [runningId, setRunningId] = useState<string | null>(null);
  const [replayingRunId, setReplayingRunId] = useState<string | null>(null);
  const [exportingAuditRunId, setExportingAuditRunId] = useState<string | null>(null);
  const [confirmDeleteId, setConfirmDeleteId] = useState<string | null>(null);
  const [deletingId, setDeletingId] = useState<string | null>(null);
  const [banner, setBanner] = useState<AutomationsBanner | null>(null);

  // Modal state
  const [editorDraft, setEditorDraft] = useState<EditorDraft | null>(null);
  const [aiDraftPrompt, setAiDraftPrompt] = useState("");
  const [generatingAi, setGeneratingAi] = useState(false);
  const [saving, setSaving] = useState(false);
  const [editorError, setEditorError] = useState<string | null>(null);
  const [eventRecipes, setEventRecipes] = useState<EventRecipesResponse | null>(null);
  const [testingEventTopic, setTestingEventTopic] = useState<string | null>(null);
  const [pickingDir, setPickingDir] = useState(false);
  const [pickingWatchDir, setPickingWatchDir] = useState(false);
  const [matchedEvents, setMatchedEvents] = useState<BusEvent[]>([]);
  const [loadingMatchedEvents, setLoadingMatchedEvents] = useState(false);
  const [expandedEventId, setExpandedEventId] = useState<string | null>(null);
  const matchedEventsReqSeqRef = useRef(0);

  useEffect(() => {
    const id = window.setInterval(() => setNowMs(Date.now()), 15000);
    return () => window.clearInterval(id);
  }, []);

  useEffect(() => {
    let active = true;
    jarvisClient
      .getEventRecipes()
      .then((res) => {
        if (active) setEventRecipes(res);
      })
      .catch(() => {
        // Fallback defaults handle unavailable recipe endpoint cleanly
      });
    return () => {
      active = false;
    };
  }, []);

  const filtered = useMemo(() => {
    const q = search.trim().toLowerCase();
    return automations.filter((a) => {
      if (viewTab === "archived" ? !a.archived : !!a.archived) return false;
      if (viewTab === "onetime" && !isOnceAutomation(a)) return false;
      if (filterMode === "active" && !a.enabled) return false;
      if (filterMode === "paused" && a.enabled) return false;
      if (filterMode === "scheduled" && primaryTriggerCategory(a.triggers) !== "scheduled")
        return false;
      if (filterMode === "event" && primaryTriggerCategory(a.triggers) !== "event") return false;
      if (filterMode === "manual" && primaryTriggerCategory(a.triggers) !== "manual")
        return false;
      if (!q) return true;
      return (
        a.name.toLowerCase().includes(q) ||
        a.id.toLowerCase().includes(q) ||
        a.description.toLowerCase().includes(q) ||
        primaryScheduleSummary(a.triggers).toLowerCase().includes(q)
      );
    });
  }, [automations, filterMode, search, viewTab]);

  const tabCounts = useMemo(() => {
    let active = 0;
    let onetime = 0;
    let archived = 0;
    for (const a of automations) {
      if (a.archived) {
        archived += 1;
      } else {
        active += 1;
        if (isOnceAutomation(a)) onetime += 1;
      }
    }
    return { active, onetime, archived };
  }, [automations]);

  useEffect(() => {
    if (selectedId && filtered.some((a) => a.id === selectedId)) return;
    setSelectedId(filtered[0]?.id ?? null);
  }, [automations, filtered, selectedId]);

  const selected = useMemo(
    () => automations.find((a) => a.id === selectedId) ?? null,
    [automations, selectedId]
  );

  const selectedReactiveAgentId = useMemo(() => {
    if (!selected) return null;
    const hasReactive = selected.triggers.some(
      (t) => t.type === "event" || t.type === "watch-folder"
    );
    return hasReactive ? selected.id : null;
  }, [selected]);

  const fetchMatchedEvents = useCallback(async (agentId: string) => {
    const seq = ++matchedEventsReqSeqRef.current;
    setLoadingMatchedEvents(true);
    try {
      const res = await jarvisClient.listAutomationEvents(agentId);
      if (matchedEventsReqSeqRef.current !== seq) return;
      const sorted = [...(res.events ?? [])]
        .sort((a, b) => (Date.parse(b.created_at) || 0) - (Date.parse(a.created_at) || 0))
        .slice(0, 10);
      setMatchedEvents(sorted);
    } catch {
      if (matchedEventsReqSeqRef.current !== seq) return;
      setMatchedEvents([]);
    } finally {
      if (matchedEventsReqSeqRef.current === seq) {
        setLoadingMatchedEvents(false);
      }
    }
  }, []);

  useEffect(() => {
    setExpandedEventId(null);
    if (!selectedReactiveAgentId) {
      matchedEventsReqSeqRef.current += 1;
      setMatchedEvents([]);
      setLoadingMatchedEvents(false);
      return;
    }
    void fetchMatchedEvents(selectedReactiveAgentId);
  }, [selectedReactiveAgentId, fetchMatchedEvents]);

  useEffect(() => {
    if (!selected) {
      lastAutoSelectedIdRef.current = null;
      return;
    }
    if (lastAutoSelectedIdRef.current !== selected.id) {
      lastAutoSelectedIdRef.current = selected.id;
      setDetailTab(
        selected.total_runs > 0 || selected.recent_runs.length > 0 ? "history" : "overview"
      );
    }
  }, [selected]);

  useEffect(() => {
    if (
      historyAutomationFilter !== "all" &&
      !automations.some((a) => a.id === historyAutomationFilter)
    ) {
      setHistoryAutomationFilter("all");
    }
  }, [automations, historyAutomationFilter]);

  const selectedRuns = useMemo(() => {
    if (!selected) return [];
    const byId = new Map<string, AutomationRunSummary>();
    const candidates = selected.last_run
      ? [...selected.recent_runs, selected.last_run]
      : selected.recent_runs;
    for (const run of candidates) {
      if (!byId.has(run.id)) byId.set(run.id, run);
    }
    return Array.from(byId.values()).sort(
      (a, b) => (Date.parse(b.started_at) || 0) - (Date.parse(a.started_at) || 0)
    );
  }, [selected]);

  const allRuns = useMemo<AggregatedAutomationRun[]>(() => {
    const byId = new Map<string, AggregatedAutomationRun>();
    for (const auto of automations) {
      const candidates = auto.last_run
        ? [...auto.recent_runs, auto.last_run]
        : auto.recent_runs;
      for (const run of candidates) {
        if (!byId.has(run.id)) {
          byId.set(run.id, {
            ...run,
            automationId: auto.id,
            automationName: auto.name,
          });
        }
      }
    }
    return Array.from(byId.values()).sort(
      (a, b) => (Date.parse(b.started_at) || 0) - (Date.parse(a.started_at) || 0)
    );
  }, [automations]);

  const historyScopedRuns = useMemo(() => {
    if (historyAutomationFilter === "all") return allRuns;
    return allRuns.filter((r) => r.automationId === historyAutomationFilter);
  }, [allRuns, historyAutomationFilter]);

  const historyStatusCounts = useMemo(() => {
    let completed = 0;
    let running = 0;
    let waiting = 0;
    let failed = 0;
    for (const run of historyScopedRuns) {
      if (run.status === "completed") completed += 1;
      else if (run.status === "running") running += 1;
      else if (isWaitingRunStatus(run.status)) waiting += 1;
      else if (run.status === "failed") failed += 1;
    }
    return {
      all: historyScopedRuns.length,
      completed,
      running,
      waiting,
      failed,
    };
  }, [historyScopedRuns]);

  const filteredRuns = useMemo(() => {
    const q = historySearch.trim().toLowerCase();
    return historyScopedRuns.filter((run) => {
      if (historyStatusFilter === "completed" && run.status !== "completed") return false;
      if (historyStatusFilter === "running" && run.status !== "running") return false;
      if (historyStatusFilter === "waiting" && !isWaitingRunStatus(run.status)) return false;
      if (historyStatusFilter === "failed" && run.status !== "failed") return false;
      if (!q) return true;
      const pill = statusPillMeta(run.status);
      return (
        run.automationName.toLowerCase().includes(q) ||
        run.automationId.toLowerCase().includes(q) ||
        run.trigger_source.toLowerCase().includes(q) ||
        run.id.toLowerCase().includes(q) ||
        run.thread_id.toLowerCase().includes(q) ||
        pill.label.toLowerCase().includes(q) ||
        (run.error ? run.error.toLowerCase().includes(q) : false)
      );
    });
  }, [historyScopedRuns, historyStatusFilter, historySearch]);

  const stats = useMemo(() => {
    let active = 0;
    let running = 0;
    let totalRuns = 0;
    let failedRuns = 0;
    for (const a of automations) {
      if (a.enabled && !a.archived) active += 1;
      if (a.active_run_id) running += 1;
      totalRuns += a.total_runs;
      failedRuns += a.failed_runs;
    }
    return { total: automations.length, active, running, totalRuns, failedRuns };
  }, [automations]);

  const totalRunsCount = Math.max(stats.totalRuns, allRuns.length);

  const openRunHistory = (status: RunHistoryStatusFilter = "all", automationId = "all") => {
    setHistoryStatusFilter(status);
    setHistoryAutomationFilter(automationId);
    setViewMode("history");
  };

  const resetHistoryFilters = () => {
    setHistoryStatusFilter("all");
    setHistoryAutomationFilter("all");
    setHistorySearch("");
  };

  const availableModels = useMemo(() => {
    const activeProvider = providersStatus?.providers.find((p) => p.active);
    return activeProvider?.available_models ?? [];
  }, [providersStatus]);

  const updateEditorDraft = useCallback((updater: (prev: EditorDraft) => EditorDraft) => {
    setEditorDraft((prev) => (prev ? updater(prev) : prev));
  }, []);

  const handleToggle = async (auto: AutomationRecord, nextEnabled: boolean) => {
    if (togglingId) return;
    setTogglingId(auto.id);
    setBanner(null);
    try {
      await jarvisClient.toggleAutomation(auto.id, nextEnabled);
      await onRefresh();
      setBanner({
        kind: "ok",
        text: nextEnabled
          ? `Resumed "${auto.name}" — live schedule updated.`
          : `Paused "${auto.name}" — scheduled triggers stopped.`,
      });
    } catch (err) {
      setBanner({ kind: "err", text: err instanceof Error ? err.message : String(err) });
    } finally {
      setTogglingId(null);
    }
  };

  const handleRunNow = async (auto: AutomationRecord, dryRun: boolean) => {
    if (runningId) return;
    setRunningId(auto.id);
    setBanner(null);
    try {
      const run = await jarvisClient.triggerAgent(
        auto.id,
        undefined,
        undefined,
        dryRun,
        undefined,
        auto.fresh_thread_per_run
      );
      await onRefresh();
      setBanner({
        kind: "ok",
        text: dryRun
          ? `Started dry run for "${auto.name}" in a fresh thread.`
          : `Started "${auto.name}" in a fresh thread.`,
      });
      onOpenThread(run.thread_id);
    } catch (err) {
      setBanner({ kind: "err", text: err instanceof Error ? err.message : String(err) });
    } finally {
      setRunningId(null);
    }
  };

  const handleDelete = async (auto: AutomationRecord) => {
    if (deletingId) return;
    setDeletingId(auto.id);
    setBanner(null);
    try {
      await jarvisClient.deleteAutomation(auto.id);
      setConfirmDeleteId(null);
      if (selectedId === auto.id) setSelectedId(null);
      await onRefresh();
      setBanner({ kind: "ok", text: `Deleted automation "${auto.name}".` });
    } catch (err) {
      setBanner({ kind: "err", text: err instanceof Error ? err.message : String(err) });
    } finally {
      setDeletingId(null);
    }
  };

  const handleArchive = async (auto: AutomationRecord, archived: boolean) => {
    if (archivingId) return;
    setArchivingId(auto.id);
    setBanner(null);
    try {
      await jarvisClient.archiveAutomation(auto.id, archived);
      await onRefresh();
      emitToast({
        kind: "info",
        title: archived ? "Archived automation" : "Restored automation",
        detail: auto.name,
      });
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      setBanner({ kind: "err", text: msg });
      emitToast({
        kind: "err",
        title: archived ? "Could not archive automation" : "Could not restore automation",
        detail: msg,
      });
    } finally {
      setArchivingId(null);
    }
  };

  /** Restore: recurring -> un-archive; past one-time -> open editor on a fresh future time. */
  const handleRestore = (auto: AutomationRecord) => {
    const once = findOnceTrigger(auto.triggers);
    const isPastOnce = !!once && !(Date.parse(once.run_at) > Date.now());
    if (isPastOnce) {
      const fresh = defaultOnceParts();
      setEditorError(null);
      setAiDraftPrompt("");
      setEditorDraft({
        ...draftFromAutomation(auto),
        scheduleKind: "once",
        onceDate: fresh.date,
        onceTime: fresh.time,
        enabled: true,
        unarchive: true,
      });
      return;
    }
    void handleArchive(auto, false);
  };

  const handleDryRunReplay = async (runId: string, automationName: string) => {
    if (replayingRunId) return;
    setReplayingRunId(runId);
    setBanner(null);
    try {
      const replayed = await jarvisClient.replayRun(runId, true);
      await onRefresh();
      setBanner({
        kind: "ok",
        text: `Started dry-run replay for "${automationName}".`,
      });
      onOpenThread(replayed.thread_id);
    } catch (err) {
      setBanner({ kind: "err", text: err instanceof Error ? err.message : String(err) });
    } finally {
      setReplayingRunId(null);
    }
  };

  const handleExportAuditJson = async (runId: string) => {
    if (exportingAuditRunId) return;
    setExportingAuditRunId(runId);
    setBanner(null);
    try {
      const bundle = await jarvisClient.getRunAuditBundle(runId);
      const blob = new Blob([JSON.stringify(bundle, null, 2)], {
        type: "application/json",
      });
      const url = URL.createObjectURL(blob);
      const link = document.createElement("a");
      link.href = url;
      link.download = `jarvis-run-${runId}.json`;
      document.body.appendChild(link);
      link.click();
      document.body.removeChild(link);
      URL.revokeObjectURL(url);
      setBanner({ kind: "ok", text: `Exported audit JSON for run ${runId}.` });
    } catch (err) {
      setBanner({ kind: "err", text: err instanceof Error ? err.message : String(err) });
    } finally {
      setExportingAuditRunId(null);
    }
  };

  const openCreateModal = () => {
    setEditorError(null);
    setAiDraftPrompt("");
    setEditorDraft(createEmptyDraft(harnessStatus?.default_working_directory ?? ""));
  };

  const handleBrowseAutomationDir = async () => {
    if (!editorDraft || pickingDir) return;
    setPickingDir(true);
    try {
      const res = await jarvisClient.pickWorkspaceFolder(
        editorDraft.workingDirectory.trim() || harnessStatus?.default_working_directory || null,
        "Select Automation Working Directory"
      );
      if (!res.canceled && res.path) {
        setEditorDraft((prev) => (prev ? { ...prev, workingDirectory: res.path ?? "" } : prev));
      }
    } catch {
      // ignore if dialog unavailable
    } finally {
      setPickingDir(false);
    }
  };

  const handleBrowseWatchDir = async () => {
    if (!editorDraft || pickingWatchDir) return;
    setPickingWatchDir(true);
    try {
      const res = await jarvisClient.pickWorkspaceFolder(
        editorDraft.watchPath.trim() ||
          editorDraft.workingDirectory.trim() ||
          harnessStatus?.default_working_directory ||
          null,
        "Select Folder to Watch"
      );
      if (!res.canceled && res.path) {
        setEditorDraft((prev) => (prev ? { ...prev, watchPath: res.path ?? "" } : prev));
      }
    } catch {
      // ignore if dialog unavailable
    } finally {
      setPickingWatchDir(false);
    }
  };

  const handleCopyText = async (text: string, title: string, detail?: string) => {
    try {
      await navigator.clipboard.writeText(text);
      emitToast({ kind: "ok", title, detail });
    } catch {
      emitToast({ kind: "err", title: "Could not copy to clipboard", detail: text });
    }
  };

  const handleSendTestEvent = async (topic: string) => {
    if (testingEventTopic) return;
    const targetTopic = concreteTestTopic(topic);
    if (!targetTopic) return;
    setTestingEventTopic(topic);
    try {
      const inboxSource = extractInboxSource(topic);
      const res = await jarvisClient.sendTestEvent({
        topic: targetTopic,
        source: inboxSource ?? "jarvis-ui",
        payload: inboxSource
          ? resolveWebhookSamplePayload(inboxSource, eventRecipes)
          : { test: true, triggered_from: "AutomationsView" },
      });
      const matched =
        res.matched_agents.length > 0
          ? `Matched: ${res.matched_agents.join(", ")}`
          : "Published (no active matching listeners)";
      emitToast({
        kind: res.matched_agents.length > 0 ? "ok" : "info",
        title: `Test event sent · ${res.topic}`,
        detail: matched,
      });
      await onRefresh();
      if (selectedReactiveAgentId) {
        await fetchMatchedEvents(selectedReactiveAgentId);
      }
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      emitToast({ kind: "err", title: "Test event failed", detail: msg });
    } finally {
      setTestingEventTopic(null);
    }
  };

  const openEditModal = (auto: AutomationRecord) => {
    setEditorError(null);
    setAiDraftPrompt("");
    setEditorDraft(draftFromAutomation(auto));
  };

  const handleAiGenerateDraft = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!aiDraftPrompt.trim() || generatingAi || !editorDraft) return;
    setGeneratingAi(true);
    setEditorError(null);
    try {
      const generated = await jarvisClient.generateAgent(aiDraftPrompt.trim());
      setEditorDraft(applyGeneratedAgentToDraft(editorDraft, generated));
    } catch (err) {
      setEditorError(err instanceof Error ? err.message : String(err));
    } finally {
      setGeneratingAi(false);
    }
  };

  const handleSaveEditor = async (runAfterSave: boolean) => {
    if (!editorDraft || saving) return;
    const validationError = validateEditorDraft(editorDraft);
    if (validationError) {
      setEditorError(validationError);
      return;
    }

    const payload = buildUpsertPayloadFromDraft(editorDraft);

    setSaving(true);
    setEditorError(null);
    try {
      const saved =
        editorDraft.mode === "create"
          ? await jarvisClient.createAutomation(payload)
          : await jarvisClient.updateAutomation(editorDraft.id, payload);

      setEditorDraft(null);
      setSelectedId(saved.id);
      await onRefresh();

      if (runAfterSave) {
        const run = await jarvisClient.triggerAgent(
          saved.id,
          undefined,
          undefined,
          false,
          undefined,
          saved.fresh_thread_per_run
        );
        await onRefresh();
        onOpenThread(run.thread_id);
      } else {
        setBanner({
          kind: "ok",
          text:
            editorDraft.mode === "create"
              ? `Created automation "${saved.name}" and activated live schedule.`
              : `Updated "${saved.name}" and reconciled live schedule.`,
        });
      }
    } catch (err) {
      setEditorError(err instanceof Error ? err.message : String(err));
    } finally {
      setSaving(false);
    }
  };

  const draftPreviewTriggers = useMemo(
    () => (editorDraft ? buildTriggersFromDraft(editorDraft) : []),
    [editorDraft]
  );

  return (
    <div className="workspace-view automations-page">
      <AutomationsHeader
        automationsCount={automations.length}
        totalRunsCount={totalRunsCount}
        stats={stats}
        viewMode={viewMode}
        historyStatusFilter={historyStatusFilter}
        banner={banner}
        onCreateNew={openCreateModal}
        onDismissBanner={() => setBanner(null)}
        onViewModeChange={setViewMode}
        onOpenRunHistory={openRunHistory}
      />

      {viewMode === "history" ? (
        <AutomationRunHistoryView
          automations={automations}
          allRuns={allRuns}
          filteredRuns={filteredRuns}
          totalRunsCount={totalRunsCount}
          historyStatusFilter={historyStatusFilter}
          historyStatusCounts={historyStatusCounts}
          historyAutomationFilter={historyAutomationFilter}
          historySearch={historySearch}
          nowMs={nowMs}
          replayingRunId={replayingRunId}
          exportingAuditRunId={exportingAuditRunId}
          onStatusFilterChange={setHistoryStatusFilter}
          onAutomationFilterChange={setHistoryAutomationFilter}
          onSearchChange={setHistorySearch}
          onResetFilters={resetHistoryFilters}
          onGoToAutomations={() => setViewMode("automations")}
          onOpenThread={onOpenThread}
          onDryRunReplay={handleDryRunReplay}
          onExportAuditJson={handleExportAuditJson}
        />
      ) : (
        <>
          <AutomationsFilterBar
            viewTab={viewTab}
            tabCounts={tabCounts}
            filterMode={filterMode}
            search={search}
            onViewTabChange={setViewTab}
            onFilterModeChange={setFilterMode}
            onSearchChange={setSearch}
          />

          <div className="automations-layout">
            <AutomationListPane
              totalAutomationsCount={automations.length}
              filtered={filtered}
              viewTab={viewTab}
              tabCounts={tabCounts}
              selectedId={selected?.id ?? null}
              nowMs={nowMs}
              togglingId={togglingId}
              runningId={runningId}
              archivingId={archivingId}
              confirmDeleteId={confirmDeleteId}
              deletingId={deletingId}
              onSelect={setSelectedId}
              onCreateNew={openCreateModal}
              onToggle={handleToggle}
              onOpenThread={onOpenThread}
              onRunNow={handleRunNow}
              onRestore={handleRestore}
              onArchive={handleArchive}
              onConfirmDeleteChange={setConfirmDeleteId}
              onDelete={handleDelete}
            />

            <AutomationDetailPane
              selected={selected}
              selectedRuns={selectedRuns}
              selectedReactiveAgentId={selectedReactiveAgentId}
              detailTab={detailTab}
              eventRecipes={eventRecipes}
              matchedEvents={matchedEvents}
              loadingMatchedEvents={loadingMatchedEvents}
              expandedEventId={expandedEventId}
              nowMs={nowMs}
              testingEventTopic={testingEventTopic}
              runningId={runningId}
              archivingId={archivingId}
              confirmDeleteId={confirmDeleteId}
              deletingId={deletingId}
              replayingRunId={replayingRunId}
              exportingAuditRunId={exportingAuditRunId}
              onDetailTabChange={setDetailTab}
              onToggleExpandedEvent={(evId) =>
                setExpandedEventId((prev) => (prev === evId ? null : evId))
              }
              onRefreshMatchedEvents={fetchMatchedEvents}
              onSendTestEvent={handleSendTestEvent}
              onCopyText={handleCopyText}
              onRunNow={handleRunNow}
              onOpenEditModal={openEditModal}
              onRestore={handleRestore}
              onArchive={handleArchive}
              onOpenInStudio={onOpenInStudio}
              onConfirmDeleteChange={setConfirmDeleteId}
              onDelete={handleDelete}
              onOpenThread={onOpenThread}
              onDryRunReplay={handleDryRunReplay}
              onExportAuditJson={handleExportAuditJson}
            />
          </div>
        </>
      )}

      {editorDraft && (
        <AutomationEditorModal
          editorDraft={editorDraft}
          automations={automations}
          integrations={integrations}
          harnessStatus={harnessStatus}
          availableModels={availableModels}
          eventRecipes={eventRecipes}
          draftPreviewTriggers={draftPreviewTriggers}
          aiDraftPrompt={aiDraftPrompt}
          generatingAi={generatingAi}
          saving={saving}
          editorError={editorError}
          pickingDir={pickingDir}
          pickingWatchDir={pickingWatchDir}
          onAiDraftPromptChange={setAiDraftPrompt}
          onAiGenerateDraft={handleAiGenerateDraft}
          onUpdateDraft={updateEditorDraft}
          onCopyText={handleCopyText}
          onBrowseAutomationDir={handleBrowseAutomationDir}
          onBrowseWatchDir={handleBrowseWatchDir}
          onClose={() => setEditorDraft(null)}
          onSave={handleSaveEditor}
        />
      )}
    </div>
  );
};
