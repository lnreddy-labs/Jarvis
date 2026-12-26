import crypto from "node:crypto";
import * as readline from "node:readline";
import type { PermissionRequestResult } from "@github/copilot-sdk";
import {
  disconnectAllManagedSessions,
  handleCopilotAuthStatus,
  handleCopilotModels,
  handleCopilotQuota,
  handleHarnessTools,
  resolveByokProvider,
  stopSharedClient,
} from "./clientPool.js";
import {
  buildSessionApprovalDecision,
  normalizeApprovalScope,
} from "./permissions.js";
import {
  activeRequests,
  activeSessions,
  cancelPendingForTarget,
  pendingPermissions,
  pendingToolInvocations,
  pendingUserInputs,
  sendError,
  sendResult,
  type CancelParams,
  type CompleteParams,
  type HarnessToolsParams,
  type PermissionRespondParams,
  type RpcRequest,
  type SessionCancelParams,
  type SessionConfigureParams,
  type SessionDeleteParams,
  type SessionSendParams,
  type ToolRespondParams,
  type UserInputRespondParams,
} from "./protocol.js";
import {
  handleComplete,
  handleSessionCancel,
  handleSessionConfigure,
  handleSessionDelete,
  handleSessionSend,
} from "./sessions.js";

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
  await stopSharedClient();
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
