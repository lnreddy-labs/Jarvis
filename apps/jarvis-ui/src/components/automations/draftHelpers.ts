import type {
  AgentRawResponse,
  AutomationRecord,
  ThreadAgentMode,
  ThreadPermissionMode,
  TriggerSpec,
  UpsertAutomationRequest,
} from "../../types/jarvis";
import {
  buildUtcCronFromLocal,
  defaultOnceParts,
  normalizeLocalTimes,
  onceToRfc3339,
  parseCronTriggersToPreset,
  parseEventTopicToBuilder,
  parseOnceParts,
  parsePatternsInput,
  parseUtcCronToLocalPreset,
  slugify,
} from "./scheduleHelpers";
import type { EditorDraft, EventSubMode, ScheduleKind } from "./types";

export function createEmptyDraft(defaultWorkdir: string): EditorDraft {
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
    eventSubMode: "webhook",
    eventWebhookSource: "outlook",
    eventWebhookCustomSource: "",
    eventAgentId: "*",
    eventAgentOutcome: "completed",
    eventTopic: "inbox.outlook.*",
    watchPath: "",
    watchPatterns: "*.md, *.txt",
    watchDebounceSecs: 5,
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

export function draftFromAutomation(auto: AutomationRecord): EditorDraft {
  const nonManualList = auto.triggers.filter((t) => t.type !== "manual");
  const nonManual = nonManualList[0];
  let scheduleKind: ScheduleKind = "manual";
  let localTimes = ["09:00"];
  let localDays = [1, 2, 3, 4, 5];
  let intervalValue = 30;
  let intervalUnit: "minutes" | "hours" = "minutes";
  let eventSubMode: EventSubMode = "webhook";
  let eventWebhookSource = "outlook";
  let eventWebhookCustomSource = "";
  let eventAgentId = "*";
  let eventAgentOutcome: "completed" | "failed" = "completed";
  let eventTopic = "inbox.outlook.*";
  let watchPath = "";
  let watchPatterns = "*.md, *.txt";
  let watchDebounceSecs = 5;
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
      const parsedEvt = parseEventTopicToBuilder(nonManual.topic);
      eventSubMode = parsedEvt.subMode;
      eventWebhookSource = parsedEvt.webhookSource;
      eventWebhookCustomSource = parsedEvt.webhookCustomSource;
      eventAgentId = parsedEvt.agentId;
      eventAgentOutcome = parsedEvt.agentOutcome;
    } else if (nonManual.type === "watch-folder") {
      scheduleKind = "watch-folder";
      watchPath = nonManual.path;
      watchPatterns = (nonManual.patterns ?? []).join(", ");
      watchDebounceSecs = nonManual.debounce_secs ?? 5;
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
    eventSubMode,
    eventWebhookSource,
    eventWebhookCustomSource,
    eventAgentId,
    eventAgentOutcome,
    eventTopic,
    watchPath,
    watchPatterns,
    watchDebounceSecs,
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

export function resolveDraftEventTopic(draft: EditorDraft): string {
  if (draft.eventSubMode === "webhook") {
    const src =
      draft.eventWebhookSource === "custom"
        ? slugify(draft.eventWebhookCustomSource)
        : draft.eventWebhookSource;
    return src ? `inbox.${src}.*` : "";
  }
  if (draft.eventSubMode === "agent") {
    const target = draft.eventAgentId.trim() || "*";
    return `agent.${target}.${draft.eventAgentOutcome}`;
  }
  return draft.eventTopic.trim();
}

export function buildTriggersFromDraft(draft: EditorDraft): TriggerSpec[] {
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
      return [{ type: "event", topic: resolveDraftEventTopic(draft) }, { type: "manual" }];
    case "watch-folder": {
      const patterns = parsePatternsInput(draft.watchPatterns);
      const debounce = Math.max(1, Math.round(draft.watchDebounceSecs || 5));
      return [
        {
          type: "watch-folder",
          path: draft.watchPath.trim(),
          ...(patterns.length > 0 ? { patterns } : {}),
          debounce_secs: debounce,
        },
        { type: "manual" },
      ];
    }
    case "custom_cron":
      return [{ type: "cron", expression: draft.customCron.trim() }, { type: "manual" }];
    case "manual":
    default:
      return [{ type: "manual" }];
  }
}

export function applyGeneratedAgentToDraft(
  draft: EditorDraft,
  generated: AgentRawResponse
): EditorDraft {
  const nonManualList = (generated.meta.triggers ?? []).filter((t) => t.type !== "manual");
  const nonManual = nonManualList[0];
  let patch: Partial<EditorDraft> = {
    name: generated.meta.name || draft.name,
    description: generated.meta.description || draft.description,
    instructions: generated.runbook || draft.instructions,
    mcpServers: generated.meta.mcp_servers ?? draft.mcpServers,
    maxSteps: generated.meta.max_steps ?? draft.maxSteps,
  };
  if (draft.mode === "create" && generated.id) {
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
        intervalUnit:
          nonManual.every_secs >= 3600 && nonManual.every_secs % 3600 === 0 ? "hours" : "minutes",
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
      const parsedEvt = parseEventTopicToBuilder(nonManual.topic);
      patch = {
        ...patch,
        scheduleKind: "event",
        eventTopic: nonManual.topic,
        eventSubMode: parsedEvt.subMode,
        eventWebhookSource: parsedEvt.webhookSource,
        eventWebhookCustomSource: parsedEvt.webhookCustomSource,
        eventAgentId: parsedEvt.agentId,
        eventAgentOutcome: parsedEvt.agentOutcome,
      };
    } else if (nonManual.type === "watch-folder") {
      patch = {
        ...patch,
        scheduleKind: "watch-folder",
        watchPath: nonManual.path,
        watchPatterns: (nonManual.patterns ?? []).join(", "),
        watchDebounceSecs: nonManual.debounce_secs ?? 5,
      };
    }
  }
  return { ...draft, ...patch };
}

