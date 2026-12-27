import crypto from "node:crypto";
import type {
  PermissionHandler,
  PermissionRequest,
  PermissionRequestResult,
  SessionPermissionOptions,
} from "@microsoft/copilot-sdk";

export type PermissionHandlerInvocation = Parameters<PermissionHandler>[1];
export type NativePermissionMode = NonNullable<SessionPermissionOptions["mode"]>;
export type SessionPermissionMode = NativePermissionMode;
export type ApprovalScope = "once" | "session";

export type AdvisoryJudgeAssessment = {
  status: string;
  recommendation: string | null;
  rationale: string | null;
};

export type PermissionRequestPayload = {
  request_id: string;
  session_id: string;
  thread_id: string | null;
  run_id: string | null;
  approval_id: string;
  kind: string;
  tool_name: string;
  tool_args: PermissionRequest;
  reason: string;
  permission_mode: SessionPermissionMode;
  outside_workspace: boolean;
  advisory_judge: AdvisoryJudgeAssessment | null;
};

export interface PermissionTurnContext {
  requestId: string;
  sessionId: string;
  threadId?: string;
  runId?: string;
  lastActivityAt?: number;
}

export interface PermissionSessionState {
  sessionId: string;
  permissionMode: SessionPermissionMode;
  currentTurn: PermissionTurnContext | null;
  approvedPathToolCalls: Map<string, ApprovalScope>;
}

export interface PendingPermissionEntry {
  approvalId: string;
  sessionId: string;
  requestId: string;
  request: PermissionRequest;
  promptRequest?: PermissionHandlerInvocation["promptRequest"];
  resolve: (result: PermissionRequestResult) => void;
}

