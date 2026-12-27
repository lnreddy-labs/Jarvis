import crypto from "node:crypto";
import type {
  PermissionRequest,
  PermissionRequestResult,
  ToolResultObject,
} from "@microsoft/copilot-sdk";
import { normalizePermissionMode } from "./permissions.js";
import {
  pendingPermissions,
  pendingToolInvocations,
  pendingUserInputs,
  sendNotification,
  truncatePreview,
  type ActiveRequestHandle,
  type SessionSendParams,
  type SessionSendResult,
  type ToolExecutionRecord,
  type UserInputResponse,
} from "./protocol.js";
import { normalizeCustomAgents } from "./tools.js";

// ---------------------------------------------------------------------------
// Mock Runtime Catalogs & Status Snapshots
// ---------------------------------------------------------------------------

export const MOCK_BUILTIN_TOOLS: Array<{ name: string; description: string }> = [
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

export function getMockAuthStatus(): {
  is_authenticated: boolean;
  auth_type: string | null;
  host: string | null;
  login: string | null;
  status_message: string | null;
} {
  return {
    is_authenticated: true,
    auth_type: "mock",
    host: null,
    login: "mock-user",
    status_message: "Mock mode enabled",
  };
}

export function getMockQuota(): {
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
} {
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

export function getMockModels(): {
  models: Array<{
    id: string;
    name: string;
    policy_state: string | null;
    billing_multiplier: number | null;
    supports_vision: boolean;
    supports_reasoning_effort: boolean;
  }>;
} {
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

// ---------------------------------------------------------------------------
// Mock Turn & Permission Simulation
// ---------------------------------------------------------------------------

export async function handleMockSessionSend(
  requestId: string,
  params: SessionSendParams,
  handle: ActiveRequestHandle,
  mockIsByok: boolean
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
    if (permissionMode === "manual" || permissionMode === "assisted") {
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
          permission_mode: permissionMode,
          outside_workspace: false,
          advisory_judge:
            permissionMode === "assisted"
              ? {
                  status: "completed",
                  recommendation: "approve",
                  rationale: "Read-only directory listing in mock assisted mode",
                }
              : null,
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
  if (
    lowerPrompt.includes("mock_custom_tool") &&
    Array.isArray(params.custom_tools) &&
    params.custom_tools.length > 0
  ) {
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
