import type { MemoryRecord } from "../types/jarvis";

export const PREFERRED_NAME_STORAGE_KEY = "jarvis.user.preferredName";
export const PREFERRED_NAME_MEMORY_KEY = "user.preferred_name";

export type TimeSlot =
  | "early_morning"
  | "morning"
  | "afternoon"
  | "evening"
  | "late_night";

export interface DynamicGreeting {
  /** Text before the user's preferred name (or the entire greeting when no name is set). */
  beforeName: string;
  /** The user's preferred name, when available and placed inside the greeting. */
  name: string | null;
  /** Text after the user's preferred name. */
  afterName: string;
  /** Full plain-text greeting for accessibility / title attributes. */
  fullText: string;
  /** Time-of-day bucket used to build this greeting. */
  timeSlot: TimeSlot;
}

interface GreetingTemplate {
  /** Template with optional `{name}` placeholder and `{day}` weekday name. */
  withName: string;
  /** Clean fallback template when no preferred name is set. */
  withoutName: string;
}

const WEEKDAY_NAMES = [
  "Sunday",
  "Monday",
  "Tuesday",
  "Wednesday",
  "Thursday",
  "Friday",
  "Saturday",
] as const;

const DAY_OF_WEEK_TEMPLATES: Record<number, GreetingTemplate[]> = {
  0: [
    {
      withName: "Happy Sunday, {name} — what are you curious about today?",
      withoutName: "Happy Sunday — what are you curious about today?",
    },
    {
      withName: "Happy Sunday, {name}. What should we build or explore?",
      withoutName: "Happy Sunday. What should we build or explore?",
    },
    {
      withName: "Easy Sunday, {name} — planning the week or tinkering?",
      withoutName: "Easy Sunday — planning the week or tinkering?",
    },
  ],
  1: [
    {
      withName: "Happy Monday, {name} — what are we kicking off this week?",
      withoutName: "Happy Monday — what are we kicking off this week?",
    },
    {
      withName: "Fresh week, {name}. What's first on the list?",
      withoutName: "Fresh week. What's first on the list?",
    },
  ],
  5: [
    {
      withName: "Happy Friday, {name} — what should we finish strong today?",
      withoutName: "Happy Friday — what should we finish strong today?",
    },
    {
      withName: "Almost the weekend, {name}. What's on your plate?",
      withoutName: "Almost the weekend. What's on your plate?",
    },
  ],
  6: [
    {
      withName: "Happy Saturday, {name} — what are you curious about today?",
      withoutName: "Happy Saturday — what are you curious about today?",
    },
    {
      withName: "Weekend build mode, {name}? What are we making today?",
      withoutName: "Weekend build mode — what are we making today?",
    },
    {
      withName: "Happy Saturday, {name} — tinkering with anything fun?",
      withoutName: "Happy Saturday — tinkering with anything fun?",
    },
  ],
};

const TIME_SLOT_TEMPLATES: Record<TimeSlot, GreetingTemplate[]> = {
  early_morning: [
    {
      withName: "Early start, {name} — what's first on the list?",
      withoutName: "Early start — what's first on the list?",
    },
    {
      withName: "Good morning, {name}. What should we build today?",
      withoutName: "Good morning. What should we build today?",
    },
    {
      withName: "Hey {name}, ready to dive into the morning?",
      withoutName: "Good morning — what are we working on?",
    },
  ],
  morning: [
    {
      withName: "Hey {name}, what should we build today?",
      withoutName: "What should we build today?",
    },
    {
      withName: "Good morning, {name}. What are we working on?",
      withoutName: "Good morning. What are we working on?",
    },
    {
      withName: "Morning, {name} — what are you curious about today?",
      withoutName: "Good morning — what are you curious about today?",
    },
  ],
  afternoon: [
    {
      withName: "Hey {name}, what should we build today?",
      withoutName: "What should we build today?",
    },
    {
      withName: "Good afternoon, {name}. What's next?",
      withoutName: "Good afternoon. What's next?",
    },
    {
      withName: "Afternoon, {name} — what are you curious about?",
      withoutName: "Good afternoon — what are you curious about?",
    },
    {
      withName: "Happy {day}, {name} — what are we shipping today?",
      withoutName: "Happy {day} — what are we shipping today?",
    },
  ],
  evening: [
    {
      withName: "Good evening, {name}. What are we working on?",
      withoutName: "Good evening. What are we working on?",
    },
    {
      withName: "Evening, {name} — wrapping up or starting something new?",
      withoutName: "Good evening — wrapping up or starting something new?",
    },
    {
      withName: "Hey {name}, what are you curious about tonight?",
      withoutName: "What are you curious about tonight?",
    },
  ],
  late_night: [
    {
      withName: "Late-night session, {name} — what are we building?",
      withoutName: "Late-night session — what are we building?",
    },
    {
      withName: "Burning the midnight oil, {name}? What's on the radar?",
      withoutName: "Burning the midnight oil? What's on the radar?",
    },
    {
      withName: "Hey {name}, still at it? What are we tackling?",
      withoutName: "What are we tackling tonight?",
    },
  ],
};

