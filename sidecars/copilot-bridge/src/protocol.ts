import crypto from "node:crypto";
import type {
  CopilotSession,
  SessionInteractionOptions,
  ToolResultObject,
} from "@microsoft/copilot-sdk";
import type {
  ApprovalScope,
  PendingPermissionEntry,
  SessionPermissionMode,
} from "./permissions.js";

// ---------------------------------------------------------------------------
// SDK Helper Types
// ---------------------------------------------------------------------------

export type UserInputHandler = NonNullable<
  SessionInteractionOptions["onUserInputRequest"]
>;
export type UserInputRequest = Parameters<UserInputHandler>[0];
export type UserInputResponse = Awaited<ReturnType<UserInputHandler>>;
export type NativeAgentMode = "interactive" | "plan" | "autopilot";
export type SessionAgentMode = NativeAgentMode;

// ---------------------------------------------------------------------------
// JSON-RPC Wire Types
// ---------------------------------------------------------------------------

export interface IncomingMessage {
  role: string;
  content: string;
  images?: string[];
  name?: string | null;
  tool_call_id?: string | null;
}

export interface IncomingToolSpec {
  name: string;
  description: string;
  parameters: Record<string, unknown>;
}

export interface IncomingCustomToolSpec {
  name: string;
  title?: string;
  description: string;
  parameters: Record<string, unknown>;
  skip_permission?: boolean;
  idempotent?: boolean;
}

export interface IncomingByokProvider {
  type?: "openai" | "azure" | "anthropic" | string;
  wire_api?: "completions" | "responses" | string;
  wireApi?: "completions" | "responses" | string;
  base_url?: string;
  baseUrl?: string;
  api_key?: string;
  apiKey?: string;
  bearer_token?: string;
  bearerToken?: string;
  azure?: {
    api_version?: string;
    apiVersion?: string;
  };
  vision?: boolean;
}

export interface IncomingMcpServerConfig {
  type?: "local" | "stdio" | "http" | "sse" | string;
  command?: string;
  args?: string[];
  url?: string;
  headers?: Record<string, string>;
  env?: Record<string, string>;
  cwd?: string;
  workingDirectory?: string;
  tools?: string[];
  timeout?: number;
}

export interface IncomingCustomAgentConfig {
  name: string;
  display_name?: string;
  description?: string;
  prompt: string;
  tools?: string[] | null;
  skills?: string[];
  mcp_servers?: Record<string, IncomingMcpServerConfig>;
  model?: string;
  infer?: boolean;
}

export interface CompleteParams {
  model?: string;
  system_instruction?: string;
  messages?: IncomingMessage[];
  tools?: IncomingToolSpec[];
  stream?: boolean;
  timeout_ms?: number;
  provider?: IncomingByokProvider | null;
}

export interface CancelParams {
  request_id?: string;
}

export interface HarnessToolsParams {
  model?: string;
  provider?: IncomingByokProvider | null;
}

export interface SessionSendParams {
  session_id?: string;
  thread_id?: string;
  run_id?: string | null;
  correlation_id?: string | null;
  model?: string;
  prompt?: string;
  attachments?: unknown[];
  system_instruction?: string;
  turn_context?: string | null;
  working_directory?: string;
  additional_directories?: string[];
  skill_directories?: string[];
  disabled_skills?: string[];
  permission_mode?: string;
  agent_mode?: string;
  mcp_servers?: Record<string, IncomingMcpServerConfig>;
  custom_tools?: IncomingCustomToolSpec[];
  custom_agents?: IncomingCustomAgentConfig[];
  selected_agent?: string | null;
  provider?: IncomingByokProvider | null;
  timeout_ms?: number;
  idle_timeout_ms?: number;
}

export interface SessionConfigureParams {
  session_id?: string;
  permission_mode?: string;
  agent_mode?: string;
}

export interface SessionCancelParams {
  request_id?: string;
  session_id?: string;
}

export interface SessionDeleteParams {
  session_id?: string;
}

export interface SkillsListParams {
  session_id?: string;
}

export interface SkillsReloadParams {
  session_id?: string;
}

export interface SkillsToggleParams {
  session_id?: string;
  name?: string;
  enabled?: boolean;
}

export interface PermissionRespondParams {
  approval_id?: string;
  approved?: boolean;
  scope?: ApprovalScope | string;
  note?: string;
}

export interface UserInputRespondParams {
  clarification_id?: string;
  answer?: string;
  was_freeform?: boolean;
  dismissed?: boolean;
}

