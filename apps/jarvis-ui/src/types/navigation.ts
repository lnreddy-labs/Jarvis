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

export type RightPanelTab = "browser" | "files" | "work";
export type LegacyRightPanelTab = RightPanelTab | "tasks";
export type FocusedChatPane = "primary" | "secondary";

export type BrowserDevToolsDrawerTab = "none" | "console" | "network" | "captures";
export type BrowserTabScope = "thread" | "all";

export interface WorkspaceFileRef {
  path: string;
  line: number | null;
  column: number | null;
}

export interface ThreadRightPanelState {
  open: boolean;
  activeTab: RightPanelTab;
  maximized: boolean;
  workAutoOpenDismissed: boolean;
  filesSubMode: "explorer" | "changes";
  relDir: string;
  fileFilter: string;
  selectedFilePath: string | null;
  highlightLine?: number | null;
  viewerMode: "file" | "diff";
  selectedSubagentId: string | null;
  showRawEvents: boolean;
  browserTabId: string | null;
  browserDrawerTab: BrowserDevToolsDrawerTab;
  browserTabScope: BrowserTabScope;
}

export interface DeepLinkTarget {
  surface: SurfaceId;
  subTab?: string | null;
  threadId?: string | null;
  missionId?: string | null;
  agentId?: string | null;
  kbPath?: string | null;
  openBrowser?: boolean;
}
