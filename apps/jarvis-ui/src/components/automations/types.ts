import type {
  AutomationRecord,
  AutomationRunSummary,
  HarnessStatusResponse,
  McpIntegration,
  ProvidersStatusResponse,
  ThreadAgentMode,
  ThreadPermissionMode,
} from "../../types/jarvis";

export interface AutomationsViewProps {
  automations: AutomationRecord[];
  integrations: McpIntegration[];
  harnessStatus: HarnessStatusResponse | null;
  providersStatus: ProvidersStatusResponse | null;
  onRefresh: () => Promise<void>;
  onOpenThread: (threadId: string) => void;
  onOpenInStudio: (agentId: string) => void;
}

export type FilterMode = "all" | "active" | "paused" | "scheduled" | "event" | "manual";
export type TopViewMode = "automations" | "history";
export type ViewTab = "active" | "onetime" | "archived";
export type RunHistoryStatusFilter = "all" | "completed" | "running" | "waiting" | "failed";
export type DetailTab = "history" | "overview";

export interface AggregatedAutomationRun extends AutomationRunSummary {
  automationId: string;
  automationName: string;
}

export type ScheduleKind =
  | "daily"
  | "weekdays"
  | "weekly"
  | "interval"
  | "once"
  | "event"
  | "watch-folder"
  | "manual"
  | "custom_cron";

export type EventSubMode = "webhook" | "agent" | "custom";

export type OnceTrigger = { type: "once"; run_at: string };

export interface ParsedCronPreset {
  kind: ScheduleKind;
  localTimes: string[];
  localDays: number[];
  rawCron: string;
}

export interface StatusPillMeta {
  label: string;
  tone: "ok" | "running" | "warn" | "err" | "idle";
}

export interface AutomationsBanner {
  kind: "ok" | "err";
  text: string;
}

export interface TabCounts {
  active: number;
  onetime: number;
  archived: number;
}

export interface HistoryStatusCounts {
  all: number;
  completed: number;
  running: number;
  waiting: number;
  failed: number;
}

export interface AutomationsStats {
  total: number;
  active: number;
  running: number;
  totalRuns: number;
  failedRuns: number;
}

export interface EditorDraft {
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
  eventSubMode: EventSubMode;
  eventWebhookSource: string;
  eventWebhookCustomSource: string;
  eventAgentId: string;
  eventAgentOutcome: "completed" | "failed";
  eventTopic: string;
  watchPath: string;
  watchPatterns: string;
  watchDebounceSecs: number;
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

export const WEBHOOK_SOURCES = [
  { id: "outlook", label: "Outlook" },
  { id: "jira", label: "Jira" },
  { id: "github", label: "GitHub" },
  { id: "teams", label: "Teams" },
  { id: "custom", label: "Custom" },
] as const;

export const KNOWN_WEBHOOK_SOURCE_IDS = new Set(["outlook", "jira", "github", "teams"]);

export const WATCH_PATTERN_PRESETS: Array<{ label: string; patterns: string }> = [
  { label: "All files", patterns: "" },
  { label: "Docs (*.md, *.txt, *.pdf)", patterns: "*.md, *.txt, *.pdf" },
  { label: "Data (*.csv, *.json)", patterns: "*.csv, *.json" },
  { label: "Logs (*.log, *.txt)", patterns: "*.log, *.txt" },
];

export const DAY_NAMES = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"] as const;