export function getTimeSlot(date: Date): TimeSlot {
  const hour = date.getHours();
  if (hour >= 5 && hour < 9) return "early_morning";
  if (hour >= 9 && hour < 12) return "morning";
  if (hour >= 12 && hour < 17) return "afternoon";
  if (hour >= 17 && hour < 21) return "evening";
  return "late_night";
}

function hashSeed(input: string): number {
  let hash = 2166136261;
  for (let i = 0; i < input.length; i += 1) {
    hash ^= input.charCodeAt(i);
    hash = Math.imul(hash, 16777619);
  }
  return hash >>> 0;
}

export function sanitizePreferredName(raw?: string | null): string | null {
  if (!raw) return null;
  let cleaned = raw
    .trim()
    .replace(/^["'`]+|["'`]+$/g, "")
    .replace(
      /^(?:the\s+)?(?:user(?:'s)?\s+)?(?:preferred\s+name|nickname|name)\s*(?:is|:)\s*/i,
      ""
    )
    .replace(/^(?:call\s+me|my\s+name\s+is|i\s+go\s+by|i'm|i\s+am)\s+/i, "")
    .replace(/[.!?,;:\s]+$/, "")
    .trim();

  // If a longer descriptive sentence was stored, take the first short phrase before punctuation
  const firstClause = cleaned.split(/[\n\r.;—–-]{1,}/)[0]?.trim() ?? "";
  if (firstClause && firstClause.length <= 32) {
    cleaned = firstClause;
  }

  if (!cleaned || cleaned.length > 32) {
    return null;
  }
  return cleaned;
}

const NAME_KEY_PRIORITY = [
  "user.preferred_name",
  "preferred_name",
  "user.nickname",
  "nickname",
  "user.name",
  "user_name",
  "name",
] as const;

export function extractPreferredNameFromMemories(
  memories: MemoryRecord[]
): string | null {
  if (!Array.isArray(memories) || memories.length === 0) return null;

  for (const candidateKey of NAME_KEY_PRIORITY) {
    const match = memories.find((m) => {
      const k = m.key.trim().toLowerCase();
      if (k !== candidateKey) return false;
      if (candidateKey === "name") {
        const sc = m.scope.trim().toLowerCase();
        return sc === "global" || sc === "jarvis" || sc === "workspace";
      }
      return true;
    });
    if (match) {
      const parsed = sanitizePreferredName(match.value);
      if (parsed) return parsed;
    }
  }
  return null;
}

export function readStoredPreferredName(): string | null {
  if (typeof window === "undefined") return null;
  try {
    return sanitizePreferredName(
      window.localStorage.getItem(PREFERRED_NAME_STORAGE_KEY)
    );
  } catch {
    return null;
  }
}

export function persistStoredPreferredName(name: string | null): void {
  if (typeof window === "undefined") return;
  try {
    const cleaned = sanitizePreferredName(name);
    if (cleaned) {
      window.localStorage.setItem(PREFERRED_NAME_STORAGE_KEY, cleaned);
    } else {
      window.localStorage.removeItem(PREFERRED_NAME_STORAGE_KEY);
    }
  } catch {
    // ignore storage quota / privacy errors
  }
}

export function buildDynamicGreeting(opts: {
  preferredName?: string | null;
  now?: Date;
  seedKey?: string;
}): DynamicGreeting {
  const now = opts.now ?? new Date();
  const timeSlot = getTimeSlot(now);
  const dayIndex = now.getDay();
  const dayName = WEEKDAY_NAMES[dayIndex] ?? "today";
  const cleanName = sanitizePreferredName(opts.preferredName);

  const dayPool = DAY_OF_WEEK_TEMPLATES[dayIndex] ?? [];
  const timePool = TIME_SLOT_TEMPLATES[timeSlot];

  // On weekends (Sat/Sun), give day-of-week greetings higher weight (like "Happy Sunday, NR — what are you curious about today?")
  const isWeekend = dayIndex === 0 || dayIndex === 6;
  const combinedPool: GreetingTemplate[] = isWeekend
    ? [...dayPool, ...dayPool, ...timePool]
    : [...dayPool, ...timePool];

  const dateStamp = `${now.getFullYear()}-${now.getMonth() + 1}-${now.getDate()}`;
  const seed = `${opts.seedKey ?? "home"}:${dateStamp}:${timeSlot}`;
  const idx = hashSeed(seed) % combinedPool.length;
  const chosen = combinedPool[idx] ?? timePool[0];

  if (cleanName && chosen.withName.includes("{name}")) {
    const resolved = chosen.withName.replace(/\{day\}/g, dayName);
    const [beforeName, afterName = ""] = resolved.split("{name}");
    return {
      beforeName,
      name: cleanName,
      afterName,
      fullText: `${beforeName}${cleanName}${afterName}`,
      timeSlot,
    };
  }

  const fallback = chosen.withoutName.replace(/\{day\}/g, dayName);
  return {
    beforeName: fallback,
    name: null,
    afterName: "",
    fullText: fallback,
    timeSlot,
  };
}
