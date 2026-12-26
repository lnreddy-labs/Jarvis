import type {
  AutomationRunSummary,
  EventRecipesResponse,
  TriggerSpec,
} from "../../types/jarvis";
import {
  DAY_NAMES,
  KNOWN_WEBHOOK_SOURCE_IDS,
  type EventSubMode,
  type OnceTrigger,
  type ParsedCronPreset,
  type StatusPillMeta,
} from "./types";

export function isWaitingRunStatus(status: AutomationRunSummary["status"]): boolean {
  return status === "waiting_approval" || status === "waiting_input" || status === "waiting_auth";
}

export function pad2(n: number): string {
  return String(n).padStart(2, "0");
}

export function slugify(input: string): string {
  return input
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "");
}

export function extractFolderBasename(folderPath: string): string {
  const cleaned = folderPath.trim().replace(/[\\/]+$/, "");
  if (!cleaned) return "folder";
  const parts = cleaned.split(/[\\/]/).filter(Boolean);
  return parts[parts.length - 1] ?? cleaned;
}

export function parsePatternsInput(raw: string): string[] {
  return raw
    .split(",")
    .map((s) => s.trim())
    .filter(Boolean);
}

export function extractInboxSource(topic: string): string | null {
  const m = /^inbox\.([a-z0-9_-]+)(?:\.|$)/i.exec(topic.trim());
  return m ? m[1].toLowerCase() : null;
}

export function concreteTestTopic(topic: string): string {
  const trimmed = topic.trim();
  return trimmed.includes("*") ? trimmed.replace(/\*/g, "test") : trimmed;
}

export function extractEventSummary(payload: unknown): string | null {
  if (!payload || typeof payload !== "object" || Array.isArray(payload)) {
    return typeof payload === "string" && payload.trim() ? payload.trim() : null;
  }
  const obj = payload as Record<string, unknown>;
  for (const key of ["summary", "filename", "message", "source"] as const) {
    const val = obj[key];
    if (typeof val === "string" && val.trim()) {
      return val.trim();
    }
  }
  return null;
}

export function formatEventPayloadJson(payload: unknown): string {
  try {
    return JSON.stringify(payload ?? {}, null, 2);
  } catch {
    return String(payload);
  }
}

export function resolveWebhookUrl(source: string, recipes: EventRecipesResponse | null): string {
  const clean = slugify(source) || "custom";
  const found = recipes?.recipes.find((r) => r.source.toLowerCase() === clean);
  if (found?.url) return found.url;
  const addr = recipes?.bind_addr?.trim() || "127.0.0.1:4789";
  const base = /^https?:\/\//i.test(addr) ? addr : `http://${addr}`;
  return `${base.replace(/\/+$/, "")}/api/inbox/${clean}`;
}

export function resolveWebhookSamplePayload(
  source: string,
  recipes: EventRecipesResponse | null
): Record<string, unknown> {
  const clean = slugify(source) || "custom";
  const found = recipes?.recipes.find((r) => r.source.toLowerCase() === clean);
  if (found?.sample_payload) return found.sample_payload;
  return {
    event_type: "item_received",
    title: `Sample ${clean} event`,
    sender: "automation@example.com",
    message: "Triggered via Jarvis Webhook Inbox",
  };
}

export function parseEventTopicToBuilder(topic: string): {
  subMode: EventSubMode;
  webhookSource: string;
  webhookCustomSource: string;
  agentId: string;
  agentOutcome: "completed" | "failed";
} {
  const trimmed = topic.trim();
  const inboxMatch = /^inbox\.([a-z0-9_-]+)\.\*$/i.exec(trimmed);
  if (inboxMatch) {
    const src = inboxMatch[1].toLowerCase();
    if (KNOWN_WEBHOOK_SOURCE_IDS.has(src)) {
      return {
        subMode: "webhook",
        webhookSource: src,
        webhookCustomSource: "",
        agentId: "*",
        agentOutcome: "completed",
      };
    }
    return {
      subMode: "webhook",
      webhookSource: "custom",
      webhookCustomSource: src,
      agentId: "*",
      agentOutcome: "completed",
    };
  }
  const agentMatch = /^agent\.([a-z0-9_*-]+)\.(completed|failed)$/i.exec(trimmed);
  if (agentMatch) {
    return {
      subMode: "agent",
      webhookSource: "outlook",
      webhookCustomSource: "",
      agentId: agentMatch[1],
      agentOutcome: agentMatch[2].toLowerCase() === "failed" ? "failed" : "completed",
    };
  }
  return {
    subMode: "custom",
    webhookSource: "outlook",
    webhookCustomSource: "",
    agentId: "*",
    agentOutcome: "completed",
  };
}

