import React, { useEffect, useMemo, useState } from "react";
import { jarvisClient } from "../lib/client";
import type {
  AutomationRecord,
  AutomationRunSummary,
  HarnessStatusResponse,
  McpIntegration,
  ProvidersStatusResponse,
  ThreadAgentMode,
  ThreadPermissionMode,
  TriggerSpec,
  UpsertAutomationRequest,
} from "../types/jarvis";
import { MarkdownBody } from "./MarkdownBody";

interface AutomationsViewProps {
  automations: AutomationRecord[];
  integrations: McpIntegration[];
  harnessStatus: HarnessStatusResponse | null;
  providersStatus: ProvidersStatusResponse | null;
  onRefresh: () => Promise<void>;
  onOpenThread: (threadId: string) => void;
  onOpenInStudio: (agentId: string) => void;
}

type FilterMode = "all" | "active" | "paused" | "scheduled" | "event" | "manual";

type ScheduleKind =
  | "daily"
  | "weekdays"
  | "weekly"
  | "interval"
  | "event"
  | "manual"
  | "custom_cron";

const DAY_NAMES = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"] as const;

function pad2(n: number): string {
  return String(n).padStart(2, "0");
}

function slugify(input: string): string {
  return input
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "");
}

function parseCronDayToken(token: string): number[] | null {
  const map: Record<string, number> = {
    sun: 0,
    "0": 0,
    "7": 0,
    mon: 1,
    "1": 1,
    tue: 2,
    "2": 2,
    wed: 3,
    "3": 3,
    thu: 4,
    "4": 4,
    fri: 5,
    "5": 5,
    sat: 6,
    "6": 6,
  };
  const out = new Set<number>();
  for (const part of token.split(",")) {
    const trimmed = part.trim().toLowerCase();
    if (!trimmed) continue;
    if (trimmed.includes("-")) {
      const [a, b] = trimmed.split("-");
      const start = map[a];
      const end = map[b];
      if (start === undefined || end === undefined) return null;
      let cur = start;
      for (let i = 0; i < 7; i++) {
        out.add(cur);
        if (cur === end) break;
        cur = (cur + 1) % 7;
      }
    } else {
      const val = map[trimmed];
      if (val === undefined) return null;
      out.add(val);
    }
  }
  return Array.from(out).sort((a, b) => a - b);
}

/**
 * Convert a local wall-clock time (HH:MM) and optional local weekday set (0=Sun..6=Sat)
 * into a 6-field UTC cron expression (`0 min hour * * dow`), shifting weekdays when the
 * timezone offset crosses midnight.
 */
function buildUtcCronFromLocal(
  localHour: number,
  localMin: number,
  localDays: number[] | null
): string {
  const offsetMins = new Date().getTimezoneOffset(); // UTC - local (e.g. -330 for IST)
  const totalLocal = localHour * 60 + localMin;
  const rawUtc = totalLocal + offsetMins;
  let dayShift = 0;
  let utcMins = rawUtc;
  if (utcMins < 0) {
    dayShift = -1;
    utcMins += 1440;
  } else if (utcMins >= 1440) {
    dayShift = 1;
    utcMins -= 1440;
  }
  const utcHour = Math.floor(utcMins / 60);
  const utcMin = utcMins % 60;

  if (!localDays || localDays.length === 0 || localDays.length === 7) {
    return `0 ${utcMin} ${utcHour} * * *`;
  }

  const shiftedDays = Array.from(
    new Set(localDays.map((d) => (((d + dayShift) % 7) + 7) % 7))
  ).sort((a, b) => a - b);

  const dowExpr = shiftedDays.map((d) => DAY_NAMES[d]).join(",");
  return `0 ${utcMin} ${utcHour} * * ${dowExpr}`;
}

interface ParsedCronPreset {
  kind: ScheduleKind;
  localTime: string;
  localDays: number[];
  rawCron: string;
}

/**
 * Attempt to parse a 5- or 6-field UTC cron expression back into a visual local-time preset.
 */
function parseUtcCronToLocalPreset(expression: string): ParsedCronPreset {
  const trimmed = expression.trim();
  const parts = trimmed.split(/\s+/);
  let minStr: string;
  let hourStr: string;
  let domStr: string;
  let monStr: string;
  let dowStr: string;

  if (parts.length === 6 && (parts[0] === "0" || parts[0] === "00")) {
    [, minStr, hourStr, domStr, monStr, dowStr] = parts;
  } else if (parts.length === 5) {
    [minStr, hourStr, domStr, monStr, dowStr] = parts;
  } else {
    return { kind: "custom_cron", localTime: "09:00", localDays: [1, 2, 3, 4, 5], rawCron: trimmed };
  }

  const utcMin = Number(minStr);
  const utcHour = Number(hourStr);
  const simpleTime =
    /^\d{1,2}$/.test(minStr) &&
    /^\d{1,2}$/.test(hourStr) &&
    utcMin >= 0 &&
    utcMin < 60 &&
    utcHour >= 0 &&
    utcHour < 24;

  if (!simpleTime || domStr !== "*" || monStr !== "*") {
    return { kind: "custom_cron", localTime: "09:00", localDays: [1, 2, 3, 4, 5], rawCron: trimmed };
  }

  const offsetMins = new Date().getTimezoneOffset(); // UTC - local
  const rawLocal = utcHour * 60 + utcMin - offsetMins;
  let dayShift = 0;
  let localMins = rawLocal;
  if (localMins < 0) {
    dayShift = -1;
    localMins += 1440;
  } else if (localMins >= 1440) {
    dayShift = 1;
    localMins -= 1440;
  }
  const localHour = Math.floor(localMins / 60);
  const localMin = localMins % 60;
  const localTime = `${pad2(localHour)}:${pad2(localMin)}`;

  if (dowStr === "*" || dowStr === "?") {
    return { kind: "daily", localTime, localDays: [1, 2, 3, 4, 5], rawCron: trimmed };
  }

  const utcDays = parseCronDayToken(dowStr);
  if (!utcDays || utcDays.length === 0) {
    return { kind: "custom_cron", localTime, localDays: [1, 2, 3, 4, 5], rawCron: trimmed };
  }

  const localDays = Array.from(
    new Set(utcDays.map((d) => (((d + dayShift) % 7) + 7) % 7))
  ).sort((a, b) => a - b);

  const isWeekdays =
    localDays.length === 5 &&
    localDays[0] === 1 &&
    localDays[1] === 2 &&
    localDays[2] === 3 &&
    localDays[3] === 4 &&
    localDays[4] === 5;

  if (isWeekdays) {
    return { kind: "weekdays", localTime, localDays, rawCron: trimmed };
  }
  if (localDays.length === 7) {
    return { kind: "daily", localTime, localDays, rawCron: trimmed };
  }
  return { kind: "weekly", localTime, localDays, rawCron: trimmed };
}

