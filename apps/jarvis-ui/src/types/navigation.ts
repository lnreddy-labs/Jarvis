export type SurfaceId =
  | "home"
  | "chat"
  | "missions"
  | "schedule"
  | "workforce"
  | "activity"
  | "settings";

/**
 * Legacy 10-tab union preserved for backward compatibility with existing
 * components, deep links, and Tauri tray events.
 */
export type WorkspaceTab =
  | "today"
  | "chat"
  | "automations"
  | "subagents"
  | "approvals"
  | "traces"
  | "usage"
  | "studio"
  | "memory"
  | "integrations";

export type MissionsSubTab = "active" | "deliverables";
export type ScheduleSubTab = "automations" | "tasks";
export type WorkforceSubTab = "specialists" | "templates" | "knowledge";
export type ActivitySubTab = "approvals" | "traces" | "subagents" | "usage";
export type SettingsSection =
  | "general"
  | "models"
  | "voice"
  | "mcp"
  | "secrets"
  | "guardrails"
  | "autonomy"
  | "notifications"
  | "system";

export type RightPanelTab = "files" | "tasks";

export interface DeepLinkTarget {
  surface: SurfaceId;
  subTab?: string | null;
  threadId?: string | null;
  missionId?: string | null;
  agentId?: string | null;
  kbPath?: string | null;
  openBrowser?: boolean;
}
