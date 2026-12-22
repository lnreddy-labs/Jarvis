import React, { useEffect, useMemo, useRef, useState } from "react";
import { jarvisClient } from "../lib/client";
import { emitToast } from "../lib/toast";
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
import "./AutomationsView.css";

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
type TopViewMode = "automations" | "history";
type ViewTab = "active" | "onetime" | "archived";
type RunHistoryStatusFilter = "all" | "completed" | "running" | "waiting" | "failed";
type DetailTab = "history" | "overview";

interface AggregatedAutomationRun extends AutomationRunSummary {
  automationId: string;
  automationName: string;
}

function isWaitingRunStatus(status: AutomationRunSummary["status"]): boolean {
  return status === "waiting_approval" || status === "waiting_input" || status === "waiting_auth";
}

type ScheduleKind =
  | "daily"
  | "weekdays"
  | "weekly"
  | "interval"
  | "once"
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
  localTimes: string[];
  localDays: number[];
  rawCron: string;
}

function normalizeLocalTimes(times: string[]): string[] {
  const seen = new Set<string>();
  const valid: string[] = [];
  for (const raw of times) {
    const trimmed = raw.trim();
    const match = /^(\d{1,2}):(\d{2})$/.exec(trimmed);
    if (!match) continue;
    const h = Math.min(23, Math.max(0, Number(match[1])));
    const m = Math.min(59, Math.max(0, Number(match[2])));
    const normalized = `${pad2(h)}:${pad2(m)}`;
    if (!seen.has(normalized)) {
      seen.add(normalized);
      valid.push(normalized);
    }
  }
  valid.sort();
  return valid.length > 0 ? valid : ["09:00"];
}

function suggestNextLocalTime(existing: string[]): string {
  const taken = new Set(existing);
  const last = existing[existing.length - 1] ?? "09:00";
  const [hStr, mStr] = last.split(":");
  const baseH = Number(hStr) || 9;
  const baseM = Number(mStr) || 0;
  for (const step of [3, 4, 2, 1, 6]) {
    const cand = `${pad2((baseH + step) % 24)}:${pad2(baseM)}`;
    if (!taken.has(cand)) return cand;
  }
  for (let h = 8; h < 24; h++) {
    const cand = `${pad2(h)}:00`;
    if (!taken.has(cand)) return cand;
  }
  return "17:00";
}

/**
 * Attempt to parse a 5- or 6-field UTC cron expression back into a visual local-time preset.
 * Supports both single-hour (`0 30 8 * * *`) and comma-separated hour lists (`0 30 8,11,16 * * *`).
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
    return { kind: "custom_cron", localTimes: ["09:00"], localDays: [1, 2, 3, 4, 5], rawCron: trimmed };
  }

  const utcMin = Number(minStr);
  const simpleMin = /^\d{1,2}$/.test(minStr) && utcMin >= 0 && utcMin < 60;
  const hourTokens = hourStr.split(",").map((s) => s.trim()).filter(Boolean);
  const utcHours: number[] = [];
  let hoursValid = hourTokens.length > 0;
  for (const tok of hourTokens) {
    if (!/^\d{1,2}$/.test(tok)) {
      hoursValid = false;
      break;
    }
    const h = Number(tok);
    if (h < 0 || h >= 24) {
      hoursValid = false;
      break;
    }
    utcHours.push(h);
  }

  if (!simpleMin || !hoursValid || domStr !== "*" || monStr !== "*") {
    return { kind: "custom_cron", localTimes: ["09:00"], localDays: [1, 2, 3, 4, 5], rawCron: trimmed };
  }

  const offsetMins = new Date().getTimezoneOffset(); // UTC - local
  const dayShifts = new Set<number>();
  const localTimesRaw: string[] = [];

  for (const utcHour of utcHours) {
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
    dayShifts.add(dayShift);
    const localHour = Math.floor(localMins / 60);
    const localMin = localMins % 60;
    localTimesRaw.push(`${pad2(localHour)}:${pad2(localMin)}`);
  }

  const localTimes = normalizeLocalTimes(localTimesRaw);

  if (dowStr === "*" || dowStr === "?") {
    return { kind: "daily", localTimes, localDays: [1, 2, 3, 4, 5], rawCron: trimmed };
  }

  // If a single comma-separated cron crosses midnight for only some hours on a day-restricted schedule,
  // keep it as custom_cron to avoid shifting weekdays inaccurately.
  if (dayShifts.size > 1) {
    return { kind: "custom_cron", localTimes, localDays: [1, 2, 3, 4, 5], rawCron: trimmed };
  }

  const utcDays = parseCronDayToken(dowStr);
  if (!utcDays || utcDays.length === 0) {
    return { kind: "custom_cron", localTimes, localDays: [1, 2, 3, 4, 5], rawCron: trimmed };
  }

  const [singleShift = 0] = Array.from(dayShifts);
  const localDays = Array.from(
    new Set(utcDays.map((d) => (((d + singleShift) % 7) + 7) % 7))
  ).sort((a, b) => a - b);

  const isWeekdays =
    localDays.length === 5 &&
    localDays[0] === 1 &&
    localDays[1] === 2 &&
    localDays[2] === 3 &&
    localDays[3] === 4 &&
    localDays[4] === 5;

  if (isWeekdays) {
    return { kind: "weekdays", localTimes, localDays, rawCron: trimmed };
  }
  if (localDays.length === 7) {
    return { kind: "daily", localTimes, localDays, rawCron: trimmed };
  }
  return { kind: "weekly", localTimes, localDays, rawCron: trimmed };
}

/**
 * Attempt to combine one or more cron triggers that share the same day cadence
 * (e.g. Daily at 2:00 PM + Daily at 5:00 PM + Daily at 10:00 PM) into one visual preset.
 */