export function validateEditorDraft(draft: EditorDraft): string | null {
  if (!draft.name.trim()) {
    return "Please enter an automation name.";
  }
  if (!draft.instructions.trim()) {
    return "Please enter instructions for what this automation should do.";
  }
  if (draft.scheduleKind === "event" && !resolveDraftEventTopic(draft)) {
    return "Please configure a valid event topic or webhook source.";
  }
  if (draft.scheduleKind === "watch-folder" && !draft.watchPath.trim()) {
    return "Please enter or browse for a folder path to watch.";
  }
  if (draft.scheduleKind === "custom_cron" && !draft.customCron.trim()) {
    return "Please enter a cron expression.";
  }
  if (draft.scheduleKind === "once") {
    const runAt = onceToRfc3339(draft.onceDate, draft.onceTime);
    if (!runAt) {
      return "Please pick a date and time for this one-time reminder.";
    }
    const staysArchived = draft.archivedOnEdit && !draft.unarchive;
    if (!staysArchived && !(Date.parse(runAt) > Date.now())) {
      return "Please pick a date and time in the future.";
    }
  }
  return null;
}

export function buildUpsertPayloadFromDraft(draft: EditorDraft): UpsertAutomationRequest {
  const triggers = buildTriggersFromDraft(draft);
  return {
    id: draft.id.trim() || undefined,
    name: draft.name.trim(),
    description: draft.description.trim(),
    enabled: draft.enabled,
    instructions: draft.instructions.trim(),
    triggers,
    working_directory: draft.workingDirectory.trim() || null,
    permission_mode: draft.permissionMode,
    agent_mode: draft.agentMode,
    fresh_thread_per_run: draft.freshThreadPerRun,
    model: draft.model.trim() || null,
    mcp_servers: draft.mcpServers,
    max_steps: draft.maxSteps,
    archived: draft.unarchive ? false : undefined,
  };
}