export interface ToolRespondParams {
  invocation_id?: string;
  ok?: boolean;
  result_text?: string;
  error?: string;
}

export interface RpcRequest {
  jsonrpc: "2.0";
  id?: string | number | null;
  method: string;
  params?: Record<string, unknown>;
}

export interface ToolCallOut {
  id: string;
  name: string;
  arguments: Record<string, unknown>;
}

export interface ToolExecutionRecord {
  tool_call_id: string;
  tool_name: string;
  arguments: unknown;
  success: boolean | null;
  result_preview: string | null;
  error: string | null;
}

export interface SessionSendResult {
  session_id: string;
  content: string;
  reasoning_text?: string | null;
  already_committed?: boolean;
  tool_executions: ToolExecutionRecord[];
}

export interface ActiveRequestHandle {
  sessionId?: string;
  aborted: boolean;
  abort: () => Promise<void> | void;
}

export interface TurnContext {
  requestId: string;
  sessionId: string;
  threadId?: string;
  runId?: string;
  correlationId?: string | null;
  lastActivityAt: number;
}

export interface ManagedSessionState {
  sessionId: string;
  permissionMode: SessionPermissionMode;
  agentMode: SessionAgentMode;
  currentTurn: TurnContext | null;
  approvedPathToolCalls: Map<string, ApprovalScope>;
}

export interface ManagedSession {
  session: CopilotSession;
  sessionId: string;
  model: string;
  workingDirectory: string | undefined;
  additionalDirectoriesHash: string;
  skillsConfigHash: string;
  systemInstructionHash: string;
  mcpHash: string;
  toolsHash: string;
  customAgentsHash: string;
  selectedAgent: string | null;
  providerHash: string;
  isByok: boolean;
  lastActivityAt: number;
  state: ManagedSessionState;
}

export interface PendingUserInputEntry {
  clarificationId: string;
  sessionId: string;
  requestId: string;
  resolve: (response: UserInputResponse) => void;
}

export interface PendingToolInvocationEntry {
  invocationId: string;
  sessionId: string;
  requestId: string;
  resolve: (result: ToolResultObject) => void;
}

export interface PendingMaps {
  pendingPermissions: Map<string, PendingPermissionEntry>;
  pendingUserInputs: Map<string, PendingUserInputEntry>;
  pendingToolInvocations: Map<string, PendingToolInvocationEntry>;
}

// ---------------------------------------------------------------------------
// Process-Wide State Maps
// ---------------------------------------------------------------------------

export const activeRequests = new Map<string, ActiveRequestHandle>();
export const activeSessions = new Map<string, ManagedSession>();
export const sessionInitPromises = new Map<string, Promise<ManagedSession>>();
export const pendingPermissions = new Map<string, PendingPermissionEntry>();
export const pendingUserInputs = new Map<string, PendingUserInputEntry>();
export const pendingToolInvocations = new Map<string, PendingToolInvocationEntry>();

// ---------------------------------------------------------------------------
// JSON-RPC Stdout Helpers
// ---------------------------------------------------------------------------

export function writeJsonLine(payload: unknown): void {
  process.stdout.write(JSON.stringify(payload) + "\n");
}

export function sendNotification(
  method: string,
  params: Record<string, unknown>
): void {
  writeJsonLine({ jsonrpc: "2.0", method, params });
}

export function sendResult(
  id: string | number | null | undefined,
  result: unknown
): void {
  if (id === undefined) return;
  writeJsonLine({ jsonrpc: "2.0", id, result });
}

export function sendError(
  id: string | number | null | undefined,
  code: number,
  message: string
): void {
  if (id === undefined) return;
  writeJsonLine({ jsonrpc: "2.0", id, error: { code, message } });
}

export interface DiagnosticLogMeta {
  correlationId?: string | null;
  runId?: string | null;
  sessionId?: string | null;
  requestId?: string | null;
  method?: string | null;
  detail?: string | null;
}

export function logSidecarDiagnostic(
  level: "info" | "warn" | "error",
  event: string,
  meta: DiagnosticLogMeta = {}
): void {
  const parts = ["[copilot-bridge]", `level=${level}`, `event=${event}`];
  if (meta.correlationId) parts.push(`correlation_id=${meta.correlationId}`);
  if (meta.runId) parts.push(`run_id=${meta.runId}`);
  if (meta.sessionId) parts.push(`session_id=${meta.sessionId}`);
  if (meta.requestId) parts.push(`request_id=${meta.requestId}`);
  if (meta.method) parts.push(`method=${meta.method}`);
  if (meta.detail) parts.push(`detail=${JSON.stringify(meta.detail)}`);
  process.stderr.write(`${parts.join(" ")}\n`);
}