export function parseCronDayToken(token: string): number[] | null {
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
export function buildUtcCronFromLocal(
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

export function normalizeLocalTimes(times: string[]): string[] {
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

export function suggestNextLocalTime(existing: string[]): string {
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
export function parseUtcCronToLocalPreset(expression: string): ParsedCronPreset {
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
export function parseCronTriggersToPreset(
  cronTriggers: Array<{ type: "cron"; expression: string }>
): ParsedCronPreset | null {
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

export function format12Hour(hhmm: string): string {
  const [hStr, mStr] = hhmm.split(":");
  const h = Number(hStr);
  const m = Number(mStr);
  if (Number.isNaN(h) || Number.isNaN(m)) return hhmm;
  const suffix = h >= 12 ? "PM" : "AM";
  const h12 = h % 12 === 0 ? 12 : h % 12;
  return `${h12}:${pad2(m)} ${suffix}`;
}

export function findOnceTrigger(triggers: TriggerSpec[]): OnceTrigger | undefined {
  return triggers.find((t): t is OnceTrigger => t.type === "once");
}

export function isOnceAutomation(auto: { triggers: TriggerSpec[]; is_one_time?: boolean }): boolean {
  return !!auto.is_one_time || !!findOnceTrigger(auto.triggers);
}

export function toDateInputValue(d: Date): string {
  return `${d.getFullYear()}-${pad2(d.getMonth() + 1)}-${pad2(d.getDate())}`;
}

export function toTimeInputValue(d: Date): string {
  return `${pad2(d.getHours())}:${pad2(d.getMinutes())}`;
}

/** Today + next full hour (local). */
export function defaultOnceParts(): { date: string; time: string } {
  const d = new Date();
  d.setMinutes(0, 0, 0);
  d.setHours(d.getHours() + 1);
  return { date: toDateInputValue(d), time: toTimeInputValue(d) };
}

/** Convert a local date + time into an RFC-3339 timestamp including the local UTC offset. */
export function onceToRfc3339(date: string, time: string): string | null {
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

export function parseOnceParts(runAt: string): { date: string; time: string } | null {
  const d = new Date(runAt);
  if (Number.isNaN(d.getTime())) return null;
  return { date: toDateInputValue(d), time: toTimeInputValue(d) };
}

export function describeOnce(runAt: string): string {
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

export function describeTrigger(trigger: TriggerSpec): string {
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
      return `Event · ${trigger.topic}`;
    case "watch-folder": {
      const folder = extractFolderBasename(trigger.path);
      const pats = trigger.patterns?.filter(Boolean) ?? [];
      return pats.length > 0 ? `Watch · ${folder} (${pats.join(", ")})` : `Watch · ${folder}`;
    }
    case "manual":
      return "Manual only";
  }
}

export function primaryScheduleSummary(triggers: TriggerSpec[]): string {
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

export function primaryTriggerCategory(triggers: TriggerSpec[]): "scheduled" | "event" | "manual" {
  if (triggers.some((t) => t.type === "cron" || t.type === "interval" || t.type === "once"))
    return "scheduled";
  if (triggers.some((t) => t.type === "event" || t.type === "watch-folder")) return "event";
  return "manual";
}

export function formatCountdown(iso: string | null, nowMs: number): string | null {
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

export function formatDateTime(iso: string | null): string {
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

export function formatDurationMs(ms: number | null): string {
  if (ms === null || ms === undefined) return "—";
  if (ms < 1000) return `${ms}ms`;
  const s = ms / 1000;
  if (s < 60) return `${s.toFixed(1)}s`;
  const m = Math.floor(s / 60);
  const rem = Math.floor(s % 60);
  return `${m}m ${pad2(rem)}s`;
}

export function formatRelativeAgo(iso: string, nowMs: number): string {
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

export function statusPillMeta(status?: AutomationRunSummary["status"] | null): StatusPillMeta {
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
