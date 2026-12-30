import type {
  ActivitySubTab,
  DeepLinkTarget,
  MissionsSubTab,
  ScheduleSubTab,
  SettingsSection,
  SurfaceId,
  WorkforceSubTab,
} from "../../types/jarvis";

export const SURFACE_LABELS: Record<SurfaceId, string> = {
  home: "Home",
  chat: "Chat",
  missions: "Missions",
  schedule: "Schedule",
  workforce: "Workforce",
  activity: "Activity",
  settings: "Settings",
};

export const VALID_SURFACES = new Set<SurfaceId>([
  "home",
  "chat",
  "missions",
  "schedule",
  "workforce",
  "activity",
  "settings",
]);

export const VALID_MISSIONS_SUB = new Set<MissionsSubTab>(["active", "deliverables"]);
export const VALID_SCHEDULE_SUB = new Set<ScheduleSubTab>(["automations", "tasks"]);
export const VALID_WORKFORCE_SUB = new Set<WorkforceSubTab>([
  "specialists",
  "templates",
  "knowledge",
]);
export const VALID_ACTIVITY_SUB = new Set<ActivitySubTab>([
  "approvals",
  "traces",
  "subagents",
  "usage",
]);
export const VALID_SETTINGS_SEC = new Set<SettingsSection>([
  "general",
  "models",
  "voice",
  "mcp",
  "secrets",
  "guardrails",
  "autonomy",
  "notifications",
  "system",
]);

/**
 * Pure resolver supporting both legacy 10-tab `?tab=...` / tray targets
 * and canonical 6-surface `?surface=...&sub=...` targets.
 */
export function resolveTargetString(
  rawTarget?: string | null,
  extras?: {
    sub?: string | null;
    threadId?: string | null;
    missionId?: string | null;
    agentId?: string | null;
    kbPath?: string | null;
    view?: string | null;
  }
): DeepLinkTarget {
  const cleaned = (rawTarget ?? "").trim().toLowerCase();
  const [head, colonSub] = cleaned.split(":");
  const sub = (extras?.sub ?? colonSub ?? "").trim().toLowerCase() || null;

  switch (head) {
    case "home":
    case "today":
      return { surface: "home", threadId: extras?.threadId ?? null };
    case "browser":
      return {
        surface: "chat",
        threadId: extras?.threadId ?? null,
        openBrowser: true,
      };
    case "chat":
    case "sessions":
      return { surface: "chat", threadId: extras?.threadId ?? null };
    case "missions":
      if (sub === "schedules" || sub === "automations") {
        return { surface: "schedule", subTab: "automations" };
      }
      return {
        surface: "missions",
        subTab: sub && VALID_MISSIONS_SUB.has(sub as MissionsSubTab) ? sub : "active",
        missionId: extras?.missionId ?? null,
      };
    case "schedule":
    case "automations":
    case "schedules":
      return {
        surface: "schedule",
        subTab: sub && VALID_SCHEDULE_SUB.has(sub as ScheduleSubTab) ? sub : "automations",
      };
    case "tasks":
      return { surface: "schedule", subTab: "tasks" };
    case "swarm":
    case "subagents":
      if (extras?.view === "subagents" || sub === "subagents") {
        return { surface: "activity", subTab: "subagents" };
      }
      return {
        surface: "missions",
        subTab: "active",
        missionId: extras?.missionId ?? null,
      };
    case "workforce":
      return {
        surface: "workforce",
        subTab: sub && VALID_WORKFORCE_SUB.has(sub as WorkforceSubTab) ? sub : "specialists",
        agentId: extras?.agentId ?? null,
        kbPath: extras?.kbPath ?? null,
      };
    case "studio":
      return {
        surface: "workforce",
        subTab: "specialists",
        agentId: extras?.agentId ?? null,
      };
    case "memory":
    case "kb":
    case "wiki":
      return {
        surface: "workforce",
        subTab: "knowledge",
        kbPath: extras?.kbPath ?? null,
      };
    case "activity":
      return {
        surface: "activity",
        subTab: sub && VALID_ACTIVITY_SUB.has(sub as ActivitySubTab) ? sub : null,
        threadId: extras?.threadId ?? null,
      };
    case "approvals":
      return {
        surface: "activity",
        subTab: "approvals",
        threadId: extras?.threadId ?? null,
      };
    case "traces":
      return { surface: "activity", subTab: "traces" };
    case "usage":
      return { surface: "activity", subTab: "usage" };
    case "integrations":
    case "mcp":
      return { surface: "settings", subTab: "mcp" };
    case "settings":
      return {
        surface: "settings",
        subTab: sub && VALID_SETTINGS_SEC.has(sub as SettingsSection) ? sub : "general",
      };
    default:
      if (VALID_SURFACES.has(head as SurfaceId)) {
        return { surface: head as SurfaceId, subTab: sub };
      }
      return { surface: "chat", threadId: extras?.threadId ?? null };
  }
}