export const MAX_APPROVED_PATH_TOOL_CALLS = 256;

export class BoundedMap<K, V> extends Map<K, V> {
  private readonly maxEntries: number;

  constructor(maxEntries: number) {
    super();
    this.maxEntries = Math.max(1, Math.floor(maxEntries));
  }

  override set(key: K, value: V): this {
    if (this.has(key)) {
      this.delete(key);
    }
    super.set(key, value);
    while (this.size > this.maxEntries) {
      const oldestKey = this.keys().next().value;
      if (oldestKey === undefined) break;
      this.delete(oldestKey);
    }
    return this;
  }
}

// ---------------------------------------------------------------------------
// General Helpers (Hashing, Truncation, Mode Normalization, Pending Cleanup)
// ---------------------------------------------------------------------------

export function stableStringify(value: unknown): string {
  if (value === null || typeof value !== "object") {
    return JSON.stringify(value);
  }
  if (Array.isArray(value)) {
    return `[${value.map((item) => stableStringify(item)).join(",")}]`;
  }
  const record = value as Record<string, unknown>;
  const keys = Object.keys(record).sort();
  return `{${keys
    .map((k) => `${JSON.stringify(k)}:${stableStringify(record[k])}`)
    .join(",")}}`;
}

export function sha256(input: string): string {
  return crypto.createHash("sha256").update(input).digest("hex");
}

export function truncatePreview(
  text: string | undefined | null,
  maxLen = 1200
): string | null {
  if (!text) return null;
  const trimmed = text.trim();
  if (!trimmed) return null;
  if (trimmed.length <= maxLen) return trimmed;
  return `${trimmed.slice(0, maxLen)}…`;
}

export function normalizeAgentMode(mode?: string): SessionAgentMode {
  switch (mode?.trim().toLowerCase()) {
    case "plan":
      return "plan";
    case "autopilot":
      return "autopilot";
    case "interactive":
    default:
      return "interactive";
  }
}

export function hasPendingHumanGateForRequest(
  requestId: string,
  maps: Pick<PendingMaps, "pendingPermissions" | "pendingUserInputs"> = {
    pendingPermissions,
    pendingUserInputs,
  }
): boolean {
  if (!requestId) return false;
  for (const entry of maps.pendingPermissions.values()) {
    if (entry.requestId === requestId) {
      return true;
    }
  }
  for (const entry of maps.pendingUserInputs.values()) {
    if (entry.requestId === requestId) {
      return true;
    }
  }
  return false;
}

export function cancelPendingForTarget(
  filter: {
    sessionId?: string;
    requestId?: string;
    all?: boolean;
  },
  maps: PendingMaps = {
    pendingPermissions,
    pendingUserInputs,
    pendingToolInvocations,
  }
): void {
  for (const [approvalId, entry] of maps.pendingPermissions.entries()) {
    const matches =
      filter.all ||
      (filter.requestId && entry.requestId === filter.requestId) ||
      (filter.sessionId && entry.sessionId === filter.sessionId);
    if (matches) {
      maps.pendingPermissions.delete(approvalId);
      entry.resolve({
        kind: "reject",
        feedback: "Session canceled",
      });
    }
  }

  for (const [clarificationId, entry] of maps.pendingUserInputs.entries()) {
    const matches =
      filter.all ||
      (filter.requestId && entry.requestId === filter.requestId) ||
      (filter.sessionId && entry.sessionId === filter.sessionId);
    if (matches) {
      maps.pendingUserInputs.delete(clarificationId);
      entry.resolve({
        answer: "Session canceled by user.",
        wasFreeform: true,
      });
    }
  }

  for (const [invocationId, entry] of maps.pendingToolInvocations.entries()) {
    const matches =
      filter.all ||
      (filter.requestId && entry.requestId === filter.requestId) ||
      (filter.sessionId && entry.sessionId === filter.sessionId);
    if (matches) {
      maps.pendingToolInvocations.delete(invocationId);
      entry.resolve({
        textResultForLlm: "Tool call canceled by Jarvis host.",
        resultType: "rejected",
        error: "Session canceled",
      });
    }
  }
}
