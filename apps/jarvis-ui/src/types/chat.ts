export type ThreadPermissionMode = "manual" | "assisted" | "allow-all";
export type ThreadAgentMode = "interactive" | "plan" | "autopilot";

export interface ThreadRecord {
  id: string;
  agent_id: string;
  mission_id?: string | null;
  title: string;
  status: string;
  harness?: string;
  harness_session_id?: string | null;
  working_directory?: string | null;
  permission_mode?: ThreadPermissionMode | "ask" | "autopilot";
  agent_mode?: ThreadAgentMode;
  enabled_mcp_servers?: string[];
  model?: string | null;
  is_main_stream?: boolean;
  created_at: string;
  updated_at: string;
}

export interface ThreadWorkspacePatch {
  title?: string;
  working_directory?: string;
  permission_mode?: ThreadPermissionMode;
  agent_mode?: ThreadAgentMode;
  enabled_mcp_servers?: string[];
  model?: string;
}

export interface NewThreadDefaults {
  permission_mode: ThreadPermissionMode;
  agent_mode: ThreadAgentMode;
}

export type AttachmentKind = "image" | "file" | "directory" | "pasted_text";

export interface AttachmentRecord {
  id: string;
  kind?: AttachmentKind;
  name?: string;
  label?: string;
  mime_type: string;
  size_bytes?: number;
  path?: string;
  url?: string;
  data_url?: string;
  preview_text?: string;
  line_count?: number;
  source?: string;
}

export type ImageAttachment = AttachmentRecord;

export interface MessageRecord {
  id: string;
  thread_id: string;
  role: string;
  content: string;
  agent_id?: string | null;
  reasoning_text?: string | null;
  tool_name?: string | null;
  tool_args?: unknown;
  attachments?: AttachmentRecord[];
  created_at: string;
}

export interface ExternalThreadRecord {
  id: string;
  source: string;
  external_id: string;
  thread_id: string;
  run_id?: string | null;
  agent_id: string;
  title?: string | null;
  metadata?: unknown;
  created_at: string;
  updated_at: string;
}

export interface InboxEventRequest {
  external_id?: string | null;
  event_type?: string | null;
  topic?: string | null;
  agent_id?: string | null;
  title?: string | null;
  sender?: string | null;
  message?: string;
  approval_id?: string | null;
  approval_decision?: boolean | null;
  clarification_id?: string | null;
  idempotency_key?: string | null;
  mission_id?: string | null;
  create_mission?: boolean;
  metadata?: unknown;
  dry_run?: boolean;
}

export interface InboxEventResponse {
  accepted: boolean;
  deduplicated?: boolean;
  action: string;
  topic: string;
  correlation_id: string;
  thread_id?: string | null;
  run_id?: string | null;
  mission_id?: string | null;
  agent_id?: string | null;
  external_thread?: ExternalThreadRecord | null;
}

export interface WorkspaceChangedFile {
  path: string;
  status: "M" | "A" | "D" | "U" | "R" | string;
}

export interface WorkspaceEntry {
  name: string;
  rel_path: string;
  is_dir: boolean;
  size: number;
  git_status: string | null;
}

export interface WorkspaceTreeResponse {
  root: string;
  path: string;
  is_git_repo: boolean;
  git_branch: string | null;
  changed_files: WorkspaceChangedFile[];
  entries: WorkspaceEntry[];
}

export interface WorkspaceFileResponse {
  path: string;
  name: string;
  size: number;
  truncated: boolean;
  is_binary: boolean;
  line_count: number;
  content: string;
}

export interface WorkspaceDiffResponse {
  path: string;
  diff: string;
}

export type BrowserControlOwner = "agent" | "human";

export interface BrowserHandoffState {
  scope_key: string;
  tab_id?: string | null;
  thread_id?: string | null;
  agent_id?: string | null;
  reason?: string | null;
  url?: string | null;
  started_at_ms: number;
}

export interface BrowserActionSnapshot {
  tool: string;
  label: string;
  url?: string | null;
  agent_id?: string | null;
  thread_id?: string | null;
  timestamp_ms: number;
}

export interface BrowserTabInfo {
  id: string;
  title: string;
  url: string;
  ws_debugger_url?: string | null;
  owner_agent_id?: string | null;
  owner_label?: string | null;
  owner_thread_id?: string | null;
  is_agent_tab?: boolean;
  control_owner?: BrowserControlOwner;
  handoff_reason?: string | null;
  browser_context_id?: string | null;
  isolated?: boolean;
}

export interface BrowserStatus {
  running: boolean;
  managed: boolean;
  cdp_endpoint: string;
  browser_binary: string | null;
  profile_dir: string;
  viewport_width: number;
  viewport_height: number;
  tabs: BrowserTabInfo[];
  active_target_id: string | null;
  control_owner?: BrowserControlOwner;
  handoff_reason?: string | null;
  handoff_url?: string | null;
  handoff_agent_id?: string | null;
  handoff_thread_id?: string | null;
  handoff_tab_id?: string | null;
  handoffs?: BrowserHandoffState[];
  tab_control_owners?: Record<string, BrowserControlOwner>;
  last_action?: BrowserActionSnapshot | null;
  headed?: boolean;
  isolated_threads?: string[];
}