function format12Hour(hhmm: string): string {
  const [hStr, mStr] = hhmm.split(":");
  const h = Number(hStr);
  const m = Number(mStr);
  if (Number.isNaN(h) || Number.isNaN(m)) return hhmm;
  const suffix = h >= 12 ? "PM" : "AM";
  const h12 = h % 12 === 0 ? 12 : h % 12;
  return `${h12}:${pad2(m)} ${suffix}`;
}

function describeTrigger(trigger: TriggerSpec): string {
  switch (trigger.type) {
    case "cron": {
      const parsed = parseUtcCronToLocalPreset(trigger.expression);
      if (parsed.kind === "daily") {
        return `Daily at ${format12Hour(parsed.localTime)}`;
      }
      if (parsed.kind === "weekdays") {
        return `Weekdays at ${format12Hour(parsed.localTime)}`;
      }
      if (parsed.kind === "weekly") {
        const days = parsed.localDays.map((d) => DAY_NAMES[d]).join(", ");
        return `${days} at ${format12Hour(parsed.localTime)}`;
      }
      return `Cron (${trigger.expression})`;
    }
    case "interval": {
      const s = trigger.every_secs;
      if (s % 3600 === 0 && s >= 3600) {
        const hrs = s / 3600;
        return hrs === 1 ? "Every hour" : `Every ${hrs} hours`;
      }
      if (s >= 60) {
        const mins = Math.round(s / 60);
        return mins === 1 ? "Every minute" : `Every ${mins} min`;
      }
      return `Every ${s}s`;
    }
    case "event":
      return `On event: ${trigger.topic}`;
    case "manual":
      return "Manual only";
  }
}

function primaryScheduleSummary(triggers: TriggerSpec[]): string {
  const nonManual = triggers.filter((t) => t.type !== "manual");
  if (nonManual.length === 0) return "Manual only";
  return nonManual.map(describeTrigger).join(" · ");
}

function primaryTriggerCategory(triggers: TriggerSpec[]): "scheduled" | "event" | "manual" {
  if (triggers.some((t) => t.type === "cron" || t.type === "interval")) return "scheduled";
  if (triggers.some((t) => t.type === "event")) return "event";
  return "manual";
}

function formatCountdown(iso: string | null, nowMs: number): string | null {
  if (!iso) return null;
  const target = Date.parse(iso);
  if (Number.isNaN(target)) return null;
  const diffSec = Math.max(0, Math.floor((target - nowMs) / 1000));
  if (diffSec < 60) return `in ${diffSec}s`;
  const mins = Math.floor(diffSec / 60);
  if (mins < 60) return `in ${mins}m`;
  const hrs = Math.floor(mins / 60);
  const remMins = mins % 60;
  if (hrs < 24) return remMins > 0 ? `in ${hrs}h ${remMins}m` : `in ${hrs}h`;
  const days = Math.floor(hrs / 24);
  const remHrs = hrs % 24;
  return remHrs > 0 ? `in ${days}d ${remHrs}h` : `in ${days}d`;
}

function formatDateTime(iso: string | null): string {
  if (!iso) return "—";
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  return d.toLocaleString(undefined, {
    month: "short",
    day: "numeric",
    hour: "numeric",
    minute: "2-digit",
  });
}

function formatDurationMs(ms: number | null): string {
  if (ms === null || ms === undefined) return "—";
  if (ms < 1000) return `${ms}ms`;
  const s = ms / 1000;
  if (s < 60) return `${s.toFixed(1)}s`;
  const m = Math.floor(s / 60);
  const rem = Math.floor(s % 60);
  return `${m}m ${pad2(rem)}s`;
}

function formatRelativeAgo(iso: string, nowMs: number): string {
  const ts = Date.parse(iso);
  if (Number.isNaN(ts)) return iso;
  const diffSec = Math.max(0, Math.floor((nowMs - ts) / 1000));
  if (diffSec < 45) return "just now";
  const mins = Math.floor(diffSec / 60);
  if (mins < 60) return `${mins}m ago`;
  const hrs = Math.floor(mins / 60);
  if (hrs < 24) return `${hrs}h ago`;
  const days = Math.floor(hrs / 24);
  return `${days}d ago`;
}

function statusPillMeta(status?: AutomationRunSummary["status"] | null): {
  label: string;
  tone: "ok" | "running" | "warn" | "err" | "idle";
} {
  switch (status) {
    case "running":
      return { label: "Running", tone: "running" };
    case "waiting_approval":
      return { label: "Needs Approval", tone: "warn" };
    case "waiting_input":
      return { label: "Waiting Input", tone: "warn" };
    case "waiting_auth":
      return { label: "Waiting Auth", tone: "warn" };
    case "completed":
      return { label: "Completed", tone: "ok" };
    case "failed":
      return { label: "Failed", tone: "err" };
    case "canceled":
      return { label: "Canceled", tone: "idle" };
    default:
      return { label: "Never run", tone: "idle" };
  }
}

interface EditorDraft {
  mode: "create" | "edit";
  id: string;
  idTouched: boolean;
  name: string;
  description: string;
  enabled: boolean;
  instructions: string;
  scheduleKind: ScheduleKind;
  localTime: string;
  localDays: number[];
  intervalValue: number;
  intervalUnit: "minutes" | "hours";
  eventTopic: string;
  customCron: string;
  workingDirectory: string;
  permissionMode: ThreadPermissionMode;
  agentMode: ThreadAgentMode;
  freshThreadPerRun: boolean;
  model: string;
  mcpServers: string[];
  maxSteps: number;
}

