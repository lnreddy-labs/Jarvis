import React, { useCallback, useEffect, useMemo, useState } from "react";
import { jarvisClient } from "../lib/client";
import { emitToast } from "../lib/toast";
import type {
  ContextZone,
  ContinuityEntity,
  ContinuityMemory,
  ContinuityPreviewResponse,
  ContinuityStateBrief,
  InjectionProfile,
  MemoryCategory,
  MemoryStatus,
  MemoryVisibility,
  ScoredMemory,
} from "../types/jarvis";
import "./ContinuityPanel.css";

export interface ContinuityPanelProps {
  revision?: number;
  onOpenThread?: (threadId: string) => void;
  onOpenWikiPage?: (path: string) => void;
}

type ZoneFilter = "all" | ContextZone;
type ContinuitySubTab =
  | "open_loops"
  | MemoryCategory
  | "entities"
  | "resolve_preview";

const ZONE_PILLS: Array<{ id: ZoneFilter; label: string }> = [
  { id: "all", label: "All" },
  { id: "enterprise", label: "Enterprise" },
  { id: "personal", label: "Personal" },
  { id: "global", label: "Global" },
];

const SUB_TABS: Array<{ id: ContinuitySubTab; label: string }> = [
  { id: "open_loops", label: "Open Loops" },
  { id: "identity", label: "Identity" },
  { id: "semantic", label: "Semantic" },
  { id: "episodic", label: "Episodic" },
  { id: "goal", label: "Goals" },
  { id: "procedural", label: "Procedural" },
  { id: "entities", label: "Entities" },
  { id: "resolve_preview", label: "Resolve Preview" },
];

const PROFILE_OPTIONS: Array<{ value: InjectionProfile; label: string }> = [
  { value: "orchestrator_full", label: "Orchestrator Full" },
  { value: "orchestrator_delta", label: "Orchestrator Delta" },
  { value: "specialist_scoped", label: "Specialist Scoped" },
  { value: "swarm_worker_minimal", label: "Swarm Worker Minimal" },
  { value: "spoken_executive", label: "Spoken Executive" },
];

const DEFAULT_SUBTYPE_FOR_CATEGORY: Record<MemoryCategory, string> = {
  goal: "open_loop",
  identity: "preference",
  semantic: "fact",
  episodic: "decision",
  procedural: "playbook",
};

function isMemoryCategoryTab(tab: ContinuitySubTab): tab is MemoryCategory {
  return (
    tab === "identity" ||
    tab === "semantic" ||
    tab === "episodic" ||
    tab === "goal" ||
    tab === "procedural"
  );
}

function formatRelativeTime(iso?: string | null): string {
  if (!iso) return "";
  const ts = Date.parse(iso);
  if (Number.isNaN(ts)) return "";
  const diffSec = Math.max(0, Math.floor((Date.now() - ts) / 1000));
  if (diffSec < 45) return "just now";
  const min = Math.floor(diffSec / 60);
  if (min < 60) return `${min}m ago`;
  const hr = Math.floor(min / 60);
  if (hr < 24) return `${hr}h ago`;
  const days = Math.floor(hr / 24);
  if (days < 14) return `${days}d ago`;
  return new Date(ts).toLocaleDateString(undefined, { month: "short", day: "numeric" });
}

function formatDueBadge(dueAt?: string | null): { label: string; tone: "err" | "warn" | "idle" } | null {
  if (!dueAt) return null;
  const ts = Date.parse(dueAt);
  if (Number.isNaN(ts)) return null;
  const now = Date.now();
  if (ts < now) {
    return { label: `Overdue · ${new Date(ts).toLocaleDateString()}`, tone: "err" };
  }
  const diffHr = (ts - now) / 3_600_000;
  if (diffHr <= 24) {
    return {
      label: `Due ${new Date(ts).toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" })}`,
      tone: "warn",
    };
  }
  return {
    label: `Due ${new Date(ts).toLocaleDateString(undefined, { month: "short", day: "numeric" })}`,
    tone: "idle",
  };
}