export function parseInitialDeepLink(): DeepLinkTarget {
  if (typeof window === "undefined") {
    return { surface: "chat" };
  }
  const params = new URLSearchParams(window.location.search);
  const surfaceParam = params.get("surface")?.trim() || null;
  const tabParam = params.get("tab")?.trim() || null;
  const subParam = params.get("sub")?.trim() || null;
  const viewParam = params.get("view")?.trim() || null;
  const threadParam = params.get("thread")?.trim() || null;
  const missionParam = params.get("mission")?.trim() || params.get("swarm")?.trim() || null;
  const agentParam = params.get("agent")?.trim() || null;
  const pathParam = params.get("path")?.trim() || null;

  if (surfaceParam) {
    return resolveTargetString(surfaceParam, {
      sub: subParam,
      view: viewParam,
      threadId: threadParam,
      missionId: missionParam,
      agentId: agentParam,
      kbPath: pathParam,
    });
  }

  if (tabParam) {
    return resolveTargetString(tabParam, {
      sub: subParam,
      view: viewParam,
      threadId: threadParam,
      missionId: missionParam,
      agentId: agentParam,
      kbPath: pathParam,
    });
  }

  return {
    surface: "chat",
    threadId: threadParam,
    missionId: missionParam,
  };
}

export interface SurfaceSubTabs {
  missionsSubTab: MissionsSubTab;
  scheduleSubTab: ScheduleSubTab;
  workforceSubTab: WorkforceSubTab;
  activitySubTab: ActivitySubTab;
  settingsSection: SettingsSection;
}

export function deriveInitialSubTabs(link: DeepLinkTarget): SurfaceSubTabs {
  return {
    missionsSubTab:
      link.surface === "missions" &&
      link.subTab &&
      VALID_MISSIONS_SUB.has(link.subTab as MissionsSubTab)
        ? (link.subTab as MissionsSubTab)
        : "active",
    scheduleSubTab:
      link.surface === "schedule" &&
      link.subTab &&
      VALID_SCHEDULE_SUB.has(link.subTab as ScheduleSubTab)
        ? (link.subTab as ScheduleSubTab)
        : "automations",
    workforceSubTab:
      link.surface === "workforce" &&
      link.subTab &&
      VALID_WORKFORCE_SUB.has(link.subTab as WorkforceSubTab)
        ? (link.subTab as WorkforceSubTab)
        : "specialists",
    activitySubTab:
      link.surface === "activity" &&
      link.subTab &&
      VALID_ACTIVITY_SUB.has(link.subTab as ActivitySubTab)
        ? (link.subTab as ActivitySubTab)
        : "approvals",
    settingsSection:
      link.surface === "settings" &&
      link.subTab &&
      VALID_SETTINGS_SEC.has(link.subTab as SettingsSection)
        ? (link.subTab as SettingsSection)
        : "general",
  };
}

export interface OpenSurfaceOptions {
  subTab?: string | null;
  agentId?: string | null;
  kbPath?: string | null;
  secretName?: string | null;
}

export function applySurfaceTransition<
  S extends SurfaceSubTabs & {
    activeSurface: SurfaceId;
    previousSurface: SurfaceId;
    isMobile: boolean;
    sidebarOpen: boolean;
    studioSelectedAgentId: string | null;
    memoryInitialPath: string | null;
    memoryPathNonce: number;
    focusedSecretName: string | null;
  },
>(prev: S, surface: SurfaceId, opts?: OpenSurfaceOptions): S {
  const next: S = {
    ...prev,
    previousSurface:
      surface === "settings" && prev.activeSurface !== "settings"
        ? prev.activeSurface
        : prev.previousSurface,
    activeSurface: surface,
    ...(prev.isMobile ? { sidebarOpen: false } : {}),
  };

  if (surface === "missions" && opts?.subTab && VALID_MISSIONS_SUB.has(opts.subTab as MissionsSubTab)) {
    next.missionsSubTab = opts.subTab as MissionsSubTab;
  }
  if (surface === "schedule" && opts?.subTab && VALID_SCHEDULE_SUB.has(opts.subTab as ScheduleSubTab)) {
    next.scheduleSubTab = opts.subTab as ScheduleSubTab;
  }
  if (surface === "workforce") {
    if (opts?.subTab && VALID_WORKFORCE_SUB.has(opts.subTab as WorkforceSubTab)) {
      next.workforceSubTab = opts.subTab as WorkforceSubTab;
    }
    if (opts?.agentId !== undefined) {
      next.studioSelectedAgentId = opts.agentId;
    }
    if (opts?.kbPath) {
      next.memoryInitialPath = opts.kbPath;
      next.memoryPathNonce = prev.memoryPathNonce + 1;
    }
  }
  if (surface === "activity" && opts?.subTab && VALID_ACTIVITY_SUB.has(opts.subTab as ActivitySubTab)) {
    next.activitySubTab = opts.subTab as ActivitySubTab;
  }
  if (surface === "settings") {
    if (opts?.subTab && VALID_SETTINGS_SEC.has(opts.subTab as SettingsSection)) {
      next.settingsSection = opts.subTab as SettingsSection;
    }
    if (opts?.secretName !== undefined) {
      next.focusedSecretName = opts.secretName;
    }
  }
  return next;
}

