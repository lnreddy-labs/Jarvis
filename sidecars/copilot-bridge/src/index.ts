import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import * as readline from "node:readline";
import type {
  AssistantMessageDeltaEvent,
  AssistantMessageEvent,
  AssistantReasoningDeltaEvent,
  AssistantReasoningEvent,
  AssistantUsageEvent,
  CopilotClient,
  CopilotClientOptions,
  CopilotSession,
  CustomAgentConfig,
  MCPHTTPServerConfig,
  MCPServerConfig,
  MCPStdioServerConfig,
  MessageOptions,
  PermissionHandler,
  PermissionRequest,
  PermissionRequestResult,
  ProviderConfig,
  ResumeSessionConfig,
  SessionConfig,
  SessionConfigBase,
  SubagentCompletedEvent,
  SubagentConfiguredEvent,
  SubagentFailedEvent,
  SubagentSelectedEvent,
  SubagentStartedEvent,
  Tool,
  ToolExecutionCompleteEvent,
  ToolExecutionStartEvent,
  ToolInvocation,
  ToolResultObject,
  UsageInfoEvent,
} from "@github/copilot-sdk";

type UserInputHandler = NonNullable<SessionConfigBase["onUserInputRequest"]>;
type UserInputRequest = Parameters<UserInputHandler>[0];
type UserInputResponse = Awaited<ReturnType<UserInputHandler>>;
type PermissionHandlerInvocation = Parameters<PermissionHandler>[1];
type NativePermissionMode = NonNullable<SessionConfigBase["permissionMode"]>; // "manual" | "assisted" | "allow-all"
type NativeAgentMode = "interactive" | "plan" | "autopilot";

// ---------------------------------------------------------------------------
// JSON-RPC Wire Types
// ---------------------------------------------------------------------------

interface IncomingMessage {
  role: string;
  content: string;
  images?: string[];
  name?: string | null;
  tool_call_id?: string | null;
}

interface IncomingToolSpec {
  name: string;
  description: string;
  parameters: Record<string, unknown>;
}

interface IncomingCustomToolSpec {
  name: string;
  title?: string;
  description: string;
  parameters: Record<string, unknown>;
  skip_permission?: boolean;
  idempotent?: boolean;
}

interface IncomingByokProvider {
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
}