function parseCronTriggersToPreset(cronTriggers: Array<{ type: "cron"; expression: string }>): ParsedCronPreset | null {
  if (cronTriggers.length === 0) return null;
  const parsed = cronTriggers.map((t) => parseUtcCronToLocalPreset(t.expression));
  if (parsed.some((p) => p.kind === "custom_cron")) {
    return parsed.length === 1 ? parsed[0] : null;
  }
  const first = parsed[0];
  const sameSchedule = parsed.every(
    (p) =>
      p.kind === first.kind &&
      (first.kind !== "weekly" || p.localDays.join(",") === first.localDays.join(","))
  );
  if (!sameSchedule) {
    return null;
  }
  const mergedTimes = normalizeLocalTimes(parsed.flatMap((p) => p.localTimes));
  return {
    kind: first.kind,
    localTimes: mergedTimes,
    localDays: first.localDays,
    rawCron: first.rawCron,
  };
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

type OnceTrigger = { type: "once"; run_at: string };

function findOnceTrigger(triggers: TriggerSpec[]): OnceTrigger | undefined {
  return triggers.find((t): t is OnceTrigger => t.type === "once");
}

function isOnceAutomation(auto: { triggers: TriggerSpec[]; is_one_time?: boolean }): boolean {
  return !!auto.is_one_time || !!findOnceTrigger(auto.triggers);
}

function toDateInputValue(d: Date): string {
  return `${d.getFullYear()}-${pad2(d.getMonth() + 1)}-${pad2(d.getDate())}`;
}

function toTimeInputValue(d: Date): string {
  return `${pad2(d.getHours())}:${pad2(d.getMinutes())}`;
}

/** Today + next full hour (local). */
function defaultOnceParts(): { date: string; time: string } {
  const d = new Date();
  d.setMinutes(0, 0, 0);
  d.setHours(d.getHours() + 1);
  return { date: toDateInputValue(d), time: toTimeInputValue(d) };
}

/** Convert a local date + time into an RFC-3339 timestamp including the local UTC offset. */
function onceToRfc3339(date: string, time: string): string | null {
  const dm = /^(\d{4})-(\d{2})-(\d{2})$/.exec(date.trim());
  const tm = /^(\d{1,2}):(\d{2})$/.exec(time.trim());
  if (!dm || !tm) return null;
  const dt = new Date(Number(dm[1]), Number(dm[2]) - 1, Number(dm[3]), Number(tm[1]), Number(tm[2]), 0, 0);
  if (Number.isNaN(dt.getTime())) return null;
  const offsetMins = -dt.getTimezoneOffset();
  const sign = offsetMins >= 0 ? "+" : "-";
  const abs = Math.abs(offsetMins);
  return (
    `${dt.getFullYear()}-${pad2(dt.getMonth() + 1)}-${pad2(dt.getDate())}` +
    `T${pad2(dt.getHours())}:${pad2(dt.getMinutes())}:00` +
    `${sign}${pad2(Math.floor(abs / 60))}:${pad2(abs % 60)}`
  );
}

function parseOnceParts(runAt: string): { date: string; time: string } | null {
  const d = new Date(runAt);
  if (Number.isNaN(d.getTime())) return null;
  return { date: toDateInputValue(d), time: toTimeInputValue(d) };
}

function describeOnce(runAt: string): string {
  const d = new Date(runAt);
  if (Number.isNaN(d.getTime())) return `Once · ${runAt}`;
  const label = d.toLocaleString(undefined, {
    month: "short",
    day: "numeric",
    hour: "numeric",
    minute: "2-digit",
  });
  return `Once · ${label}`;
}

function describeTrigger(trigger: TriggerSpec): string {
  switch (trigger.type) {
    case "cron": {
      const parsed = parseUtcCronToLocalPreset(trigger.expression);
      const formattedTimes = parsed.localTimes.map(format12Hour).join(", ");
      if (parsed.kind === "daily") {
        return `Daily at ${formattedTimes}`;
      }
      if (parsed.kind === "weekdays") {
        return `Weekdays at ${formattedTimes}`;
      }
      if (parsed.kind === "weekly") {
        const days = parsed.localDays.map((d) => DAY_NAMES[d]).join(", ");
        return `${days} at ${formattedTimes}`;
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
    case "once":
      return describeOnce(trigger.run_at);
    case "event":
      return `On event: ${trigger.topic}`;
    case "manual":
      return "Manual only";
  }
}

function primaryScheduleSummary(triggers: TriggerSpec[]): string {
  const nonManual = triggers.filter((t) => t.type !== "manual");
  if (nonManual.length === 0) return "Manual only";

  const cronTriggers = nonManual.filter(
    (t): t is { type: "cron"; expression: string } => t.type === "cron"
  );
  if (cronTriggers.length === nonManual.length && cronTriggers.length > 1) {
    const merged = parseCronTriggersToPreset(cronTriggers);
    if (merged && merged.kind !== "custom_cron") {
      const formattedTimes = merged.localTimes.map(format12Hour).join(", ");
      if (merged.kind === "daily") return `Daily at ${formattedTimes}`;
      if (merged.kind === "weekdays") return `Weekdays at ${formattedTimes}`;
      const days = merged.localDays.map((d) => DAY_NAMES[d]).join(", ");
      return `${days} at ${formattedTimes}`;
    }
  }

  return nonManual.map(describeTrigger).join(" · ");
}

function primaryTriggerCategory(triggers: TriggerSpec[]): "scheduled" | "event" | "manual" {
  if (triggers.some((t) => t.type === "cron" || t.type === "interval" || t.type === "once"))
    return "scheduled";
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
  localTimes: string[];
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
  onceDate: string;
  onceTime: string;
  /** Automation being edited is currently archived. */
  archivedOnEdit: boolean;
  /** Save should also restore (un-archive) the automation. */
  unarchive: boolean;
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
    localTimes: ["09:00"],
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
    onceDate: defaultOnceParts().date,
    onceTime: defaultOnceParts().time,
    archivedOnEdit: false,
    unarchive: false,
  };
}

function draftFromAutomation(auto: AutomationRecord): EditorDraft {
  const nonManualList = auto.triggers.filter((t) => t.type !== "manual");
  const nonManual = nonManualList[0];
  let scheduleKind: ScheduleKind = "manual";
  let localTimes = ["09:00"];
  let localDays = [1, 2, 3, 4, 5];
  let intervalValue = 30;
  let intervalUnit: "minutes" | "hours" = "minutes";
  let eventTopic = "agent.completed";
  let customCron = "0 0 9 * * *";
  const onceDefaults = defaultOnceParts();
  let onceDate = onceDefaults.date;
  let onceTime = onceDefaults.time;

  const cronTriggers = nonManualList.filter(
    (t): t is { type: "cron"; expression: string } => t.type === "cron"
  );

  if (cronTriggers.length > 0 && cronTriggers.length === nonManualList.length) {
    const merged = parseCronTriggersToPreset(cronTriggers);
    if (merged) {
      scheduleKind = merged.kind;
      localTimes = merged.localTimes;
      localDays = merged.localDays;
      customCron = merged.rawCron;
    } else {
      const parsed = parseUtcCronToLocalPreset(cronTriggers[0].expression);
      scheduleKind = "custom_cron";
      localTimes = parsed.localTimes;
      localDays = parsed.localDays;
      customCron = cronTriggers[0].expression;
    }
  } else if (nonManual) {
    if (nonManual.type === "cron") {
      const parsed = parseUtcCronToLocalPreset(nonManual.expression);
      scheduleKind = parsed.kind;
      localTimes = parsed.localTimes;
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
    } else if (nonManual.type === "once") {
      scheduleKind = "once";
      const parts = parseOnceParts(nonManual.run_at);
      if (parts) {
        onceDate = parts.date;
        onceTime = parts.time;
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
    localTimes,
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
    onceDate,
    onceTime,
    archivedOnEdit: !!auto.archived,
    unarchive: false,
  };
}

function buildTriggersFromDraft(draft: EditorDraft): TriggerSpec[] {
  const times = normalizeLocalTimes(draft.localTimes);
  const buildCronTriggers = (days: number[] | null): TriggerSpec[] =>
    times.map((hhmm) => {
      const [hStr, mStr] = hhmm.split(":");
      const hour = Math.min(23, Math.max(0, Number(hStr) || 0));
      const min = Math.min(59, Math.max(0, Number(mStr) || 0));
      return { type: "cron", expression: buildUtcCronFromLocal(hour, min, days) };
    });

  switch (draft.scheduleKind) {
    case "daily":
      return [...buildCronTriggers(null), { type: "manual" }];
    case "weekdays":
      return [...buildCronTriggers([1, 2, 3, 4, 5]), { type: "manual" }];
    case "weekly": {
      const days = draft.localDays.length > 0 ? draft.localDays : [5];
      return [...buildCronTriggers(days), { type: "manual" }];
    }
    case "interval": {
      const multiplier = draft.intervalUnit === "hours" ? 3600 : 60;
      const secs = Math.max(15, Math.round((draft.intervalValue || 1) * multiplier));
      return [{ type: "interval", every_secs: secs }, { type: "manual" }];
    }
    case "once": {
      const runAt = onceToRfc3339(draft.onceDate, draft.onceTime);
      return runAt ? [{ type: "once", run_at: runAt }, { type: "manual" }] : [{ type: "manual" }];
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

  const [pickingDir, setPickingDir] = useState(false);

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
      const nonManualList = (generated.meta.triggers ?? []).filter((t) => t.type !== "manual");
      const nonManual = nonManualList[0];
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
      const generatedCrons = nonManualList.filter(
        (t): t is { type: "cron"; expression: string } => t.type === "cron"
      );
      if (generatedCrons.length > 0 && generatedCrons.length === nonManualList.length) {
        const parsed =
          parseCronTriggersToPreset(generatedCrons) ??
          parseUtcCronToLocalPreset(generatedCrons[0].expression);
        patch = {
          ...patch,
          scheduleKind: parsed.kind,
          localTimes: parsed.localTimes,
          localDays: parsed.localDays,
          customCron: parsed.rawCron,
        };
      } else if (nonManual) {
        if (nonManual.type === "cron") {
          const parsed = parseUtcCronToLocalPreset(nonManual.expression);
          patch = {
            ...patch,
            scheduleKind: parsed.kind,
            localTimes: parsed.localTimes,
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
        } else if (nonManual.type === "once") {
          const parts = parseOnceParts(nonManual.run_at);
          patch = {
            ...patch,
            scheduleKind: "once",
            ...(parts ? { onceDate: parts.date, onceTime: parts.time } : {}),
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
    if (editorDraft.scheduleKind === "once") {
      const runAt = onceToRfc3339(editorDraft.onceDate, editorDraft.onceTime);
      if (!runAt) {
        setEditorError("Please pick a date and time for this one-time reminder.");
        return;
      }
      const staysArchived = editorDraft.archivedOnEdit && !editorDraft.unarchive;
      if (!staysArchived && !(Date.parse(runAt) > Date.now())) {
        setEditorError("Please pick a date and time in the future.");
        return;
      }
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
      archived: editorDraft.unarchive ? false : undefined,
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

      <div className="automations-mode-bar">
        <div
          className="automations-mode-switcher"
          role="tablist"
          aria-label="Automations view mode"
        >
          <button
            type="button"
            role="tab"
            aria-selected={viewMode === "automations"}
            className={`automations-mode-tab ${viewMode === "automations" ? "active" : ""}`}
            onClick={() => setViewMode("automations")}
          >
            <span>Automations</span>
            <span className="auto-mode-count">{automations.length}</span>
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={viewMode === "history"}
            className={`automations-mode-tab ${viewMode === "history" ? "active" : ""}`}
            onClick={() => setViewMode("history")}
          >
            <span>Run History</span>
            <span className="auto-mode-count">{totalRunsCount}</span>
            {stats.failedRuns > 0 && (
              <span
                className="auto-mode-badge-err"
                title={`${stats.failedRuns} failed ${stats.failedRuns === 1 ? "run" : "runs"}`}
              >
                {stats.failedRuns} failed
              </span>
            )}
          </button>
        </div>

        <span className="automations-mode-hint">
          {viewMode === "history"
            ? "Click any run row to jump straight into its thread"
            : "Select an automation to inspect runs, schedule, and runbook"}
        </span>
      </div>

      <div className="automations-kpi-strip">
        <div
          role="button"
          tabIndex={0}
          className={`automation-kpi automation-kpi-clickable ${
            viewMode === "automations" ? "is-active" : ""
          }`}
          onClick={() => setViewMode("automations")}
          onKeyDown={(e) => {
            if (e.key === "Enter" || e.key === " ") {
              e.preventDefault();
              setViewMode("automations");
            }
          }}
        >
          <span className="automation-kpi-label">Automations</span>
          <span className="automation-kpi-value">{stats.total}</span>
        </div>
        <div className="automation-kpi">
          <span className="automation-kpi-label">Active</span>
          <span className="automation-kpi-value kpi-ok">{stats.active}</span>
        </div>
        <div
          role="button"
          tabIndex={0}
          className={`automation-kpi ${stats.running > 0 ? "automation-kpi-clickable" : ""} ${
            viewMode === "history" && historyStatusFilter === "running" ? "is-active" : ""
          }`}
          onClick={() => {
            if (stats.running > 0) openRunHistory("running", "all");
          }}
          onKeyDown={(e) => {
            if (stats.running > 0 && (e.key === "Enter" || e.key === " ")) {
              e.preventDefault();
              openRunHistory("running", "all");
            }
          }}
        >
          <span className="automation-kpi-label">Running Now</span>
          <span className={`automation-kpi-value ${stats.running > 0 ? "kpi-live" : ""}`}>
            {stats.running}
          </span>
        </div>
        <div
          role="button"
          tabIndex={0}
          className={`automation-kpi automation-kpi-clickable ${
            viewMode === "history" && historyStatusFilter === "all" ? "is-active" : ""
          }`}
          title="View all automation run history"
          onClick={() => openRunHistory("all", "all")}
          onKeyDown={(e) => {
            if (e.key === "Enter" || e.key === " ") {
              e.preventDefault();
              openRunHistory("all", "all");
            }
          }}
        >
          <div className="automation-kpi-label-row">
            <span className="automation-kpi-label">Total Runs</span>
            <span className="automation-kpi-cue">History →</span>
          </div>
          <span className="automation-kpi-value">{totalRunsCount}</span>
        </div>
        <div
          role="button"
          tabIndex={0}
          className={`automation-kpi ${stats.failedRuns > 0 ? "automation-kpi-clickable" : ""} ${
            viewMode === "history" && historyStatusFilter === "failed" ? "is-active" : ""
          }`}
          title={stats.failedRuns > 0 ? "View failed automation runs" : undefined}
          onClick={() => {
            if (stats.failedRuns > 0) openRunHistory("failed", "all");
          }}
          onKeyDown={(e) => {
            if (stats.failedRuns > 0 && (e.key === "Enter" || e.key === " ")) {
              e.preventDefault();
              openRunHistory("failed", "all");
            }
          }}
        >
          <div className="automation-kpi-label-row">
            <span className="automation-kpi-label">Failed Runs</span>
            {stats.failedRuns > 0 && <span className="automation-kpi-cue">Filter →</span>}
          </div>
          <span className={`automation-kpi-value ${stats.failedRuns > 0 ? "kpi-err" : ""}`}>
            {stats.failedRuns}
          </span>
        </div>
      </div>

      {viewMode === "history" ? (
        <div className="auto-history-view">
          <div className="auto-history-toolbar">
            <div className="automations-filter-pills" role="tablist" aria-label="Filter runs by status">
              {(
                [
                  ["all", "All", historyStatusCounts.all],
                  ["completed", "Completed", historyStatusCounts.completed],
                  ["running", "Running", historyStatusCounts.running],
                  ["waiting", "Waiting", historyStatusCounts.waiting],
                  ["failed", "Failed", historyStatusCounts.failed],
                ] as Array<[RunHistoryStatusFilter, string, number]>
              ).map(([key, label, count]) => (
                <button
                  key={key}
                  type="button"
                  role="tab"
                  aria-selected={historyStatusFilter === key}
                  className={`auto-filter-pill ${historyStatusFilter === key ? "active" : ""}`}
                  onClick={() => setHistoryStatusFilter(key)}
                >
                  <span>{label}</span>
                  <span className="auto-pill-count">{count}</span>
                </button>
              ))}
            </div>

            <div className="auto-history-controls">
              <select
                className="auto-history-select"
                aria-label="Filter runs by automation"
                value={historyAutomationFilter}
                onChange={(e) => setHistoryAutomationFilter(e.target.value)}
              >
                <option value="all">All Automations ({automations.length})</option>
                {automations.map((auto) => (
                  <option key={auto.id} value={auto.id}>
                    {auto.name} ({auto.total_runs})
                  </option>
                ))}
              </select>

              <input
                type="text"
                className="automations-search"
                placeholder="Search runs, triggers, errors..."
                value={historySearch}
                onChange={(e) => setHistorySearch(e.target.value)}
                aria-label="Search run history"
              />
            </div>
          </div>

          <div className="auto-history-panel">
            <div className="auto-history-panel-head">
              <div className="auto-history-panel-meta">
                <span>
                  Showing <strong>{filteredRuns.length}</strong> of{" "}
                  <strong>{allRuns.length}</strong> recent{" "}
                  {allRuns.length === 1 ? "run" : "runs"}
                  {totalRunsCount > allRuns.length ? ` (${totalRunsCount} total)` : ""}
                </span>
              </div>
              {(historyStatusFilter !== "all" ||
                historyAutomationFilter !== "all" ||
                historySearch.trim() !== "") && (
                <button
                  type="button"
                  className="btn-ghost btn-xs"
                  onClick={() => {
                    setHistoryStatusFilter("all");
                    setHistoryAutomationFilter("all");
                    setHistorySearch("");
                  }}
                >
                  Reset Filters
                </button>
              )}
            </div>

            {filteredRuns.length === 0 ? (
              <div className="auto-history-list">
                <div className="automations-empty">
                  <p className="muted">
                    {allRuns.length === 0
                      ? "No automation runs recorded yet. Trigger an automation to start building run history."
                      : "No runs match the current filters."}
                  </p>
                  {allRuns.length === 0 ? (
                    <button
                      type="button"
                      className="btn-primary"
                      onClick={() => setViewMode("automations")}
                    >
                      Go to Automations
                    </button>
                  ) : (
                    <button
                      type="button"
                      className="btn-secondary"
                      onClick={() => {
                        setHistoryStatusFilter("all");
                        setHistoryAutomationFilter("all");
                        setHistorySearch("");
                      }}
                    >
                      Clear Filters
                    </button>
                  )}
                </div>
              </div>
            ) : (
              <div className="auto-history-list">
                {filteredRuns.map((run) => {
                  const pill = statusPillMeta(run.status);
                  const isReplaying = replayingRunId === run.id;
                  const isExporting = exportingAuditRunId === run.id;
                  return (
                    <div
                      key={run.id}
                      role="button"
                      tabIndex={0}
                      className="auto-history-row auto-run-row-clickable"
                      onClick={() => {
                        if (run.thread_id) onOpenThread(run.thread_id);
                      }}
                      onKeyDown={(e) => {
                        if (e.key === "Enter" || e.key === " ") {
                          e.preventDefault();
                          if (run.thread_id) onOpenThread(run.thread_id);
                        }
                      }}
                    >
                      <div className="auto-history-row-top">
                        <div className="auto-history-row-main">
                          <span className={`auto-status-pill tone-${pill.tone}`}>
                            <span className={`auto-status-dot tone-${pill.tone}`} />
                            <span>{pill.label}</span>
                          </span>
                          <span
                            className="auto-history-name"
                            title={`${run.automationName} (${run.automationId})`}
                          >
                            {run.automationName}
                          </span>
                          <span className="auto-trigger-badge">{run.trigger_source}</span>
                          <span className="auto-history-time-group">
                            <span className="automation-run-time">
                              {formatDateTime(run.started_at)}
                            </span>
                            <span className="auto-run-rel-time">
                              ({formatRelativeAgo(run.started_at, nowMs)})
                            </span>
                          </span>
                          <span className="auto-run-metrics">
                            {formatDurationMs(run.duration_ms)} · {run.steps_taken}{" "}
                            {run.steps_taken === 1 ? "step" : "steps"}
                          </span>
                        </div>

                        <div className="auto-run-row-actions">
                          <button
                            type="button"
                            className="auto-run-secondary-btn"
                            title="Replay this run as a dry run"
                            disabled={isReplaying}
                            onClick={(e) => {
                              e.stopPropagation();
                              void handleDryRunReplay(run.id, run.automationName);
                            }}
                            onKeyDown={(e) => e.stopPropagation()}
                          >
                            {isReplaying ? "Replaying..." : "Dry Run"}
                          </button>
                          <button
                            type="button"
                            className="auto-run-secondary-btn"
                            title="Download full audit JSON bundle for this run"
                            disabled={isExporting}
                            onClick={(e) => {
                              e.stopPropagation();
                              void handleExportAuditJson(run.id);
                            }}
                            onKeyDown={(e) => e.stopPropagation()}
                          >
                            {isExporting ? "Exporting..." : "Audit JSON"}
                          </button>
                          <span className="auto-open-thread-cue" aria-hidden="true">
                            <span>Open Thread</span>
                            <span className="auto-open-thread-arrow">→</span>
                          </span>
                        </div>
                      </div>

                      {run.error && (
                        <div className="auto-history-error" title={run.error}>
                          {run.error}
                        </div>
                      )}
                    </div>
                  );
                })}
              </div>
            )}
          </div>
        </div>
      ) : (
        <>
          <div
            className="automations-filter-pills auto-view-tabs"
            role="tablist"
            aria-label="Automation views"
          >
            {(
              [
                ["active", "Active", tabCounts.active],
                ["onetime", "One-Time", tabCounts.onetime],
                ["archived", "Archived", tabCounts.archived],
              ] as Array<[ViewTab, string, number]>
            ).map(([key, label, count]) => (
              <button
                key={key}
                type="button"
                role="tab"
                aria-selected={viewTab === key}
                className={`auto-filter-pill ${viewTab === key ? "active" : ""}`}
                onClick={() => setViewTab(key)}
              >
                <span>{label}</span>
                <span className="auto-pill-count">{count}</span>
              </button>
            ))}
          </div>

          <div className="automations-toolbar">
            <div className="automations-filter-pills" role="tablist" aria-label="Filter automations">
              {(
                [
                  ["all", "All"],
                  ["active", "Enabled"],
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
                      : viewTab === "archived" && tabCounts.archived === 0
                        ? "Nothing archived yet. One-time reminders move here automatically after they run."
                        : viewTab === "onetime" && tabCounts.onetime === 0
                          ? "No upcoming one-time reminders. Create one with the Once (One-Time) schedule."
                          : "No automations match the current filter."}
                  </p>
                  {automations.length === 0 && (
                    <button type="button" className="btn-primary" onClick={openCreateModal}>
                      + Create Your First Automation
                    </button>
                  )}
                </div>
              ) : (
                filtered.map((auto) => {
                  const isSelected = auto.id === selected?.id;
                  const pill = statusPillMeta(auto.last_run?.status);
                  const isArchivedCard = !!auto.archived;
                  const isOnce = isOnceAutomation(auto);
                  const countdown =
                    auto.enabled && !isArchivedCard ? formatCountdown(auto.next_run_at, nowMs) : null;
                  const archivedWhen =
                    auto.archived_at ?? auto.last_run?.finished_at ?? auto.last_run?.started_at ?? null;
                  return (
                    <div
                      key={auto.id}
                      role="button"
                      tabIndex={0}
                      className={`automation-card ${isSelected ? "selected" : ""} ${
                        !auto.enabled ? "paused" : ""} ${isArchivedCard ? "archived" : ""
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
                        {!isArchivedCard && (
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
                        )}
                      </div>

                      {auto.description && (
                        <p className="automation-card-desc">{auto.description}</p>
                      )}

                      <div className="automation-card-schedule">
                        <span className="auto-schedule-chip">
                          {primaryScheduleSummary(auto.triggers)}
                        </span>
                        {isOnce && <span className="auto-onetime-badge">One-Time</span>}
                        {countdown && (
                          <span className="auto-next-chip" title={formatDateTime(auto.next_run_at)}>
                            Next {countdown}
                          </span>
                        )}
                        {!auto.enabled && !isArchivedCard && (
                          <span className="auto-paused-chip">Paused</span>
                        )}
                      </div>

                      <div className="automation-card-footer">
                        <span className={`auto-status-pill tone-${pill.tone}`}>
                          <span className={`auto-status-dot tone-${pill.tone}`} />
                          <span>{pill.label}</span>
                        </span>
                        <span
                          className={`auto-runs-badge ${auto.total_runs > 0 ? "has-runs" : ""}`}
                        >
                          <span className="auto-runs-badge-count">
                            {auto.total_runs} {auto.total_runs === 1 ? "run" : "runs"}
                          </span>
                          {auto.last_run && (
                            <>
                              <span className="auto-runs-badge-sep">·</span>
                              <span className="auto-runs-badge-ago">
                                {formatRelativeAgo(auto.last_run.started_at, nowMs)}
                              </span>
                            </>
                          )}
                        </span>
                      </div>

                      {isArchivedCard ? (
                        <div className="auto-archived-block">
                          <div className="auto-archived-head">
                            <span className="auto-archived-pill">
                              {auto.last_run?.status === "completed" ? "Completed · Archived" : "Archived"}
                            </span>
                            {archivedWhen && (
                              <span className="muted auto-archived-when">
                                {formatDateTime(archivedWhen)}
                              </span>
                            )}
                          </div>
                          <div className="auto-archived-result">
                            {auto.last_run ? (
                              <>
                                <span>
                                  {statusPillMeta(auto.last_run.status).label} ·{" "}
                                  {formatDurationMs(auto.last_run.duration_ms)} · {auto.last_run.steps_taken}{" "}
                                  {auto.last_run.steps_taken === 1 ? "step" : "steps"}
                                </span>
                                {auto.last_run.error && (
                                  <span className="auto-archived-error" title={auto.last_run.error}>
                                    {auto.last_run.error}
                                  </span>
                                )}
                              </>
                            ) : (
                              <span>No run recorded yet.</span>
                            )}
                          </div>
                          <div className="auto-card-actions" onClick={(e) => e.stopPropagation()}>
                            {auto.last_run?.thread_id && (
                              <button
                                type="button"
                                className="auto-card-btn primary"
                                onClick={() => onOpenThread(auto.last_run!.thread_id)}
                              >
                                View Result ↗
                              </button>
                            )}
                            <button
                              type="button"
                              className="auto-card-btn"
                              disabled={runningId === auto.id}
                              onClick={() => void handleRunNow(auto, false)}
                            >
                              {runningId === auto.id ? "Starting..." : "Run Again"}
                            </button>
                            <button
                              type="button"
                              className="auto-card-btn"
                              disabled={archivingId === auto.id}
                              onClick={() => handleRestore(auto)}
                            >
                              Restore
                            </button>
                            {confirmDeleteId === auto.id ? (
                              <>
                                <button
                                  type="button"
                                  className="auto-card-btn danger"
                                  disabled={deletingId === auto.id}
                                  onClick={() => void handleDelete(auto)}
                                >
                                  {deletingId === auto.id ? "Deleting..." : "Confirm Delete"}
                                </button>
                                <button
                                  type="button"
                                  className="auto-card-btn"
                                  onClick={() => setConfirmDeleteId(null)}
                                >
                                  Cancel
                                </button>
                              </>
                            ) : (
                              <button
                                type="button"
                                className="auto-card-btn danger"
                                onClick={() => setConfirmDeleteId(auto.id)}
                              >
                                Delete
                              </button>
                            )}
                          </div>
                        </div>
                      ) : (
                        <div className="auto-card-actions" onClick={(e) => e.stopPropagation()}>
                          <button
                            type="button"
                            className="auto-card-btn subtle"
                            title="Move to Archived (keeps run history)"
                            disabled={archivingId === auto.id}
                            onClick={() => void handleArchive(auto, true)}
                          >
                            Archive
                          </button>
                        </div>
                      )}
                    </div>
                  );
                })
              )}
            </div>

            <div className="automations-detail-pane">
              {!selected ? (
                <div className="automations-empty">
                  <p className="muted">
                    Select an automation on the left to inspect its run history, schedule, and instructions.
                  </p>
                </div>
              ) : (
                <div className="automation-detail">
                  <div className="automation-detail-header">
                    <div>
                      <div className="automation-detail-title-row">
                        <h3>{selected.name}</h3>
                        <span
                          className={`auto-status-pill tone-${selected.enabled && !selected.archived ? "ok" : "idle"}`}
                        >
                          {selected.archived ? "Archived" : selected.enabled ? "Active" : "Paused"}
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
                      {selected.archived ? (
                        <button
                          type="button"
                          className="btn-secondary"
                          disabled={archivingId === selected.id}
                          onClick={() => handleRestore(selected)}
                        >
                          Restore
                        </button>
                      ) : (
                        <button
                          type="button"
                          className="btn-ghost"
                          title="Move to Archived (keeps run history)"
                          disabled={archivingId === selected.id}
                          onClick={() => void handleArchive(selected, true)}
                        >
                          Archive
                        </button>
                      )}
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

                  <div
                    className="automation-detail-tabs"
                    role="tablist"
                    aria-label="Automation detail sections"
                  >
                    <button
                      type="button"
                      role="tab"
                      aria-selected={detailTab === "history"}
                      className={`automation-detail-tab ${detailTab === "history" ? "active" : ""}`}
                      onClick={() => setDetailTab("history")}
                    >
                      <span>Run History</span>
                      <span className="auto-detail-tab-count">{selected.total_runs}</span>
                      {selected.failed_runs > 0 && (
                        <span className="auto-detail-tab-err">
                          {selected.failed_runs} failed
                        </span>
                      )}
                    </button>
                    <button
                      type="button"
                      role="tab"
                      aria-selected={detailTab === "overview"}
                      className={`automation-detail-tab ${detailTab === "overview" ? "active" : ""}`}
                      onClick={() => setDetailTab("overview")}
                    >
                      <span>Overview &amp; Runbook</span>
                    </button>
                  </div>

                  {detailTab === "history" ? (
                    <div className="automation-section">
                      <div className="automation-section-head">
                        <h4>Recent Runs ({selected.total_runs})</h4>
                        <span className="muted">
                          Click any run to inspect its dedicated thread
                        </span>
                      </div>
                      {selectedRuns.length === 0 ? (
                        <div className="automation-empty-inline automation-empty-inline-row">
                          <span>
                            No runs yet. Click <strong>Run Now</strong> to execute this automation
                            in a fresh thread.
                          </span>
                          <button
                            type="button"
                            className="btn-primary btn-xs"
                            disabled={runningId === selected.id}
                            onClick={() => handleRunNow(selected, false)}
                          >
                            {runningId === selected.id ? "Starting..." : "Run Now"}
                          </button>
                        </div>
                      ) : (
                        <div className="automation-runs-list">
                          {selectedRuns.map((run) => {
                            const pill = statusPillMeta(run.status);
                            const isReplaying = replayingRunId === run.id;
                            const isExporting = exportingAuditRunId === run.id;
                            return (
                              <div
                                key={run.id}
                                role="button"
                                tabIndex={0}
                                className="automation-run-row auto-run-row-clickable"
                                onClick={() => {
                                  if (run.thread_id) onOpenThread(run.thread_id);
                                }}
                                onKeyDown={(e) => {
                                  if (e.key === "Enter" || e.key === " ") {
                                    e.preventDefault();
                                    if (run.thread_id) onOpenThread(run.thread_id);
                                  }
                                }}
                              >
                                <div className="automation-run-main">
                                  <span className={`auto-status-pill tone-${pill.tone}`}>
                                    <span className={`auto-status-dot tone-${pill.tone}`} />
                                    <span>{pill.label}</span>
                                  </span>
                                  <span className="auto-trigger-badge">{run.trigger_source}</span>
                                  <span className="auto-history-time-group">
                                    <span className="automation-run-time">
                                      {formatDateTime(run.started_at)}
                                    </span>
                                    <span className="auto-run-rel-time">
                                      ({formatRelativeAgo(run.started_at, nowMs)})
                                    </span>
                                  </span>
                                  <span className="auto-run-metrics">
                                    {formatDurationMs(run.duration_ms)} · {run.steps_taken}{" "}
                                    {run.steps_taken === 1 ? "step" : "steps"}
                                  </span>
                                </div>
                                <div className="auto-run-row-actions">
                                  <button
                                    type="button"
                                    className="auto-run-secondary-btn"
                                    title="Replay this run as a dry run"
                                    disabled={isReplaying}
                                    onClick={(e) => {
                                      e.stopPropagation();
                                      void handleDryRunReplay(run.id, selected.name);
                                    }}
                                    onKeyDown={(e) => e.stopPropagation()}
                                  >
                                    {isReplaying ? "Replaying..." : "Dry Run"}
                                  </button>
                                  <button
                                    type="button"
                                    className="auto-run-secondary-btn"
                                    title="Download full audit JSON bundle for this run"
                                    disabled={isExporting}
                                    onClick={(e) => {
                                      e.stopPropagation();
                                      void handleExportAuditJson(run.id);
                                    }}
                                    onKeyDown={(e) => e.stopPropagation()}
                                  >
                                    {isExporting ? "Exporting..." : "Audit JSON"}
                                  </button>
                                  <span className="auto-open-thread-cue" aria-hidden="true">
                                    <span>Open Thread</span>
                                    <span className="auto-open-thread-arrow">→</span>
                                  </span>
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
                  ) : (
                    <div className="automation-detail-overview">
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
                            {selected.fresh_thread_per_run
                              ? "Fresh thread per run"
                              : "Shared default thread"}
                          </div>
                          <div className="muted auto-meta-sub">
                            Mode: {selected.agent_mode} · Permissions: {selected.permission_mode}
                          </div>
                        </div>

                        <div className="automation-meta-cell">
                          <span className="field-label">Working Directory</span>
                          <div
                            className="automation-meta-val truncate"
                            title={selected.working_directory ?? "Daemon default"}
                          >
                            {selected.working_directory || "Daemon default workspace"}
                          </div>
                          <div className="muted auto-meta-sub">
                            Model: {selected.model || "Active default"} · Max steps:{" "}
                            {selected.max_steps}
                          </div>
                        </div>

                        <div className="automation-meta-cell">
                          <span className="field-label">MCP Servers</span>
                          <div className="automation-meta-val">
                            {selected.mcp_servers.length > 0
                              ? selected.mcp_servers.join(", ")
                              : "None"}
                          </div>
                          <div className="muted auto-meta-sub">
                            File: ./agents/{selected.id}/AGENT.md
                          </div>
                        </div>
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
                          <MarkdownBody
                            content={selected.instructions || "_No instructions set._"}
                          />
                        </div>
                      </div>
                    </div>
                  )}
                </div>
              )}
            </div>
          </div>
        </>
      )}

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
                      ["once", "Once (One-Time)"],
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
                    <div className="auto-field">
                      <div className="auto-times-header">
                        <label className="field-label" htmlFor="auto-time-0">
                          Run time{editorDraft.localTimes.length > 1 ? "s" : ""} (your local time)
                        </label>
                        {editorDraft.localTimes.length < 12 && (
                          <button
                            type="button"
                            className="btn-ghost btn-xs auto-add-time-btn"
                            onClick={() =>
                              setEditorDraft((prev) =>
                                prev
                                  ? {
                                      ...prev,
                                      localTimes: [
                                        ...prev.localTimes,
                                        suggestNextLocalTime(prev.localTimes),
                                      ],
                                    }
                                  : prev
                              )
                            }
                          >
                            + Add time
                          </button>
                        )}
                      </div>
                      <div className="auto-times-list">
                        {editorDraft.localTimes.map((timeVal, idx) => (
                          <div key={`time-slot-${idx}`} className="auto-time-chip">
                            <input
                              id={idx === 0 ? "auto-time-0" : `auto-time-${idx}`}
                              type="time"
                              value={timeVal}
                              onChange={(e) => {
                                const nextVal = e.target.value;
                                setEditorDraft((prev) => {
                                  if (!prev) return prev;
                                  const next = [...prev.localTimes];
                                  next[idx] = nextVal;
                                  return { ...prev, localTimes: next };
                                });
                              }}
                            />
                            {editorDraft.localTimes.length > 1 && (
                              <button
                                type="button"
                                className="auto-time-remove"
                                title="Remove run time"
                                aria-label={`Remove ${format12Hour(timeVal)}`}
                                onClick={() =>
                                  setEditorDraft((prev) => {
                                    if (!prev || prev.localTimes.length <= 1) return prev;
                                    return {
                                      ...prev,
                                      localTimes: prev.localTimes.filter((_, i) => i !== idx),
                                    };
                                  })
                                }
                              >
                                ×
                              </button>
                            )}
                          </div>
                        ))}
                      </div>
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

                {editorDraft.scheduleKind === "once" && (
                  <div className="auto-schedule-controls auto-once-controls">
                    <div className="auto-field">
                      <label className="field-label" htmlFor="auto-once-date">
                        Date
                      </label>
                      <input
                        id="auto-once-date"
                        type="date"
                        value={editorDraft.onceDate}
                        onChange={(e) =>
                          setEditorDraft((prev) =>
                            prev ? { ...prev, onceDate: e.target.value } : prev
                          )
                        }
                      />
                    </div>
                    <div className="auto-field">
                      <label className="field-label" htmlFor="auto-once-time">
                        Time (your local time)
                      </label>
                      <input
                        id="auto-once-time"
                        type="time"
                        value={editorDraft.onceTime}
                        onChange={(e) =>
                          setEditorDraft((prev) =>
                            prev ? { ...prev, onceTime: e.target.value } : prev
                          )
                        }
                      />
                    </div>
                    <p className="muted auto-once-note">
                      Runs once at this date &amp; time, then automatically moves to Archived so you can
                      inspect the result anytime.
                    </p>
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
                  {draftPreviewTriggers.some((t) => t.type === "cron") && (
                    <div className="auto-cron-preview-list">
                      {draftPreviewTriggers
                        .filter((t): t is { type: "cron"; expression: string } => t.type === "cron")
                        .map((t, i) => (
                          <code key={`${t.expression}-${i}`} className="auto-cron-code">
                            {t.expression} UTC
                          </code>
                        ))}
                    </div>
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
                  <div className="auto-workdir-row">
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
                    <button
                      type="button"
                      className="btn-secondary auto-dir-browse-btn"
                      title="Browse for working directory folder…"
                      disabled={pickingDir}
                      onClick={() => void handleBrowseAutomationDir()}
                    >
                      {pickingDir ? "…" : "Browse…"}
                    </button>
                  </div>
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
