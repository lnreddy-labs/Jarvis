import crypto from "node:crypto";
import type {
  CopilotClient,
  CopilotSession,
  CreateSessionOptions,
  CustomAgentConfig,
  MCPServerConfig,
  MessageOptions,
  NamedProviderConfig,
  PermissionHandler,
  ResumeSessionOptions,
  SessionOptionsBase,
} from "@microsoft/copilot-sdk";
import { materializeAttachments } from "./attachments.js";
import {
  DEFAULT_BYOK_VISION_CAPABILITIES,
  getCurrentSharedClient,
  getSharedClient,
  resolveByokProvider,
  resolveByokVision,
  stopSharedClient,
} from "./clientPool.js";
import { handleMockSessionSend } from "./mockMode.js";
import {
  createPermissionRequestHandler,
  normalizePermissionMode,
  type ApprovalScope,
  type SessionPermissionMode,
} from "./permissions.js";
import {
  BoundedMap,
  MAX_APPROVED_PATH_TOOL_CALLS,
  activeRequests,
  activeSessions,
  cancelPendingForTarget,
  hasPendingHumanGateForRequest,
  logSidecarDiagnostic,
  normalizeAgentMode,
  pendingPermissions,
  pendingUserInputs,
  sendNotification,
  sessionInitPromises,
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
  type SkillsListParams,
  type SkillsReloadParams,
  type SkillsToggleParams,
  type ToolCallOut,
  type TurnContext,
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

export { hasPendingHumanGateForRequest, sessionInitPromises };

export const DEFAULT_IDLE_TIMEOUT_MS = 300_000;
/**
 * Maximum 32-bit signed setTimeout delay (~24.85 days). Passed to SDK
 * `sendAndWait` so the SDK's own wall-clock timer never kills a turn while
 * waiting on human approval/clarification; the approval-aware idle watchdog
 * in `handleSessionSend` owns inactivity timeout enforcement.
 */
export const SDK_UNBOUNDED_SEND_TIMEOUT_MS = 2_147_483_647;

export const MAX_RESIDENT_SESSIONS = 24;
export const IDLE_SESSION_TTL_MS = 20 * 60_000;

let maxResidentSessionsLimit = MAX_RESIDENT_SESSIONS;
let idleSessionTtlMsLimit = IDLE_SESSION_TTL_MS;

export function configureSessionEvictionLimits(opts?: {
  maxResidentSessions?: number;
  idleSessionTtlMs?: number;
}): void {
  maxResidentSessionsLimit =
    typeof opts?.maxResidentSessions === "number" &&
    Number.isFinite(opts.maxResidentSessions) &&
    opts.maxResidentSessions >= 0
      ? Math.floor(opts.maxResidentSessions)
      : MAX_RESIDENT_SESSIONS;
  idleSessionTtlMsLimit =
    typeof opts?.idleSessionTtlMs === "number" &&
    Number.isFinite(opts.idleSessionTtlMs) &&
    opts.idleSessionTtlMs >= 0
      ? Math.floor(opts.idleSessionTtlMs)
      : IDLE_SESSION_TTL_MS;
}

export function isConnectionError(err: unknown): boolean {
  const msg = (err instanceof Error ? err.message : String(err)).toLowerCase();
  return (
    msg.includes("disconnect") ||
    msg.includes("connection") ||
    msg.includes("epipe") ||
    msg.includes("broken pipe") ||
    msg.includes("client is not running")
  );
}

export async function evictIdleSessions(options?: {
  maxResidentSessions?: number;
  idleTtlMs?: number;
  now?: number;
  excludeSessionId?: string;
}): Promise<string[]> {
  const now = options?.now ?? Date.now();
  const maxSessions = options?.maxResidentSessions ?? maxResidentSessionsLimit;
  const ttlMs = options?.idleTtlMs ?? idleSessionTtlMsLimit;
  const excludeSessionId = options?.excludeSessionId;
  const evicted: string[] = [];

  const disconnectCandidate = async (
    id: string,
    managed: ManagedSession,
    reason: "ttl" | "lru"
  ) => {
    // Re-check right before evicting so an active turn is never disrupted.
    if (managed.state.currentTurn !== null) return;
    if (activeSessions.get(id) !== managed) return;
    activeSessions.delete(id);
    evicted.push(id);
    logSidecarDiagnostic("info", "session.evicted", {
      sessionId: id,
      detail: `reason=${reason} active_sessions=${activeSessions.size}`,
    });
    try {
      await managed.session.disconnect();
    } catch {
      // ignore disconnect errors during idle eviction
    }
  };

  // Phase 1: Evict idle sessions past the idle TTL.
  if (ttlMs > 0) {
    const expired: Array<{ id: string; managed: ManagedSession }> = [];
    for (const [id, managed] of activeSessions.entries()) {
      if (id === excludeSessionId) continue;
      if (managed.state.currentTurn !== null) continue;
      if (sessionInitPromises.has(id)) continue;
      if (now - managed.lastActivityAt >= ttlMs) {
        expired.push({ id, managed });
      }
    }
    for (const item of expired) {
      await disconnectCandidate(item.id, item.managed, "ttl");
    }
  }

  // Phase 2: Enforce idle LRU cap while never evicting sessions with an active currentTurn.
  if (activeSessions.size > maxSessions) {
    const idleCandidates: Array<{ id: string; managed: ManagedSession }> = [];
    for (const [id, managed] of activeSessions.entries()) {
      if (id === excludeSessionId) continue;
      if (managed.state.currentTurn !== null) continue;
      if (sessionInitPromises.has(id)) continue;
      idleCandidates.push({ id, managed });
    }
    idleCandidates.sort(
      (a, b) => a.managed.lastActivityAt - b.managed.lastActivityAt
    );

    for (const item of idleCandidates) {
      if (activeSessions.size <= maxSessions) break;
      await disconnectCandidate(item.id, item.managed, "lru");
    }
  }

  return evicted;
}

export function composeEffectivePrompt(
  prompt: string,
  turnContext?: string | null
): string {
  const trimmedContext =
    typeof turnContext === "string" ? turnContext.trim() : "";
  return trimmedContext ? `${trimmedContext}\n\n${prompt}` : prompt;
}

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
    if (turn) {
      turn.lastActivityAt = Date.now();
    }

    return await new Promise<UserInputResponse>((resolve) => {
      pendingUserInputs.set(clarificationId, {
        clarificationId,
        sessionId: state.sessionId,
        requestId,
        resolve: (response) => {
          if (state.currentTurn && state.currentTurn.requestId === requestId) {
            state.currentTurn.lastActivityAt = Date.now();
          }
          resolve(response);
        },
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

export interface GetOrCreateManagedSessionOptions {
  client: CopilotClient;
  sessionId: string;
  model: string;
  workingDirectory: string | undefined;
  additionalDirectories: string[] | undefined;
  skillDirectories?: string[] | undefined;
  disabledSkills?: string[] | undefined;
  mcpServers: Record<string, MCPServerConfig> | undefined;
  customTools: IncomingCustomToolSpec[] | undefined;
  customAgents: CustomAgentConfig[] | undefined;
  selectedAgent: string | null;
  systemInstruction: string | undefined;
  permissionMode: SessionPermissionMode;
  agentMode: SessionAgentMode;
  byokProvider: NamedProviderConfig | undefined;
  byokVision?: boolean;
}

export interface SessionSendDependencies {
  getClient?: (isByok: boolean) => Promise<{ client: CopilotClient }>;
  stopClient?: () => Promise<void>;
  watchdogCheckIntervalMs?: number;
}

function touchManagedSession(sessionId: string, managed: ManagedSession): void {
  managed.lastActivityAt = Date.now();
  if (activeSessions.get(sessionId) === managed) {
    activeSessions.delete(sessionId);
    activeSessions.set(sessionId, managed);
  }
}

async function getOrCreateManagedSessionUnlocked(
  opts: GetOrCreateManagedSessionOptions
): Promise<ManagedSession> {
  const {
    client,
    sessionId,
    model,
    workingDirectory,
    additionalDirectories,
    skillDirectories,
    disabledSkills,
    mcpServers,
    customTools,
    customAgents,
    selectedAgent,
    systemInstruction,
    permissionMode,
    agentMode,
    byokProvider,
    byokVision,
  } = opts;

  const isByok = Boolean(byokProvider);
  const effectiveByokVision = isByok ? byokVision !== false : false;
  const normalizedSystemInstruction = systemInstruction?.trim() || undefined;
  const systemInstructionHash = sha256(normalizedSystemInstruction ?? "");
  const mcpHash = sha256(stableStringify(mcpServers ?? {}));
  const toolsHash = sha256(stableStringify(customTools ?? []));
  const customAgentsHash = sha256(stableStringify(customAgents ?? []));
  const providerHash = sha256(
    stableStringify(
      byokProvider ? { provider: byokProvider, vision: effectiveByokVision } : null
    )
  );
  const additionalDirectoriesHash = sha256(
    stableStringify(additionalDirectories ?? [])
  );
  const skillsConfigHash = sha256(
    stableStringify({
      directories: skillDirectories ?? [],
      disabledSkills: disabledSkills ?? [],
    })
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
      existing.systemInstructionHash === systemInstructionHash &&
      existing.mcpHash === mcpHash &&
      existing.toolsHash === toolsHash &&
      existing.customAgentsHash === customAgentsHash &&
      existing.isByok === isByok &&
      existing.providerHash === providerHash &&
      existing.additionalDirectoriesHash === additionalDirectoriesHash &&
      existing.skillsConfigHash === skillsConfigHash;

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
          touchManagedSession(sessionId, existing);
          return existing;
        }
        // Attempt live model switch on the resident session first
        try {
          await existing.session.setModel(model);
          existing.model = model;
          touchManagedSession(sessionId, existing);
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
    approvedPathToolCalls: new BoundedMap<string, ApprovalScope>(
      MAX_APPROVED_PATH_TOOL_CALLS
    ),
  };

  // Leave `tools.availableTools` and `agents.includedBuiltinAgents` UNSET so all
  // built-in tools, subagents, skills, and configured MCP server tools remain natively enabled.
  const baseConfig: SessionOptionsBase = {
    model,
    events: {
      streaming: true,
    },
    permissions: {
      mode: permissionMode,
      onRequest: createSessionPermissionHandler(state),
    },
    execution: {
      autopilot: {
        continuationEnabled: agentMode === "autopilot",
        maxContinues: 5,
      },
    },
    state: {
      infiniteSessions: { enabled: true },
    },
    tools: {
      search: {
        enabled: true,
        deferThreshold: 8,
      },
    },
    filesystem: {
      trackFileChanges: true,
    },
    github: {
      interactiveUser: true,
    },
    interaction: {
      onUserInputRequest: createSessionUserInputHandler(state),
    },
  };

  if (byokProvider) {
    baseConfig.inference = {
      providers: [byokProvider],
      defaultProvider: byokProvider.name,
      capabilities: effectiveByokVision
        ? DEFAULT_BYOK_VISION_CAPABILITIES
        : { supports: { vision: false } },
    };
    baseConfig.github = {
      ...baseConfig.github,
      capi: { enabled: false },
    };
  }
  if (normalizedSystemInstruction) {
    baseConfig.systemMessage = {
      mode: "append",
      content: normalizedSystemInstruction,
    };
  }
  if (workingDirectory) {
    baseConfig.workingDirectory = workingDirectory;
  }
  if (additionalDirectories && additionalDirectories.length > 0) {
    baseConfig.filesystem = {
      ...baseConfig.filesystem,
      additionalDirectories,
    };
  }
  if (mcpServers) {
    baseConfig.mcp = {
      servers: mcpServers,
    };
  }
  const sdkCustomTools = buildSdkCustomTools(customTools, state);
  if (sdkCustomTools) {
    baseConfig.tools = {
      ...baseConfig.tools,
      definitions: sdkCustomTools,
    };
  }
  if ((customAgents && customAgents.length > 0) || effectiveSelectedAgent) {
    baseConfig.agents = {
      ...(customAgents && customAgents.length > 0
        ? { definitions: customAgents }
        : {}),
      ...(effectiveSelectedAgent ? { selected: effectiveSelectedAgent } : {}),
    };
  }
  if (
    (skillDirectories && skillDirectories.length > 0) ||
    (disabledSkills && disabledSkills.length > 0)
  ) {
    baseConfig.skills = {
      ...(skillDirectories && skillDirectories.length > 0
        ? { directories: skillDirectories }
        : {}),
      ...(disabledSkills && disabledSkills.length > 0
        ? { disabledSkills }
        : {}),
    };
  }

  let session: CopilotSession;
  let resumed = false;
  try {
    const resumeConfig: ResumeSessionOptions = byokProvider
      ? { ...baseConfig }
      : {
          ...baseConfig,
          github: {
            ...baseConfig.github,
            capi: { enabled: true },
          },
          inference: {
            ...baseConfig.inference,
            defaultProvider: null,
          },
        };
    session = await client.resumeSession(sessionId, resumeConfig);
    resumed = true;
  } catch {
    const createConfig: CreateSessionOptions = {
      ...baseConfig,
      sessionId,
      ...(workingDirectory
        ? {
            filesystem: {
              ...baseConfig.filesystem,
              trustWorkingDirectory: "session",
            },
          }
        : {}),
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
    skillsConfigHash,
    systemInstructionHash,
    mcpHash,
    toolsHash,
    customAgentsHash,
    selectedAgent: effectiveSelectedAgent,
    providerHash,
    isByok,
    lastActivityAt: Date.now(),
    state,
  };
  activeSessions.set(sessionId, managed);
  await evictIdleSessions({ excludeSessionId: sessionId });
  return managed;
}

export async function getOrCreateManagedSession(
  opts: GetOrCreateManagedSessionOptions
): Promise<ManagedSession> {
  const { sessionId } = opts;

  while (true) {
    const inFlight = sessionInitPromises.get(sessionId);
    if (inFlight) {
      try {
        await inFlight;
      } catch {
        // Previous init failed; loop to attempt initialization for this caller.
      }
      continue;
    }

    let initPromise!: Promise<ManagedSession>;
    initPromise = (async () => {
      try {
        return await getOrCreateManagedSessionUnlocked(opts);
      } finally {
        if (sessionInitPromises.get(sessionId) === initPromise) {
          sessionInitPromises.delete(sessionId);
        }
      }
    })();

    sessionInitPromises.set(sessionId, initPromise);
    return await initPromise;
  }
}

// ---------------------------------------------------------------------------
// Session RPC Handlers (send / configure / cancel / delete / complete)
// ---------------------------------------------------------------------------

export async function handleSessionSend(
  requestId: string,
  params: SessionSendParams,
  deps?: SessionSendDependencies
): Promise<SessionSendResult> {
  const sessionId = params.session_id?.trim() || crypto.randomUUID();
  const threadId = params.thread_id;
  const runId = params.run_id?.trim() || undefined;
  const correlationId = params.correlation_id?.trim() || null;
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
  const byokVision = resolveByokVision(params.provider);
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
  const skillDirectories = Array.isArray(params.skill_directories)
    ? params.skill_directories
        .map((d) => String(d).trim())
        .filter((d) => d.length > 0)
    : undefined;
  const disabledSkills = Array.isArray(params.disabled_skills)
    ? params.disabled_skills
        .map((s) => String(s).trim())
        .filter((s) => s.length > 0)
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
  const effectivePrompt = composeEffectivePrompt(prompt, params.turn_context);
  const idleTimeoutMs =
    typeof params.idle_timeout_ms === "number" && params.idle_timeout_ms > 0
      ? params.idle_timeout_ms
      : typeof params.timeout_ms === "number" && params.timeout_ms > 0
        ? params.timeout_ms
        : DEFAULT_IDLE_TIMEOUT_MS;

  const materialized = materializeAttachments(
    Array.isArray(params.attachments) ? params.attachments : []
  );

  const stopClient = deps?.stopClient ?? stopSharedClient;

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

    const resolveClient = deps?.getClient ?? getSharedClient;
    let managed: ManagedSession;
    try {
      const { client } = await resolveClient(Boolean(byokProvider));
      if (handle.aborted) {
        throw new Error("Session turn canceled before Copilot session started.");
      }

      managed = await getOrCreateManagedSession({
        client,
        sessionId,
        model,
        workingDirectory,
        additionalDirectories,
        skillDirectories,
        disabledSkills,
        mcpServers,
        customTools: params.custom_tools,
        customAgents,
        selectedAgent,
        systemInstruction,
        permissionMode,
        agentMode,
        byokProvider,
        byokVision,
      });
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      if (isConnectionError(err)) {
        activeSessions.delete(sessionId);
        logSidecarDiagnostic("error", "session.connection_reset", {
          correlationId,
          runId,
          sessionId,
          requestId,
          detail: msg,
        });
        await stopClient();
      }
      throw err;
    }

    const session = managed.session;
    const turnStartedAt = Date.now();
    const turnContext: TurnContext = {
      requestId,
      sessionId: session.sessionId,
      threadId,
      runId,
      correlationId,
      lastActivityAt: turnStartedAt,
    };
    managed.lastActivityAt = turnStartedAt;
    managed.state.currentTurn = turnContext;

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
    const unsubscribeActivity = session.on(() => {
      if (!handle.aborted) {
        const now = Date.now();
        turnContext.lastActivityAt = now;
        managed.lastActivityAt = now;
      }
    });

    let settled = false;
    let timedOut = false;
    let timeoutError: Error | null = null;
    let watchdogTimer: ReturnType<typeof setInterval> | null = null;

    try {
      const sendPayload: MessageOptions = { prompt: effectivePrompt };
      if (materialized.files.length > 0) {
        sendPayload.attachments = materialized.files;
      }

      const sendPromise = session.sendAndWait(
        sendPayload,
        SDK_UNBOUNDED_SEND_TIMEOUT_MS
      );
      // Prevent unhandled rejection if the idle watchdog rejects first and
      // session.abort() later causes sendAndWait to reject.
      sendPromise.catch(() => {});

      const idleCheckIntervalMs =
        typeof deps?.watchdogCheckIntervalMs === "number" &&
        deps.watchdogCheckIntervalMs > 0
          ? deps.watchdogCheckIntervalMs
          : Math.max(10, Math.min(1_000, Math.floor(idleTimeoutMs / 4) || 10));

      const watchdogPromise = new Promise<never>((_resolve, reject) => {
        watchdogTimer = setInterval(() => {
          if (settled || handle.aborted) {
            return;
          }
          const now = Date.now();
          if (hasPendingHumanGateForRequest(requestId)) {
            // Human approval or clarification is actively pending: pause/reset
            // the idle clock so waits > 5 minutes are never killed.
            turnContext.lastActivityAt = now;
            managed.lastActivityAt = now;
            return;
          }
          if (now - turnContext.lastActivityAt >= idleTimeoutMs) {
            timedOut = true;
            settled = true;
            if (watchdogTimer) {
              clearInterval(watchdogTimer);
              watchdogTimer = null;
            }
            cancelPendingForTarget({ requestId, sessionId: session.sessionId });
            timeoutError = new Error(
              `Session turn timed out after ${idleTimeoutMs}ms of inactivity.`
            );
            logSidecarDiagnostic("warn", "session.idle_timeout", {
              correlationId,
              runId,
              sessionId: session.sessionId,
              requestId,
              detail: timeoutError.message,
            });
            reject(timeoutError);
            try {
              const abortPromise = session.abort();
              if (abortPromise && typeof abortPromise.catch === "function") {
                abortPromise.catch(() => {
                  // ignore abort race on idle timeout
                });
              }
            } catch {
              // ignore synchronous abort error on idle timeout
            }
          }
        }, idleCheckIntervalMs);
      });

      const reply = await Promise.race([sendPromise, watchdogPromise]);
      settled = true;

      if (handle.aborted) {
        throw new Error("Session turn canceled by Jarvis host.");
      }

      return turnEvents.buildFinalResult(reply);
    } catch (err) {
      if (timedOut && timeoutError) {
        throw timeoutError;
      }
      const msg = err instanceof Error ? err.message : String(err);
      if (isConnectionError(err)) {
        activeSessions.delete(sessionId);
        logSidecarDiagnostic("error", "session.connection_reset", {
          correlationId,
          runId,
          sessionId,
          requestId,
          detail: msg,
        });
        await stopClient();
      } else {
        logSidecarDiagnostic("error", "session.send_error", {
          correlationId,
          runId,
          sessionId,
          requestId,
          detail: msg,
        });
      }
      throw err;
    } finally {
      settled = true;
      if (watchdogTimer) {
        clearInterval(watchdogTimer);
        watchdogTimer = null;
      }
      try {
        unsubscribeActivity();
      } catch {
        // ignore unsubscribe errors
      }
      turnEvents.unsubscribe();
      managed.lastActivityAt = Date.now();
      if (managed.state.currentTurn?.requestId === requestId) {
        managed.state.currentTurn = null;
      }
      if (managed.state.currentTurn === null) {
        managed.state.approvedPathToolCalls.clear();
      }
      cancelPendingForTarget({ requestId });
      if (activeSessions.size > maxResidentSessionsLimit) {
        await evictIdleSessions();
      }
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
  touchManagedSession(sessionId, managed);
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

  const inFlightInit = sessionInitPromises.get(sessionId);
  if (inFlightInit) {
    await inFlightInit.catch(() => {});
  }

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

// ---------------------------------------------------------------------------
// Live Skill Management RPC Handlers (list / reload / toggle)
// ---------------------------------------------------------------------------

function resolveTargetManagedSessions(sessionId?: string): ManagedSession[] {
  const trimmed = sessionId?.trim() ?? "";
  if (trimmed) {
    const managed = activeSessions.get(trimmed);
    return managed ? [managed] : [];
  }
  return Array.from(activeSessions.values());
}

export async function handleSkillsList(params: SkillsListParams): Promise<{
  session_id: string | null;
  skills: Array<{
    name: string;
    description: string;
    source: string | null;
    path: string | null;
    user_invocable: boolean;
    enabled: boolean;
  }>;
}> {
  const targets = resolveTargetManagedSessions(params.session_id);
  const target = targets.length > 0 ? targets[targets.length - 1] : undefined;
  if (!target) {
    return { session_id: params.session_id?.trim() || null, skills: [] };
  }
  const res = await target.session.rpc.skills.list();
  const skills = Array.isArray(res?.skills)
    ? res.skills.map((s) => ({
        name: s.name,
        description: s.description ?? "",
        source: s.source ?? null,
        path: s.path ?? null,
        user_invocable: Boolean(s.userInvocable),
        enabled: Boolean(s.enabled),
      }))
    : [];
  return { session_id: target.sessionId, skills };
}

export async function handleSkillsReload(params: SkillsReloadParams): Promise<{
  reloaded_sessions: string[];
  warnings: string[];
  errors: string[];
}> {
  const targets = resolveTargetManagedSessions(params.session_id);
  const reloadedSessions: string[] = [];
  const warnings: string[] = [];
  const errors: string[] = [];

  for (const managed of targets) {
    try {
      const diag = await managed.session.rpc.skills.reload();
      reloadedSessions.push(managed.sessionId);
      if (Array.isArray(diag?.warnings)) {
        warnings.push(...diag.warnings);
      }
      if (Array.isArray(diag?.errors)) {
        errors.push(...diag.errors);
      }
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      errors.push(`session ${managed.sessionId}: ${msg}`);
    }
  }

  return {
    reloaded_sessions: reloadedSessions,
    warnings: Array.from(new Set(warnings)),
    errors: Array.from(new Set(errors)),
  };
}

export async function handleSkillsToggle(params: SkillsToggleParams): Promise<{
  name: string;
  enabled: boolean;
  updated_sessions: string[];
  errors: string[];
}> {
  const name = params.name?.trim() ?? "";
  if (!name) {
    throw new Error("skills.toggle requires a non-empty skill name.");
  }
  const enabled = params.enabled !== false;
  const targets = resolveTargetManagedSessions(params.session_id);
  const updatedSessions: string[] = [];
  const errors: string[] = [];

  for (const managed of targets) {
    try {
      if (enabled) {
        await managed.session.rpc.skills.enable({ name });
      } else {
        await managed.session.rpc.skills.disable({ name });
      }
      updatedSessions.push(managed.sessionId);
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      errors.push(`session ${managed.sessionId}: ${msg}`);
    }
  }

  return {
    name,
    enabled,
    updated_sessions: updatedSessions,
    errors,
  };
}