function createEmptyDraft(defaultWorkdir: string): EditorDraft {
  return {
    mode: "create",
    id: "",
    idTouched: false,
    name: "",
    description: "",
    enabled: true,
    instructions: "",
    scheduleKind: "weekdays",
    localTime: "09:00",
    localDays: [1, 2, 3, 4, 5],
    intervalValue: 30,
    intervalUnit: "minutes",
    eventTopic: "agent.completed",
    customCron: "0 30 3 * * Mon-Fri",
    workingDirectory: defaultWorkdir,
    permissionMode: "manual",
    agentMode: "autopilot",
    freshThreadPerRun: true,
    model: "",
    mcpServers: [],
    maxSteps: 10,
  };
}

function draftFromAutomation(auto: AutomationRecord): EditorDraft {
  const nonManual = auto.triggers.find((t) => t.type !== "manual");
  let scheduleKind: ScheduleKind = "manual";
  let localTime = "09:00";
  let localDays = [1, 2, 3, 4, 5];
  let intervalValue = 30;
  let intervalUnit: "minutes" | "hours" = "minutes";
  let eventTopic = "agent.completed";
  let customCron = "0 0 9 * * *";

  if (nonManual) {
    if (nonManual.type === "cron") {
      const parsed = parseUtcCronToLocalPreset(nonManual.expression);
      scheduleKind = parsed.kind;
      localTime = parsed.localTime;
      localDays = parsed.localDays;
      customCron = parsed.rawCron;
    } else if (nonManual.type === "interval") {
      scheduleKind = "interval";
      if (nonManual.every_secs >= 3600 && nonManual.every_secs % 3600 === 0) {
        intervalUnit = "hours";
        intervalValue = nonManual.every_secs / 3600;
      } else {
        intervalUnit = "minutes";
        intervalValue = Math.max(1, Math.round(nonManual.every_secs / 60));
      }
    } else if (nonManual.type === "event") {
      scheduleKind = "event";
      eventTopic = nonManual.topic;
    }
  }

  const normalizedPerm: ThreadPermissionMode =
    auto.permission_mode === "allow-all"
      ? "allow-all"
      : auto.permission_mode === "assisted"
        ? "assisted"
        : "manual";

  const normalizedAgentMode: ThreadAgentMode =
    auto.agent_mode === "plan"
      ? "plan"
      : auto.agent_mode === "interactive"
        ? "interactive"
        : "autopilot";

  return {
    mode: "edit",
    id: auto.id,
    idTouched: true,
    name: auto.name,
    description: auto.description,
    enabled: auto.enabled,
    instructions: auto.instructions,
    scheduleKind,
    localTime,
    localDays,
    intervalValue,
    intervalUnit,
    eventTopic,
    customCron,
    workingDirectory: auto.working_directory ?? "",
    permissionMode: normalizedPerm,
    agentMode: normalizedAgentMode,
    freshThreadPerRun: auto.fresh_thread_per_run,
    model: auto.model ?? "",
    mcpServers: [...auto.mcp_servers],
    maxSteps: auto.max_steps || 10,
  };
}

function buildTriggersFromDraft(draft: EditorDraft): TriggerSpec[] {
  const [hStr, mStr] = draft.localTime.split(":");
  const hour = Math.min(23, Math.max(0, Number(hStr) || 0));
  const min = Math.min(59, Math.max(0, Number(mStr) || 0));

  switch (draft.scheduleKind) {
    case "daily":
      return [{ type: "cron", expression: buildUtcCronFromLocal(hour, min, null) }, { type: "manual" }];
    case "weekdays":
      return [
        { type: "cron", expression: buildUtcCronFromLocal(hour, min, [1, 2, 3, 4, 5]) },
        { type: "manual" },
      ];
    case "weekly": {
      const days = draft.localDays.length > 0 ? draft.localDays : [5];
      return [{ type: "cron", expression: buildUtcCronFromLocal(hour, min, days) }, { type: "manual" }];
    }
    case "interval": {
      const multiplier = draft.intervalUnit === "hours" ? 3600 : 60;
      const secs = Math.max(15, Math.round((draft.intervalValue || 1) * multiplier));
      return [{ type: "interval", every_secs: secs }, { type: "manual" }];
    }
    case "event":
      return [{ type: "event", topic: draft.eventTopic.trim() }, { type: "manual" }];
    case "custom_cron":
      return [{ type: "cron", expression: draft.customCron.trim() }, { type: "manual" }];
    case "manual":
    default:
      return [{ type: "manual" }];
  }
}

