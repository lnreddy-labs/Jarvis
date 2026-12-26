import crypto from "node:crypto";
import type {
  CopilotClient,
  CopilotSession,
  CustomAgentConfig,
  MCPServerConfig,
  MessageOptions,
  PermissionHandler,
  ProviderConfig,
  ResumeSessionConfig,
  SessionConfig,
  SessionConfigBase,
} from "@github/copilot-sdk";
import { materializeAttachments } from "./attachments.js";
import {
  getCurrentSharedClient,
  getSharedClient,
  resolveByokProvider,
} from "./clientPool.js";
import { handleMockSessionSend } from "./mockMode.js";
import {
  createPermissionRequestHandler,
  normalizePermissionMode,
  type SessionPermissionMode,
} from "./permissions.js";
import {
  activeRequests,
  activeSessions,
  cancelPendingForTarget,
  normalizeAgentMode,
  pendingPermissions,
  pendingUserInputs,
  sendNotification,
  sha256,
  stableStringify,
  type ActiveRequestHandle,
  type CompleteParams,
  type IncomingCustomToolSpec,
  type ManagedSession,
  type ManagedSessionState,
  type SessionAgentMode,
  type SessionCancelParams,
  type SessionConfigureParams,
  type SessionDeleteParams,
  type SessionSendParams,
  type SessionSendResult,
  type ToolCallOut,
  type UserInputHandler,
  type UserInputRequest,
  type UserInputResponse,
} from "./protocol.js";
import { attachTurnEventListeners } from "./sessionEvents.js";
import {
  buildSdkCustomTools,
  normalizeCustomAgents,
  normalizeMcpServers,
} from "./tools.js";

// ---------------------------------------------------------------------------
// Native Copilot SDK Session Handlers (Permissions & User Input)
// ---------------------------------------------------------------------------

export function createSessionPermissionHandler(
  state: ManagedSessionState
): PermissionHandler {
  return createPermissionRequestHandler({
    state,
    pendingPermissions,
    sendPermissionRequest: (payload) => {
      sendNotification("session.permission_request", { ...payload });
    },
  });
}

export function createSessionUserInputHandler(
  state: ManagedSessionState
): UserInputHandler {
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

// ---------------------------------------------------------------------------
// Managed Session Lifecycle (Create / Resume / Live Reconfigure)
// ---------------------------------------------------------------------------

export async function applyLiveSessionModes(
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

export async function getOrCreateManagedSession(opts: {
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

// ---------------------------------------------------------------------------
// Session RPC Handlers (send / configure / cancel / delete / complete)
// ---------------------------------------------------------------------------

export async function handleSessionSend(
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
        handle,
        Boolean(byokProvider)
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

    const turnEvents = attachTurnEventListeners({
      session,
      requestId,
      threadId,
      runId,
      model,
      isByokDefault: Boolean(byokProvider),
      handle,
    });

    try {
      const sendPayload: MessageOptions = { prompt };
      if (materialized.files.length > 0) {
        sendPayload.attachments = materialized.files;
      }

      const reply = await session.sendAndWait(sendPayload, timeoutMs);

      if (handle.aborted) {
        throw new Error("Session turn canceled by Jarvis host.");
      }

      return turnEvents.buildFinalResult(reply);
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
      turnEvents.unsubscribe();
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

export async function handleSessionConfigure(params: SessionConfigureParams): Promise<{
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

export async function handleSessionCancel(params: SessionCancelParams): Promise<{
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

export async function handleSessionDelete(params: SessionDeleteParams): Promise<{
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
        getCurrentSharedClient() ??
        (await getSharedClient(Boolean(resolveByokProvider()))).client;
      await client.deleteSession(sessionId);
    } catch {
      // ignore not-found or already-deleted errors
    }
  }

  return { deleted: true, session_id: sessionId };
}

// ---------------------------------------------------------------------------
// Minimal Stateless Completion Shim (for one-off callers like generate_agent)
// ---------------------------------------------------------------------------

export async function handleComplete(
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