export function normalizePermissionMode(mode?: string): SessionPermissionMode {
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

export function normalizeApprovalScope(scope?: string): ApprovalScope {
  const s = scope?.trim().toLowerCase();
  if (s === "session" || s === "agent_tool" || s === "approve-for-session") {
    return "session";
  }
  return "once";
}

export function isOutsideWorkspacePrompt(
  invocation?: PermissionHandlerInvocation
): boolean {
  const promptReq = invocation?.promptRequest as
    | { kind?: string; paths?: string[] }
    | undefined;
  return promptReq?.kind === "path";
}

export function extractAdvisoryJudge(
  invocation?: PermissionHandlerInvocation
): AdvisoryJudgeAssessment | null {
  const assessment = invocation?.assistedApprovalAssessment;
  if (!assessment) return null;

  const status =
    typeof assessment.status === "string" && assessment.status.trim()
      ? assessment.status.trim()
      : "";
  const rawRecommendation =
    "recommendation" in assessment ? assessment.recommendation : undefined;
  const rawRationale =
    "rationale" in assessment ? assessment.rationale : undefined;

  const recommendation =
    typeof rawRecommendation === "string" && rawRecommendation.trim()
      ? rawRecommendation.trim()
      : null;
  const rationale =
    typeof rawRationale === "string" && rawRationale.trim()
      ? rawRationale.trim()
      : null;

  if (!status && !recommendation && !rationale) {
    return null;
  }

  return {
    status: status || "unknown",
    recommendation,
    rationale,
  };
}

export function deriveToolName(
  request: PermissionRequest,
  platform: NodeJS.Platform = process.platform
): string {
  switch (request.kind) {
    case "shell":
      return platform === "win32" ? "powershell" : "bash";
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

export function derivePermissionReason(
  request: PermissionRequest,
  invocation?: PermissionHandlerInvocation,
  platform: NodeJS.Platform = process.platform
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
      base = `Permission requested (${deriveToolName(request, platform)})`;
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

export function buildSessionApprovalDecision(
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

export function buildPermissionRequestPayload(args: {
  requestId: string;
  sessionId: string;
  threadId?: string | null;
  runId?: string | null;
  approvalId: string;
  permissionMode: SessionPermissionMode;
  request: PermissionRequest;
  invocation?: PermissionHandlerInvocation;
  platform?: NodeJS.Platform;
}): PermissionRequestPayload {
  const platform = args.platform ?? process.platform;
  return {
    request_id: args.requestId,
    session_id: args.sessionId,
    thread_id: args.threadId ?? null,
    run_id: args.runId ?? null,
    approval_id: args.approvalId,
    kind: args.request.kind,
    tool_name: deriveToolName(args.request, platform),
    tool_args: args.request,
    reason: derivePermissionReason(args.request, args.invocation, platform),
    permission_mode: args.permissionMode,
    outside_workspace: isOutsideWorkspacePrompt(args.invocation),
    advisory_judge: extractAdvisoryJudge(args.invocation),
  };
}

export function createPermissionRequestHandler(options: {
  state: PermissionSessionState;
  pendingPermissions: Map<string, PendingPermissionEntry>;
  sendPermissionRequest: (payload: PermissionRequestPayload) => void;
  generateApprovalId?: () => string;
  platform?: NodeJS.Platform;
}): PermissionHandler {
  const {
    state,
    pendingPermissions,
    sendPermissionRequest,
    generateApprovalId = () => crypto.randomUUID(),
    platform = process.platform,
  } = options;

  return async (
    request: PermissionRequest,
    invocation: PermissionHandlerInvocation
  ): Promise<PermissionRequestResult> => {
    // Deduplicate back-to-back outside-workspace `path` + same-kind checks for
    // the exact same toolCallId only after jarvisd already approved that exact
    // permission kind. Key by `${toolCallId}:${normalizedKind}` so approving a
    // `path` or `read` prompt NEVER skips PolicyEngine for a subsequent `write`
    // or `shell` check on the same toolCallId.
    const toolCallId =
      typeof request.toolCallId === "string" ? request.toolCallId : "";
    const normalizedKind =
      typeof (request as { kind?: unknown }).kind === "string"
        ? String((request as { kind?: unknown }).kind).trim().toLowerCase()
        : "";
    const promptReq = invocation?.promptRequest as
      | { kind?: string; accessKind?: string }
      | undefined;
    const promptKind = promptReq?.kind;
    const promptAccessKind =
      typeof promptReq?.accessKind === "string"
        ? promptReq.accessKind.trim().toLowerCase()
        : "";
    const cacheKey =
      toolCallId && normalizedKind ? `${toolCallId}:${normalizedKind}` : "";
    if (
      cacheKey &&
      normalizedKind !== "path" &&
      promptKind !== "path" &&
      state.approvedPathToolCalls.has(cacheKey)
    ) {
      const priorScope = state.approvedPathToolCalls.get(cacheKey) ?? "once";
      state.approvedPathToolCalls.delete(cacheKey);
      return priorScope === "session"
        ? buildSessionApprovalDecision(request, invocation?.promptRequest)
        : { kind: "approve-once", approvedInteractively: true };
    }

    // Route every permission request (including `"assisted"` LLM judge approvals,
    // `"read"` requests, and any `"allow-all"` fallback callbacks) through jarvisd's
    // `session.permission_request` RPC so Layer 2 `PolicyEngine` remains the sole
    // policy & audit authority (enforcing Standing Rules, `denied_tools`, dry-run
    // guarantees, capability clamps, and `PolicyDecisionRecorded` audit logs).
    const turn = state.currentTurn;
    const approvalId = generateApprovalId();
    const requestId = turn?.requestId ?? "";
    if (turn) {
      turn.lastActivityAt = Date.now();
    }

    return await new Promise<PermissionRequestResult>((resolve) => {
      pendingPermissions.set(approvalId, {
        approvalId,
        sessionId: state.sessionId,
        requestId,
        request,
        promptRequest: invocation?.promptRequest,
        resolve: (result) => {
          if (state.currentTurn && state.currentTurn.requestId === requestId) {
            state.currentTurn.lastActivityAt = Date.now();
          }
          if (
            cacheKey &&
            normalizedKind !== "path" &&
            promptKind === "path" &&
            (!promptAccessKind || promptAccessKind === normalizedKind) &&
            (result.kind === "approve-once" ||
              result.kind === "approve-for-session")
          ) {
            state.approvedPathToolCalls.set(
              cacheKey,
              result.kind === "approve-for-session" ? "session" : "once"
            );
          }
          resolve(result);
        },
      });

      sendPermissionRequest(
        buildPermissionRequestPayload({
          requestId,
          sessionId: state.sessionId,
          threadId: turn?.threadId ?? null,
          runId: turn?.runId ?? null,
          approvalId,
          permissionMode: state.permissionMode,
          request,
          invocation,
          platform,
        })
      );
    });
  };
}