interface IncomingMcpServerConfig {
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

interface IncomingCustomAgentConfig {
  name: string;
  display_name?: string;
  description?: string;
  prompt: string;
  tools?: string[] | null;
  mcp_servers?: Record<string, IncomingMcpServerConfig>;
  model?: string;
  infer?: boolean;
}

type SessionPermissionMode = NativePermissionMode;
type SessionAgentMode = NativeAgentMode;
type ApprovalScope = "once" | "session";

interface CompleteParams {
  model?: string;
  system_instruction?: string;
  messages?: IncomingMessage[];
  tools?: IncomingToolSpec[];
  stream?: boolean;
  timeout_ms?: number;
  provider?: IncomingByokProvider | null;
}

interface CancelParams {
  request_id?: string;
}

interface HarnessToolsParams {
  model?: string;
  provider?: IncomingByokProvider | null;
}

interface SessionSendParams {
  session_id?: string;
  thread_id?: string;
  run_id?: string;
  model?: string;
  prompt?: string;
  attachments?: unknown[];
  system_instruction?: string;
  working_directory?: string;
  additional_directories?: string[];
  permission_mode?: string;
  agent_mode?: string;
  mcp_servers?: Record<string, IncomingMcpServerConfig>;
  custom_tools?: IncomingCustomToolSpec[];
  custom_agents?: IncomingCustomAgentConfig[];
  selected_agent?: string | null;
  provider?: IncomingByokProvider | null;
  timeout_ms?: number;
}

interface SessionConfigureParams {
  session_id?: string;
  permission_mode?: string;
  agent_mode?: string;
}

interface SessionCancelParams {
  request_id?: string;
  session_id?: string;
}

interface SessionDeleteParams {
  session_id?: string;
}

interface PermissionRespondParams {
  approval_id?: string;
  approved?: boolean;
  scope?: ApprovalScope | string;
  note?: string;
}

interface UserInputRespondParams {
  clarification_id?: string;
  answer?: string;
  was_freeform?: boolean;
  dismissed?: boolean;
}

interface ToolRespondParams {
  invocation_id?: string;
  ok?: boolean;
  result_text?: string;
  error?: string;
}

interface RpcRequest {
  jsonrpc: "2.0";
  id?: string | number | null;
  method: string;
  params?: Record<string, unknown>;
}

interface ToolCallOut {
  id: string;
  name: string;
  arguments: Record<string, unknown>;
}

interface ToolExecutionRecord {
  tool_call_id: string;
  tool_name: string;
  arguments: unknown;
  success: boolean | null;
  result_preview: string | null;
  error: string | null;
}

interface SessionSendResult {
  session_id: string;
  content: string;
  reasoning_text?: string | null;
  already_committed?: boolean;
  tool_executions: ToolExecutionRecord[];
}

interface ActiveRequestHandle {
  sessionId?: string;
  aborted: boolean;
  abort: () => Promise<void> | void;
}

interface TurnContext {
  requestId: string;
  sessionId: string;
  threadId?: string;
  runId?: string;
}

interface ManagedSessionState {
  sessionId: string;
  permissionMode: SessionPermissionMode;
  agentMode: SessionAgentMode;
  currentTurn: TurnContext | null;
  approvedPathToolCalls: Map<string, ApprovalScope>;
}

interface ManagedSession {
  session: CopilotSession;
  sessionId: string;
  model: string;
  workingDirectory: string | undefined;
  additionalDirectoriesHash: string;
  mcpHash: string;
  toolsHash: string;
  customAgentsHash: string;
  selectedAgent: string | null;
  providerHash: string;
  isByok: boolean;
  state: ManagedSessionState;
}

interface PendingPermissionEntry {
  approvalId: string;
  sessionId: string;
  requestId: string;
  request: PermissionRequest;
  promptRequest?: PermissionHandlerInvocation["promptRequest"];
  resolve: (result: PermissionRequestResult) => void;
}

interface PendingUserInputEntry {
  clarificationId: string;
  sessionId: string;
  requestId: string;
  resolve: (response: UserInputResponse) => void;
}

interface PendingToolInvocationEntry {
  invocationId: string;
  sessionId: string;
  requestId: string;
  resolve: (result: ToolResultObject) => void;
}

// ---------------------------------------------------------------------------
// Process-Wide State Maps
// ---------------------------------------------------------------------------

const activeRequests = new Map<string, ActiveRequestHandle>();
const activeSessions = new Map<string, ManagedSession>();
const pendingPermissions = new Map<string, PendingPermissionEntry>();
const pendingUserInputs = new Map<string, PendingUserInputEntry>();
const pendingToolInvocations = new Map<string, PendingToolInvocationEntry>();

const MOCK_BUILTIN_TOOLS: Array<{ name: string; description: string }> = [
  { name: "powershell", description: "Execute PowerShell commands in the workspace" },
  { name: "view", description: "Read files and directory listings" },
  { name: "create", description: "Create new files in the workspace" },
  { name: "edit", description: "Apply targeted edits to existing files" },
  { name: "glob", description: "Find files matching glob patterns" },
  { name: "grep", description: "Search file contents with regex" },
  { name: "web_fetch", description: "Fetch content from web URLs" },
  { name: "task", description: "Delegate parallel subtasks to subagents" },
  { name: "skill", description: "Load and run workspace skills" },
  { name: "ask_user", description: "Request interactive clarification from the user" },
];

// ---------------------------------------------------------------------------
// JSON-RPC Stdout Helpers
// ---------------------------------------------------------------------------

function writeJsonLine(payload: unknown): void {
  process.stdout.write(JSON.stringify(payload) + "\n");
}

function sendNotification(method: string, params: Record<string, unknown>): void {
  writeJsonLine({ jsonrpc: "2.0", method, params });
}

function sendResult(id: string | number | null | undefined, result: unknown): void {
  if (id === undefined) return;
  writeJsonLine({ jsonrpc: "2.0", id, result });
}

function sendError(
  id: string | number | null | undefined,
  code: number,
  message: string
): void {
  if (id === undefined) return;
  writeJsonLine({ jsonrpc: "2.0", id, error: { code, message } });
}

// ---------------------------------------------------------------------------
// General Helpers (Hashing, Truncation, Pending Cleanup)
// ---------------------------------------------------------------------------

function stableStringify(value: unknown): string {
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

function sha256(input: string): string {
  return crypto.createHash("sha256").update(input).digest("hex");
}

function truncatePreview(text: string | undefined | null, maxLen = 1200): string | null {
  if (!text) return null;
  const trimmed = text.trim();
  if (!trimmed) return null;
  if (trimmed.length <= maxLen) return trimmed;
  return `${trimmed.slice(0, maxLen)}…`;
}

function normalizeReasoningKey(text: string): string {
  return text.replace(/\r\n/g, "\n").replace(/\s+/g, " ").trim();
}

function splitGluedBoldHeadings(text: string): string {
  // OpenAI Responses / Copilot reasoning summaries use standalone **Heading** lines.
  // When two reasoning passes or duplicate summaries get concatenated without a newline
  // (e.g. `...posts.**Checking tool status and updates**\n\n...`), separate them cleanly
  // so paragraph/section deduplication and markdown rendering treat them as distinct blocks.
  return text.replace(
    /([^\s*\n])(\*\*[^*\n]{3,120}\*\*)(?=\s*\n|\s*$)/g,
    "$1\n\n$2"
  );
}

function isBoldHeadingParagraph(para: string): boolean {
  const t = para.trim();
  return /^\*\*[^*\n]{2,140}\*\*$/.test(t);
}

function dedupeRepeatedReasoning(text: string): string {
  let current = splitGluedBoldHeadings(text.replace(/\r\n/g, "\n")).trim();
  if (!current) return "";

  // Pass 1: exact or whitespace-separated full-string halving (A+A, A\nA, A\n\nA)
  for (let pass = 0; pass < 4; pass++) {
    if (current.length < 24) break;

    if (current.length % 2 === 0) {
      const half = current.length / 2;
      if (current.slice(0, half) === current.slice(half)) {
        current = current.slice(0, half).trim();
        continue;
      }
    }

    const mid = Math.floor(current.length / 2);
    if (/\s/.test(current[mid])) {
      let wsStart = mid;
      while (wsStart > 0 && /\s/.test(current[wsStart - 1])) {
        wsStart--;
      }
      let wsEnd = mid + 1;
      while (wsEnd < current.length && /\s/.test(current[wsEnd])) {
        wsEnd++;
      }
      if (
        wsStart >= 12 &&
        normalizeReasoningKey(current.slice(0, wsStart)) ===
          normalizeReasoningKey(current.slice(wsEnd))
      ) {
        current = current.slice(0, wsStart).trim();
        continue;
      }
    }

    break;
  }

  // Pass 2: split into paragraphs, collapse repeated consecutive multi-paragraph runs
  // (e.g. [P1, P2, P1, P2] -> [P1, P2] for period 1..6), then group into logical thought
  // sections (**Heading** + body) and drop duplicate sections.
  const rawParagraphs = current
    .split(/\n\n+/)
    .map((p) => p.trim())
    .filter((p) => p.length > 0);

  if (rawParagraphs.length <= 1) {
    return rawParagraphs[0] ?? "";
  }

  let paras = rawParagraphs;
  let changed = true;
  let guard = 0;
  while (changed && guard < 8) {
    changed = false;
    guard++;
    for (let period = 1; period <= Math.min(6, Math.floor(paras.length / 2)); period++) {
      const next: string[] = [];
      let i = 0;
      while (i < paras.length) {
        if (next.length >= period && i + period <= paras.length) {
          let matches = true;
          for (let k = 0; k < period; k++) {
            if (
              normalizeReasoningKey(next[next.length - period + k]) !==
              normalizeReasoningKey(paras[i + k])
            ) {
              matches = false;
              break;
            }
          }
          if (matches) {
            i += period;
            changed = true;
            continue;
          }
        }
        next.push(paras[i]);
        i++;
      }
      paras = next;
    }
  }

  // Group into logical sections (**Bold Heading** starts a new section) and drop duplicates.
  const sections: string[] = [];
  let buf: string[] = [];
  for (const para of paras) {
    if (isBoldHeadingParagraph(para) && buf.length > 0) {
      sections.push(buf.join("\n\n"));
      buf = [para];
    } else {
      buf.push(para);
    }
  }
  if (buf.length > 0) {
    sections.push(buf.join("\n\n"));
  }

  const seenSections = new Set<string>();
  const uniqueSections: string[] = [];
  for (const sec of sections) {
    const key = normalizeReasoningKey(sec);
    if (!key || seenSections.has(key)) continue;
    seenSections.add(key);
    uniqueSections.push(sec);
  }

  return uniqueSections.join("\n\n").trim();
}

function splitReasoningSections(text: string): string[] {
  const cleaned = dedupeRepeatedReasoning(text);
  if (!cleaned) return [];
  const paras = cleaned
    .split(/\n\n+/)
    .map((p) => p.trim())
    .filter((p) => p.length > 0);
  const sections: string[] = [];
  let buf: string[] = [];
  for (const para of paras) {
    if (isBoldHeadingParagraph(para) && buf.length > 0) {
      sections.push(buf.join("\n\n"));
      buf = [para];
    } else {
      buf.push(para);
    }
  }
  if (buf.length > 0) {
    sections.push(buf.join("\n\n"));
  }
  return sections;
}

function stripCommittedReasoningSections(
  text: string,
  committedKeys: Set<string>
): string {
  if (!text.trim()) return "";
  if (committedKeys.size === 0) return dedupeRepeatedReasoning(text);
  const sections = splitReasoningSections(text);
  const remaining = sections.filter((sec) => {
    const key = normalizeReasoningKey(sec);
    return key.length > 0 && !committedKeys.has(key);
  });
  return remaining.join("\n\n").trim();
}

function recordCommittedReasoningSections(
  text: string,
  committedKeys: Set<string>
): void {
  for (const sec of splitReasoningSections(text)) {
    const key = normalizeReasoningKey(sec);
    if (key) {
      committedKeys.add(key);
    }
  }
}

function normalizePermissionMode(mode?: string): SessionPermissionMode {
  switch (mode?.trim().toLowerCase()) {
    case "allow-all":
    case "allow_all":
    case "autopilot":
    case "auto":
      return "allow-all";
    case "assisted":
      return "assisted";
    case "manual":
    case "ask":
    default:
      return "manual";
  }
}

function normalizeAgentMode(mode?: string): SessionAgentMode {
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

function normalizeApprovalScope(scope?: string): ApprovalScope {
  const s = scope?.trim().toLowerCase();
  if (s === "session" || s === "agent_tool" || s === "approve-for-session") {
    return "session";
  }
  return "once";
}

function buildSessionApprovalDecision(
  request: PermissionRequest,
  promptRequest?: PermissionHandlerInvocation["promptRequest"]
): PermissionRequestResult {
  // For path prompts (outside-workspace directory access), SDK spec omits `approval`
  if (promptRequest && (promptRequest as { kind?: string }).kind === "path") {
    return { kind: "approve-for-session" };
  }

  switch (request.kind) {
    case "write":
      return { kind: "approve-for-session", approval: { kind: "write" } };
    case "read":
      return { kind: "approve-for-session", approval: { kind: "read" } };
    case "url": {
      const rawUrl = (request as { url?: string }).url;
      if (rawUrl) {
        try {
          const domain = new URL(rawUrl).hostname;
          if (domain) {
            return { kind: "approve-for-session", domain };
          }
        } catch {
          // fall through to approve-once
        }
      }
      return { kind: "approve-once", approvedInteractively: true };
    }
    case "mcp": {
      const serverName = (request as { serverName?: string }).serverName;
      const toolName = (request as { toolName?: string }).toolName ?? null;
      if (serverName) {
        return {
          kind: "approve-for-session",
          approval: { kind: "mcp", serverName, toolName },
        };
      }
      return { kind: "approve-once", approvedInteractively: true };
    }
    case "custom-tool": {
      const toolName = (request as { toolName?: string }).toolName;
      if (toolName) {
        return {
          kind: "approve-for-session",
          approval: { kind: "custom-tool", toolName },
        };
      }
      return { kind: "approve-once", approvedInteractively: true };
    }
    case "shell": {
      const cmds = (request as { commands?: Array<{ identifier?: string }> }).commands;
      const identifiers = Array.isArray(cmds)
        ? cmds
            .map((c) => c?.identifier?.trim())
            .filter((v): v is string => Boolean(v))
        : [];
      if (identifiers.length > 0) {
        return {
          kind: "approve-for-session",
          approval: {
            kind: "commands",
            commandIdentifiers: Array.from(new Set(identifiers)),
          },
        };
      }
      return { kind: "approve-once", approvedInteractively: true };
    }
    default:
      return { kind: "approve-once", approvedInteractively: true };
  }
}

function cancelPendingForTarget(filter: {
  sessionId?: string;
  requestId?: string;
  all?: boolean;
}): void {
  for (const [approvalId, entry] of pendingPermissions.entries()) {
    const matches =
      filter.all ||
      (filter.requestId && entry.requestId === filter.requestId) ||
      (filter.sessionId && entry.sessionId === filter.sessionId);
    if (matches) {
      pendingPermissions.delete(approvalId);
      entry.resolve({
        kind: "reject",
        feedback: "Session canceled",
      });
    }
  }

  for (const [clarificationId, entry] of pendingUserInputs.entries()) {
    const matches =
      filter.all ||
      (filter.requestId && entry.requestId === filter.requestId) ||
      (filter.sessionId && entry.sessionId === filter.sessionId);
    if (matches) {
      pendingUserInputs.delete(clarificationId);
      entry.resolve({
        answer: "Session canceled by user.",
        wasFreeform: true,
      });
    }
  }

  for (const [invocationId, entry] of pendingToolInvocations.entries()) {
    const matches =
      filter.all ||
      (filter.requestId && entry.requestId === filter.requestId) ||
      (filter.sessionId && entry.sessionId === filter.sessionId);
    if (matches) {
      pendingToolInvocations.delete(invocationId);
      entry.resolve({
        textResultForLlm: "Tool call canceled by Jarvis host.",
        resultType: "rejected",
        error: "Session canceled",
      });
    }
  }
}

// ---------------------------------------------------------------------------
// BYOK Provider Resolution (e.g., Gemini OpenAI-Compatible Endpoint)
// ---------------------------------------------------------------------------

function resolveByokProvider(
  param?: IncomingByokProvider | null
): ProviderConfig | undefined {
  // Explicit `null` means the caller selected native GitHub Copilot mode — do not fall back to env vars.
  if (param === null) {
    return undefined;
  }

  const baseUrl = (
    param?.baseUrl ??
    param?.base_url ??
    process.env.JARVIS_COPILOT_BYOK_BASE_URL ??
    ""
  ).trim();

  if (!baseUrl) {
    return undefined;
  }

  const rawType = (
    param?.type ??
    process.env.JARVIS_COPILOT_BYOK_TYPE ??
    "openai"
  )
    .trim()
    .toLowerCase();
  const type: "openai" | "azure" | "anthropic" =
    rawType === "azure" || rawType === "anthropic" ? rawType : "openai";

  const rawWireApi = (
    param?.wireApi ??
    param?.wire_api ??
    process.env.JARVIS_COPILOT_BYOK_WIRE_API ??
    "completions"
  )
    .trim()
    .toLowerCase();
  const wireApi: "completions" | "responses" =
    rawWireApi === "responses" ? "responses" : "completions";

  const envKeyName = process.env.JARVIS_COPILOT_BYOK_API_KEY_ENV?.trim();
  const apiKey = (
    param?.apiKey ??
    param?.api_key ??
    process.env.JARVIS_COPILOT_BYOK_API_KEY ??
    (envKeyName ? process.env[envKeyName] : undefined) ??
    ""
  ).trim();

  const bearerToken = (
    param?.bearerToken ??
    param?.bearer_token ??
    process.env.JARVIS_COPILOT_BYOK_BEARER_TOKEN ??
    ""
  ).trim();

  const config: ProviderConfig = {
    type,
    baseUrl,
  };

  if (type === "openai" || type === "azure") {
    config.wireApi = wireApi;
  }

  if (bearerToken) {
    config.bearerToken = bearerToken;
  } else if (apiKey) {
    config.apiKey = apiKey;
  }

  if (type === "azure") {
    const apiVersion = (
      param?.azure?.apiVersion ??
      param?.azure?.api_version ??
      process.env.JARVIS_COPILOT_BYOK_AZURE_API_VERSION ??
      ""
    ).trim();
    if (apiVersion) {
      config.azure = { apiVersion };
    }
  }

  return config;
}

// ---------------------------------------------------------------------------
// MCP Server Normalization
// ---------------------------------------------------------------------------

function normalizeMcpServers(
  incoming?: Record<string, IncomingMcpServerConfig>
): Record<string, MCPServerConfig> | undefined {
  if (!incoming || typeof incoming !== "object") {
    return undefined;
  }

  const out: Record<string, MCPServerConfig> = {};

  for (const [rawName, cfg] of Object.entries(incoming)) {
    const name = rawName.trim();
    if (!name || !cfg || typeof cfg !== "object") continue;

    const rawType = (cfg.type ?? "").trim().toLowerCase();
    const tools = Array.isArray(cfg.tools) ? cfg.tools.map(String) : ["*"];
    const timeout =
      typeof cfg.timeout === "number" && cfg.timeout > 0 ? cfg.timeout : undefined;

    const isHttpLike =
      rawType === "http" ||
      rawType === "sse" ||
      (!cfg.command?.trim() && Boolean(cfg.url?.trim()));

    if (isHttpLike) {
      const url = cfg.url?.trim();
      if (!url) continue;
      const httpCfg: MCPHTTPServerConfig = {
        type: rawType === "sse" ? "sse" : "http",
        url,
        tools,
      };
      if (cfg.headers && typeof cfg.headers === "object") {
        httpCfg.headers = cfg.headers;
      }
      if (timeout !== undefined) {
        httpCfg.timeout = timeout;
      }
      out[name] = httpCfg;
    } else {
      const command = cfg.command?.trim();
      if (!command) continue;
      const stdioCfg: MCPStdioServerConfig = {
        type: rawType === "local" ? "local" : "stdio",
        command,
        tools,
      };
      if (Array.isArray(cfg.args)) {
        stdioCfg.args = cfg.args.map(String);
      }
      if (cfg.env && typeof cfg.env === "object") {
        stdioCfg.env = cfg.env;
      }
      const cwd = (cfg.cwd ?? cfg.workingDirectory)?.trim();
      if (cwd) {
        stdioCfg.workingDirectory = cwd;
      }
      if (timeout !== undefined) {
        stdioCfg.timeout = timeout;
      }
      out[name] = stdioCfg;
    }
  }

  return Object.keys(out).length > 0 ? out : undefined;
}

function normalizeCustomAgents(
  raw?: IncomingCustomAgentConfig[]
): CustomAgentConfig[] | undefined {
  if (!Array.isArray(raw) || raw.length === 0) {
    return undefined;
  }

  const out: CustomAgentConfig[] = [];
  for (const item of raw) {
    if (!item || typeof item !== "object") continue;
    const name = typeof item.name === "string" ? item.name.trim() : "";
    const prompt = typeof item.prompt === "string" ? item.prompt.trim() : "";
    if (!name || !prompt) continue;

    const cfg: CustomAgentConfig = {
      name,
      prompt,
    };

    const displayName =
      typeof item.display_name === "string" ? item.display_name.trim() : "";
    if (displayName) {
      cfg.displayName = displayName;
    }

    const description =
      typeof item.description === "string" ? item.description.trim() : "";
    if (description) {
      cfg.description = description;
    }

    if (item.tools === null) {
      cfg.tools = null;
    } else if (Array.isArray(item.tools)) {
      cfg.tools = item.tools
        .map((t) => String(t).trim())
        .filter((t) => t.length > 0);
    }

    const mcpServers = normalizeMcpServers(item.mcp_servers);
    if (mcpServers) {
      cfg.mcpServers = mcpServers;
    }

    const model = typeof item.model === "string" ? item.model.trim() : "";
    if (model) {
      cfg.model = model;
    }

    if (typeof item.infer === "boolean") {
      cfg.infer = item.infer;
    }

    out.push(cfg);
  }

  return out.length > 0 ? out : undefined;
}

// ---------------------------------------------------------------------------
// Persistent Shared CopilotClient (supports parallel sessions & A2A fan-out)
// ---------------------------------------------------------------------------

type ClientAuthMode = "byok" | "github";

// eslint-disable-next-line @typescript-eslint/no-explicit-any
let sharedSdkModule: any | null = null;
let sharedClient: CopilotClient | null = null;
let sharedClientMode: ClientAuthMode | null = null;
let clientStartPromise: Promise<CopilotClient> | null = null;

// eslint-disable-next-line @typescript-eslint/no-explicit-any
async function getCopilotSdk(): Promise<any> {
  if (sharedSdkModule) return sharedSdkModule;
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  const sdk: any = await import("@github/copilot-sdk");
  sharedSdkModule = sdk;
  return sdk;
}

function buildClientLogLevel(): NonNullable<CopilotClientOptions["logLevel"]> {
  const raw = (process.env.JARVIS_COPILOT_LOG_LEVEL ?? "error").trim().toLowerCase();
  if (
    raw === "none" ||
    raw === "error" ||
    raw === "warning" ||
    raw === "info" ||
    raw === "debug" ||
    raw === "all"
  ) {
    return raw;
  }
  return "error";
}

async function disconnectAllManagedSessions(): Promise<void> {
  cancelPendingForTarget({ all: true });
  const sessions = Array.from(activeSessions.values());
  activeSessions.clear();
  for (const managed of sessions) {
    try {
      await managed.session.disconnect();
    } catch {
      // ignore disconnect race
    }
  }
}

function resolveGithubToken(): string | undefined {
  const raw = process.env.GITHUB_TOKEN?.trim();
  if (!raw) return undefined;
  const lower = raw.toLowerCase();
  if (
    lower === "ghp_your_token_here" ||
    lower.includes("your_token_here") ||
    lower.includes("replace_me")
  ) {
    return undefined;
  }
  return raw;
}

// eslint-disable-next-line @typescript-eslint/no-explicit-any
async function getSharedClient(isByok: boolean): Promise<{ sdk: any; client: CopilotClient }> {
  const sdk = await getCopilotSdk();
  const desiredMode: ClientAuthMode = isByok ? "byok" : "github";

  if (sharedClient && sharedClientMode === desiredMode) {
    return { sdk, client: sharedClient };
  }

  // If switching between BYOK and GitHub Copilot modes, close active sessions and stop old client cleanly
  if (sharedClient && sharedClientMode !== desiredMode) {
    await disconnectAllManagedSessions();
    const oldClient = sharedClient;
    sharedClient = null;
    sharedClientMode = null;
    clientStartPromise = null;
    try {
      await oldClient.stop();
    } catch {
      // ignore stop race when switching auth mode
    }
  }

  if (!clientStartPromise) {
    sharedClientMode = desiredMode;
    clientStartPromise = (async () => {
      const CopilotClientCtor = sdk.CopilotClient ?? sdk.default?.CopilotClient;
      if (!CopilotClientCtor) {
        throw new Error(
          "Could not find CopilotClient export in @github/copilot-sdk. Verify package version or set JARVIS_COPILOT_MOCK=1."
        );
      }
      const clientOpts: CopilotClientOptions = {
        logLevel: buildClientLogLevel(),
      };
      const cliOverride = process.env.JARVIS_COPILOT_CLI_PATH?.trim();
      if (cliOverride && fs.existsSync(cliOverride)) {
        clientOpts.connection = { kind: "stdio", path: cliOverride };
      }
      if (isByok) {
        // In BYOK mode, Copilot runtime does not need GitHub authentication;
        // disabling logged-in user auth ignores ambient GITHUB_TOKEN/GH_TOKEN env vars.
        clientOpts.useLoggedInUser = false;
      } else {
        const ghToken = resolveGithubToken();
        if (ghToken) {
          clientOpts.gitHubToken = ghToken;
        }
      }
      const client: CopilotClient = new CopilotClientCtor(clientOpts);
      await client.start();
      sharedClient = client;
      return client;
    })().catch((err) => {
      clientStartPromise = null;
      sharedClient = null;
      sharedClientMode = null;
      throw err;
    });
  }

  const client = await clientStartPromise;
  return { sdk, client };
}

// ---------------------------------------------------------------------------
// Attachment Materialization (durable disk paths + ephemeral data URL fallback)
// ---------------------------------------------------------------------------

type SdkMessageAttachment =
  | { type: "file"; path: string; displayName: string }
  | { type: "directory"; path: string; displayName: string };

interface MaterializedAttachments {
  dir: string | null;
  files: SdkMessageAttachment[];
  cleanup: () => void;
}

interface IncomingAttachmentObject {
  kind?: unknown;
  type?: unknown;
  path?: unknown;
  display_name?: unknown;
  displayName?: unknown;
  name?: unknown;
  label?: unknown;
  mime_type?: unknown;
  mimeType?: unknown;
  data_url?: unknown;
  dataUrl?: unknown;
}

function extensionForMime(mime: string): string {
  const lower = mime.toLowerCase();
  if (lower.includes("jpeg") || lower.includes("jpg")) return "jpg";
  if (lower.includes("webp")) return "webp";
  if (lower.includes("gif")) return "gif";
  if (lower.includes("png")) return "png";
  if (lower.includes("pdf")) return "pdf";
  if (lower.includes("json")) return "json";
  if (lower.includes("csv")) return "csv";
  if (lower.includes("markdown")) return "md";
  if (lower.startsWith("text/")) return "txt";
  return "bin";
}

function sanitizeAttachmentFileName(raw: string, fallback: string): string {
  const base = path.basename(raw.trim()).replace(/[^a-zA-Z0-9._-]/g, "_");
  return base && base !== "." && base !== ".." ? base : fallback;
}

function materializeAttachments(rawInputs: unknown[]): MaterializedAttachments {
  if (!Array.isArray(rawInputs) || rawInputs.length === 0) {
    return { dir: null, files: [], cleanup: () => {} };
  }

  // Keep prompt attachments bounded
  const selected = rawInputs.slice(-20);
  const files: SdkMessageAttachment[] = [];
  let tempDir: string | null = null;
  let tempCounter = 0;

  const ensureTempDir = (): string => {
    if (!tempDir) {
      tempDir = fs.mkdtempSync(path.join(os.tmpdir(), "jarvis-copilot-attach-"));
    }
    return tempDir;
  };

  const materializeDataUrl = (dataUrl: string, displayNameHint?: string): void => {
    const match = /^data:([a-zA-Z0-9.+/-]+)(?:;[^,]*)?;base64,(.+)$/.exec(dataUrl.trim());
    if (!match) return;
    const mime = match[1].toLowerCase();
    const ext = extensionForMime(mime);
    tempCounter += 1;
    const fallbackName = mime.startsWith("image/")
      ? `screenshot-${tempCounter}.${ext}`
      : `attachment-${tempCounter}.${ext}`;
    const filename = displayNameHint
      ? sanitizeAttachmentFileName(displayNameHint, fallbackName)
      : fallbackName;
    const dir = ensureTempDir();
    const diskName = `${tempCounter}-${filename}`;
    const filePath = path.join(dir, diskName);
    try {
      fs.writeFileSync(filePath, Buffer.from(match[2], "base64"));
      files.push({
        type: "file",
        path: filePath,
        displayName: displayNameHint?.trim() || filename,
      });
    } catch {
      // ignore malformed base64 attachment
    }
  };

  for (const item of selected) {
    if (typeof item === "string") {
      const trimmed = item.trim();
      if (trimmed.startsWith("data:")) {
        materializeDataUrl(trimmed);
      } else if (trimmed && fs.existsSync(trimmed)) {
        try {
          const stat = fs.statSync(trimmed);
          const displayName = path.basename(trimmed) || trimmed;
          files.push({
            type: stat.isDirectory() ? "directory" : "file",
            path: trimmed,
            displayName,
          });
        } catch {
          // ignore unreadable path
        }
      }
      continue;
    }

    if (!item || typeof item !== "object") {
      continue;
    }

    const obj = item as IncomingAttachmentObject;
    const rawKind = String(obj.kind ?? obj.type ?? "")
      .trim()
      .toLowerCase();
    const rawPath = typeof obj.path === "string" ? obj.path.trim() : "";
    const displayNameHint =
      [obj.display_name, obj.displayName, obj.name, obj.label].find(
        (v): v is string => typeof v === "string" && v.trim().length > 0
      )?.trim() ?? undefined;

    if (rawPath && fs.existsSync(rawPath)) {
      try {
        const stat = fs.statSync(rawPath);
        const isDir = rawKind === "directory" || stat.isDirectory();
        files.push({
          type: isDir ? "directory" : "file",
          path: rawPath,
          displayName: displayNameHint || path.basename(rawPath) || rawPath,
        });
        continue;
      } catch {
        // fall through to dataUrl fallback if available
      }
    }

    const dataUrl =
      typeof obj.data_url === "string"
        ? obj.data_url
        : typeof obj.dataUrl === "string"
          ? obj.dataUrl
          : "";
    if (dataUrl.trim().startsWith("data:")) {
      materializeDataUrl(dataUrl, displayNameHint);
    }
  }

  return {
    dir: tempDir,
    files,
    cleanup: () => {
      if (!tempDir) return;
      try {
        fs.rmSync(tempDir, { recursive: true, force: true });
      } catch {
        // best-effort temp cleanup (never deletes durable disk attachments)
      }
    },
  };
}

function materializeImages(messages: IncomingMessage[]): MaterializedAttachments {
  const rawImages: string[] = [];
  for (const m of messages) {
    if (Array.isArray(m.images)) {
      for (const img of m.images) {
        if (typeof img === "string" && img.startsWith("data:image/")) {
          rawImages.push(img);
        }
      }
    }
  }
  return materializeAttachments(rawImages);
}

// ---------------------------------------------------------------------------
// Permission Metadata Derivation Helpers
// ---------------------------------------------------------------------------

function deriveToolName(request: PermissionRequest): string {
  switch (request.kind) {
    case "shell":
      return process.platform === "win32" ? "powershell" : "bash";
    case "write":
      return "edit";
    case "read":
      return "view";
    case "url":
      return "web_fetch";
    case "mcp":
      return request.serverName
        ? `${request.serverName}/${request.toolName}`
        : request.toolName || "mcp";
    case "custom-tool":
      return request.toolName || "custom_tool";
    case "hook":
      return request.toolName || "hook";
    case "memory":
      return request.action === "vote" ? "vote_memory" : "store_memory";
    case "workflow":
      return "workflow";
    case "extension-management":
      return `extension:${request.operation}`;
    default:
      return String((request as { kind?: unknown }).kind ?? "tool");
  }
}

function derivePermissionReason(
  request: PermissionRequest,
  invocation?: PermissionHandlerInvocation
): string {
  let base: string;
  switch (request.kind) {
    case "shell":
      base =
        request.intention?.trim() ||
        (request.fullCommandText
          ? `Run shell command: ${request.fullCommandText}`
          : "Execute shell command");
      break;
    case "write":
      base =
        request.intention?.trim() ||
        (request.fileName ? `Modify file: ${request.fileName}` : "Write to file");
      break;
    case "read":
      base =
        request.intention?.trim() ||
        (request.path ? `Read path: ${request.path}` : "Read file or directory");
      break;
    case "url":
      base =
        request.intention?.trim() ||
        (request.url ? `Fetch URL: ${request.url}` : "Access external URL");
      break;
    case "mcp":
      base =
        request.toolTitle?.trim() ||
        `Invoke MCP tool ${request.serverName}/${request.toolName}`;
      break;
    case "custom-tool":
      base =
        request.toolDescription?.trim() || `Invoke custom tool ${request.toolName}`;
      break;
    case "hook":
      base =
        request.hookMessage?.trim() || `Confirm hook execution for ${request.toolName}`;
      break;
    case "memory":
      base = request.subject
        ? `Memory (${request.subject}): ${request.fact}`
        : request.fact;
      break;
    case "workflow":
      base = `Workflow permission required (${request.approvalKey})`;
      break;
    case "extension-management":
      base = `Extension ${request.operation}${request.extensionName ? ` (${request.extensionName})` : ""}`;
      break;
    default:
      base = `Permission requested (${deriveToolName(request)})`;
      break;
  }

  const promptReq = invocation?.promptRequest as
    | { kind?: string; paths?: string[] }
    | undefined;
  if (promptReq?.kind === "path") {
    const pathPreview =
      Array.isArray(promptReq.paths) && promptReq.paths.length > 0
        ? `: ${promptReq.paths.join(", ")}`
        : "";
    base = `${base}${pathPreview} (outside working folder)`;
  }

  const assessment = invocation?.assistedApprovalAssessment;
  if (assessment?.status === "completed" && assessment.rationale?.trim()) {
    base = `${base} — Safety check: ${assessment.rationale.trim()}`;
  }

  return base;
}

// ---------------------------------------------------------------------------
// Native Copilot SDK Session Harness (session.send / configure / cancel / delete)
// ---------------------------------------------------------------------------

function createSessionPermissionHandler(state: ManagedSessionState): PermissionHandler {
  return async (
    request: PermissionRequest,
    invocation: PermissionHandlerInvocation
  ): Promise<PermissionRequestResult> => {
    // Native `permissionMode: "allow-all"` already auto-approves inside the runtime;
    // keep this fallback for any edge case where the runtime still invokes the handler.
    if (state.permissionMode === "allow-all") {
      return { kind: "approve-once" };
    }

    // Native `permissionMode: "assisted"`: honor the runtime LLM safety judge verdict.
    if (
      state.permissionMode === "assisted" &&
      invocation?.assistedApprovalAssessment?.status === "completed" &&
      invocation.assistedApprovalAssessment.recommendation === "approve"
    ) {
      return { kind: "approve-once" };
    }

    // Auto-approve read-only inspections so exploring files/directories doesn't spam approvals.
    if (request.kind === "read") {
      return { kind: "approve-once" };
    }

    // Deduplicate back-to-back outside-workspace `path` + `write`/`shell` checks for the exact same toolCallId.
    const toolCallId =
      typeof request.toolCallId === "string" ? request.toolCallId : "";
    const promptKind = (invocation?.promptRequest as { kind?: string } | undefined)
      ?.kind;
    if (
      toolCallId &&
      promptKind !== "path" &&
      state.approvedPathToolCalls.has(toolCallId)
    ) {
      const priorScope = state.approvedPathToolCalls.get(toolCallId) ?? "once";
      state.approvedPathToolCalls.delete(toolCallId);
      return priorScope === "session"
        ? buildSessionApprovalDecision(request, invocation?.promptRequest)
        : { kind: "approve-once", approvedInteractively: true };
    }

    const turn = state.currentTurn;
    const approvalId = crypto.randomUUID();
    const requestId = turn?.requestId ?? "";

    return await new Promise<PermissionRequestResult>((resolve) => {
      pendingPermissions.set(approvalId, {
        approvalId,
        sessionId: state.sessionId,
        requestId,
        request,
        promptRequest: invocation?.promptRequest,
        resolve: (result) => {
          if (
            toolCallId &&
            promptKind === "path" &&
            (result.kind === "approve-once" ||
              result.kind === "approve-for-session")
          ) {
            state.approvedPathToolCalls.set(
              toolCallId,
              result.kind === "approve-for-session" ? "session" : "once"
            );
          }
          resolve(result);
        },
      });

      sendNotification("session.permission_request", {
        request_id: requestId,
        session_id: state.sessionId,
        thread_id: turn?.threadId ?? null,
        run_id: turn?.runId ?? null,
        approval_id: approvalId,
        kind: request.kind,
        tool_name: deriveToolName(request),
        tool_args: request,
        reason: derivePermissionReason(request, invocation),
      });
    });
  };
}

function createSessionUserInputHandler(state: ManagedSessionState): UserInputHandler {
  return async (req: UserInputRequest): Promise<UserInputResponse> => {
    const turn = state.currentTurn;
    const clarificationId = crypto.randomUUID();
    const requestId = turn?.requestId ?? "";

    return await new Promise<UserInputResponse>((resolve) => {
      pendingUserInputs.set(clarificationId, {
        clarificationId,
        sessionId: state.sessionId,
        requestId,
        resolve,
      });

      sendNotification("session.user_input_request", {
        request_id: requestId,
        session_id: state.sessionId,
        thread_id: turn?.threadId ?? null,
        run_id: turn?.runId ?? null,
        clarification_id: clarificationId,
        question: req.question,
        choices: Array.isArray(req.choices) ? req.choices : [],
        allow_freeform: req.allowFreeform !== false,
      });
    });
  };
}

function buildSdkCustomTools(
  specs: IncomingCustomToolSpec[] | undefined,
  state: ManagedSessionState
): Tool<Record<string, unknown>>[] | undefined {
  if (!Array.isArray(specs) || specs.length === 0) {
    return undefined;
  }

  const tools: Tool<Record<string, unknown>>[] = [];
  for (const spec of specs) {
    const name = spec?.name?.trim();
    if (!name) continue;
    const parameters =
      spec.parameters && typeof spec.parameters === "object"
        ? spec.parameters
        : { type: "object", properties: {} };

    tools.push({
      name,
      title: spec.title?.trim() || name,
      description: spec.description?.trim() || `Jarvis control-plane tool ${name}`,
      parameters,
      skipPermission: Boolean(spec.skip_permission),
      idempotent: Boolean(spec.idempotent),
      defer: "auto",
      handler: async (
        args: Record<string, unknown>,
        invocation: ToolInvocation
      ): Promise<ToolResultObject> => {
        const turn = state.currentTurn;
        const invocationId = crypto.randomUUID();
        const requestId = turn?.requestId ?? "";

        return await new Promise<ToolResultObject>((resolve) => {
          const onAbort = () => {
            if (pendingToolInvocations.delete(invocationId)) {
              resolve({
                textResultForLlm: "Tool call aborted.",
                resultType: "rejected",
                error: "Aborted",
              });
            }
          };

          if (invocation.signal?.aborted) {
            onAbort();
            return;
          }
          invocation.signal?.addEventListener("abort", onAbort, { once: true });

          pendingToolInvocations.set(invocationId, {
            invocationId,
            sessionId: state.sessionId,
            requestId,
            resolve: (result) => {
              invocation.signal?.removeEventListener("abort", onAbort);
              resolve(result);
            },
          });

          sendNotification("session.tool_invoke", {
            request_id: requestId,
            session_id: state.sessionId,
            thread_id: turn?.threadId ?? null,
            run_id: turn?.runId ?? null,
            invocation_id: invocationId,
            tool_call_id: invocation.toolCallId ?? "",
            tool_name: name,
            arguments: args ?? {},
          });
        });
      },
    });
  }

  return tools.length > 0 ? tools : undefined;
}

async function applyLiveSessionModes(
  session: CopilotSession,
  state: ManagedSessionState,
  permissionMode: SessionPermissionMode,
  agentMode: SessionAgentMode
): Promise<void> {
  if (state.permissionMode !== permissionMode) {
    state.permissionMode = permissionMode;
    try {
      await session.rpc.permissions.setMode({ mode: permissionMode });
    } catch {
      // Fallback: permissionMode is still enforced inside onPermissionRequest
    }
  }
  if (state.agentMode !== agentMode) {
    state.agentMode = agentMode;
    try {
      await session.rpc.mode.set({ mode: agentMode });
    } catch {
      // ignore if runtime rejects mode switch
    }
  }
}

async function getOrCreateManagedSession(opts: {
  client: CopilotClient;
  sessionId: string;
  model: string;
  workingDirectory: string | undefined;
  additionalDirectories: string[] | undefined;
  mcpServers: Record<string, MCPServerConfig> | undefined;
  customTools: IncomingCustomToolSpec[] | undefined;
  customAgents: CustomAgentConfig[] | undefined;
  selectedAgent: string | null;
  systemInstruction: string | undefined;
  permissionMode: SessionPermissionMode;
  agentMode: SessionAgentMode;
  byokProvider: ProviderConfig | undefined;
}): Promise<ManagedSession> {
  const {
    client,
    sessionId,
    model,
    workingDirectory,
    additionalDirectories,
    mcpServers,
    customTools,
    customAgents,
    selectedAgent,
    systemInstruction,
    permissionMode,
    agentMode,
    byokProvider,
  } = opts;

  const isByok = Boolean(byokProvider);
  const mcpHash = sha256(stableStringify(mcpServers ?? {}));
  const toolsHash = sha256(stableStringify(customTools ?? []));
  const customAgentsHash = sha256(stableStringify(customAgents ?? []));
  const providerHash = sha256(stableStringify(byokProvider ?? null));
  const additionalDirectoriesHash = sha256(
    stableStringify(additionalDirectories ?? [])
  );

  const rawSelectedAgent = selectedAgent?.trim() || null;
  const effectiveSelectedAgent =
    rawSelectedAgent && customAgents?.some((a) => a.name === rawSelectedAgent)
      ? rawSelectedAgent
      : null;

  const existing = activeSessions.get(sessionId);
  if (existing) {
    const configMatches =
      existing.workingDirectory === workingDirectory &&
      existing.mcpHash === mcpHash &&
      existing.toolsHash === toolsHash &&
      existing.customAgentsHash === customAgentsHash &&
      existing.isByok === isByok &&
      existing.providerHash === providerHash &&
      existing.additionalDirectoriesHash === additionalDirectoriesHash;

    if (configMatches) {
      await applyLiveSessionModes(
        existing.session,
        existing.state,
        permissionMode,
        agentMode
      );

      let agentSwitchOk = true;
      if (existing.selectedAgent !== effectiveSelectedAgent) {
        try {
          if (effectiveSelectedAgent) {
            await existing.session.rpc.agent.select({ name: effectiveSelectedAgent });
          } else {
            await existing.session.rpc.agent.deselect();
          }
          existing.selectedAgent = effectiveSelectedAgent;
        } catch {
          agentSwitchOk = false;
        }
      }

      if (agentSwitchOk) {
        if (existing.model === model) {
          return existing;
        }
        // Attempt live model switch on the resident session first
        try {
          await existing.session.setModel(model);
          existing.model = model;
          return existing;
        } catch {
          // Fall through to disconnect and resume/recreate with the new model
        }
      }
    }

    activeSessions.delete(sessionId);
    try {
      await existing.session.disconnect();
    } catch {
      // ignore disconnect errors during reconfiguration
    }
  }

  const state: ManagedSessionState = {
    sessionId,
    permissionMode,
    agentMode,
    currentTurn: null,
    approvedPathToolCalls: new Map(),
  };

  // Leave `availableTools` and `includedBuiltinAgents` UNSET so all 15 built-in tools,
  // subagents, skills, and configured MCP server tools remain natively enabled.
  const baseConfig: SessionConfigBase = {
    model,
    streaming: true,
    permissionMode,
    autopilot: {
      continuationEnabled: agentMode === "autopilot",
      maxContinues: 5,
    },
    infiniteSessions: { enabled: true },
    toolSearch: {
      enabled: true,
      deferThreshold: 8,
    },
    enableFileChangeTracking: true,
    interactiveUser: true,
    onPermissionRequest: createSessionPermissionHandler(state),
    onUserInputRequest: createSessionUserInputHandler(state),
  };

  if (byokProvider) {
    baseConfig.provider = byokProvider;
  }
  if (systemInstruction) {
    baseConfig.systemMessage = {
      mode: "append",
      content: systemInstruction,
    };
  }
  if (workingDirectory) {
    baseConfig.workingDirectory = workingDirectory;
  }
  if (additionalDirectories && additionalDirectories.length > 0) {
    baseConfig.additionalDirectories = additionalDirectories;
  }
  if (mcpServers) {
    baseConfig.mcpServers = mcpServers;
  }
  const sdkCustomTools = buildSdkCustomTools(customTools, state);
  if (sdkCustomTools) {
    baseConfig.tools = sdkCustomTools;
  }
  if (customAgents && customAgents.length > 0) {
    baseConfig.customAgents = customAgents;
  }
  if (effectiveSelectedAgent) {
    baseConfig.agent = effectiveSelectedAgent;
  }

  let session: CopilotSession;
  let resumed = false;
  try {
    const resumeConfig: ResumeSessionConfig = { ...baseConfig };
    session = await client.resumeSession(sessionId, resumeConfig);
    resumed = true;
  } catch {
    const createConfig: SessionConfig = {
      ...baseConfig,
      sessionId,
      ...(workingDirectory ? { trustWorkingDirectory: "session" } : {}),
    };
    session = await client.createSession(createConfig);
  }

  // If resuming a session and switching back to default (no custom agent selected), clear selection safely
  if (resumed && !effectiveSelectedAgent) {
    try {
      await session.rpc.agent.deselect();
    } catch {
      // ignore if no agent was selected or runtime declines deselect
    }
  }

  // Apply native agent interaction mode ("interactive" | "plan" | "autopilot")
  if (agentMode !== "interactive") {
    try {
      await session.rpc.mode.set({ mode: agentMode });
    } catch {
      // ignore if runtime declines mode switch on fresh session
    }
  }

  const managed: ManagedSession = {
    session,
    sessionId: session.sessionId,
    model,
    workingDirectory,
    additionalDirectoriesHash,
    mcpHash,
    toolsHash,
    customAgentsHash,
    selectedAgent: effectiveSelectedAgent,
    providerHash,
    isByok,
    state,
  };
  activeSessions.set(sessionId, managed);
  return managed;
}

async function handleMockSessionSend(
  requestId: string,
  params: SessionSendParams,
  handle: ActiveRequestHandle
): Promise<SessionSendResult> {
  const sessionId = params.session_id?.trim() || crypto.randomUUID();
  const threadId = params.thread_id;
  const runId = params.run_id;
  const prompt = params.prompt ?? "";
  const lowerPrompt = prompt.toLowerCase();
  const permissionMode = normalizePermissionMode(params.permission_mode);
  const model = params.model?.trim() || process.env.JARVIS_COPILOT_MODEL || "gpt-4.1";
  const toolExecutions: ToolExecutionRecord[] = [];

  const waitWithAbort = async (ms: number): Promise<void> => {
    await new Promise((r) => setTimeout(r, ms));
    if (handle.aborted) {
      throw new Error("Session turn canceled by Jarvis host.");
    }
  };

  sendNotification("session.reasoning_delta", {
    request_id: requestId,
    session_id: sessionId,
    thread_id: threadId ?? null,
    run_id: runId ?? null,
    delta: `Planning response for session ${sessionId} (${permissionMode})...`,
  });

  if (lowerPrompt.includes("mock_permission") || lowerPrompt.includes("approve_test")) {
    if (permissionMode === "manual") {
      const approvalId = crypto.randomUUID();
      const mockReq = {
        kind: "shell" as const,
        fullCommandText: "Get-ChildItem",
        intention: "List workspace files",
      } as unknown as PermissionRequest;
      const decision = await new Promise<PermissionRequestResult>((resolve) => {
        pendingPermissions.set(approvalId, {
          approvalId,
          sessionId,
          requestId,
          request: mockReq,
          resolve,
        });
        sendNotification("session.permission_request", {
          request_id: requestId,
          session_id: sessionId,
          thread_id: threadId ?? null,
          run_id: runId ?? null,
          approval_id: approvalId,
          kind: "shell",
          tool_name: "powershell",
          tool_args: mockReq,
          reason: "List workspace files",
        });
      });

      if (handle.aborted) {
        throw new Error("Session turn canceled by Jarvis host.");
      }

      if (
        decision.kind !== "approve-once" &&
        decision.kind !== "approve-for-session" &&
        decision.kind !== "approved"
      ) {
        const deniedText = `[Copilot Harness Mock · ${model}] Permission denied (${decision.kind}).`;
        sendNotification("session.delta", {
          request_id: requestId,
          session_id: sessionId,
          thread_id: threadId ?? null,
          run_id: runId ?? null,
          delta: deniedText,
        });
        return {
          session_id: sessionId,
          content: deniedText,
          tool_executions: toolExecutions,
        };
      }
    }
  }

  let userAnswerNote = "";
  if (lowerPrompt.includes("mock_user_input") || lowerPrompt.includes("ask_user_test")) {
    const clarificationId = crypto.randomUUID();
    const response = await new Promise<UserInputResponse>((resolve) => {
      pendingUserInputs.set(clarificationId, {
        clarificationId,
        sessionId,
        requestId,
        resolve,
      });
      sendNotification("session.user_input_request", {
        request_id: requestId,
        session_id: sessionId,
        thread_id: threadId ?? null,
        run_id: runId ?? null,
        clarification_id: clarificationId,
        question: "Which target environment should I use?",
        choices: ["staging", "production"],
        allow_freeform: true,
      });
    });

    if (handle.aborted) {
      throw new Error("Session turn canceled by Jarvis host.");
    }
    userAnswerNote = ` User answered: "${response.answer}".`;
  }

  if (lowerPrompt.includes("mock_tool") || lowerPrompt.includes("powershell")) {
    const toolCallId = crypto.randomUUID();
    const args = { command: "Get-Location" };
    sendNotification("session.tool_start", {
      request_id: requestId,
      session_id: sessionId,
      thread_id: threadId ?? null,
      run_id: runId ?? null,
      tool_call_id: toolCallId,
      tool_name: "powershell",
      arguments: args,
    });
    await waitWithAbort(20);
    const preview = params.working_directory || process.cwd();
    const record: ToolExecutionRecord = {
      tool_call_id: toolCallId,
      tool_name: "powershell",
      arguments: args,
      success: true,
      result_preview: preview,
      error: null,
    };
    toolExecutions.push(record);
    sendNotification("session.tool_complete", {
      request_id: requestId,
      session_id: sessionId,
      thread_id: threadId ?? null,
      run_id: runId ?? null,
      tool_call_id: toolCallId,
      tool_name: "powershell",
      success: true,
      result_preview: preview,
      error: null,
    });
  }

  let customToolNote = "";
  if (lowerPrompt.includes("mock_custom_tool") && Array.isArray(params.custom_tools) && params.custom_tools.length > 0) {
    const targetTool =
      params.custom_tools.find((t) => lowerPrompt.includes(t.name.toLowerCase())) ??
      params.custom_tools[0];
    const toolCallId = crypto.randomUUID();
    const invocationId = crypto.randomUUID();
    const toolArgs = {};

    sendNotification("session.tool_start", {
      request_id: requestId,
      session_id: sessionId,
      thread_id: threadId ?? null,
      run_id: runId ?? null,
      tool_call_id: toolCallId,
      tool_name: targetTool.name,
      arguments: toolArgs,
    });

    const toolRes = await new Promise<ToolResultObject>((resolve) => {
      pendingToolInvocations.set(invocationId, {
        invocationId,
        sessionId,
        requestId,
        resolve,
      });
      sendNotification("session.tool_invoke", {
        request_id: requestId,
        session_id: sessionId,
        thread_id: threadId ?? null,
        run_id: runId ?? null,
        invocation_id: invocationId,
        tool_call_id: toolCallId,
        tool_name: targetTool.name,
        arguments: toolArgs,
      });
    });

    if (handle.aborted) {
      throw new Error("Session turn canceled by Jarvis host.");
    }

    const ok = toolRes.resultType === "success";
    const preview = truncatePreview(toolRes.textResultForLlm, 1200);
    toolExecutions.push({
      tool_call_id: toolCallId,
      tool_name: targetTool.name,
      arguments: toolArgs,
      success: ok,
      result_preview: preview,
      error: toolRes.error ?? null,
    });
    sendNotification("session.tool_complete", {
      request_id: requestId,
      session_id: sessionId,
      thread_id: threadId ?? null,
      run_id: runId ?? null,
      tool_call_id: toolCallId,
      tool_name: targetTool.name,
      success: ok,
      result_preview: preview,
      error: toolRes.error ?? null,
    });
    customToolNote = ` Custom tool ${targetTool.name} (${toolRes.resultType}): ${preview ?? ""}`;
  }

  const sleepMs = lowerPrompt.includes("slow_cancel_test") ? 180 : 16;
  const mcpCount = params.mcp_servers ? Object.keys(params.mcp_servers).length : 0;
  const customToolCount = Array.isArray(params.custom_tools) ? params.custom_tools.length : 0;
  const mockCustomAgents = normalizeCustomAgents(params.custom_agents);
  const customAgentCount = mockCustomAgents?.length ?? 0;
  const rawSelectedAgent =
    typeof params.selected_agent === "string" ? params.selected_agent.trim() : "";
  const effectiveSelectedAgent =
    rawSelectedAgent &&
    (!mockCustomAgents || mockCustomAgents.some((a) => a.name === rawSelectedAgent))
      ? rawSelectedAgent
      : null;
  const customAgentNote =
    customAgentCount > 0 || effectiveSelectedAgent
      ? `, ${customAgentCount} custom agent${customAgentCount === 1 ? "" : "s"}${effectiveSelectedAgent ? `, selected=${effectiveSelectedAgent}` : ""}`
      : "";
  const chunks = [
    `[Copilot Harness Mock · ${model}] `,
    `Session ${sessionId} (${permissionMode}, ${mcpCount} MCP server${mcpCount === 1 ? "" : "s"}, ${customToolCount} custom tool${customToolCount === 1 ? "" : "s"}${customAgentNote}). `,
    `Reply to: "${prompt.slice(0, 120)}"`,
    userAnswerNote,
    customToolNote,
  ];

  let full = "";
  for (const part of chunks) {
    if (!part) continue;
    await waitWithAbort(sleepMs);
    full += part;
    sendNotification("session.delta", {
      request_id: requestId,
      session_id: sessionId,
      thread_id: threadId ?? null,
      run_id: runId ?? null,
      delta: part,
    });
  }

  const mockInputTokens = Math.max(240, Math.round(prompt.length * 1.4) + 320);
  const mockOutputTokens = Math.max(48, Math.round(full.length / 3.5));
  const mockIsByok = Boolean(resolveByokProvider(params.provider));

  sendNotification("session.usage", {
    request_id: requestId,
    session_id: sessionId,
    thread_id: threadId ?? null,
    run_id: runId ?? null,
    subagent_id: null,
    model,
    model_display_name: model,
    is_byok: mockIsByok,
    interaction_type: "conversation-agent",
    initiator: null,
    input_tokens: mockInputTokens,
    output_tokens: mockOutputTokens,
    cache_read_tokens: 120,
    cache_write_tokens: 0,
    reasoning_tokens: 42,
    cost: mockIsByok ? null : 1,
    nano_aiu: null,
    ai_credits_status: mockIsByok ? "unavailable" : "complete",
    duration_ms: 180,
    api_call_id: `mock-${crypto.randomUUID().slice(0, 8)}`,
  });

  sendNotification("session.usage_info", {
    request_id: requestId,
    session_id: sessionId,
    thread_id: threadId ?? null,
    run_id: runId ?? null,
    subagent_id: null,
    current_tokens: mockInputTokens + mockOutputTokens + 1800,
    token_limit: 128000,
    messages_length: 4,
    system_tokens: 1200,
    conversation_tokens: mockInputTokens + mockOutputTokens,
    tool_definitions_tokens: 600,
  });

  return {
    session_id: sessionId,
    content: full,
    tool_executions: toolExecutions,
  };
}

async function handleSessionSend(
  requestId: string,
  params: SessionSendParams
): Promise<SessionSendResult> {
  const sessionId = params.session_id?.trim() || crypto.randomUUID();
  const threadId = params.thread_id;
  const runId = params.run_id;
  const prompt = params.prompt?.trim() ?? "";

  if (!prompt) {
    throw new Error("session.send requires a non-empty prompt.");
  }

  const handle: ActiveRequestHandle = {
    sessionId,
    aborted: false,
    abort: () => {
      handle.aborted = true;
      cancelPendingForTarget({ requestId, sessionId });
    },
  };
  activeRequests.set(requestId, handle);

  const byokProvider = resolveByokProvider(params.provider);
  const model =
    params.model?.trim() ||
    process.env.JARVIS_COPILOT_MODEL?.trim() ||
    (byokProvider ? "gemini-4-hydrogen" : "gpt-4.1");
  const workingDirectory = params.working_directory?.trim() || undefined;
  const additionalDirectories = Array.isArray(params.additional_directories)
    ? params.additional_directories
        .map((d) => String(d).trim())
        .filter((d) => d.length > 0)
    : undefined;
  const permissionMode = normalizePermissionMode(params.permission_mode);
  const agentMode = normalizeAgentMode(params.agent_mode);
  const mcpServers = normalizeMcpServers(params.mcp_servers);
  const customAgents = normalizeCustomAgents(params.custom_agents);
  const selectedAgent =
    typeof params.selected_agent === "string" && params.selected_agent.trim()
      ? params.selected_agent.trim()
      : null;
  const systemInstruction = params.system_instruction?.trim() || undefined;
  const timeoutMs =
    typeof params.timeout_ms === "number" && params.timeout_ms > 0
      ? params.timeout_ms
      : 300_000;

  const materialized = materializeAttachments(
    Array.isArray(params.attachments) ? params.attachments : []
  );

  try {
    if (process.env.JARVIS_COPILOT_MOCK === "1") {
      return await handleMockSessionSend(
        requestId,
        {
          ...params,
          session_id: sessionId,
          model,
          permission_mode: permissionMode,
          agent_mode: agentMode,
        },
        handle
      );
    }

    const { client } = await getSharedClient(Boolean(byokProvider));
    if (handle.aborted) {
      throw new Error("Session turn canceled before Copilot session started.");
    }

    const managed = await getOrCreateManagedSession({
      client,
      sessionId,
      model,
      workingDirectory,
      additionalDirectories,
      mcpServers,
      customTools: params.custom_tools,
      customAgents,
      selectedAgent,
      systemInstruction,
      permissionMode,
      agentMode,
      byokProvider,
    });

    const session = managed.session;
    managed.state.currentTurn = {
      requestId,
      sessionId: session.sessionId,
      threadId,
      runId,
    };

    handle.abort = async () => {
      handle.aborted = true;
      cancelPendingForTarget({ requestId, sessionId: session.sessionId });
      try {
        await session.abort();
      } catch {
        // ignore abort race
      }
    };

    if (handle.aborted) {
      await handle.abort();
      throw new Error("Session turn canceled by Jarvis host.");
    }

    interface ReasoningBlockState {
      streamed: string;
      finalized?: string;
    }

    let currentStreamedText = "";
    const activeReasoningBlocks = new Map<string, ReasoningBlockState>();
    const completedStepReasonings: string[] = [];
    const committedReasoningIds = new Set<string>();
    const committedReasoningSectionKeys = new Set<string>();
    const subagentReasoningBlocks = new Map<string, Map<string, ReasoningBlockState>>();
    const lastEmittedSubagentReasoning = new Map<string, string>();
    let lastEmittedRootReasoning = "";
    let lastCommittedTextNorm = "";
    let preToolFlushedThisStep = false;
    let hadToolActivitySinceLastCommit = false;
    const committedMessageIds = new Set<string>();
    const toolExecutions = new Map<string, ToolExecutionRecord>();
    const toolSubagentMap = new Map<string, string | null>();
    const subagentByTaskToolCallId = new Map<string, string>();
    const taskArgsByToolCallId = new Map<
      string,
      { prompt?: string; description?: string; agentType?: string; mode?: string }
    >();
    const unsubscribers: Array<() => void> = [];

    const renderBlockMap = (
      blocks: Map<string, ReasoningBlockState>,
      excludeSectionKeys?: Set<string>
    ): string => {
      const seen = new Set<string>();
      const parts: string[] = [];
      for (const block of blocks.values()) {
        const raw = block.finalized !== undefined ? block.finalized : block.streamed;
        const cleaned = excludeSectionKeys
          ? stripCommittedReasoningSections(raw, excludeSectionKeys)
          : dedupeRepeatedReasoning(raw);
        const key = normalizeReasoningKey(cleaned);
        if (!key || seen.has(key)) continue;
        seen.add(key);
        parts.push(cleaned);
      }
      const joined = dedupeRepeatedReasoning(parts.join("\n\n"));
      return excludeSectionKeys
        ? stripCommittedReasoningSections(joined, excludeSectionKeys)
        : joined;
    };

    const renderCurrentStepReasoning = (): string =>
      renderBlockMap(activeReasoningBlocks, committedReasoningSectionKeys);

    const renderFullPendingReasoning = (fallbackStepReasoning?: string): string => {
      const seen = new Set<string>();
      const parts: string[] = [];
      for (const prev of completedStepReasonings) {
        const cleaned = stripCommittedReasoningSections(prev, committedReasoningSectionKeys);
        const key = normalizeReasoningKey(cleaned);
        if (!key || seen.has(key)) continue;
        seen.add(key);
        parts.push(cleaned);
      }
      const step =
        renderCurrentStepReasoning() ||
        stripCommittedReasoningSections(
          fallbackStepReasoning ?? "",
          committedReasoningSectionKeys
        );
      if (step) {
        const key = normalizeReasoningKey(step);
        if (key && !seen.has(key)) {
          seen.add(key);
          parts.push(step);
        }
      }
      return stripCommittedReasoningSections(
        parts.join("\n\n"),
        committedReasoningSectionKeys
      );
    };

    const emitRootReasoningSnapshot = () => {
      const snapshot = renderFullPendingReasoning();
      if (!snapshot || snapshot === lastEmittedRootReasoning) return;
      lastEmittedRootReasoning = snapshot;
      sendNotification("session.reasoning_delta", {
        request_id: requestId,
        session_id: session.sessionId,
        thread_id: threadId ?? null,
        run_id: runId ?? null,
        subagent_id: null,
        text: snapshot,
      });
    };

    const applyReasoningDelta = (
      blocks: Map<string, ReasoningBlockState>,
      reasoningId: string,
      delta: string
    ): boolean => {
      let block = blocks.get(reasoningId);
      if (!block) {
        block = { streamed: "" };
        blocks.set(reasoningId, block);
      }
      // Once a reasoning block is finalized via `assistant.reasoning`, ignore late/replayed deltas.
      if (block.finalized !== undefined) {
        return false;
      }
      const cur = block.streamed;
      const curTrim = cur.trim();
      const deltaTrim = delta.trim();
      if (deltaTrim.length >= 16 && (curTrim === deltaTrim || curTrim.endsWith(deltaTrim))) {
        return false;
      }
      if (curTrim.length >= 16 && delta.startsWith(cur)) {
        if (delta.length === cur.length) return false;
        block.streamed = delta;
        return true;
      }
      block.streamed += delta;
      return true;
    };

    const applyReasoningFinal = (
      blocks: Map<string, ReasoningBlockState>,
      reasoningId: string,
      content: string
    ): boolean => {
      const cleaned = dedupeRepeatedReasoning(content);
      if (!cleaned) return false;
      let block = blocks.get(reasoningId);
      if (!block) {
        block = { streamed: cleaned, finalized: cleaned };
        blocks.set(reasoningId, block);
        return true;
      }
      if (block.finalized === cleaned) return false;
      block.finalized = cleaned;
      return true;
    };

    const normalizeMessageForDedupe = (text: string): string =>
      text.replace(/\r\n/g, "\n").trim();

    const flushRootAssistantMessage = (
      content: string,
      explicitReasoning: string | null | undefined,
      messageId: string | null | undefined,
      isIntermediate: boolean,
      source: "assistant_event" | "pre_tool"
    ) => {
      // Guard 1: messageId idempotency
      if (messageId && committedMessageIds.has(messageId)) {
        currentStreamedText = "";
        activeReasoningBlocks.clear();
        return;
      }

      const trimmedContent = content.trim();
      const incomingNorm = normalizeMessageForDedupe(trimmedContent);

      // Strict fallback rule (matches VS Code Copilot / Codex / Copilot SDK spec):
      // Prefer the reasoningId-keyed blocks from `assistant.reasoning*`; only fall back to
      // `assistant.message.data.reasoningText` when no reasoning events arrived for this step.
      const streamedOrFinalized = renderCurrentStepReasoning();
      const stepReasoning = streamedOrFinalized
        ? streamedOrFinalized
        : explicitReasoning
          ? dedupeRepeatedReasoning(explicitReasoning)
          : "";
      const combinedReasoning = renderFullPendingReasoning(stepReasoning);

      // Guard 2: pre_tool -> assistant_event reconciliation
      if (source === "assistant_event" && preToolFlushedThisStep) {
        preToolFlushedThisStep = false;
        if (messageId) {
          committedMessageIds.add(messageId);
        }
        if (
          !incomingNorm ||
          incomingNorm === lastCommittedTextNorm ||
          (lastCommittedTextNorm.length > 0 &&
            (lastCommittedTextNorm.startsWith(incomingNorm) ||
              incomingNorm.startsWith(lastCommittedTextNorm)))
        ) {
          // Already committed this step's text & reasoning on pre_tool; never re-queue its reasoning.
          currentStreamedText = "";
          activeReasoningBlocks.clear();
          return;
        }
      }

      // Guard 3: Consecutive duplicate without intervening tool activity
      if (
        incomingNorm.length > 0 &&
        !hadToolActivitySinceLastCommit &&
        lastCommittedTextNorm === incomingNorm
      ) {
        if (messageId) {
          committedMessageIds.add(messageId);
        }
        currentStreamedText = "";
        activeReasoningBlocks.clear();
        return;
      }

      // Commit
      if (messageId) {
        committedMessageIds.add(messageId);
      }
      currentStreamedText = "";
      const activeIdsToCommit = Array.from(activeReasoningBlocks.keys());
      activeReasoningBlocks.clear();

      if (!trimmedContent) {
        // Thinking-only step (e.g. model reasoned and invoked a tool with no text):
        // store this step's reasoning cleanly separated so the next step never glues onto it.
        if (stepReasoning) {
          const stepKey = normalizeReasoningKey(stepReasoning);
          const alreadySaved = completedStepReasonings.some(
            (r) => normalizeReasoningKey(r) === stepKey
          );
          if (!alreadySaved && !committedReasoningSectionKeys.has(stepKey)) {
            completedStepReasonings.push(stepReasoning);
          }
          emitRootReasoningSnapshot();
        }
        return;
      }

      for (const rid of activeIdsToCommit) {
        if (rid && rid !== "__default__") {
          committedReasoningIds.add(rid);
        }
      }
      if (combinedReasoning) {
        recordCommittedReasoningSections(combinedReasoning, committedReasoningSectionKeys);
      }

      completedStepReasonings.length = 0;
      lastEmittedRootReasoning = "";
      lastCommittedTextNorm = incomingNorm;
      preToolFlushedThisStep = source === "pre_tool";
      hadToolActivitySinceLastCommit = false;

      sendNotification("session.assistant_message", {
        request_id: requestId,
        session_id: session.sessionId,
        thread_id: threadId ?? null,
        run_id: runId ?? null,
        message_id: messageId ?? null,
        content,
        reasoning_text: combinedReasoning || null,
        is_intermediate: isIntermediate,
      });
    };

    const resolveSubagentId = (
      agentId?: string | null,
      parentToolCallId?: string | null
    ): string | null => {
      const cleanAgent = agentId?.trim();
      if (cleanAgent) return cleanAgent;
      const cleanParent = parentToolCallId?.trim();
      if (cleanParent) {
        return subagentByTaskToolCallId.get(cleanParent) ?? cleanParent;
      }
      return null;
    };

    unsubscribers.push(
      session.on("assistant.message_delta", (evt: AssistantMessageDeltaEvent) => {
        if (handle.aborted) return;
        const delta = evt.data?.deltaContent ?? "";
        if (typeof delta === "string" && delta.length > 0) {
          const subagentId = evt.agentId?.trim() || null;
          let emitDelta = delta;
          if (!subagentId) {
            if (hadToolActivitySinceLastCommit) {
              preToolFlushedThisStep = false;
            }
            if (
              currentStreamedText.trim().length >= 16 &&
              delta.startsWith(currentStreamedText)
            ) {
              const suffix = delta.slice(currentStreamedText.length);
              if (!suffix) return;
              emitDelta = suffix;
            }
            currentStreamedText += emitDelta;
          }
          sendNotification("session.delta", {
            request_id: requestId,
            session_id: session.sessionId,
            thread_id: threadId ?? null,
            run_id: runId ?? null,
            subagent_id: subagentId,
            delta: emitDelta,
          });
        }
      })
    );

    unsubscribers.push(
      session.on("assistant.reasoning_delta", (evt: AssistantReasoningDeltaEvent) => {
        if (handle.aborted) return;
        const delta = evt.data?.deltaContent ?? "";
        if (typeof delta !== "string" || delta.length === 0) return;

        const subagentId = evt.agentId?.trim() || null;
        const reasoningId =
          typeof evt.data?.reasoningId === "string" && evt.data.reasoningId.trim()
            ? evt.data.reasoningId.trim()
            : "__default__";

        if (subagentId) {
          let subBlocks = subagentReasoningBlocks.get(subagentId);
          if (!subBlocks) {
            subBlocks = new Map<string, ReasoningBlockState>();
            subagentReasoningBlocks.set(subagentId, subBlocks);
          }
          if (!applyReasoningDelta(subBlocks, reasoningId, delta)) return;
          const snapshot = renderBlockMap(subBlocks);
          if (!snapshot || snapshot === lastEmittedSubagentReasoning.get(subagentId)) return;
          lastEmittedSubagentReasoning.set(subagentId, snapshot);
          sendNotification("session.reasoning_delta", {
            request_id: requestId,
            session_id: session.sessionId,
            thread_id: threadId ?? null,
            run_id: runId ?? null,
            subagent_id: subagentId,
            text: snapshot,
          });
          return;
        }

        if (reasoningId !== "__default__" && committedReasoningIds.has(reasoningId)) {
          return;
        }
        if (applyReasoningDelta(activeReasoningBlocks, reasoningId, delta)) {
          emitRootReasoningSnapshot();
        }
      })
    );

    unsubscribers.push(
      session.on("assistant.reasoning", (evt: AssistantReasoningEvent) => {
        if (handle.aborted) return;
        const content = typeof evt.data?.content === "string" ? evt.data.content : "";
        if (!content.trim()) return;

        const subagentId = evt.agentId?.trim() || null;
        const reasoningId =
          typeof evt.data?.reasoningId === "string" && evt.data.reasoningId.trim()
            ? evt.data.reasoningId.trim()
            : "__default__";

        if (subagentId) {
          let subBlocks = subagentReasoningBlocks.get(subagentId);
          if (!subBlocks) {
            subBlocks = new Map<string, ReasoningBlockState>();
            subagentReasoningBlocks.set(subagentId, subBlocks);
          }
          if (!applyReasoningFinal(subBlocks, reasoningId, content)) return;
          const snapshot = renderBlockMap(subBlocks);
          if (!snapshot || snapshot === lastEmittedSubagentReasoning.get(subagentId)) return;
          lastEmittedSubagentReasoning.set(subagentId, snapshot);
          sendNotification("session.reasoning_delta", {
            request_id: requestId,
            session_id: session.sessionId,
            thread_id: threadId ?? null,
            run_id: runId ?? null,
            subagent_id: subagentId,
            text: snapshot,
          });
          return;
        }

        if (reasoningId !== "__default__" && committedReasoningIds.has(reasoningId)) {
          return;
        }
        const remaining = stripCommittedReasoningSections(
          content,
          committedReasoningSectionKeys
        );
        if (!remaining) {
          return;
        }
        if (applyReasoningFinal(activeReasoningBlocks, reasoningId, remaining)) {
          emitRootReasoningSnapshot();
        }
      })
    );

    unsubscribers.push(
      session.on("assistant.message", (evt: AssistantMessageEvent) => {
        if (handle.aborted) return;
        const subagentId = evt.agentId?.trim();
        const evtContent = typeof evt.data?.content === "string" ? evt.data.content : "";
        if (subagentId) {
          if (evtContent.trim().length > 0) {
            sendNotification("session.subagent", {
              request_id: requestId,
              session_id: session.sessionId,
              thread_id: threadId ?? null,
              run_id: runId ?? null,
              event_type: "subagent.message",
              agent_id: subagentId,
              output_text: evtContent,
            });
          }
          return;
        }

        const messageId = typeof evt.data?.messageId === "string" ? evt.data.messageId : null;
        const resolvedContent =
          currentStreamedText.trim().length > evtContent.trim().length
            ? currentStreamedText
            : evtContent;
        const evtReasoning =
          typeof evt.data?.reasoningText === "string" ? evt.data.reasoningText : "";
        const hasToolCalls =
          Array.isArray(evt.data?.toolRequests) && evt.data.toolRequests.length > 0;
        const isNonFinalChunk =
          typeof evt.data?.chunkIndex === "number" &&
          typeof evt.data?.chunkCount === "number" &&
          evt.data.chunkIndex < evt.data.chunkCount - 1;

        flushRootAssistantMessage(
          resolvedContent,
          evtReasoning,
          messageId,
          hasToolCalls || isNonFinalChunk,
          "assistant_event"
        );
      })
    );

    unsubscribers.push(
      session.on("tool.execution_start", (evt: ToolExecutionStartEvent) => {
        if (handle.aborted) return;
        const toolCallId = evt.data.toolCallId;
        const toolName = evt.data.mcpServerName && evt.data.mcpToolName
          ? `${evt.data.mcpServerName}/${evt.data.mcpToolName}`
          : evt.data.toolName;
        const args = evt.data.arguments ?? {};
        const subagentId = resolveSubagentId(evt.agentId, evt.data.parentToolCallId);
        toolSubagentMap.set(toolCallId, subagentId);

        if (!subagentId && currentStreamedText.trim().length > 0) {
          flushRootAssistantMessage(
            currentStreamedText,
            null,
            null,
            true,
            "pre_tool"
          );
        }

        if (toolName === "task" && args && typeof args === "object" && !Array.isArray(args)) {
          const obj = args as Record<string, unknown>;
          taskArgsByToolCallId.set(toolCallId, {
            prompt: typeof obj.prompt === "string" ? obj.prompt : undefined,
            description: typeof obj.description === "string" ? obj.description : undefined,
            agentType:
              typeof obj.agent_type === "string"
                ? obj.agent_type
                : typeof obj.agentType === "string"
                  ? obj.agentType
                  : undefined,
            mode: typeof obj.mode === "string" ? obj.mode : undefined,
          });
        }

        toolExecutions.set(toolCallId, {
          tool_call_id: toolCallId,
          tool_name: toolName,
          arguments: args,
          success: null,
          result_preview: null,
          error: null,
        });

        sendNotification("session.tool_start", {
          request_id: requestId,
          session_id: session.sessionId,
          thread_id: threadId ?? null,
          run_id: runId ?? null,
          tool_call_id: toolCallId,
          tool_name: toolName,
          arguments: args,
          subagent_id: subagentId,
          parent_tool_call_id: evt.data.parentToolCallId ?? null,
        });
      })
    );

    unsubscribers.push(
      session.on("tool.execution_complete", (evt: ToolExecutionCompleteEvent) => {
        if (handle.aborted) return;
        const toolCallId = evt.data.toolCallId;
        const existing = toolExecutions.get(toolCallId);
        const toolName =
          existing?.tool_name ?? evt.data.toolDescription?.name ?? "tool";
        const success = Boolean(evt.data.success);
        const rawContent =
          evt.data.result?.content ?? evt.data.result?.detailedContent ?? "";
        const resultPreview = truncatePreview(rawContent, 1600);
        const errorMsg = evt.data.error?.message ?? null;
        const subagentId =
          resolveSubagentId(evt.agentId, evt.data.parentToolCallId) ??
          toolSubagentMap.get(toolCallId) ??
          null;
        if (!subagentId) {
          hadToolActivitySinceLastCommit = true;
          preToolFlushedThisStep = false;
        }
        const spawnedSubagentId = subagentByTaskToolCallId.get(toolCallId) ?? null;

        const record: ToolExecutionRecord = {
          tool_call_id: toolCallId,
          tool_name: toolName,
          arguments: existing?.arguments ?? {},
          success,
          result_preview: resultPreview,
          error: errorMsg,
        };
        toolExecutions.set(toolCallId, record);

        sendNotification("session.tool_complete", {
          request_id: requestId,
          session_id: session.sessionId,
          thread_id: threadId ?? null,
          run_id: runId ?? null,
          tool_call_id: toolCallId,
          tool_name: toolName,
          success,
          result_preview: resultPreview,
          error: errorMsg,
          subagent_id: subagentId,
          parent_tool_call_id: evt.data.parentToolCallId ?? null,
          spawned_subagent_id: spawnedSubagentId,
        });
      })
    );

    unsubscribers.push(
      session.on("subagent.started", (evt: SubagentStartedEvent) => {
        if (handle.aborted) return;
        const displayName = evt.data.agentDisplayName || evt.data.agentName || "subagent";
        const internalName = evt.data.agentName || displayName;
        const toolCallId = evt.data.toolCallId || null;
        const subId = evt.agentId?.trim() || toolCallId || crypto.randomUUID();
        if (toolCallId) {
          subagentByTaskToolCallId.set(toolCallId, subId);
        }
        const taskMeta = toolCallId ? taskArgsByToolCallId.get(toolCallId) : undefined;
        const description =
          taskMeta?.description?.trim() ||
          evt.data.agentDescription?.trim() ||
          `Started ${displayName}`;
        sendNotification("session.subagent", {
          request_id: requestId,
          session_id: session.sessionId,
          thread_id: threadId ?? null,
          run_id: runId ?? null,
          event_type: evt.type,
          agent_id: subId,
          tool_call_id: toolCallId,
          parent_subagent_id: evt.data.parentId ?? null,
          agent_name: internalName,
          agent_display_name: displayName,
          agent_type: evt.data.agentType ?? taskMeta?.agentType ?? null,
          execution_mode: evt.data.executionMode ?? taskMeta?.mode ?? "sync",
          model: evt.data.model ?? null,
          description,
          prompt: taskMeta?.prompt ?? null,
          summary: description,
        });
      })
    );

    unsubscribers.push(
      session.on("subagent.configured", (evt: SubagentConfiguredEvent) => {
        if (handle.aborted) return;
        const subId = evt.agentId?.trim();
        if (!subId) return;
        sendNotification("session.subagent", {
          request_id: requestId,
          session_id: session.sessionId,
          thread_id: threadId ?? null,
          run_id: runId ?? null,
          event_type: evt.type,
          agent_id: subId,
          model: evt.data.model ?? null,
          multi_turn: Boolean(evt.data.multiTurn),
          reasoning_effort: evt.data.reasoningEffort ?? null,
        });
      })
    );

    unsubscribers.push(
      session.on("subagent.completed", (evt: SubagentCompletedEvent) => {
        if (handle.aborted) return;
        const displayName = evt.data.agentDisplayName || evt.data.agentName || "subagent";
        const internalName = evt.data.agentName || displayName;
        const toolCallId = evt.data.toolCallId || null;
        const subId =
          evt.agentId?.trim() ||
          (toolCallId ? subagentByTaskToolCallId.get(toolCallId) : undefined) ||
          toolCallId ||
          "";
        const callsNote =
          typeof evt.data.totalToolCalls === "number" && evt.data.totalToolCalls > 0
            ? ` (${evt.data.totalToolCalls} tool calls)`
            : "";
        sendNotification("session.subagent", {
          request_id: requestId,
          session_id: session.sessionId,
          thread_id: threadId ?? null,
          run_id: runId ?? null,
          event_type: evt.type,
          agent_id: subId,
          tool_call_id: toolCallId,
          agent_name: internalName,
          agent_display_name: displayName,
          model: evt.data.model ?? null,
          duration_ms: typeof evt.data.durationMs === "number" ? evt.data.durationMs : null,
          total_tokens: typeof evt.data.totalTokens === "number" ? evt.data.totalTokens : null,
          total_tool_calls:
            typeof evt.data.totalToolCalls === "number" ? evt.data.totalToolCalls : null,
          cancelled: Boolean(evt.data.cancelled),
          summary: evt.data.cancelled
            ? `Canceled ${displayName}`
            : `Completed ${displayName}${callsNote}`,
        });
      })
    );

    unsubscribers.push(
      session.on("subagent.failed", (evt: SubagentFailedEvent) => {
        if (handle.aborted) return;
        const displayName = evt.data.agentDisplayName || evt.data.agentName || "subagent";
        const internalName = evt.data.agentName || displayName;
        const toolCallId = evt.data.toolCallId || null;
        const subId =
          evt.agentId?.trim() ||
          (toolCallId ? subagentByTaskToolCallId.get(toolCallId) : undefined) ||
          toolCallId ||
          "";
        sendNotification("session.subagent", {
          request_id: requestId,
          session_id: session.sessionId,
          thread_id: threadId ?? null,
          run_id: runId ?? null,
          event_type: evt.type,
          agent_id: subId,
          tool_call_id: toolCallId,
          agent_name: internalName,
          agent_display_name: displayName,
          model: evt.data.model ?? null,
          duration_ms: typeof evt.data.durationMs === "number" ? evt.data.durationMs : null,
          total_tokens: typeof evt.data.totalTokens === "number" ? evt.data.totalTokens : null,
          total_tool_calls:
            typeof evt.data.totalToolCalls === "number" ? evt.data.totalToolCalls : null,
          error: evt.data.error || `Subagent ${displayName} failed`,
          summary: evt.data.error || `Subagent ${displayName} failed`,
        });
      })
    );

    unsubscribers.push(
      session.on("subagent.selected", (evt: SubagentSelectedEvent) => {
        if (handle.aborted) return;
        const displayName = evt.data.agentDisplayName || evt.data.agentName || "agent";
        sendNotification("session.subagent", {
          request_id: requestId,
          session_id: session.sessionId,
          thread_id: threadId ?? null,
          run_id: runId ?? null,
          event_type: evt.type,
          agent_id: evt.agentId ?? "",
          agent_name: evt.data.agentName || displayName,
          agent_display_name: displayName,
          summary: `Selected ${displayName}`,
        });
      })
    );

    unsubscribers.push(
      session.on("assistant.usage", (evt: AssistantUsageEvent) => {
        if (handle.aborted) return;
        const data = evt.data;
        if (!data) return;
        const subagentId = resolveSubagentId(evt.agentId, data.parentToolCallId);
        const inputTokens =
          typeof data.inputTokens === "number" && Number.isFinite(data.inputTokens)
            ? Math.max(0, Math.round(data.inputTokens))
            : 0;
        const outputTokens =
          typeof data.outputTokens === "number" && Number.isFinite(data.outputTokens)
            ? Math.max(0, Math.round(data.outputTokens))
            : 0;
        const cacheReadTokens =
          typeof data.cacheReadTokens === "number" && Number.isFinite(data.cacheReadTokens)
            ? Math.max(0, Math.round(data.cacheReadTokens))
            : 0;
        const cacheWriteTokens =
          typeof data.cacheWriteTokens === "number" && Number.isFinite(data.cacheWriteTokens)
            ? Math.max(0, Math.round(data.cacheWriteTokens))
            : 0;
        const reasoningTokens =
          typeof data.reasoningTokens === "number" && Number.isFinite(data.reasoningTokens)
            ? Math.max(0, Math.round(data.reasoningTokens))
            : 0;
        const cost =
          typeof data.cost === "number" && Number.isFinite(data.cost) && data.cost >= 0
            ? data.cost
            : null;
        const nanoAiu =
          typeof data.copilotUsage?.totalNanoAiu === "number" &&
          Number.isFinite(data.copilotUsage.totalNanoAiu) &&
          data.copilotUsage.totalNanoAiu >= 0
            ? data.copilotUsage.totalNanoAiu
            : null;
        const isByok =
          typeof data.isByok === "boolean" ? data.isByok : Boolean(byokProvider);
        const durationMs =
          typeof data.duration === "number" && Number.isFinite(data.duration) && data.duration >= 0
            ? Math.round(data.duration)
            : null;

        sendNotification("session.usage", {
          request_id: requestId,
          session_id: session.sessionId,
          thread_id: threadId ?? null,
          run_id: runId ?? null,
          subagent_id: subagentId,
          model: data.model || model,
          model_display_name: data.modelDisplayName ?? null,
          is_byok: isByok,
          interaction_type: data.interactionType ?? null,
          initiator: data.initiator ?? null,
          input_tokens: inputTokens,
          output_tokens: outputTokens,
          cache_read_tokens: cacheReadTokens,
          cache_write_tokens: cacheWriteTokens,
          reasoning_tokens: reasoningTokens,
          cost,
          nano_aiu: nanoAiu,
          ai_credits_status: data.aiCreditsStatus ?? null,
          duration_ms: durationMs,
          api_call_id: data.apiCallId ?? null,
        });
      })
    );

    unsubscribers.push(
      session.on("session.usage_info", (evt: UsageInfoEvent) => {
        if (handle.aborted) return;
        const data = evt.data;
        if (!data) return;
        const currentTokens =
          typeof data.currentTokens === "number" && Number.isFinite(data.currentTokens)
            ? Math.max(0, Math.round(data.currentTokens))
            : 0;
        const tokenLimit =
          typeof data.tokenLimit === "number" && Number.isFinite(data.tokenLimit)
            ? Math.max(0, Math.round(data.tokenLimit))
            : 0;
        if (tokenLimit <= 0 && currentTokens <= 0) return;

        sendNotification("session.usage_info", {
          request_id: requestId,
          session_id: session.sessionId,
          thread_id: threadId ?? null,
          run_id: runId ?? null,
          subagent_id: evt.agentId?.trim() || null,
          current_tokens: currentTokens,
          token_limit: tokenLimit,
          messages_length:
            typeof data.messagesLength === "number" && Number.isFinite(data.messagesLength)
              ? Math.max(0, Math.round(data.messagesLength))
              : 0,
          system_tokens:
            typeof data.systemTokens === "number" && Number.isFinite(data.systemTokens)
              ? Math.max(0, Math.round(data.systemTokens))
              : null,
          conversation_tokens:
            typeof data.conversationTokens === "number" && Number.isFinite(data.conversationTokens)
              ? Math.max(0, Math.round(data.conversationTokens))
              : null,
          tool_definitions_tokens:
            typeof data.toolDefinitionsTokens === "number" &&
            Number.isFinite(data.toolDefinitionsTokens)
              ? Math.max(0, Math.round(data.toolDefinitionsTokens))
              : null,
        });
      })
    );

    try {
      const sendPayload: MessageOptions = { prompt };
      if (materialized.files.length > 0) {
        sendPayload.attachments = materialized.files;
      }

      const reply = await session.sendAndWait(sendPayload, timeoutMs);

      if (handle.aborted) {
        throw new Error("Session turn canceled by Jarvis host.");
      }

      const replyMsgId =
        typeof reply?.data?.messageId === "string" ? reply.data.messageId : null;
      const replyContent =
        typeof reply?.data?.content === "string" ? reply.data.content : "";
      const replyReasoning =
        typeof reply?.data?.reasoningText === "string" ? reply.data.reasoningText : "";

      const replyNorm = normalizeMessageForDedupe(replyContent);
      const alreadyCommitted =
        currentStreamedText.trim().length === 0 &&
        (Boolean(replyMsgId && committedMessageIds.has(replyMsgId)) ||
          (replyNorm.length > 0 &&
            replyNorm === lastCommittedTextNorm &&
            !hadToolActivitySinceLastCommit));

      if (alreadyCommitted) {
        return {
          session_id: session.sessionId,
          content: "",
          reasoning_text: renderFullPendingReasoning() || null,
          already_committed: true,
          tool_executions: Array.from(toolExecutions.values()),
        };
      }

      const finalText =
        currentStreamedText.trim().length > replyContent.trim().length
          ? currentStreamedText
          : replyContent || currentStreamedText || "";
      const finalReasoning = renderFullPendingReasoning(replyReasoning);

      if (!currentStreamedText && finalText) {
        sendNotification("session.delta", {
          request_id: requestId,
          session_id: session.sessionId,
          thread_id: threadId ?? null,
          run_id: runId ?? null,
          delta: finalText,
        });
      }

      return {
        session_id: session.sessionId,
        content: finalText,
        reasoning_text: finalReasoning || null,
        already_committed: false,
        tool_executions: Array.from(toolExecutions.values()),
      };
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      if (
        msg.toLowerCase().includes("disconnect") ||
        msg.toLowerCase().includes("connection")
      ) {
        activeSessions.delete(sessionId);
      }
      throw err;
    } finally {
      for (const unsub of unsubscribers) {
        try {
          unsub();
        } catch {
          // ignore unsubscribe errors
        }
      }
      if (managed.state.currentTurn?.requestId === requestId) {
        managed.state.currentTurn = null;
      }
      cancelPendingForTarget({ requestId });
    }
  } finally {
    activeRequests.delete(requestId);
    materialized.cleanup();
  }
}

async function handleSessionCancel(params: SessionCancelParams): Promise<{
  canceled: boolean;
  request_id: string | null;
  session_id: string | null;
}> {
  const requestId = params.request_id ? String(params.request_id) : "";
  const sessionId = params.session_id ? String(params.session_id) : "";
  let canceled = false;

  cancelPendingForTarget({
    requestId: requestId || undefined,
    sessionId: sessionId || undefined,
  });

  if (requestId) {
    const target = activeRequests.get(requestId);
    if (target) {
      await target.abort();
      canceled = true;
    }
  }

  if (sessionId) {
    for (const handle of activeRequests.values()) {
      if (handle.sessionId === sessionId) {
        await handle.abort();
        canceled = true;
      }
    }
    const managed = activeSessions.get(sessionId);
    if (managed) {
      try {
        await managed.session.abort();
        canceled = true;
      } catch {
        // ignore abort error if session is idle
      }
    }
  }

  return {
    canceled,
    request_id: requestId || null,
    session_id: sessionId || null,
  };
}

async function handleSessionDelete(params: SessionDeleteParams): Promise<{
  deleted: boolean;
  session_id: string;
}> {
  const sessionId = params.session_id?.trim() ?? "";
  if (!sessionId) {
    throw new Error("session.delete requires session_id.");
  }

  await handleSessionCancel({ session_id: sessionId });

  const managed = activeSessions.get(sessionId);
  if (managed) {
    activeSessions.delete(sessionId);
    try {
      await managed.session.disconnect();
    } catch {
      // ignore disconnect errors
    }
  }

  if (process.env.JARVIS_COPILOT_MOCK !== "1") {
    try {
      const client =
        sharedClient ??
        (await getSharedClient(Boolean(resolveByokProvider()))).client;
      await client.deleteSession(sessionId);
    } catch {
      // ignore not-found or already-deleted errors
    }
  }

  return { deleted: true, session_id: sessionId };
}

async function handleCopilotAuthStatus(): Promise<{
  is_authenticated: boolean;
  auth_type: string | null;
  host: string | null;
  login: string | null;
  status_message: string | null;
}> {
  if (process.env.JARVIS_COPILOT_MOCK === "1") {
    return {
      is_authenticated: true,
      auth_type: "mock",
      host: null,
      login: "mock-user",
      status_message: "Mock mode enabled",
    };
  }

  const { client } = await getSharedClient(false);
  const auth = await client.getAuthStatus();
  return {
    is_authenticated: Boolean(auth?.isAuthenticated),
    auth_type: auth?.authType ?? null,
    host: auth?.host ?? null,
    login: auth?.login ?? null,
    status_message: auth?.statusMessage ?? null,
  };
}

function formatQuotaLabel(key: string): string {
  switch (key.trim().toLowerCase()) {
    case "premium_interactions":
      return "Premium Requests";
    case "chat":
      return "Chat";
    case "completions":
      return "Code Completions";
    default:
      return key
        .split(/[_\-\s]+/)
        .filter(Boolean)
        .map((part) => part.charAt(0).toUpperCase() + part.slice(1))
        .join(" ");
  }
}

async function handleCopilotQuota(): Promise<{
  available: boolean;
  mode: string;
  note: string | null;
  snapshots: Array<{
    key: string;
    label: string;
    is_unlimited: boolean;
    entitlement_requests: number;
    used_requests: number;
    remaining_percentage: number;
    overage: number;
    overage_allowed: boolean;
    usage_allowed_when_exhausted: boolean;
    reset_date: string | null;
  }>;
}> {
  if (process.env.JARVIS_COPILOT_MOCK === "1") {
    return {
      available: true,
      mode: "mock",
      note: "Mock mode quota snapshot",
      snapshots: [
        {
          key: "premium_interactions",
          label: "Premium Requests",
          is_unlimited: false,
          entitlement_requests: 300,
          used_requests: 64,
          remaining_percentage: 78.7,
          overage: 0,
          overage_allowed: false,
          usage_allowed_when_exhausted: false,
          reset_date: new Date(Date.now() + 12 * 86_400_000).toISOString(),
        },
        {
          key: "chat",
          label: "Chat",
          is_unlimited: true,
          entitlement_requests: -1,
          used_requests: 0,
          remaining_percentage: 100,
          overage: 0,
          overage_allowed: false,
          usage_allowed_when_exhausted: true,
          reset_date: null,
        },
      ],
    };
  }

  const { client } = await getSharedClient(false);
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  const rpcAccount = (client as any)?.rpc?.account;
  if (!rpcAccount || typeof rpcAccount.getQuota !== "function") {
    return {
      available: false,
      mode: "unavailable",
      note: "account.getQuota RPC is not supported by this Copilot runtime version.",
      snapshots: [],
    };
  }

  const res = await rpcAccount.getQuota({});
  const rawMap = (res?.quotaSnapshots ?? {}) as Record<
    string,
    {
      isUnlimitedEntitlement?: boolean;
      entitlementRequests?: number;
      usedRequests?: number;
      remainingPercentage?: number;
      overage?: number;
      overageAllowedWithExhaustedQuota?: boolean;
      usageAllowedWithExhaustedQuota?: boolean;
      resetDate?: string;
    } | null
  >;

  const snapshots = Object.entries(rawMap)
    .filter(([, val]) => Boolean(val && typeof val === "object"))
    .map(([key, snap]) => ({
      key,
      label: formatQuotaLabel(key),
      is_unlimited: Boolean(snap?.isUnlimitedEntitlement),
      entitlement_requests:
        typeof snap?.entitlementRequests === "number" && Number.isFinite(snap.entitlementRequests)
          ? snap.entitlementRequests
          : 0,
      used_requests:
        typeof snap?.usedRequests === "number" && Number.isFinite(snap.usedRequests)
          ? snap.usedRequests
          : 0,
      remaining_percentage:
        typeof snap?.remainingPercentage === "number" && Number.isFinite(snap.remainingPercentage)
          ? Math.max(0, Math.min(100, snap.remainingPercentage))
          : 0,
      overage:
        typeof snap?.overage === "number" && Number.isFinite(snap.overage) ? snap.overage : 0,
      overage_allowed: Boolean(snap?.overageAllowedWithExhaustedQuota),
      usage_allowed_when_exhausted: Boolean(snap?.usageAllowedWithExhaustedQuota),
      reset_date: typeof snap?.resetDate === "string" && snap.resetDate.trim() ? snap.resetDate : null,
    }))
    .sort((a, b) => {
      const rank = (k: string) =>
        k === "premium_interactions" ? 0 : k === "chat" ? 1 : k === "completions" ? 2 : 3;
      return rank(a.key) - rank(b.key) || a.key.localeCompare(b.key);
    });

  return {
    available: snapshots.length > 0,
    mode: "github",
    note: snapshots.length > 0 ? null : "No quota snapshots returned for the signed-in GitHub account.",
    snapshots,
  };
}

async function handleCopilotModels(): Promise<{
  models: Array<{
    id: string;
    name: string;
    policy_state: string | null;
    billing_multiplier: number | null;
    supports_vision: boolean;
    supports_reasoning_effort: boolean;
  }>;
}> {
  if (process.env.JARVIS_COPILOT_MOCK === "1") {
    return {
      models: [
        {
          id: "gpt-4.1",
          name: "GPT-4.1 (Mock)",
          policy_state: "enabled",
          billing_multiplier: 0,
          supports_vision: true,
          supports_reasoning_effort: false,
        },
        {
          id: "claude-sonnet-4.5",
          name: "Claude Sonnet 4.5 (Mock)",
          policy_state: "enabled",
          billing_multiplier: 1,
          supports_vision: true,
          supports_reasoning_effort: true,
        },
        {
          id: "gpt-5",
          name: "GPT-5 (Mock)",
          policy_state: "enabled",
          billing_multiplier: 1,
          supports_vision: true,
          supports_reasoning_effort: true,
        },
      ],
    };
  }

  const { client } = await getSharedClient(false);
  const rawModels = await client.listModels();
  const list = Array.isArray(rawModels) ? rawModels : [];
  const filtered = list.filter((m) => {
    const id = typeof m?.id === "string" ? m.id.trim() : "";
    if (!id) return false;
    const state = m?.policy?.state;
    return state !== "disabled";
  });

  return {
    models: filtered.map((m) => ({
      id: m.id.trim(),
      name: (m.name ?? m.id).trim(),
      policy_state: m.policy?.state ?? null,
      billing_multiplier:
        typeof m.billing?.multiplier === "number" ? m.billing.multiplier : null,
      supports_vision: Boolean(m.capabilities?.supports?.vision),
      supports_reasoning_effort: Boolean(m.capabilities?.supports?.reasoningEffort),
    })),
  };
}

async function handleHarnessTools(params: HarnessToolsParams): Promise<{
  tools: Array<{ name: string; description: string }>;
}> {
  if (process.env.JARVIS_COPILOT_MOCK === "1") {
    return { tools: MOCK_BUILTIN_TOOLS };
  }

  const byokProvider = resolveByokProvider(params.provider);
  const { client } = await getSharedClient(Boolean(byokProvider));
  const listParams = params.model?.trim() ? { model: params.model.trim() } : {};
  const result = await client.rpc.tools.list(listParams);
  const tools = Array.isArray(result?.tools) ? result.tools : [];
  return {
    tools: tools.map((t) => ({
      name: t.name,
      description: t.description ?? "",
    })),
  };
}

async function handleSessionConfigure(params: SessionConfigureParams): Promise<{
  configured: boolean;
  session_id: string;
  permission_mode?: SessionPermissionMode;
  agent_mode?: SessionAgentMode;
}> {
  const sessionId = params.session_id?.trim() ?? "";
  if (!sessionId) {
    throw new Error("session.configure requires session_id.");
  }
  const managed = activeSessions.get(sessionId);
  if (!managed) {
    return { configured: false, session_id: sessionId };
  }
  const nextPerm = params.permission_mode
    ? normalizePermissionMode(params.permission_mode)
    : managed.state.permissionMode;
  const nextAgent = params.agent_mode
    ? normalizeAgentMode(params.agent_mode)
    : managed.state.agentMode;
  await applyLiveSessionModes(managed.session, managed.state, nextPerm, nextAgent);
  return {
    configured: true,
    session_id: sessionId,
    permission_mode: managed.state.permissionMode,
    agent_mode: managed.state.agentMode,
  };
}

// ---------------------------------------------------------------------------
// Minimal Stateless Completion Shim (for one-off callers like generate_agent)
// ---------------------------------------------------------------------------

async function handleComplete(
  requestId: string,
  params: CompleteParams
): Promise<{ content: string | null; tool_calls: ToolCallOut[] }> {
  const messages = params.messages ?? [];
  const systemChunks: string[] = [];
  if (params.system_instruction?.trim()) {
    systemChunks.push(params.system_instruction.trim());
  }
  const promptParts: string[] = [];
  const attachments: string[] = [];
  for (const m of messages) {
    if (m.role === "system") {
      if (m.content.trim()) systemChunks.push(m.content.trim());
    } else {
      promptParts.push(`[${m.role.toUpperCase()}]\n${m.content}`);
    }
    if (Array.isArray(m.images)) {
      attachments.push(...m.images);
    }
  }

  const ephemeralId = `jarvis-oneshot-${crypto.randomUUID()}`;
  try {
    const res = await handleSessionSend(requestId, {
      session_id: ephemeralId,
      model: params.model,
      prompt: promptParts.join("\n\n") || "Follow your system instructions.",
      attachments,
      system_instruction: systemChunks.join("\n\n") || undefined,
      permission_mode: "allow-all",
      agent_mode: "interactive",
      provider: params.provider,
      timeout_ms: params.timeout_ms ?? 120_000,
    });
    return { content: res.content, tool_calls: [] };
  } finally {
    await handleSessionDelete({ session_id: ephemeralId }).catch(() => {});
  }
}

// ---------------------------------------------------------------------------
// JSON-RPC Dispatcher
// ---------------------------------------------------------------------------

async function dispatchRpc(req: RpcRequest): Promise<void> {
  const id = req.id;

  if (req.method === "copilot.health") {
    const envByok = resolveByokProvider();
    sendResult(id, {
      ok: true,
      mock_mode: process.env.JARVIS_COPILOT_MOCK === "1",
      model:
        process.env.JARVIS_COPILOT_MODEL ||
        (envByok ? "gemini-4-hydrogen" : "gpt-4.1"),
      byok: envByok
        ? {
            enabled: true,
            type: envByok.type ?? "openai",
            wire_api: envByok.wireApi ?? "completions",
            base_url: envByok.baseUrl,
            has_key: Boolean(envByok.apiKey || envByok.bearerToken),
          }
        : { enabled: false },
      capabilities: {
        streaming: true,
        tools: true,
        vision_attachments: true,
        cancellation: true,
        concurrent_requests: true,
        byok: true,
        session_harness: true,
        mcp: true,
        permissions: true,
        user_input: true,
      },
      active_requests: activeRequests.size,
      active_sessions: activeSessions.size,
    });
    return;
  }

  if (req.method === "copilot.auth_status") {
    try {
      const result = await handleCopilotAuthStatus();
      sendResult(id, result);
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      sendError(id, -32000, msg);
    }
    return;
  }

  if (req.method === "copilot.quota") {
    try {
      const result = await handleCopilotQuota();
      sendResult(id, result);
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      sendError(id, -32000, msg);
    }
    return;
  }

  if (req.method === "copilot.models") {
    try {
      const result = await handleCopilotModels();
      sendResult(id, result);
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      sendError(id, -32000, msg);
    }
    return;
  }

  if (req.method === "harness.tools") {
    try {
      const result = await handleHarnessTools(
        (req.params ?? {}) as HarnessToolsParams
      );
      sendResult(id, result);
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      sendError(id, -32000, msg);
    }
    return;
  }

  if (req.method === "session.send") {
    const reqIdStr = String(id ?? crypto.randomUUID());
    try {
      const result = await handleSessionSend(
        reqIdStr,
        (req.params ?? {}) as SessionSendParams
      );
      sendResult(id, result);
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      const isCancel = msg.toLowerCase().includes("cancel");
      sendError(id, isCancel ? -32800 : -32000, msg);
    }
    return;
  }

  if (req.method === "session.configure") {
    try {
      const result = await handleSessionConfigure(
        (req.params ?? {}) as SessionConfigureParams
      );
      sendResult(id, result);
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      sendError(id, -32000, msg);
    }
    return;
  }

  if (req.method === "session.cancel") {
    try {
      const result = await handleSessionCancel(
        (req.params ?? {}) as SessionCancelParams
      );
      sendResult(id, result);
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      sendError(id, -32000, msg);
    }
    return;
  }

  if (req.method === "session.delete") {
    try {
      const result = await handleSessionDelete(
        (req.params ?? {}) as SessionDeleteParams
      );
      sendResult(id, result);
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      sendError(id, -32000, msg);
    }
    return;
  }

  if (req.method === "permission.respond") {
    const params = (req.params ?? {}) as PermissionRespondParams;
    const approvalId = params.approval_id ? String(params.approval_id) : "";
    const pending = approvalId ? pendingPermissions.get(approvalId) : undefined;
    if (pending) {
      pendingPermissions.delete(approvalId);
      const scope = normalizeApprovalScope(params.scope);
      const result: PermissionRequestResult = params.approved
        ? scope === "session"
          ? buildSessionApprovalDecision(pending.request, pending.promptRequest)
          : { kind: "approve-once", approvedInteractively: true }
        : {
            kind: "reject",
            feedback: params.note?.trim() || "Rejected by user",
          };
      pending.resolve(result);
      sendResult(id, { resolved: true, approval_id: approvalId, scope });
    } else {
      sendResult(id, { resolved: false, approval_id: approvalId });
    }
    return;
  }

  if (req.method === "user_input.respond") {
    const params = (req.params ?? {}) as UserInputRespondParams;
    const clarificationId = params.clarification_id
      ? String(params.clarification_id)
      : "";
    const pending = clarificationId
      ? pendingUserInputs.get(clarificationId)
      : undefined;
    if (pending) {
      pendingUserInputs.delete(clarificationId);
      pending.resolve({
        answer: params.dismissed
          ? "User dismissed the question."
          : (params.answer ?? ""),
        wasFreeform: Boolean(params.was_freeform ?? true),
      });
      sendResult(id, { resolved: true, clarification_id: clarificationId });
    } else {
      sendResult(id, { resolved: false, clarification_id: clarificationId });
    }
    return;
  }

  if (req.method === "tool.respond") {
    const params = (req.params ?? {}) as ToolRespondParams;
    const invocationId = params.invocation_id ? String(params.invocation_id) : "";
    const pending = invocationId
      ? pendingToolInvocations.get(invocationId)
      : undefined;
    if (pending) {
      pendingToolInvocations.delete(invocationId);
      const ok = params.ok !== false;
      const resultText =
        typeof params.result_text === "string"
          ? params.result_text
          : ok
            ? "ok"
            : params.error ?? "Tool execution failed";
      const errStr = params.error ? String(params.error) : "";
      const resultType = ok
        ? "success"
        : errStr.toLowerCase().startsWith("rejected")
          ? "rejected"
          : "failure";
      pending.resolve({
        textResultForLlm: resultText,
        resultType,
        ...(errStr ? { error: errStr } : {}),
      });
      sendResult(id, { resolved: true, invocation_id: invocationId });
    } else {
      sendResult(id, { resolved: false, invocation_id: invocationId });
    }
    return;
  }

  if (req.method === "copilot.cancel") {
    const params = (req.params ?? {}) as CancelParams;
    const targetId = params.request_id ? String(params.request_id) : "";
    const target = targetId ? activeRequests.get(targetId) : undefined;
    if (target) {
      await target.abort();
      sendResult(id, { canceled: true, request_id: targetId });
    } else {
      sendResult(id, { canceled: false, request_id: targetId });
    }
    return;
  }

  if (req.method === "copilot.complete") {
    const reqIdStr = String(id ?? crypto.randomUUID());
    try {
      const result = await handleComplete(
        reqIdStr,
        (req.params ?? {}) as CompleteParams
      );
      sendResult(id, result);
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      const isCancel = msg.toLowerCase().includes("cancel");
      sendError(id, isCancel ? -32800 : -32000, msg);
    }
    return;
  }

  sendError(id, -32601, `Unknown method: ${req.method}`);
}

async function shutdown(): Promise<void> {
  cancelPendingForTarget({ all: true });
  for (const handle of activeRequests.values()) {
    try {
      await handle.abort();
    } catch {
      // ignore
    }
  }
  activeRequests.clear();
  await disconnectAllManagedSessions();
  try {
    await sharedClient?.stop();
  } catch {
    // ignore
  }
}

async function main(): Promise<void> {
  const rl = readline.createInterface({
    input: process.stdin,
    crlfDelay: Infinity,
  });

  rl.on("line", (line) => {
    const trimmed = line.trim();
    if (!trimmed) return;

    let req: RpcRequest;
    try {
      req = JSON.parse(trimmed) as RpcRequest;
    } catch (err) {
      sendError(null, -32700, `Parse error: ${String(err)}`);
      return;
    }

    // Dispatch concurrently so parallel sessions, permissions, user input, and cancels never block each other
    void dispatchRpc(req);
  });

  rl.on("close", () => {
    void shutdown().finally(() => process.exit(0));
  });

  process.on("SIGINT", () => {
    void shutdown().finally(() => process.exit(0));
  });
  process.on("SIGTERM", () => {
    void shutdown().finally(() => process.exit(0));
  });
}

main().catch((err) => {
  process.stderr.write(`Fatal copilot-bridge error: ${String(err)}\n`);
  process.exit(1);
});