function toDatetimeLocalValue(iso?: string | null): string {
  if (!iso) return "";
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return "";
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

function toIsoOrNull(localVal: string): string | null {
  const trimmed = localVal.trim();
  if (!trimmed) return null;
  const d = new Date(trimmed);
  return Number.isNaN(d.getTime()) ? null : d.toISOString();
}

function clampPct(value: number): number {
  if (!Number.isFinite(value)) return 0;
  return Math.max(0, Math.min(100, Math.round(value * 100)));
}

export const ContinuityPanel: React.FC<ContinuityPanelProps> = ({
  revision = 0,
  onOpenThread,
  onOpenWikiPage,
}) => {
  const [zoneFilter, setZoneFilter] = useState<ZoneFilter>("all");
  const [activeTab, setActiveTab] = useState<ContinuitySubTab>("open_loops");
  const [searchText, setSearchText] = useState("");
  const [appliedSearch, setAppliedSearch] = useState("");
  const [includeResolved, setIncludeResolved] = useState(false);
  const [statusFilter, setStatusFilter] = useState<"active" | "all" | MemoryStatus>("active");
  const [entityKindFilter, setEntityKindFilter] = useState<string>("all");

  const [stateBrief, setStateBrief] = useState<ContinuityStateBrief | null>(null);
  const [memories, setMemories] = useState<ContinuityMemory[]>([]);
  const [entities, setEntities] = useState<ContinuityEntity[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [consolidating, setConsolidating] = useState(false);

  // + Remember form state
  const [showRememberForm, setShowRememberForm] = useState(false);
  const [remTitle, setRemTitle] = useState("");
  const [remContent, setRemContent] = useState("");
  const [remCategory, setRemCategory] = useState<MemoryCategory>("goal");
  const [remSubtype, setRemSubtype] = useState("open_loop");
  const [remSubtypeTouched, setRemSubtypeTouched] = useState(false);
  const [remZone, setRemZone] = useState<ContextZone>("global");
  const [remScope, setRemScope] = useState("user");
  const [remVisibility, setRemVisibility] = useState<MemoryVisibility>("orchestrator");
  const [remTags, setRemTags] = useState("");
  const [remDueAt, setRemDueAt] = useState("");
  const [remPinned, setRemPinned] = useState(false);
  const [savingRemember, setSavingRemember] = useState(false);

  // Per-card inline Edit / Resolve / Forget state
  const [editingId, setEditingId] = useState<string | null>(null);
  const [editTitle, setEditTitle] = useState("");
  const [editContent, setEditContent] = useState("");
  const [editCategory, setEditCategory] = useState<MemoryCategory>("semantic");
  const [editSubtype, setEditSubtype] = useState("");
  const [editZone, setEditZone] = useState<ContextZone>("global");
  const [editScope, setEditScope] = useState("");
  const [editTags, setEditTags] = useState("");
  const [editStatus, setEditStatus] = useState<MemoryStatus>("active");
  const [editDueAt, setEditDueAt] = useState("");
  const [editInitialDueAt, setEditInitialDueAt] = useState("");
  const [savingEdit, setSavingEdit] = useState(false);

  const [resolvingId, setResolvingId] = useState<string | null>(null);
  const [resolutionNote, setResolutionNote] = useState("");
  const [confirmForgetId, setConfirmForgetId] = useState<string | null>(null);
  const [busyMemoryId, setBusyMemoryId] = useState<string | null>(null);

  // Resolve Preview tab state
  const [previewPrompt, setPreviewPrompt] = useState("");
  const [previewZone, setPreviewZone] = useState<ContextZone>("global");
  const [previewProfile, setPreviewProfile] = useState<InjectionProfile>("orchestrator_full");
  const [previewBudget, setPreviewBudget] = useState("");
  const [previewing, setPreviewing] = useState(false);
  const [previewResult, setPreviewResult] = useState<ContinuityPreviewResponse | null>(null);
  const [previewError, setPreviewError] = useState<string | null>(null);

  const activeZoneParam: ContextZone | undefined =
    zoneFilter === "all" ? undefined : zoneFilter;

  const loadState = useCallback(async () => {
    try {
      const brief = await jarvisClient.getContinuityState({ zone: activeZoneParam });
      setStateBrief(brief);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to load continuity state.");
    }
  }, [activeZoneParam]);

  const loadActiveTab = useCallback(async () => {
    if (activeTab === "resolve_preview") {
      setLoading(false);
      return;
    }
    setLoading(true);
    setError(null);
    try {
      if (activeTab === "open_loops") {
        const res = await jarvisClient.listContinuityOpenLoops({
          zone: activeZoneParam,
          include_resolved: includeResolved,
        });
        setMemories(res.open_loops ?? []);
      } else if (activeTab === "entities") {
        const res = await jarvisClient.listContinuityEntities({
          zone: activeZoneParam,
          limit: 120,
        });
        setEntities(res.entities ?? []);
      } else {
        const res = await jarvisClient.listContinuityMemories({
          category: activeTab,
          zone: activeZoneParam,
          status: statusFilter === "all" ? undefined : statusFilter,
          q: appliedSearch.trim() || undefined,
          limit: 120,
        });
        setMemories(res.memories ?? []);
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to load continuity records.");
    } finally {
      setLoading(false);
    }
  }, [activeTab, activeZoneParam, includeResolved, statusFilter, appliedSearch]);

  const refreshAll = useCallback(async () => {
    await Promise.all([loadState(), loadActiveTab()]);
  }, [loadState, loadActiveTab]);

  useEffect(() => {
    void loadState();
  }, [loadState, revision]);

  useEffect(() => {
    void loadActiveTab();
  }, [loadActiveTab, revision]);

  // Keep preview zone synced when user filters to a concrete zone
  useEffect(() => {
    if (zoneFilter !== "all") {
      setPreviewZone(zoneFilter);
      setRemZone(zoneFilter);
    }
  }, [zoneFilter]);

  const totalMemoryCount = useMemo(() => {
    if (!stateBrief) return 0;
    return Object.values(stateBrief.counts_by_category ?? {}).reduce((sum, n) => sum + n, 0);
  }, [stateBrief]);

  const visibleMemories = useMemo(() => {
    const q = appliedSearch.trim().toLowerCase();
    if (!q || isMemoryCategoryTab(activeTab)) return memories;
    return memories.filter(
      (m) =>
        m.title.toLowerCase().includes(q) ||
        m.content.toLowerCase().includes(q) ||
        m.scope.toLowerCase().includes(q) ||
        m.subtype.toLowerCase().includes(q) ||
        m.tags.some((t) => t.toLowerCase().includes(q))
    );
  }, [memories, appliedSearch, activeTab]);

  const entityKinds = useMemo(() => {
    const set = new Set<string>();
    for (const ent of entities) {
      if (ent.kind) set.add(ent.kind);
    }
    return Array.from(set).sort();
  }, [entities]);

  const visibleEntities = useMemo(() => {
    const q = appliedSearch.trim().toLowerCase();
    return entities.filter((ent) => {
      if (entityKindFilter !== "all" && ent.kind !== entityKindFilter) return false;
      if (!q) return true;
      return (
        ent.name.toLowerCase().includes(q) ||
        ent.slug.toLowerCase().includes(q) ||
        ent.summary.toLowerCase().includes(q) ||
        ent.kind.toLowerCase().includes(q) ||
        ent.aliases.some((a) => a.toLowerCase().includes(q))
      );
    });
  }, [entities, entityKindFilter, appliedSearch]);

  const handleConsolidate = async () => {
    if (consolidating) return;
    setConsolidating(true);
    try {
      const report = await jarvisClient.runContinuityMaintenance({ sync_wiki: true });
      emitToast({
        kind: "ok",
        title: "Continuity synced & consolidated",
        detail: `${report.snapshots_refreshed} snapshots · ${report.wiki_pages_synced} wiki pages · ${report.stale_loops_bumped} stale loops bumped · ${report.decayed_count} decayed`,
      });
      await refreshAll();
    } catch (err) {
      emitToast({
        kind: "err",
        title: "Maintenance failed",
        detail: err instanceof Error ? err.message : String(err),
      });
    } finally {
      setConsolidating(false);
    }
  };

  const handleSearchSubmit = (e: React.FormEvent) => {
    e.preventDefault();
    setAppliedSearch(searchText);
  };

  const openRememberFormForTab = () => {
    if (!showRememberForm) {
      const defaultCat: MemoryCategory = isMemoryCategoryTab(activeTab)
        ? activeTab
        : "goal";
      setRemCategory(defaultCat);
      setRemSubtype(DEFAULT_SUBTYPE_FOR_CATEGORY[defaultCat]);
      setRemSubtypeTouched(false);
      if (zoneFilter !== "all") setRemZone(zoneFilter);
    }
    setShowRememberForm((prev) => !prev);
  };

  const handleCreateMemory = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!remTitle.trim() || !remContent.trim() || savingRemember) return;
    setSavingRemember(true);
    try {
      const tags = remTags
        .split(",")
        .map((t) => t.trim())
        .filter(Boolean);
      await jarvisClient.createContinuityMemory({
        category: remCategory,
        subtype: remSubtype.trim() || DEFAULT_SUBTYPE_FOR_CATEGORY[remCategory],
        zone: remZone,
        scope: remScope.trim() || "user",
        visibility: remVisibility,
        title: remTitle.trim(),
        content: remContent.trim(),
        tags,
        pinned: remPinned,
        due_at: toIsoOrNull(remDueAt),
        source_kind: "manual_ui",
      });
      emitToast({
        kind: "ok",
        title: "Saved to Continuity",
        detail: remTitle.trim(),
      });
      setRemTitle("");
      setRemContent("");
      setRemTags("");
      setRemDueAt("");
      setRemPinned(false);
      setShowRememberForm(false);
      await refreshAll();
    } catch (err) {
      emitToast({
        kind: "err",
        title: "Could not save memory",
        detail: err instanceof Error ? err.message : String(err),
      });
    } finally {
      setSavingRemember(false);
    }
  };

  const handleTogglePin = async (mem: ContinuityMemory) => {
    if (busyMemoryId === mem.id) return;
    setBusyMemoryId(mem.id);
    try {
      const updated = await jarvisClient.updateContinuityMemory(mem.id, {
        pinned: !mem.pinned,
      });
      setMemories((prev) => prev.map((item) => (item.id === mem.id ? updated : item)));
      emitToast({
        kind: "ok",
        title: updated.pinned ? "Pinned memory" : "Unpinned memory",
        detail: updated.title,
      });
    } catch (err) {
      emitToast({
        kind: "err",
        title: "Could not update pin",
        detail: err instanceof Error ? err.message : String(err),
      });
    } finally {
      setBusyMemoryId(null);
    }
  };

  const beginEdit = (mem: ContinuityMemory) => {
    setResolvingId(null);
    setConfirmForgetId(null);
    setEditingId(mem.id);
    setEditTitle(mem.title);
    setEditContent(mem.content);
    setEditCategory(mem.category);
    setEditSubtype(mem.subtype);
    setEditZone(mem.zone);
    setEditScope(mem.scope);
    setEditTags(mem.tags.join(", "));
    setEditStatus(mem.status);
    const dueLocal = toDatetimeLocalValue(mem.due_at);
    setEditDueAt(dueLocal);
    setEditInitialDueAt(dueLocal);
  };

  const handleSaveEdit = async (e: React.FormEvent, memId: string) => {
    e.preventDefault();
    if (!editTitle.trim() || !editContent.trim() || savingEdit) return;
    setSavingEdit(true);
    try {
      const tags = editTags
        .split(",")
        .map((t) => t.trim())
        .filter(Boolean);
      const payload: {
        title: string;
        content: string;
        category: MemoryCategory;
        subtype: string;
        zone: ContextZone;
        scope: string;
        tags: string[];
        status: MemoryStatus;
        due_at?: string | null;
      } = {
        title: editTitle.trim(),
        content: editContent.trim(),
        category: editCategory,
        subtype: editSubtype.trim() || DEFAULT_SUBTYPE_FOR_CATEGORY[editCategory],
        zone: editZone,
        scope: editScope.trim() || "user",
        tags,
        status: editStatus,
      };
      if (editDueAt !== editInitialDueAt) {
        payload.due_at = toIsoOrNull(editDueAt);
      }
      await jarvisClient.updateContinuityMemory(memId, payload);
      setEditingId(null);
      emitToast({ kind: "ok", title: "Memory updated", detail: editTitle.trim() });
      await refreshAll();
    } catch (err) {
      emitToast({
        kind: "err",
        title: "Could not save changes",
        detail: err instanceof Error ? err.message : String(err),
      });
    } finally {
      setSavingEdit(false);
    }
  };

  const handleResolveOpenLoop = async (mem: ContinuityMemory) => {
    if (busyMemoryId === mem.id) return;
    setBusyMemoryId(mem.id);
    try {
      await jarvisClient.resolveContinuityOpenLoop(mem.id, resolutionNote);
      setResolvingId(null);
      setResolutionNote("");
      emitToast({ kind: "ok", title: "Open loop resolved", detail: mem.title });
      await refreshAll();
    } catch (err) {
      emitToast({
        kind: "err",
        title: "Could not resolve open loop",
        detail: err instanceof Error ? err.message : String(err),
      });
    } finally {
      setBusyMemoryId(null);
    }
  };

  const handleForgetMemory = async (mem: ContinuityMemory) => {
    if (busyMemoryId === mem.id) return;
    setBusyMemoryId(mem.id);
    try {
      await jarvisClient.deleteContinuityMemory(mem.id);
      setConfirmForgetId(null);
      setMemories((prev) => prev.filter((item) => item.id !== mem.id));
      emitToast({ kind: "ok", title: "Memory forgotten", detail: mem.title });
      await loadState();
    } catch (err) {
      emitToast({
        kind: "err",
        title: "Could not delete memory",
        detail: err instanceof Error ? err.message : String(err),
      });
    } finally {
      setBusyMemoryId(null);
    }
  };

  const handleRunPreview = async (e: React.FormEvent) => {
    e.preventDefault();
    const prompt = previewPrompt.trim();
    if (!prompt || previewing) return;
    setPreviewing(true);
    setPreviewError(null);
    try {
      const parsedBudget = previewBudget.trim() ? Number(previewBudget.trim()) : undefined;
      const res = await jarvisClient.previewContinuityResolve({
        prompt,
        zone: previewZone,
        profile: previewProfile,
        budget_tokens:
          parsedBudget && Number.isFinite(parsedBudget) && parsedBudget > 0
            ? Math.round(parsedBudget)
            : undefined,
      });
      setPreviewResult(res);
    } catch (err) {
      setPreviewError(err instanceof Error ? err.message : String(err));
    } finally {
      setPreviewing(false);
    }
  };

  const handleCopyPromptBlock = async () => {
    const text = previewResult?.rendered.prompt_block;
    if (!text) return;
    try {
      await navigator.clipboard.writeText(text);
      emitToast({ kind: "ok", title: "Copied rendered context block" });
    } catch (err) {
      emitToast({
        kind: "err",
        title: "Copy failed",
        detail: err instanceof Error ? err.message : undefined,
      });
    }
  };

  const tabCountFor = (tabId: ContinuitySubTab): number | null => {
    if (!stateBrief) return null;
    if (tabId === "open_loops") return stateBrief.active_open_loops_count;
    if (tabId === "entities") return stateBrief.entities_count;
    if (tabId === "resolve_preview") return null;
    return stateBrief.counts_by_category?.[tabId] ?? 0;
  };

  const renderScoredRow = (item: ScoredMemory, kindLabel?: string) => (
    <div key={item.memory.id} className="ct-scored-row">
      <div className="ct-scored-head">
        <div className="ct-memory-title-wrap">
          <strong className="ct-memory-title">{item.memory.title}</strong>
          <div className="ct-badges-row">
            {kindLabel && <span className="ct-badge">{kindLabel}</span>}
            <span className="ct-badge">{item.memory.category}</span>
            {item.memory.subtype && <span className="ct-badge">{item.memory.subtype}</span>}
            <span className={`ct-badge ct-badge-zone-${item.memory.zone}`}>
              {item.memory.zone}
            </span>
          </div>
        </div>
        <span className="ct-score-total" title="Composite relevance score">
          score {item.score.toFixed(2)}
        </span>
      </div>
      <p className="ct-memory-content">{item.memory.content}</p>
      <div className="ct-score-breakdown">
        <span className="ct-score-chip">FTS {item.fts_score.toFixed(2)}</span>
        <span className="ct-score-chip">Entity {item.entity_score.toFixed(2)}</span>
        <span className="ct-score-chip">Recency {item.recency_score.toFixed(2)}</span>
        <span className="ct-score-chip">Salience {item.salience_score.toFixed(2)}</span>
        <span className="ct-score-chip">Urgency {item.urgency_score.toFixed(2)}</span>
        {item.matched_entities.map((ent) => (
          <span key={ent} className="ct-badge ct-badge-zone-enterprise">
            @{ent}
          </span>
        ))}
      </div>
    </div>
  );

  return (
    <div className="ct-panel">
      {/* Header Row */}
      <div className="ct-header">
        <div className="ct-header-copy">
          <h2>Continuity Engine</h2>
          <p>
            Persistent cross-session memory across identity, open loops, decisions, entities, and
            procedures — resolved automatically into every Jarvis turn.
          </p>
        </div>
        <div className="ct-header-actions">
          <button
            type="button"
            className="btn-primary btn-xs"
            onClick={openRememberFormForTab}
          >
            {showRememberForm ? "Close Form" : "+ Remember"}
          </button>
          <button
            type="button"
            className="btn-secondary btn-xs"
            disabled={consolidating}
            onClick={() => void handleConsolidate()}
          >
            {consolidating ? "Consolidating…" : "Sync & Consolidate"}
          </button>
        </div>
      </div>

      {/* Summary Counts Strip */}
      {stateBrief && (
        <div className="ct-metrics-strip">
          <div className="ct-metric-pill">
            <span>Memories</span>
            <strong>{totalMemoryCount}</strong>
          </div>
          <div
            className={`ct-metric-pill ${stateBrief.active_open_loops_count > 0 ? "tone-warn" : ""}`}
          >
            <span>Open Loops</span>
            <strong>{stateBrief.active_open_loops_count}</strong>
          </div>
          <div className="ct-metric-pill">
            <span>Entities</span>
            <strong>{stateBrief.entities_count}</strong>
          </div>
          <div className="ct-metric-pill tone-accent">
            <span>Snapshots</span>
            <strong>{stateBrief.snapshots_count}</strong>
          </div>
          {stateBrief.last_maintenance_at && (
            <span className="ct-metric-timestamp">
              Consolidated {formatRelativeTime(stateBrief.last_maintenance_at)}
            </span>
          )}
        </div>
      )}

      {/* Identity & Active Work Snapshot Cards */}
      <div className="ct-snapshots-grid">
        <section className="ct-snapshot-card">
          <div className="ct-snapshot-head">
            <span className="ct-snapshot-label">Identity &amp; Preferences Snapshot</span>
            {zoneFilter !== "all" && (
              <span className={`ct-badge ct-badge-zone-${zoneFilter}`}>{zoneFilter}</span>
            )}
          </div>
          {stateBrief?.identity_summary?.trim() ? (
            <p className="ct-snapshot-body">{stateBrief.identity_summary}</p>
          ) : (
            <p className="ct-snapshot-empty">
              No compiled identity snapshot yet. Add identity memories or click Sync &amp;
              Consolidate.
            </p>
          )}
        </section>

        <section className="ct-snapshot-card">
          <div className="ct-snapshot-head">
            <span className="ct-snapshot-label">Active Work &amp; Current Focus</span>
            {stateBrief && stateBrief.recent_decisions.length > 0 && (
              <span className="ct-badge">
                {stateBrief.recent_decisions.length} recent decision
                {stateBrief.recent_decisions.length === 1 ? "" : "s"}
              </span>
            )}
          </div>
          {stateBrief?.active_work_summary?.trim() ? (
            <p className="ct-snapshot-body">{stateBrief.active_work_summary}</p>
          ) : (
            <p className="ct-snapshot-empty">
              No active work snapshot compiled yet. Jarvis refreshes this as you work and resolve
              open loops.
            </p>
          )}
        </section>
      </div>

      {/* + Remember Inline Composer */}
      {showRememberForm && (
        <form className="ct-form-card" onSubmit={(e) => void handleCreateMemory(e)}>
          <div className="ct-form-head">
            <strong>Remember Something New</strong>
            <button
              type="button"
              className="btn-ghost btn-xs"
              onClick={() => setShowRememberForm(false)}
            >
              Close
            </button>
          </div>
          <div className="ct-form-grid">
            <label className="ct-field" style={{ gridColumn: "span 2" }}>
              <span className="ct-field-label">Title</span>
              <input
                type="text"
                className="ct-input"
                placeholder="e.g., Follow up with Alex on Q3 rollout budget"
                value={remTitle}
                onChange={(e) => setRemTitle(e.target.value)}
                required
              />
            </label>
            <label className="ct-field">
              <span className="ct-field-label">Category</span>
              <select
                className="ct-select"
                value={remCategory}
                onChange={(e) => {
                  const next = e.target.value as MemoryCategory;
                  setRemCategory(next);
                  if (!remSubtypeTouched) {
                    setRemSubtype(DEFAULT_SUBTYPE_FOR_CATEGORY[next]);
                  }
                }}
              >
                <option value="goal">Goal / Open Loop</option>
                <option value="identity">Identity</option>
                <option value="semantic">Semantic Fact</option>
                <option value="episodic">Episodic / Decision</option>
                <option value="procedural">Procedural / Playbook</option>
              </select>
            </label>
            <label className="ct-field">
              <span className="ct-field-label">Subtype</span>
              <input
                type="text"
                className="ct-input"
                placeholder="open_loop, preference, decision…"
                value={remSubtype}
                onChange={(e) => {
                  setRemSubtypeTouched(true);
                  setRemSubtype(e.target.value);
                }}
              />
            </label>
          </div>

          <div className="ct-form-grid">
            <label className="ct-field">
              <span className="ct-field-label">Zone</span>
              <select
                className="ct-select"
                value={remZone}
                onChange={(e) => setRemZone(e.target.value as ContextZone)}
              >
                <option value="global">Global</option>
                <option value="enterprise">Enterprise</option>
                <option value="personal">Personal</option>
              </select>
            </label>
            <label className="ct-field">
              <span className="ct-field-label">Scope</span>
              <input
                type="text"
                className="ct-input"
                placeholder="user, project:jarvis, team:core"
                value={remScope}
                onChange={(e) => setRemScope(e.target.value)}
              />
            </label>
            <label className="ct-field">
              <span className="ct-field-label">Visibility</span>
              <select
                className="ct-select"
                value={remVisibility}
                onChange={(e) => setRemVisibility(e.target.value as MemoryVisibility)}
              >
                <option value="orchestrator">Orchestrator</option>
                <option value="workforce">Workforce</option>
                <option value="specialist_only">Specialist Only</option>
              </select>
            </label>
            <label className="ct-field">
              <span className="ct-field-label">Due (optional)</span>
              <input
                type="datetime-local"
                className="ct-input"
                value={remDueAt}
                onChange={(e) => setRemDueAt(e.target.value)}
              />
            </label>
          </div>

          <label className="ct-field">
            <span className="ct-field-label">Details</span>
            <textarea
              className="ct-textarea"
              rows={3}
              placeholder="Write the durable fact, preference, decision, or commitment Jarvis should remember…"
              value={remContent}
              onChange={(e) => setRemContent(e.target.value)}
              required
            />
          </label>

          <label className="ct-field">
            <span className="ct-field-label">Tags (comma-separated)</span>
            <input
              type="text"
              className="ct-input"
              placeholder="q3, finance, follow-up"
              value={remTags}
              onChange={(e) => setRemTags(e.target.value)}
            />
          </label>

          <div className="ct-form-footer">
            <label className="ct-checkbox">
              <input
                type="checkbox"
                checked={remPinned}
                onChange={(e) => setRemPinned(e.target.checked)}
              />
              <span>Pin (keep high priority &amp; exempt from decay)</span>
            </label>
            <div className="btn-row">
              <button
                type="submit"
                className="btn-primary btn-xs"
                disabled={savingRemember || !remTitle.trim() || !remContent.trim()}
              >
                {savingRemember ? "Saving…" : "Save Memory"}
              </button>
              <button
                type="button"
                className="btn-ghost btn-xs"
                onClick={() => setShowRememberForm(false)}
              >
                Cancel
              </button>
            </div>
          </div>
        </form>
      )}

      {/* Zone Pills + Search / Filter Row */}
      <div className="ct-controls-bar">
        <div className="ct-zone-pills" role="group" aria-label="Filter by context zone">
          {ZONE_PILLS.map((pill) => (
            <button
              key={pill.id}
              type="button"
              aria-pressed={zoneFilter === pill.id}
              className={`ct-zone-pill ${zoneFilter === pill.id ? "active" : ""}`}
              onClick={() => setZoneFilter(pill.id)}
            >
              {pill.label}
            </button>
          ))}
        </div>

        {activeTab !== "resolve_preview" && (
          <form className="ct-search-row" onSubmit={handleSearchSubmit}>
            <input
              type="text"
              className="ct-search-input"
              placeholder={
                activeTab === "entities"
                  ? "Filter entities by name, alias, or summary…"
                  : "Search memories, tags, or scope…"
              }
              value={searchText}
              onChange={(e) => {
                setSearchText(e.target.value);
                if (!e.target.value.trim()) setAppliedSearch("");
              }}
            />
            {activeTab === "open_loops" && (
              <label className="ct-checkbox" style={{ whiteSpace: "nowrap" }}>
                <input
                  type="checkbox"
                  checked={includeResolved}
                  onChange={(e) => setIncludeResolved(e.target.checked)}
                />
                <span>Resolved</span>
              </label>
            )}
            {isMemoryCategoryTab(activeTab) && (
              <select
                className="ct-select"
                aria-label="Filter by status"
                value={statusFilter}
                onChange={(e) =>
                  setStatusFilter(e.target.value as "active" | "all" | MemoryStatus)
                }
              >
                <option value="active">Active</option>
                <option value="all">All statuses</option>
                <option value="resolved">Resolved</option>
                <option value="contested">Contested</option>
                <option value="superseded">Superseded</option>
                <option value="archived">Archived</option>
              </select>
            )}
            {appliedSearch && (
              <button
                type="button"
                className="btn-ghost btn-xs"
                onClick={() => {
                  setSearchText("");
                  setAppliedSearch("");
                }}
              >
                Clear
              </button>
            )}
          </form>
        )}
      </div>

      {/* Category Sub-Tabs */}
      <div className="ct-subtabs" role="tablist" aria-label="Continuity memory categories">
        {SUB_TABS.map((tab) => {
          const count = tabCountFor(tab.id);
          return (
            <button
              key={tab.id}
              type="button"
              role="tab"
              aria-selected={activeTab === tab.id}
              className={`ct-subtab ${activeTab === tab.id ? "active" : ""}`}
              onClick={() => {
                setActiveTab(tab.id);
                setEditingId(null);
                setResolvingId(null);
                setConfirmForgetId(null);
              }}
            >
              <span>{tab.label}</span>
              {count !== null && <span className="ct-subtab-count">{count}</span>}
            </button>
          );
        })}
      </div>

      {error && (
        <div className="feedback-banner feedback-err" role="alert">
          {error}
        </div>
      )}

      {/* TAB BODY: Resolve Preview */}
      {activeTab === "resolve_preview" ? (
        <div className="ct-preview-wrap">
          <form className="ct-preview-form" onSubmit={(e) => void handleRunPreview(e)}>
            <label className="ct-field">
              <span className="ct-field-label">Sample User Prompt</span>
              <textarea
                className="ct-textarea"
                rows={3}
                placeholder="Type any prompt to inspect the exact Continuity context block Jarvis will inject…"
                value={previewPrompt}
                onChange={(e) => setPreviewPrompt(e.target.value)}
                required
              />
            </label>
            <div className="ct-form-grid">
              <label className="ct-field">
                <span className="ct-field-label">Context Zone</span>
                <select
                  className="ct-select"
                  value={previewZone}
                  onChange={(e) => setPreviewZone(e.target.value as ContextZone)}
                >
                  <option value="global">Global</option>
                  <option value="enterprise">Enterprise</option>
                  <option value="personal">Personal</option>
                </select>
              </label>
              <label className="ct-field">
                <span className="ct-field-label">Injection Profile</span>
                <select
                  className="ct-select"
                  value={previewProfile}
                  onChange={(e) => setPreviewProfile(e.target.value as InjectionProfile)}
                >
                  {PROFILE_OPTIONS.map((opt) => (
                    <option key={opt.value} value={opt.value}>
                      {opt.label}
                    </option>
                  ))}
                </select>
              </label>
              <label className="ct-field">
                <span className="ct-field-label">Token Budget (optional)</span>
                <input
                  type="number"
                  min={100}
                  max={16000}
                  step={50}
                  className="ct-input"
                  placeholder="Profile default"
                  value={previewBudget}
                  onChange={(e) => setPreviewBudget(e.target.value)}
                />
              </label>
            </div>
            <div className="ct-form-footer">
              <span className="muted" style={{ fontSize: 12 }}>
                Dry-run preview — does not mutate access counters or write provenance records.
              </span>
              <button
                type="submit"
                className="btn-primary btn-xs"
                disabled={previewing || !previewPrompt.trim()}
              >
                {previewing ? "Resolving…" : "Preview Context"}
              </button>
            </div>
          </form>

          {previewError && (
            <div className="feedback-banner feedback-err" role="alert">
              {previewError}
            </div>
          )}

          {previewResult && (
            <div className="ct-preview-result">
              <div className="ct-metrics-strip">
                <div className="ct-metric-pill tone-accent">
                  <span>Tokens</span>
                  <strong>~{previewResult.rendered.token_estimate.toLocaleString()}</strong>
                </div>
                <div className="ct-metric-pill">
                  <span>Resolution</span>
                  <strong>{previewResult.resolved.resolution_ms} ms</strong>
                </div>
                <div className="ct-metric-pill">
                  <span>Render</span>
                  <strong>{previewResult.rendered.latency_ms} ms</strong>
                </div>
                <div className="ct-metric-pill">
                  <span>Profile</span>
                  <strong>{previewResult.rendered.profile}</strong>
                </div>
                <div className="ct-metric-pill">
                  <span>Memories</span>
                  <strong>{previewResult.rendered.memory_ids.length}</strong>
                </div>
                <div className="ct-metric-pill">
                  <span>Snapshots</span>
                  <strong>{previewResult.rendered.snapshot_keys.length}</strong>
                </div>
              </div>

              <div className="ct-prompt-block-card">
                <div className="ct-form-head">
                  <strong>Rendered Prompt Block</strong>
                  <div className="ct-badges-row">
                    {previewResult.resolved.temporal?.local_time_label && (
                      <span className="ct-badge">
                        {previewResult.resolved.temporal.local_time_label}
                      </span>
                    )}
                    <button
                      type="button"
                      className="btn-secondary btn-xs"
                      onClick={() => void handleCopyPromptBlock()}
                    >
                      Copy Block
                    </button>
                  </div>
                </div>
                <pre className="ct-prompt-pre">
                  {previewResult.rendered.prompt_block || "(Empty prompt block for this query/profile)"}
                </pre>
              </div>

              {previewResult.resolved.open_loops.length > 0 && (
                <div className="ct-scored-list">
                  <div className="ct-snapshot-label">
                    Scored Open Loops ({previewResult.resolved.open_loops.length})
                  </div>
                  {previewResult.resolved.open_loops.map((item) =>
                    renderScoredRow(item, "open loop")
                  )}
                </div>
              )}

              <div className="ct-scored-list">
                <div className="ct-snapshot-label">
                  Scored Memory Breakdown ({previewResult.resolved.memories.length})
                </div>
                {previewResult.resolved.memories.length === 0 ? (
                  <div className="empty-hint">
                    No individual memories scored above threshold for this prompt.
                  </div>
                ) : (
                  previewResult.resolved.memories.map((item) => renderScoredRow(item))
                )}
              </div>

              {previewResult.resolved.entities.length > 0 && (
                <div className="ct-tags-row">
                  <span className="ct-snapshot-label">Matched Entities:</span>
                  {previewResult.resolved.entities.map((ent) => (
                    <span key={ent.id} className="ct-badge ct-badge-zone-enterprise">
                      {ent.name} ({ent.kind})
                    </span>
                  ))}
                </div>
              )}
            </div>
          )}
        </div>
      ) : activeTab === "entities" ? (
        /* TAB BODY: Entities */
        loading ? (
          <div className="empty-hint">Loading Continuity entities…</div>
        ) : (
          <div className="ct-card-list">
            {entityKinds.length > 1 && (
              <div className="ct-badges-row">
                <button
                  type="button"
                  className={`ct-zone-pill ${entityKindFilter === "all" ? "active" : ""}`}
                  onClick={() => setEntityKindFilter("all")}
                >
                  All Kinds
                </button>
                {entityKinds.map((kind) => (
                  <button
                    key={kind}
                    type="button"
                    className={`ct-zone-pill ${entityKindFilter === kind ? "active" : ""}`}
                    onClick={() => setEntityKindFilter(kind)}
                  >
                    {kind}
                  </button>
                ))}
              </div>
            )}

            {visibleEntities.length === 0 ? (
              <div className="empty-hint">
                No entities recorded yet. Jarvis automatically extracts people, projects, and
                systems from your conversations and missions.
              </div>
            ) : (
              <div className="ct-entities-grid">
                {visibleEntities.map((ent) => (
                  <article key={ent.id} className="ct-entity-card">
                    <div className="ct-entity-head">
                      <div>
                        <h3 className="ct-entity-name">{ent.name}</h3>
                        <div className="ct-entity-slug">{ent.slug}</div>
                      </div>
                      <div className="ct-badges-row">
                        <span className="ct-badge">{ent.kind}</span>
                        <span className={`ct-badge ct-badge-zone-${ent.zone}`}>{ent.zone}</span>
                      </div>
                    </div>
                    {ent.summary && <p className="ct-entity-summary">{ent.summary}</p>}
                    {ent.aliases.length > 0 && (
                      <div className="ct-tags-row">
                        {ent.aliases.map((alias) => (
                          <span key={alias} className="ct-tag">
                            aka {alias}
                          </span>
                        ))}
                      </div>
                    )}
                    <div className="ct-entity-foot">
                      <span>scope: {ent.scope}</span>
                      <span>seen {formatRelativeTime(ent.last_seen_at)}</span>
                    </div>
                  </article>
                ))}
              </div>
            )}
          </div>
        )
      ) : loading ? (
        <div className="empty-hint">Loading Continuity memories…</div>
      ) : visibleMemories.length === 0 ? (
        <div className="empty-hint">
          {activeTab === "open_loops"
            ? "No active open loops — everything is closed out."
            : "No memories in this category yet. Click + Remember to add one."}
        </div>
      ) : (
        /* TAB BODY: Memory Cards (Open Loops + Categories) */
        <div className="ct-card-list">
          {visibleMemories.map((mem) => {
            const isEditing = editingId === mem.id;
            const isResolving = resolvingId === mem.id;
            const isConfirmingForget = confirmForgetId === mem.id;
            const isBusy = busyMemoryId === mem.id;
            const dueBadge = formatDueBadge(mem.due_at);
            const canResolve =
              mem.status === "active" &&
              (activeTab === "open_loops" || mem.category === "goal");
            const saliencePct = clampPct(mem.salience);
            const confidencePct = clampPct(mem.confidence);

            return (
              <article
                key={mem.id}
                className={`ct-memory-card ${mem.pinned ? "is-pinned" : ""} ${
                  mem.status === "resolved" ? "is-resolved" : ""
                }`}
              >
                {isEditing ? (
                  <form
                    className="ct-card-list"
                    onSubmit={(e) => void handleSaveEdit(e, mem.id)}
                  >
                    <div className="ct-form-grid">
                      <label className="ct-field" style={{ gridColumn: "span 2" }}>
                        <span className="ct-field-label">Title</span>
                        <input
                          type="text"
                          className="ct-input"
                          value={editTitle}
                          onChange={(e) => setEditTitle(e.target.value)}
                          required
                        />
                      </label>
                      <label className="ct-field">
                        <span className="ct-field-label">Category</span>
                        <select
                          className="ct-select"
                          value={editCategory}
                          onChange={(e) => setEditCategory(e.target.value as MemoryCategory)}
                        >
                          <option value="goal">Goal</option>
                          <option value="identity">Identity</option>
                          <option value="semantic">Semantic</option>
                          <option value="episodic">Episodic</option>
                          <option value="procedural">Procedural</option>
                        </select>
                      </label>
                      <label className="ct-field">
                        <span className="ct-field-label">Subtype</span>
                        <input
                          type="text"
                          className="ct-input"
                          value={editSubtype}
                          onChange={(e) => setEditSubtype(e.target.value)}
                        />
                      </label>
                    </div>
                    <div className="ct-form-grid">
                      <label className="ct-field">
                        <span className="ct-field-label">Zone</span>
                        <select
                          className="ct-select"
                          value={editZone}
                          onChange={(e) => setEditZone(e.target.value as ContextZone)}
                        >
                          <option value="global">Global</option>
                          <option value="enterprise">Enterprise</option>
                          <option value="personal">Personal</option>
                        </select>
                      </label>
                      <label className="ct-field">
                        <span className="ct-field-label">Scope</span>
                        <input
                          type="text"
                          className="ct-input"
                          value={editScope}
                          onChange={(e) => setEditScope(e.target.value)}
                        />
                      </label>
                      <label className="ct-field">
                        <span className="ct-field-label">Status</span>
                        <select
                          className="ct-select"
                          value={editStatus}
                          onChange={(e) => setEditStatus(e.target.value as MemoryStatus)}
                        >
                          <option value="active">Active</option>
                          <option value="resolved">Resolved</option>
                          <option value="contested">Contested</option>
                          <option value="superseded">Superseded</option>
                          <option value="archived">Archived</option>
                        </select>
                      </label>
                      <label className="ct-field">
                        <span className="ct-field-label">Due</span>
                        <input
                          type="datetime-local"
                          className="ct-input"
                          value={editDueAt}
                          onChange={(e) => setEditDueAt(e.target.value)}
                        />
                      </label>
                    </div>
                    <label className="ct-field">
                      <span className="ct-field-label">Content</span>
                      <textarea
                        className="ct-textarea"
                        rows={3}
                        value={editContent}
                        onChange={(e) => setEditContent(e.target.value)}
                        required
                      />
                    </label>
                    <label className="ct-field">
                      <span className="ct-field-label">Tags</span>
                      <input
                        type="text"
                        className="ct-input"
                        value={editTags}
                        onChange={(e) => setEditTags(e.target.value)}
                      />
                    </label>
                    <div className="btn-row">
                      <button
                        type="submit"
                        className="btn-primary btn-xs"
                        disabled={savingEdit || !editTitle.trim() || !editContent.trim()}
                      >
                        {savingEdit ? "Saving…" : "Save Correction"}
                      </button>
                      <button
                        type="button"
                        className="btn-ghost btn-xs"
                        onClick={() => setEditingId(null)}
                      >
                        Cancel
                      </button>
                    </div>
                  </form>
                ) : (
                  <>
                    <div className="ct-memory-head">
                      <div className="ct-memory-title-wrap">
                        {mem.pinned && <span className="ct-pin-badge">Pinned</span>}
                        <h3 className="ct-memory-title">{mem.title}</h3>
                      </div>
                      <div className="ct-badges-row">
                        {mem.subtype && <span className="ct-badge">{mem.subtype}</span>}
                        <span className={`ct-badge ct-badge-zone-${mem.zone}`}>{mem.zone}</span>
                        {mem.scope && <span className="ct-badge">{mem.scope}</span>}
                        {mem.status !== "active" && (
                          <span className={`ct-badge ct-badge-status-${mem.status}`}>
                            {mem.status}
                          </span>
                        )}
                        {dueBadge && (
                          <span
                            className={`ct-badge ${
                              dueBadge.tone !== "idle" ? `ct-badge-due-${dueBadge.tone}` : ""
                            }`}
                          >
                            {dueBadge.label}
                          </span>
                        )}
                      </div>
                    </div>

                    <p className="ct-memory-content">{mem.content}</p>

                    {(mem.tags.length > 0 || mem.wiki_path || mem.source_thread_id) && (
                      <div className="ct-tags-row">
                        {mem.tags.map((tag) => (
                          <span key={tag} className="ct-tag">
                            #{tag}
                          </span>
                        ))}
                        {mem.wiki_path && onOpenWikiPage && (
                          <button
                            type="button"
                            className="ct-link-chip"
                            onClick={() => onOpenWikiPage(mem.wiki_path!)}
                          >
                            wiki: {mem.wiki_path}
                          </button>
                        )}
                        {mem.source_thread_id && onOpenThread && (
                          <button
                            type="button"
                            className="ct-link-chip"
                            onClick={() => onOpenThread(mem.source_thread_id!)}
                          >
                            source thread ↗
                          </button>
                        )}
                      </div>
                    )}

                    {isResolving && (
                      <div className="ct-resolve-bar">
                        <input
                          type="text"
                          className="ct-input"
                          placeholder="Optional resolution note…"
                          value={resolutionNote}
                          onChange={(e) => setResolutionNote(e.target.value)}
                          onKeyDown={(e) => {
                            if (e.key === "Enter") {
                              e.preventDefault();
                              void handleResolveOpenLoop(mem);
                            }
                          }}
                        />
                        <button
                          type="button"
                          className="btn-primary btn-xs"
                          disabled={isBusy}
                          onClick={() => void handleResolveOpenLoop(mem)}
                        >
                          {isBusy ? "Resolving…" : "Mark Resolved"}
                        </button>
                        <button
                          type="button"
                          className="btn-ghost btn-xs"
                          onClick={() => {
                            setResolvingId(null);
                            setResolutionNote("");
                          }}
                        >
                          Cancel
                        </button>
                      </div>
                    )}

                    <div className="ct-memory-foot">
                      <div className="ct-meters-group">
                        <span className="ct-meter" title={`Salience: ${saliencePct}%`}>
                          <span>Salience</span>
                          <span className="ct-meter-track">
                            <span
                              className="ct-meter-fill"
                              style={{ width: `${saliencePct}%` }}
                            />
                          </span>
                          <span>{saliencePct}%</span>
                        </span>
                        <span className="ct-meter" title={`Confidence: ${confidencePct}%`}>
                          <span>Confidence</span>
                          <span className="ct-meter-track">
                            <span
                              className="ct-meter-fill confidence"
                              style={{ width: `${confidencePct}%` }}
                            />
                          </span>
                          <span>{confidencePct}%</span>
                        </span>
                        <span>
                          {mem.evidence_count} ev · {mem.access_count} hits ·{" "}
                          {formatRelativeTime(mem.updated_at)}
                        </span>
                      </div>

                      <div className="ct-card-actions">
                        <button
                          type="button"
                          className="btn-ghost btn-xs"
                          disabled={isBusy}
                          onClick={() => void handleTogglePin(mem)}
                        >
                          {mem.pinned ? "Unpin" : "Pin"}
                        </button>
                        <button
                          type="button"
                          className="btn-ghost btn-xs"
                          disabled={isBusy}
                          onClick={() => beginEdit(mem)}
                        >
                          Edit
                        </button>
                        {canResolve && !isResolving && (
                          <button
                            type="button"
                            className="btn-secondary btn-xs"
                            disabled={isBusy}
                            onClick={() => {
                              setConfirmForgetId(null);
                              setResolvingId(mem.id);
                              setResolutionNote("");
                            }}
                          >
                            Resolve
                          </button>
                        )}
                        {isConfirmingForget ? (
                          <>
                            <button
                              type="button"
                              className="btn-danger-ghost btn-xs"
                              disabled={isBusy}
                              onClick={() => void handleForgetMemory(mem)}
                            >
                              {isBusy ? "Forgetting…" : "Confirm Forget"}
                            </button>
                            <button
                              type="button"
                              className="btn-ghost btn-xs"
                              onClick={() => setConfirmForgetId(null)}
                            >
                              Cancel
                            </button>
                          </>
                        ) : (
                          <button
                            type="button"
                            className="btn-danger-ghost btn-xs"
                            disabled={isBusy}
                            onClick={() => {
                              setResolvingId(null);
                              setConfirmForgetId(mem.id);
                            }}
                          >
                            Forget
                          </button>
                        )}
                      </div>
                    </div>
                  </>
                )}
              </article>
            );
          })}
        </div>
      )}
    </div>
  );
};

export default ContinuityPanel;