export const AutomationsView: React.FC<AutomationsViewProps> = ({
  automations,
  integrations,
  harnessStatus,
  providersStatus,
  onRefresh,
  onOpenThread,
  onOpenInStudio,
}) => {
  const [filterMode, setFilterMode] = useState<FilterMode>("all");
  const [search, setSearch] = useState("");
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [nowMs, setNowMs] = useState(() => Date.now());
  const [togglingId, setTogglingId] = useState<string | null>(null);
  const [runningId, setRunningId] = useState<string | null>(null);
  const [confirmDeleteId, setConfirmDeleteId] = useState<string | null>(null);
  const [deletingId, setDeletingId] = useState<string | null>(null);
  const [banner, setBanner] = useState<{ kind: "ok" | "err"; text: string } | null>(null);

  // Modal state
  const [editorDraft, setEditorDraft] = useState<EditorDraft | null>(null);
  const [aiDraftPrompt, setAiDraftPrompt] = useState("");
  const [generatingAi, setGeneratingAi] = useState(false);
  const [saving, setSaving] = useState(false);
  const [editorError, setEditorError] = useState<string | null>(null);

  useEffect(() => {
    const id = window.setInterval(() => setNowMs(Date.now()), 15000);
    return () => window.clearInterval(id);
  }, []);

  const filtered = useMemo(() => {
    const q = search.trim().toLowerCase();
    return automations.filter((a) => {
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
  }, [automations, filterMode, search]);

  useEffect(() => {
    if (selectedId && automations.some((a) => a.id === selectedId)) return;
    setSelectedId(filtered[0]?.id ?? automations[0]?.id ?? null);
  }, [automations, filtered, selectedId]);

  const selected = useMemo(
    () => automations.find((a) => a.id === selectedId) ?? null,
    [automations, selectedId]
  );

  const stats = useMemo(() => {
    let active = 0;
    let running = 0;
    let totalRuns = 0;
    let failedRuns = 0;
    for (const a of automations) {
      if (a.enabled) active += 1;
      if (a.active_run_id) running += 1;
      totalRuns += a.total_runs;
      failedRuns += a.failed_runs;
    }
    return { total: automations.length, active, running, totalRuns, failedRuns };
  }, [automations]);

  const availableModels = useMemo(() => {
    const activeProvider = providersStatus?.providers.find((p) => p.active);
    return activeProvider?.available_models ?? [];
  }, [providersStatus]);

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

  const openCreateModal = () => {
    setEditorError(null);
    setAiDraftPrompt("");
    setEditorDraft(createEmptyDraft(harnessStatus?.default_working_directory ?? ""));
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
      const nonManual = generated.meta.triggers?.find((t) => t.type !== "manual");
      let patch: Partial<EditorDraft> = {
        name: generated.meta.name || editorDraft.name,
        description: generated.meta.description || editorDraft.description,
        instructions: generated.runbook || editorDraft.instructions,
        mcpServers: generated.meta.mcp_servers ?? editorDraft.mcpServers,
        maxSteps: generated.meta.max_steps ?? editorDraft.maxSteps,
      };
      if (editorDraft.mode === "create" && generated.id) {
        patch.id = generated.id;
      }
      if (nonManual) {
        if (nonManual.type === "cron") {
          const parsed = parseUtcCronToLocalPreset(nonManual.expression);
          patch = {
            ...patch,
            scheduleKind: parsed.kind,
            localTime: parsed.localTime,
            localDays: parsed.localDays,
            customCron: parsed.rawCron,
          };
        } else if (nonManual.type === "interval") {
          patch = {
            ...patch,
            scheduleKind: "interval",
            intervalUnit: nonManual.every_secs >= 3600 && nonManual.every_secs % 3600 === 0 ? "hours" : "minutes",
            intervalValue:
              nonManual.every_secs >= 3600 && nonManual.every_secs % 3600 === 0
                ? nonManual.every_secs / 3600
                : Math.max(1, Math.round(nonManual.every_secs / 60)),
          };
        } else if (nonManual.type === "event") {
          patch = {
            ...patch,
            scheduleKind: "event",
            eventTopic: nonManual.topic,
          };
        }
      }
      setEditorDraft({ ...editorDraft, ...patch });
    } catch (err) {
      setEditorError(err instanceof Error ? err.message : String(err));
    } finally {
      setGeneratingAi(false);
    }
  };

  const handleSaveEditor = async (runAfterSave: boolean) => {
    if (!editorDraft || saving) return;
    if (!editorDraft.name.trim()) {
      setEditorError("Please enter an automation name.");
      return;
    }
    if (!editorDraft.instructions.trim()) {
      setEditorError("Please enter instructions for what this automation should do.");
      return;
    }
    if (editorDraft.scheduleKind === "event" && !editorDraft.eventTopic.trim()) {
      setEditorError("Please enter an event topic.");
      return;
    }
    if (editorDraft.scheduleKind === "custom_cron" && !editorDraft.customCron.trim()) {
      setEditorError("Please enter a cron expression.");
      return;
    }

    const triggers = buildTriggersFromDraft(editorDraft);
    const payload: UpsertAutomationRequest = {
      id: editorDraft.id.trim() || undefined,
      name: editorDraft.name.trim(),
      description: editorDraft.description.trim(),
      enabled: editorDraft.enabled,
      instructions: editorDraft.instructions.trim(),
      triggers,
      working_directory: editorDraft.workingDirectory.trim() || null,
      permission_mode: editorDraft.permissionMode,
      agent_mode: editorDraft.agentMode,
      fresh_thread_per_run: editorDraft.freshThreadPerRun,
      model: editorDraft.model.trim() || null,
      mcp_servers: editorDraft.mcpServers,
      max_steps: editorDraft.maxSteps,
    };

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
      <div className="view-header view-header-row">
        <div>
          <h2>Automations</h2>
          <p className="muted">
            Schedule recurring workflows in the background daemon. Each run starts in a fresh thread so history stays clean and easy to inspect.
          </p>
        </div>
        <button type="button" className="btn-primary" onClick={openCreateModal}>
          + New Automation
        </button>
      </div>

      {banner && (
        <div className={`studio-feedback ${banner.kind === "err" ? "err" : "ok"}`}>
          <span>{banner.text}</span>
          <button
            type="button"
            className="btn-ghost btn-xs"
            onClick={() => setBanner(null)}
            aria-label="Dismiss message"
          >
            Dismiss
          </button>
        </div>
      )}

      <div className="automations-kpi-strip">
        <div className="automation-kpi">
          <span className="automation-kpi-label">Automations</span>
          <span className="automation-kpi-value">{stats.total}</span>
        </div>
        <div className="automation-kpi">
          <span className="automation-kpi-label">Active</span>
          <span className="automation-kpi-value kpi-ok">{stats.active}</span>
        </div>
        <div className="automation-kpi">
          <span className="automation-kpi-label">Running Now</span>
          <span className={`automation-kpi-value ${stats.running > 0 ? "kpi-live" : ""}`}>
            {stats.running}
          </span>
        </div>
        <div className="automation-kpi">
          <span className="automation-kpi-label">Total Runs</span>
          <span className="automation-kpi-value">{stats.totalRuns}</span>
        </div>
        <div className="automation-kpi">
          <span className="automation-kpi-label">Failed Runs</span>
          <span className={`automation-kpi-value ${stats.failedRuns > 0 ? "kpi-err" : ""}`}>
            {stats.failedRuns}
          </span>
        </div>
      </div>

      <div className="automations-toolbar">
        <div className="automations-filter-pills" role="tablist" aria-label="Filter automations">
          {(
            [
              ["all", "All"],
              ["active", "Active"],
              ["paused", "Paused"],
              ["scheduled", "Scheduled"],
              ["event", "Event-Driven"],
              ["manual", "Manual"],
            ] as Array<[FilterMode, string]>
          ).map(([key, label]) => (
            <button
              key={key}
              type="button"
              className={`auto-filter-pill ${filterMode === key ? "active" : ""}`}
              onClick={() => setFilterMode(key)}
            >
              {label}
            </button>
          ))}
        </div>
        <input
          type="text"
          className="automations-search"
          placeholder="Search automations or schedules..."
          value={search}
          onChange={(e) => setSearch(e.target.value)}
          aria-label="Search automations"
        />
      </div>

      <div className="automations-layout">
        <div className="automations-list-pane">
          {filtered.length === 0 ? (
            <div className="automations-empty">
              <p className="muted">
                {automations.length === 0
                  ? "No automations configured yet."
                  : "No automations match the current filter."}
              </p>
              <button type="button" className="btn-primary" onClick={openCreateModal}>
                + Create Your First Automation
              </button>
            </div>
          ) : (
            filtered.map((auto) => {
              const isSelected = auto.id === selected?.id;
              const pill = statusPillMeta(auto.last_run?.status);
              const countdown = auto.enabled ? formatCountdown(auto.next_run_at, nowMs) : null;
              return (
                <div
                  key={auto.id}
                  role="button"
                  tabIndex={0}
                  className={`automation-card ${isSelected ? "selected" : ""} ${
                    !auto.enabled ? "paused" : ""
                  }`}
                  onClick={() => setSelectedId(auto.id)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter" || e.key === " ") {
                      e.preventDefault();
                      setSelectedId(auto.id);
                    }
                  }}
                >
                  <div className="automation-card-top">
                    <div className="automation-card-title-wrap">
                      <span className="automation-card-title truncate">{auto.name}</span>
                      <span className="automation-id-chip">{auto.id}</span>
                    </div>
                    <label
                      className="auto-switch"
                      title={auto.enabled ? "Pause automation" : "Enable automation"}
                      onClick={(e) => e.stopPropagation()}
                    >
                      <input
                        type="checkbox"
                        checked={auto.enabled}
                        disabled={togglingId === auto.id}
                        onChange={(e) => handleToggle(auto, e.target.checked)}
                      />
                      <span className="auto-switch-slider" />
                    </label>
                  </div>

                  {auto.description && (
                    <p className="automation-card-desc">{auto.description}</p>
                  )}

                  <div className="automation-card-schedule">
                    <span className="auto-schedule-chip">
                      {primaryScheduleSummary(auto.triggers)}
                    </span>
                    {countdown && (
                      <span className="auto-next-chip" title={formatDateTime(auto.next_run_at)}>
                        Next {countdown}
                      </span>
                    )}
                    {!auto.enabled && <span className="auto-paused-chip">Paused</span>}
                  </div>

                  <div className="automation-card-footer">
                    <span className={`auto-status-pill tone-${pill.tone}`}>
                      <span className={`auto-status-dot tone-${pill.tone}`} />
                      <span>{pill.label}</span>
                    </span>
                    <span className="muted auto-runs-meta">
                      {auto.total_runs} {auto.total_runs === 1 ? "run" : "runs"}
                      {auto.last_run
                        ? ` · ${formatRelativeAgo(auto.last_run.started_at, nowMs)}`
                        : ""}
                    </span>
                  </div>
                </div>
              );
            })
          )}
        </div>

        <div className="automations-detail-pane">
          {!selected ? (
            <div className="automations-empty">
              <p className="muted">Select an automation on the left to inspect its schedule, instructions, and run history.</p>
            </div>
          ) : (
            <div className="automation-detail">
              <div className="automation-detail-header">
                <div>
                  <div className="automation-detail-title-row">
                    <h3>{selected.name}</h3>
                    <span
                      className={`auto-status-pill tone-${selected.enabled ? "ok" : "idle"}`}
                    >
                      {selected.enabled ? "Active" : "Paused"}
                    </span>
                  </div>
                  <p className="muted" style={{ margin: "4px 0 0" }}>
                    {selected.description || "No description provided."}
                  </p>
                </div>

                <div className="automation-detail-actions">
                  <button
                    type="button"
                    className="btn-primary"
                    disabled={runningId === selected.id}
                    onClick={() => handleRunNow(selected, false)}
                  >
                    {runningId === selected.id ? "Starting..." : "Run Now"}
                  </button>
                  <button
                    type="button"
                    className="btn-secondary"
                    disabled={runningId === selected.id}
                    onClick={() => handleRunNow(selected, true)}
                  >
                    Dry Run
                  </button>
                  <button
                    type="button"
                    className="btn-secondary"
                    onClick={() => openEditModal(selected)}
                  >
                    Edit
                  </button>
                  <button
                    type="button"
                    className="btn-ghost"
                    title="Inspect raw AGENT.md in Studio"
                    onClick={() => onOpenInStudio(selected.id)}
                  >
                    AGENT.md
                  </button>
                  {confirmDeleteId === selected.id ? (
                    <>
                      <button
                        type="button"
                        className="btn-danger-ghost"
                        disabled={deletingId === selected.id}
                        onClick={() => handleDelete(selected)}
                      >
                        {deletingId === selected.id ? "Deleting..." : "Confirm Delete"}
                      </button>
                      <button
                        type="button"
                        className="btn-ghost"
                        onClick={() => setConfirmDeleteId(null)}
                      >
                        Cancel
                      </button>
                    </>
                  ) : (
                    <button
                      type="button"
                      className="btn-danger-ghost"
                      onClick={() => setConfirmDeleteId(selected.id)}
                    >
                      Delete
                    </button>
                  )}
                </div>
              </div>

              <div className="automation-meta-grid">
                <div className="automation-meta-cell">
                  <span className="field-label">Schedule</span>
                  <div className="automation-meta-val">
                    {primaryScheduleSummary(selected.triggers)}
                  </div>
                  <div className="muted auto-meta-sub">
                    {selected.enabled && selected.next_run_at
                      ? `Next run: ${formatDateTime(selected.next_run_at)} (${formatCountdown(selected.next_run_at, nowMs)})`
                      : selected.enabled
                        ? "Triggered manually or by event"
                        : "Paused — toggle switch to resume"}
                  </div>
                </div>

                <div className="automation-meta-cell">
                  <span className="field-label">Thread Behavior</span>
                  <div className="automation-meta-val">
                    {selected.fresh_thread_per_run ? "Fresh thread per run" : "Shared default thread"}
                  </div>
                  <div className="muted auto-meta-sub">
                    Mode: {selected.agent_mode} · Permissions: {selected.permission_mode}
                  </div>
                </div>

                <div className="automation-meta-cell">
                  <span className="field-label">Working Directory</span>
                  <div className="automation-meta-val truncate" title={selected.working_directory ?? "Daemon default"}>
                    {selected.working_directory || "Daemon default workspace"}
                  </div>
                  <div className="muted auto-meta-sub">
                    Model: {selected.model || "Active default"} · Max steps: {selected.max_steps}
                  </div>
                </div>

                <div className="automation-meta-cell">
                  <span className="field-label">MCP Servers</span>
                  <div className="automation-meta-val">
                    {selected.mcp_servers.length > 0 ? selected.mcp_servers.join(", ") : "None"}
                  </div>
                  <div className="muted auto-meta-sub">
                    File: ./agents/{selected.id}/AGENT.md
                  </div>
                </div>
              </div>

              <div className="automation-section">
                <div className="automation-section-head">
                  <h4>Run History ({selected.total_runs})</h4>
                  <span className="muted">Click any run to inspect its dedicated thread</span>
                </div>
                {selected.recent_runs.length === 0 ? (
                  <div className="automation-empty-inline">
                    No runs yet. Click <strong>Run Now</strong> to execute this automation in a fresh thread.
                  </div>
                ) : (
                  <div className="automation-runs-list">
                    {selected.recent_runs.map((run) => {
                      const pill = statusPillMeta(run.status);
                      return (
                        <div key={run.id} className="automation-run-row">
                          <div className="automation-run-main">
                            <span className={`auto-status-pill tone-${pill.tone}`}>
                              <span className={`auto-status-dot tone-${pill.tone}`} />
                              <span>{pill.label}</span>
                            </span>
                            <span className="auto-trigger-badge">{run.trigger_source}</span>
                            <span className="automation-run-time">
                              {formatDateTime(run.started_at)}
                            </span>
                            <span className="muted">
                              {formatDurationMs(run.duration_ms)} · {run.steps_taken}{" "}
                              {run.steps_taken === 1 ? "step" : "steps"}
                            </span>
                          </div>
                          <div className="automation-run-actions">
                            <button
                              type="button"
                              className="btn-ghost btn-xs"
                              onClick={() => onOpenThread(run.thread_id)}
                            >
                              Open Thread →
                            </button>
                          </div>
                          {run.error && (
                            <div className="automation-run-error">{run.error}</div>
                          )}
                        </div>
                      );
                    })}
                  </div>
                )}
              </div>

              <div className="automation-section">
                <div className="automation-section-head">
                  <h4>Instructions / Runbook</h4>
                  <button
                    type="button"
                    className="btn-ghost btn-xs"
                    onClick={() => openEditModal(selected)}
                  >
                    Edit Instructions
                  </button>
                </div>
                <div className="automation-instructions-box">
                  <MarkdownBody content={selected.instructions || "_No instructions set._"} />
                </div>
              </div>
            </div>
          )}
        </div>
      </div>

      {editorDraft && (
        <div
          className="auto-modal-backdrop"
          role="dialog"
          aria-modal="true"
          aria-label={editorDraft.mode === "create" ? "Create Automation" : "Edit Automation"}
          onClick={() => !saving && setEditorDraft(null)}
        >
          <div className="auto-modal" onClick={(e) => e.stopPropagation()}>
            <div className="auto-modal-header">
              <div>
                <h3>
                  {editorDraft.mode === "create"
                    ? "New Automation"
                    : `Edit Automation · ${editorDraft.name}`}
                </h3>
                <p className="muted" style={{ margin: "2px 0 0", fontSize: "12px" }}>
                  Saved as a standard AGENT.md runbook and immediately reconciled in the live scheduler.
                </p>
              </div>
              <button
                type="button"
                className="btn-ghost"
                disabled={saving}
                onClick={() => setEditorDraft(null)}
              >
                ✕
              </button>
            </div>

            <div className="auto-modal-body">
              {editorDraft.mode === "create" && (
                <form className="auto-ai-helper" onSubmit={handleAiGenerateDraft}>
                  <input
                    type="text"
                    placeholder="Optional: Describe what you want in plain English and let AI draft the automation..."
                    value={aiDraftPrompt}
                    onChange={(e) => setAiDraftPrompt(e.target.value)}
                    disabled={generatingAi}
                  />
                  <button
                    type="submit"
                    className="btn-secondary"
                    disabled={generatingAi || !aiDraftPrompt.trim()}
                  >
                    {generatingAi ? "Drafting..." : "Draft with AI"}
                  </button>
                </form>
              )}

              {editorError && <div className="studio-feedback err">{editorError}</div>}

              <div className="auto-form-grid">
                <div className="auto-field">
                  <label className="field-label" htmlFor="auto-name">
                    Name
                  </label>
                  <input
                    id="auto-name"
                    type="text"
                    placeholder="e.g., Morning Commit & PR Digest"
                    value={editorDraft.name}
                    onChange={(e) => {
                      const name = e.target.value;
                      setEditorDraft((prev) =>
                        prev
                          ? {
                              ...prev,
                              name,
                              id:
                                prev.mode === "create" && !prev.idTouched
                                  ? slugify(name)
                                  : prev.id,
                            }
                          : prev
                      );
                    }}
                  />
                </div>

                <div className="auto-field">
                  <label className="field-label" htmlFor="auto-id">
                    Identifier (folder name)
                  </label>
                  <input
                    id="auto-id"
                    type="text"
                    placeholder="morning-pr-digest"
                    value={editorDraft.id}
                    disabled={editorDraft.mode === "edit"}
                    onChange={(e) =>
                      setEditorDraft((prev) =>
                        prev ? { ...prev, id: slugify(e.target.value), idTouched: true } : prev
                      )
                    }
                  />
                </div>
              </div>

              <div className="auto-field">
                <label className="field-label" htmlFor="auto-desc">
                  Short Description
                </label>
                <input
                  id="auto-desc"
                  type="text"
                  placeholder="One-line summary shown in the automations list"
                  value={editorDraft.description}
                  onChange={(e) =>
                    setEditorDraft((prev) => (prev ? { ...prev, description: e.target.value } : prev))
                  }
                />
              </div>

              <div className="auto-schedule-box">
                <div className="auto-schedule-header">
                  <span className="field-label" style={{ marginBottom: 0 }}>
                    Trigger & Schedule
                  </span>
                  <label className="auto-checkbox-inline">
                    <input
                      type="checkbox"
                      checked={editorDraft.enabled}
                      onChange={(e) =>
                        setEditorDraft((prev) =>
                          prev ? { ...prev, enabled: e.target.checked } : prev
                        )
                      }
                    />
                    <span>Active immediately</span>
                  </label>
                </div>

                <div className="auto-schedule-tabs">
                  {(
                    [
                      ["daily", "Daily"],
                      ["weekdays", "Weekdays"],
                      ["weekly", "Weekly"],
                      ["interval", "Interval"],
                      ["event", "Event"],
                      ["manual", "Manual Only"],
                      ["custom_cron", "Custom Cron"],
                    ] as Array<[ScheduleKind, string]>
                  ).map(([kind, label]) => (
                    <button
                      key={kind}
                      type="button"
                      className={`auto-filter-pill ${editorDraft.scheduleKind === kind ? "active" : ""}`}
                      onClick={() =>
                        setEditorDraft((prev) => (prev ? { ...prev, scheduleKind: kind } : prev))
                      }
                    >
                      {label}
                    </button>
                  ))}
                </div>

                {(editorDraft.scheduleKind === "daily" ||
                  editorDraft.scheduleKind === "weekdays" ||
                  editorDraft.scheduleKind === "weekly") && (
                  <div className="auto-schedule-controls">
                    <div className="auto-field" style={{ maxWidth: "180px" }}>
                      <label className="field-label" htmlFor="auto-time">
                        Time (your local time)
                      </label>
                      <input
                        id="auto-time"
                        type="time"
                        value={editorDraft.localTime}
                        onChange={(e) =>
                          setEditorDraft((prev) =>
                            prev ? { ...prev, localTime: e.target.value } : prev
                          )
                        }
                      />
                    </div>

                    {editorDraft.scheduleKind === "weekly" && (
                      <div className="auto-field">
                        <span className="field-label">Days of Week</span>
                        <div className="auto-days-row">
                          {DAY_NAMES.map((day, idx) => {
                            const active = editorDraft.localDays.includes(idx);
                            return (
                              <button
                                key={day}
                                type="button"
                                className={`auto-day-btn ${active ? "active" : ""}`}
                                onClick={() =>
                                  setEditorDraft((prev) => {
                                    if (!prev) return prev;
                                    const exists = prev.localDays.includes(idx);
                                    const nextDays = exists
                                      ? prev.localDays.filter((d) => d !== idx)
                                      : [...prev.localDays, idx].sort((a, b) => a - b);
                                    return {
                                      ...prev,
                                      localDays: nextDays.length > 0 ? nextDays : [idx],
                                    };
                                  })
                                }
                              >
                                {day}
                              </button>
                            );
                          })}
                        </div>
                      </div>
                    )}
                  </div>
                )}

                {editorDraft.scheduleKind === "interval" && (
                  <div className="auto-schedule-controls">
                    <div className="auto-field" style={{ maxWidth: "140px" }}>
                      <label className="field-label" htmlFor="auto-interval-val">
                        Every
                      </label>
                      <input
                        id="auto-interval-val"
                        type="number"
                        min={1}
                        max={1440}
                        value={editorDraft.intervalValue}
                        onChange={(e) =>
                          setEditorDraft((prev) =>
                            prev
                              ? { ...prev, intervalValue: Math.max(1, Number(e.target.value) || 1) }
                              : prev
                          )
                        }
                      />
                    </div>
                    <div className="auto-field" style={{ maxWidth: "160px" }}>
                      <label className="field-label" htmlFor="auto-interval-unit">
                        Unit
                      </label>
                      <select
                        id="auto-interval-unit"
                        value={editorDraft.intervalUnit}
                        onChange={(e) =>
                          setEditorDraft((prev) =>
                            prev
                              ? {
                                  ...prev,
                                  intervalUnit:
                                    e.target.value === "hours" ? "hours" : "minutes",
                                }
                              : prev
                          )
                        }
                      >
                        <option value="minutes">Minutes</option>
                        <option value="hours">Hours</option>
                      </select>
                    </div>
                  </div>
                )}

                {editorDraft.scheduleKind === "event" && (
                  <div className="auto-field">
                    <label className="field-label" htmlFor="auto-event-topic">
                      Event Bus Topic
                    </label>
                    <input
                      id="auto-event-topic"
                      type="text"
                      placeholder="e.g., github.pr.flagged or agent.completed"
                      value={editorDraft.eventTopic}
                      onChange={(e) =>
                        setEditorDraft((prev) =>
                          prev ? { ...prev, eventTopic: e.target.value } : prev
                        )
                      }
                    />
                  </div>
                )}

                {editorDraft.scheduleKind === "custom_cron" && (
                  <div className="auto-field">
                    <label className="field-label" htmlFor="auto-cron">
                      Cron Expression (5-field or 6-field UTC)
                    </label>
                    <input
                      id="auto-cron"
                      type="text"
                      placeholder="0 30 10 * * Fri"
                      value={editorDraft.customCron}
                      onChange={(e) =>
                        setEditorDraft((prev) =>
                          prev ? { ...prev, customCron: e.target.value } : prev
                        )
                      }
                    />
                  </div>
                )}

                <div className="auto-schedule-preview">
                  <span>
                    <strong>Summary:</strong> {primaryScheduleSummary(draftPreviewTriggers)}
                  </span>
                  {draftPreviewTriggers[0]?.type === "cron" && (
                    <code className="auto-cron-code">{draftPreviewTriggers[0].expression} UTC</code>
                  )}
                </div>
              </div>

              <div className="auto-field">
                <label className="field-label" htmlFor="auto-instructions">
                  Instructions / Prompt
                </label>
                <textarea
                  id="auto-instructions"
                  rows={7}
                  placeholder="Write clear step-by-step instructions for what this automation should inspect, summarize, or act on..."
                  value={editorDraft.instructions}
                  onChange={(e) =>
                    setEditorDraft((prev) =>
                      prev ? { ...prev, instructions: e.target.value } : prev
                    )
                  }
                />
              </div>

              <div className="auto-form-grid">
                <div className="auto-field">
                  <label className="field-label" htmlFor="auto-workdir">
                    Working Directory (optional)
                  </label>
                  <input
                    id="auto-workdir"
                    type="text"
                    placeholder={harnessStatus?.default_working_directory || "Daemon default"}
                    value={editorDraft.workingDirectory}
                    onChange={(e) =>
                      setEditorDraft((prev) =>
                        prev ? { ...prev, workingDirectory: e.target.value } : prev
                      )
                    }
                  />
                </div>

                <div className="auto-field">
                  <label className="field-label" htmlFor="auto-model">
                    Model Override (optional)
                  </label>
                  {availableModels.length > 0 ? (
                    <select
                      id="auto-model"
                      value={editorDraft.model}
                      onChange={(e) =>
                        setEditorDraft((prev) =>
                          prev ? { ...prev, model: e.target.value } : prev
                        )
                      }
                    >
                      <option value="">Use active default model</option>
                      {availableModels.map((m) => (
                        <option key={m} value={m}>
                          {m}
                        </option>
                      ))}
                    </select>
                  ) : (
                    <input
                      id="auto-model"
                      type="text"
                      placeholder="Leave blank for active default"
                      value={editorDraft.model}
                      onChange={(e) =>
                        setEditorDraft((prev) =>
                          prev ? { ...prev, model: e.target.value } : prev
                        )
                      }
                    />
                  )}
                </div>
              </div>

              <div className="auto-form-grid auto-form-grid-3">
                <div className="auto-field">
                  <label className="field-label" htmlFor="auto-perm">
                    Permission Mode
                  </label>
                  <select
                    id="auto-perm"
                    value={editorDraft.permissionMode}
                    onChange={(e) =>
                      setEditorDraft((prev) =>
                        prev
                          ? { ...prev, permissionMode: e.target.value as ThreadPermissionMode }
                          : prev
                      )
                    }
                  >
                    <option value="manual">Manual (Ask for approval)</option>
                    <option value="assisted">Assisted (Safe reads auto)</option>
                    <option value="allow-all">Allow All (Full auto)</option>
                  </select>
                </div>

                <div className="auto-field">
                  <label className="field-label" htmlFor="auto-mode">
                    Agent Mode
                  </label>
                  <select
                    id="auto-mode"
                    value={editorDraft.agentMode}
                    onChange={(e) =>
                      setEditorDraft((prev) =>
                        prev ? { ...prev, agentMode: e.target.value as ThreadAgentMode } : prev
                      )
                    }
                  >
                    <option value="autopilot">Autopilot</option>
                    <option value="interactive">Interactive</option>
                    <option value="plan">Plan</option>
                  </select>
                </div>

                <div className="auto-field">
                  <label className="field-label" htmlFor="auto-steps">
                    Max Steps
                  </label>
                  <input
                    id="auto-steps"
                    type="number"
                    min={1}
                    max={50}
                    value={editorDraft.maxSteps}
                    onChange={(e) =>
                      setEditorDraft((prev) =>
                        prev
                          ? { ...prev, maxSteps: Math.max(1, Math.min(50, Number(e.target.value) || 10)) }
                          : prev
                      )
                    }
                  />
                </div>
              </div>

              <div className="auto-options-row">
                <label className="auto-checkbox-inline">
                  <input
                    type="checkbox"
                    checked={editorDraft.freshThreadPerRun}
                    onChange={(e) =>
                      setEditorDraft((prev) =>
                        prev ? { ...prev, freshThreadPerRun: e.target.checked } : prev
                      )
                    }
                  />
                  <span>Create a fresh thread for every run (recommended)</span>
                </label>
              </div>

              {integrations.length > 0 && (
                <div className="auto-field">
                  <span className="field-label">Enabled MCP Servers</span>
                  <div className="auto-mcp-grid">
                    {integrations.map((mcp) => {
                      const checked = editorDraft.mcpServers.includes(mcp.id);
                      return (
                        <label key={mcp.id} className="auto-mcp-chip">
                          <input
                            type="checkbox"
                            checked={checked}
                            onChange={(e) =>
                              setEditorDraft((prev) => {
                                if (!prev) return prev;
                                const next = e.target.checked
                                  ? Array.from(new Set([...prev.mcpServers, mcp.id]))
                                  : prev.mcpServers.filter((x) => x !== mcp.id);
                                return { ...prev, mcpServers: next };
                              })
                            }
                          />
                          <span>{mcp.name || mcp.id}</span>
                        </label>
                      );
                    })}
                  </div>
                </div>
              )}
            </div>

            <div className="auto-modal-footer">
              <button
                type="button"
                className="btn-ghost"
                disabled={saving}
                onClick={() => setEditorDraft(null)}
              >
                Cancel
              </button>
              <div className="auto-modal-footer-right">
                <button
                  type="button"
                  className="btn-secondary"
                  disabled={saving}
                  onClick={() => handleSaveEditor(false)}
                >
                  {saving ? "Saving..." : "Save Automation"}
                </button>
                <button
                  type="button"
                  className="btn-primary"
                  disabled={saving}
                  onClick={() => handleSaveEditor(true)}
                >
                  {saving ? "Saving..." : "Save & Run Now"}
                </button>
              </div>
            </div>
          </div>
        </div>
      )}
    </div>
  );
};
