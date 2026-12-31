import assert from "node:assert/strict";
import { afterEach, beforeEach, describe, it } from "node:test";
import {
  BoundedMap,
  MAX_APPROVED_PATH_TOOL_CALLS,
  activeRequests,
  activeSessions,
  hasPendingHumanGateForRequest,
  pendingPermissions,
  pendingToolInvocations,
  pendingUserInputs,
  sessionInitPromises,
} from "../dist/protocol.js";
import {
  IDLE_SESSION_TTL_MS,
  MAX_RESIDENT_SESSIONS,
  SDK_UNBOUNDED_SEND_TIMEOUT_MS,
  composeEffectivePrompt,
  configureSessionEvictionLimits,
  evictIdleSessions,
  getOrCreateManagedSession,
  handleSessionSend,
  handleSkillsList,
  handleSkillsReload,
  handleSkillsToggle,
} from "../dist/sessions.js";

function delay(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

function createFakeSession(sessionId, options = {}) {
  const typedListeners = new Map();
  const wildcardListeners = new Set();
  const sentPayloads = [];
  const sendTimeouts = [];
  let abortCalls = 0;
  let disconnectCalls = 0;
  let setModelCalls = [];

  const session = {
    sessionId,
    sentPayloads,
    sendTimeouts,
    get abortCalls() {
      return abortCalls;
    },
    get disconnectCalls() {
      return disconnectCalls;
    },
    get setModelCalls() {
      return setModelCalls;
    },
    rpc: {
      permissions: {
        setMode: async () => {},
      },
      mode: {
        set: async () => {},
      },
      agent: {
        select: async () => {},
        deselect: async () => {},
      },
      skills: {
        list: async () => ({
          skills: options.skillsList ?? [],
        }),
        reload: async () => {
          if (typeof options.onSkillsReload === "function") {
            return await options.onSkillsReload(sessionId);
          }
          return { warnings: [], errors: [] };
        },
        enable: async (p) => {
          if (typeof options.onSkillsToggle === "function") {
            await options.onSkillsToggle(sessionId, p.name, true);
          }
        },
        disable: async (p) => {
          if (typeof options.onSkillsToggle === "function") {
            await options.onSkillsToggle(sessionId, p.name, false);
          }
        },
      },
    },
    on(eventTypeOrHandler, maybeHandler) {
      if (typeof eventTypeOrHandler === "string" && typeof maybeHandler === "function") {
        if (!typedListeners.has(eventTypeOrHandler)) {
          typedListeners.set(eventTypeOrHandler, new Set());
        }
        typedListeners.get(eventTypeOrHandler).add(maybeHandler);
        return () => {
          typedListeners.get(eventTypeOrHandler)?.delete(maybeHandler);
        };
      }
      wildcardListeners.add(eventTypeOrHandler);
      return () => {
        wildcardListeners.delete(eventTypeOrHandler);
      };
    },
    emit(event) {
      const typed = typedListeners.get(event.type);
      if (typed) {
        for (const fn of typed) fn(event);
      }
      for (const fn of wildcardListeners) fn(event);
    },
    async sendAndWait(payload, timeout) {
      sentPayloads.push(payload);
      sendTimeouts.push(timeout);
      if (typeof options.onSendAndWait === "function") {
        return await options.onSendAndWait(payload, timeout, session);
      }
      return {
        type: "assistant.message",
        data: {
          messageId: `msg-${sentPayloads.length}`,
          content: `reply:${payload.prompt}`,
        },
      };
    },
    async setModel(nextModel) {
      setModelCalls.push(nextModel);
    },
    async abort() {
      abortCalls += 1;
      if (typeof options.onAbort === "function") {
        await options.onAbort();
      }
    },
    async disconnect() {
      disconnectCalls += 1;
    },
  };

  return session;
}

function createFakeClient(options = {}) {
  let resumeCalls = 0;
  let createCalls = 0;
  const createdSessions = [];
  const createConfigs = [];

  const client = {
    get resumeCalls() {
      return resumeCalls;
    },
    get createCalls() {
      return createCalls;
    },
    createdSessions,
    createConfigs,
    async resumeSession(sessionId, config) {
      resumeCalls += 1;
      if (options.resumeDelayMs) {
        await delay(options.resumeDelayMs);
      }
      if (options.allowResume) {
        const s = createFakeSession(sessionId, options.sessionOptions);
        createdSessions.push(s);
        createConfigs.push(config);
        return s;
      }
      throw new Error("session not found");
    },
    async createSession(config) {
      createCalls += 1;
      if (options.createDelayMs) {
        await delay(options.createDelayMs);
      }
      if (typeof options.onCreateSession === "function") {
        return await options.onCreateSession(config);
      }
      const s = createFakeSession(config.sessionId, options.sessionOptions);
      createdSessions.push(s);
      createConfigs.push(config);
      return s;
    },
    async deleteSession() {},
  };

  return client;
}

describe("copilot-bridge sessions P0-6 / P0-8 / P0-9", () => {
  const originalStdoutWrite = process.stdout.write.bind(process.stdout);
  let capturedNotifications = [];

  beforeEach(() => {
    capturedNotifications = [];
    process.stdout.write = (chunk, encoding, cb) => {
      const text = typeof chunk === "string" ? chunk : chunk.toString("utf8");
      if (text.trimStart().startsWith('{"jsonrpc":"2.0"')) {
        try {
          capturedNotifications.push(JSON.parse(text));
        } catch {
          // ignore non-json fragments
        }
        if (typeof encoding === "function") encoding();
        else if (typeof cb === "function") cb();
        return true;
      }
      return originalStdoutWrite(chunk, encoding, cb);
    };
  });

  afterEach(() => {
    process.stdout.write = originalStdoutWrite;
    configureSessionEvictionLimits();
    activeSessions.clear();
    activeRequests.clear();
    sessionInitPromises.clear();
    pendingPermissions.clear();
    pendingUserInputs.clear();
    pendingToolInvocations.clear();
  });

  it("P0-6: deduplicates concurrent getOrCreateManagedSession calls for the same sessionId", async () => {
    const client = createFakeClient({ createDelayMs: 40 });
    const baseOpts = {
      client,
      sessionId: "sess-concurrent-1",
      model: "gpt-4.1",
      workingDirectory: "/tmp/work",
      additionalDirectories: undefined,
      mcpServers: undefined,
      customTools: undefined,
      customAgents: undefined,
      selectedAgent: null,
      systemInstruction: "Base static instruction",
      permissionMode: "manual",
      agentMode: "interactive",
      byokProvider: undefined,
    };

    const [m1, m2, m3] = await Promise.all([
      getOrCreateManagedSession(baseOpts),
      getOrCreateManagedSession(baseOpts),
      getOrCreateManagedSession(baseOpts),
    ]);

    assert.equal(client.createCalls, 1, "only one CopilotSession should be created");
    assert.equal(client.resumeCalls, 1, "only one resume attempt should occur");
    assert.equal(m1, m2, "concurrent callers must share the exact same ManagedSession");
    assert.equal(m2, m3);
    assert.equal(sessionInitPromises.size, 0, "in-flight map must be cleaned up in finally");
  });

  it("P0-6: cleans up sessionInitPromises when session initialization fails so retries succeed", async () => {
    let attempts = 0;
    const client = createFakeClient({
      onCreateSession: async (config) => {
        attempts += 1;
        if (attempts === 1) {
          await delay(15);
          throw new Error("transient init failure");
        }
        return createFakeSession(config.sessionId);
      },
    });

    const opts = {
      client,
      sessionId: "sess-retry-1",
      model: "gpt-4.1",
      workingDirectory: undefined,
      additionalDirectories: undefined,
      mcpServers: undefined,
      customTools: undefined,
      customAgents: undefined,
      selectedAgent: null,
      systemInstruction: "Static sys",
      permissionMode: "manual",
      agentMode: "interactive",
      byokProvider: undefined,
    };

    await assert.rejects(() => getOrCreateManagedSession(opts), /transient init failure/);
    assert.equal(sessionInitPromises.size, 0);

    const recovered = await getOrCreateManagedSession(opts);
    assert.equal(recovered.sessionId, "sess-retry-1");
    assert.equal(sessionInitPromises.size, 0);
  });

  it("P0-9: delivers turn_context on warm Turn 2 without recreating session, and invalidates configMatches when system_instruction changes", async () => {
    const client = createFakeClient();
    const deps = { getClient: async () => ({ client }) };

    assert.equal(
      composeEffectivePrompt("Hello", "  [OrchestratorDelta] state=ready  "),
      "[OrchestratorDelta] state=ready\n\nHello"
    );
    assert.equal(composeEffectivePrompt("Hello", "   "), "Hello");
    assert.equal(composeEffectivePrompt("Hello", null), "Hello");

    // Turn 1: creates session with static base system_instruction
    const res1 = await handleSessionSend(
      "req-turn-1",
      {
        session_id: "sess-warm-1",
        model: "gpt-4.1",
        system_instruction: "Static Jarvis identity v1",
        prompt: "Turn 1 user question",
      },
      deps
    );
    assert.equal(client.createCalls, 1);
    assert.equal(res1.content, "reply:Turn 1 user question");
    assert.equal(client.createConfigs[0].systemMessage.content, "Static Jarvis identity v1");

    const firstSession = client.createdSessions[0];
    assert.equal(firstSession.sentPayloads[0].prompt, "Turn 1 user question");
    assert.equal(firstSession.sendTimeouts[0], SDK_UNBOUNDED_SEND_TIMEOUT_MS);

    // Turn 2: same static system_instruction + dynamic turn_context -> reuses warm session!
    const res2 = await handleSessionSend(
      "req-turn-2",
      {
        session_id: "sess-warm-1",
        model: "gpt-4.1",
        system_instruction: "Static Jarvis identity v1",
        turn_context: "[OrchestratorDelta]\nRecall: User prefers Rust.",
        prompt: "Turn 2 follow-up",
      },
      deps
    );
    assert.equal(client.createCalls, 1, "warm session must NOT be recreated for turn_context");
    assert.equal(firstSession.disconnectCalls, 0);
    assert.equal(firstSession.sentPayloads.length, 2);
    assert.equal(
      firstSession.sentPayloads[1].prompt,
      "[OrchestratorDelta]\nRecall: User prefers Rust.\n\nTurn 2 follow-up"
    );
    assert.equal(
      res2.content,
      "reply:[OrchestratorDelta]\nRecall: User prefers Rust.\n\nTurn 2 follow-up"
    );

    // Turn 3: changed static system_instruction -> invalidates configMatches and recreates session!
    await handleSessionSend(
      "req-turn-3",
      {
        session_id: "sess-warm-1",
        model: "gpt-4.1",
        system_instruction: "Static Jarvis identity v2 (updated persona)",
        prompt: "Turn 3 after persona edit",
      },
      deps
    );
    assert.equal(client.createCalls, 2, "changing system_instruction must invalidate configMatches");
    assert.equal(firstSession.disconnectCalls, 1, "previous session must be disconnected");
    assert.equal(
      client.createConfigs[1].systemMessage.content,
      "Static Jarvis identity v2 (updated persona)"
    );
  });

  it("P0-8: does NOT time out while a pendingPermissions human gate exists for requestId, and completes after approval", async () => {
    let finishTurn;
    const client = createFakeClient({
      sessionOptions: {
        onSendAndWait: async (payload) => {
          return await new Promise((resolve) => {
            finishTurn = () =>
              resolve({
                type: "assistant.message",
                data: {
                  messageId: "msg-after-approval",
                  content: `approved:${payload.prompt}`,
                },
              });
          });
        },
      },
    });
    const deps = {
      getClient: async () => ({ client }),
      watchdogCheckIntervalMs: 25,
    };

    const requestId = "req-human-gate-perm";
    // Simulate an active pending permission gate for this requestId
    pendingPermissions.set("appr-long-wait", {
      approvalId: "appr-long-wait",
      sessionId: "sess-watchdog-perm",
      requestId,
      request: { kind: "shell", fullCommandText: "rm -rf build" },
      resolve: () => {},
    });

    assert.equal(hasPendingHumanGateForRequest(requestId), true);
    assert.equal(hasPendingHumanGateForRequest("other-req"), false);

    const sendPromise = handleSessionSend(
      requestId,
      {
        session_id: "sess-watchdog-perm",
        model: "gpt-4.1",
        prompt: "Run guarded command",
        idle_timeout_ms: 150,
      },
      deps
    );

    // Wait 400ms (> 2.6x idle_timeout_ms) while permission gate is still pending
    await delay(400);
    assert.equal(
      client.createdSessions[0].abortCalls,
      0,
      "watchdog must NOT abort while pendingPermissions entry exists"
    );

    // Human approves -> remove pending permission and let turn complete 50ms later
    pendingPermissions.delete("appr-long-wait");
    assert.equal(hasPendingHumanGateForRequest(requestId), false);
    await delay(50);
    finishTurn();

    const result = await sendPromise;
    assert.equal(result.content, "approved:Run guarded command");
    assert.equal(client.createdSessions[0].abortCalls, 0);
  });

  it("P0-8: does NOT time out while a pendingUserInputs clarification gate exists for requestId", async () => {
    let finishTurn;
    const client = createFakeClient({
      sessionOptions: {
        onSendAndWait: async () =>
          await new Promise((resolve) => {
            finishTurn = () =>
              resolve({
                type: "assistant.message",
                data: { messageId: "msg-clarified", content: "clarified" },
              });
          }),
      },
    });
    const deps = {
      getClient: async () => ({ client }),
      watchdogCheckIntervalMs: 25,
    };

    const requestId = "req-human-gate-clar";
    pendingUserInputs.set("clar-long-wait", {
      clarificationId: "clar-long-wait",
      sessionId: "sess-watchdog-clar",
      requestId,
      resolve: () => {},
    });

    const sendPromise = handleSessionSend(
      requestId,
      {
        session_id: "sess-watchdog-clar",
        model: "gpt-4.1",
        prompt: "Ask user before continuing",
        idle_timeout_ms: 150,
      },
      deps
    );

    await delay(350);
    assert.equal(client.createdSessions[0].abortCalls, 0);

    pendingUserInputs.delete("clar-long-wait");
    finishTurn();

    const result = await sendPromise;
    assert.equal(result.content, "clarified");
  });

  it("P0-8: resets idle clock on session activity events and times out cleanly when truly idle with no human gate", async () => {
    let activeSessionRef = null;
    const client = createFakeClient({
      sessionOptions: {
        onSendAndWait: async (_payload, _timeout, session) => {
          activeSessionRef = session;
          // Hang indefinitely to test activity keepalive followed by true inactivity timeout
          return await new Promise(() => {});
        },
      },
    });
    const deps = {
      getClient: async () => ({ client }),
      watchdogCheckIntervalMs: 25,
    };

    const requestId = "req-idle-timeout";
    const startedAt = Date.now();
    const sendPromise = handleSessionSend(
      requestId,
      {
        session_id: "sess-watchdog-idle",
        model: "gpt-4.1",
        prompt: "Do something that stalls",
        idle_timeout_ms: 150,
      },
      deps
    );

    // Emit 3 activity events spaced 70ms apart (~210ms total > 150ms idle timeout)
    for (let i = 0; i < 3; i += 1) {
      await delay(70);
      activeSessionRef.emit({
        type: "assistant.message_delta",
        data: { deltaContent: `chunk-${i}` },
      });
    }
    assert.equal(
      activeSessionRef.abortCalls,
      0,
      "session events should refresh lastActivityAt and prevent timeout"
    );

    // Now stop emitting events and let the idle watchdog fire
    await assert.rejects(
      () => sendPromise,
      /Session turn timed out after 150ms of inactivity\./
    );

    const elapsedMs = Date.now() - startedAt;
    assert.ok(elapsedMs >= 340, `expected >=340ms total elapsed, got ${elapsedMs}ms`);
    assert.equal(
      activeSessionRef.abortCalls,
      1,
      "idle timeout must call session.abort()"
    );
    assert.equal(activeRequests.has(requestId), false, "activeRequests must be cleaned up");
  });

  it("P1-7: evicts oldest idle sessions beyond MAX_RESIDENT_SESSIONS while keeping activeSessions.size <= MAX_RESIDENT_SESSIONS", async () => {
    const client = createFakeClient();
    const total = MAX_RESIDENT_SESSIONS + 5;
    const baseTime = Date.now() - 100_000;

    for (let i = 0; i < total; i += 1) {
      const managed = await getOrCreateManagedSession({
        client,
        sessionId: `sess-lru-${i}`,
        model: "gpt-4.1",
        workingDirectory: "/tmp/work",
        additionalDirectories: undefined,
        mcpServers: undefined,
        customTools: undefined,
        customAgents: undefined,
        selectedAgent: null,
        systemInstruction: "Static sys",
        permissionMode: "manual",
        agentMode: "interactive",
        byokProvider: undefined,
      });
      // Assign monotonically increasing timestamps so oldest 5 are unambiguous
      managed.lastActivityAt = baseTime + i * 100;
    }

    assert.equal(
      activeSessions.size,
      MAX_RESIDENT_SESSIONS,
      `activeSessions.size must stay <= ${MAX_RESIDENT_SESSIONS}`
    );

    // Oldest 5 sessions (0..4) must have been disconnected and removed
    for (let i = 0; i < 5; i += 1) {
      assert.equal(
        activeSessions.has(`sess-lru-${i}`),
        false,
        `oldest idle session sess-lru-${i} should be evicted`
      );
      assert.equal(
        client.createdSessions[i].disconnectCalls,
        1,
        `evicted session sess-lru-${i} must have disconnect() called`
      );
    }

    // Newest MAX_RESIDENT_SESSIONS (5..total-1) must remain resident and connected
    for (let i = 5; i < total; i += 1) {
      assert.equal(activeSessions.has(`sess-lru-${i}`), true);
      assert.equal(client.createdSessions[i].disconnectCalls, 0);
    }
  });

  it("P1-7: never evicts sessions with an active currentTurn during LRU or TTL eviction", async () => {
    configureSessionEvictionLimits({ maxResidentSessions: 3, idleTtlMs: 60_000 });
    const client = createFakeClient();
    const now = Date.now();

    const makeOpts = (sessionId) => ({
      client,
      sessionId,
      model: "gpt-4.1",
      workingDirectory: "/tmp/work",
      additionalDirectories: undefined,
      mcpServers: undefined,
      customTools: undefined,
      customAgents: undefined,
      selectedAgent: null,
      systemInstruction: "Static sys",
      permissionMode: "manual",
      agentMode: "interactive",
      byokProvider: undefined,
    });

    const activeOldest = await getOrCreateManagedSession(makeOpts("sess-active-oldest"));
    activeOldest.state.currentTurn = {
      requestId: "req-active-1",
      sessionId: "sess-active-oldest",
      lastActivityAt: now,
    };

    const idleExpired = await getOrCreateManagedSession(makeOpts("sess-idle-expired"));
    const idleMid = await getOrCreateManagedSession(makeOpts("sess-idle-mid"));

    // Backdate timestamps after creation to test explicit TTL eviction sweep
    activeOldest.lastActivityAt = now - IDLE_SESSION_TTL_MS - 10_000;
    idleExpired.lastActivityAt = now - IDLE_SESSION_TTL_MS - 5_000;
    idleMid.lastActivityAt = now - 10_000;

    // Trigger TTL eviction explicitly
    const ttlEvicted = await evictIdleSessions({ now, idleTtlMs: IDLE_SESSION_TTL_MS });
    assert.deepEqual(ttlEvicted, ["sess-idle-expired"]);
    assert.equal(activeSessions.has("sess-active-oldest"), true);
    assert.equal(activeOldest.session.disconnectCalls, 0);
    assert.equal(idleExpired.session.disconnectCalls, 1);

    // Add 3 more idle sessions (cap is 3, activeOldest is busy -> only idle sessions get LRU evicted)
    const idleA = await getOrCreateManagedSession(makeOpts("sess-idle-a"));
    idleA.lastActivityAt = now - 5_000;
    const idleB = await getOrCreateManagedSession(makeOpts("sess-idle-b"));
    idleB.lastActivityAt = now - 2_000;
    const idleC = await getOrCreateManagedSession(makeOpts("sess-idle-c"));
    idleC.lastActivityAt = now - 1_000;

    assert.equal(activeSessions.size, 3);
    assert.equal(
      activeSessions.has("sess-active-oldest"),
      true,
      "session with active currentTurn must NEVER be evicted by LRU"
    );
    assert.equal(activeOldest.session.disconnectCalls, 0);
    assert.equal(activeSessions.has("sess-idle-mid"), false);
    assert.equal(idleMid.session.disconnectCalls, 1);
    assert.equal(activeSessions.has("sess-idle-a"), false);
    assert.equal(idleA.session.disconnectCalls, 1);
    assert.equal(activeSessions.has("sess-idle-b"), true);
    assert.equal(activeSessions.has("sess-idle-c"), true);
  });

  it("P1-7: caps approvedPathToolCalls at 256 entries and clears it in handleSessionSend finally", async () => {
    const bounded = new BoundedMap(MAX_APPROVED_PATH_TOOL_CALLS);
    assert.equal(MAX_APPROVED_PATH_TOOL_CALLS, 256);
    for (let i = 0; i < 300; i += 1) {
      bounded.set(`call-${i}`, "once");
    }
    assert.equal(bounded.size, 256);
    assert.equal(bounded.has("call-0"), false, "oldest entries beyond 256 must be evicted");
    assert.equal(bounded.has("call-43"), false);
    assert.equal(bounded.has("call-44"), true);
    assert.equal(bounded.has("call-299"), true);

    let observedTurnContext = null;
    const client = createFakeClient({
      sessionOptions: {
        onSendAndWait: async (payload) => {
          const managed = activeSessions.get("sess-approved-paths");
          observedTurnContext = managed.state.currentTurn;
          for (let i = 0; i < 270; i += 1) {
            managed.state.approvedPathToolCalls.set(`tc-${i}`, "once");
          }
          assert.equal(
            managed.state.approvedPathToolCalls.size,
            256,
            "approvedPathToolCalls must enforce 256-entry cap mid-turn"
          );
          return {
            type: "assistant.message",
            data: { messageId: "m-paths", content: `done:${payload.prompt}` },
          };
        },
      },
    });
    const deps = { getClient: async () => ({ client }) };

    await handleSessionSend(
      "req-paths-1",
      {
        session_id: "sess-approved-paths",
        run_id: "run-paths-1",
        correlation_id: "corr-paths-1",
        model: "gpt-4.1",
        prompt: "check path approvals",
      },
      deps
    );

    assert.equal(observedTurnContext.runId, "run-paths-1");
    assert.equal(observedTurnContext.correlationId, "corr-paths-1");

    const managedAfter = activeSessions.get("sess-approved-paths");
    assert.equal(managedAfter.state.currentTurn, null);
    assert.equal(
      managedAfter.state.approvedPathToolCalls.size,
      0,
      "approvedPathToolCalls must be cleared in finally at turn end"
    );
  });

  it("v2 migration: sends restructured nested CreateSessionOptions and BYOK NamedProviderConfig routing", async () => {
    const client = createFakeClient();
    const deps = { getClient: async () => ({ client }) };

    await handleSessionSend(
      "req-v2-1",
      {
        session_id: "sess-v2-byok",
        model: "gemini-4-hydrogen",
        prompt: "Hello v2",
        working_directory: "/tmp/workspace",
        additional_directories: ["/tmp/kb"],
        permission_mode: "assisted",
        agent_mode: "autopilot",
        mcp_servers: {
          docs: { url: "https://mcp.example.test" },
        },
        custom_tools: [
          {
            name: "jarvis_ping",
            description: "Ping",
            parameters: { type: "object", properties: {} },
          },
        ],
        custom_agents: [
          {
            name: "reviewer",
            prompt: "Review PRs",
          },
        ],
        selected_agent: "reviewer",
        provider: {
          type: "openai",
          base_url: "https://byok.example.test/v1",
          api_key: "sk-v2",
        },
      },
      deps
    );

    assert.equal(client.createConfigs.length, 1);
    const cfg = client.createConfigs[0];
    assert.equal(cfg.sessionId, "sess-v2-byok");
    assert.equal(cfg.model, "gemini-4-hydrogen");
    assert.equal(cfg.workingDirectory, "/tmp/workspace");
    assert.deepEqual(cfg.events, { streaming: true });
    assert.equal(cfg.permissions?.mode, "assisted");
    assert.equal(typeof cfg.permissions?.onRequest, "function");
    assert.equal(typeof cfg.interaction?.onUserInputRequest, "function");
    assert.deepEqual(cfg.execution, {
      autopilot: { continuationEnabled: true, maxContinues: 5 },
    });
    assert.deepEqual(cfg.state, { infiniteSessions: { enabled: true } });
    assert.deepEqual(cfg.tools?.search, { enabled: true, deferThreshold: 8 });
    assert.equal(cfg.tools?.definitions?.length, 1);
    assert.deepEqual(cfg.filesystem, {
      trackFileChanges: true,
      additionalDirectories: ["/tmp/kb"],
      trustWorkingDirectory: "session",
    });
    assert.deepEqual(cfg.mcp?.servers?.docs, {
      type: "http",
      url: "https://mcp.example.test",
      tools: ["*"],
    });
    assert.equal(cfg.agents?.definitions?.length, 1);
    assert.equal(cfg.agents?.selected, "reviewer");
    assert.deepEqual(cfg.github, {
      interactiveUser: true,
      capi: { enabled: false },
    });
    assert.deepEqual(cfg.inference, {
      providers: [
        {
          name: "jarvis-byok",
          type: "openai",
          baseUrl: "https://byok.example.test/v1",
          wireApi: "completions",
          apiKey: "sk-v2",
        },
      ],
      defaultProvider: "jarvis-byok",
      capabilities: {
        supports: {
          vision: true,
        },
        limits: {
          vision: {
            supported_media_types: [
              "image/png",
              "image/jpeg",
              "image/webp",
              "image/gif",
            ],
            max_prompt_images: 16,
            max_prompt_image_size: 20 * 1024 * 1024,
          },
        },
      },
    });

    // Disabling vision explicitly overrides supports.vision to false and invalidates cached session
    await handleSessionSend(
      "req-v2-2",
      {
        session_id: "sess-v2-byok",
        model: "gemini-4-hydrogen",
        prompt: "Text only turn",
        working_directory: "/tmp/workspace",
        provider: {
          type: "openai",
          base_url: "https://byok.example.test/v1",
          api_key: "sk-v2",
          vision: false,
        },
      },
      deps
    );
    assert.equal(client.createConfigs.length, 2);
    assert.deepEqual(client.createConfigs[1].inference?.capabilities, {
      supports: { vision: false },
    });
  });

  it("native Agent Skills: configures skills.directories/disabledSkills, emits skill events, and supports live list/reload/toggle", async () => {
    const reloadCalls = [];
    const toggleCalls = [];
    const client = createFakeClient({
      sessionOptions: {
        skillsList: [
          {
            name: "code-review",
            description: "Reviews code",
            source: "custom",
            path: "/skills/code-review/SKILL.md",
            userInvocable: true,
            enabled: true,
          },
        ],
        onSkillsReload: async (sid) => {
          reloadCalls.push(sid);
          return { warnings: ["warn-1"], errors: [] };
        },
        onSkillsToggle: async (sid, name, enabled) => {
          toggleCalls.push({ sid, name, enabled });
        },
        onSendAndWait: async (payload, _timeout, session) => {
          session.emit({
            type: "session.skills_loaded",
            data: {
              skills: [
                {
                  name: "code-review",
                  description: "Reviews code",
                  source: "custom",
                  path: "/skills/code-review/SKILL.md",
                  userInvocable: true,
                  enabled: true,
                },
              ],
              warnings: [],
              errors: [],
            },
          });
          session.emit({
            type: "skill.invoked",
            data: {
              name: "code-review",
              path: "/skills/code-review/SKILL.md",
              description: "Reviews code",
              source: "custom",
              trigger: "agent-invoked",
              allowedTools: ["view"],
              content: "# Review",
            },
          });
          return {
            type: "assistant.message",
            data: { messageId: "msg-skill-1", content: `reply:${payload.prompt}` },
          };
        },
      },
    });
    const deps = { getClient: async () => ({ client }) };

    await handleSessionSend(
      "req-skills-1",
      {
        session_id: "sess-skills-1",
        model: "gpt-4.1",
        prompt: "Review this PR",
        skill_directories: ["/abs/skills"],
        disabled_skills: ["deprecated-skill"],
        custom_agents: [
          {
            name: "reviewer",
            prompt: "Review PRs",
            skills: ["code-review"],
          },
        ],
      },
      deps
    );

    assert.equal(client.createConfigs.length, 1);
    assert.deepEqual(client.createConfigs[0].skills, {
      directories: ["/abs/skills"],
      disabledSkills: ["deprecated-skill"],
    });
    assert.deepEqual(client.createConfigs[0].agents?.definitions?.[0]?.skills, [
      "code-review",
    ]);

    const loadedNotif = capturedNotifications.find(
      (n) => n.method === "session.skills_loaded"
    );
    assert.ok(loadedNotif, "expected session.skills_loaded notification");
    assert.equal(loadedNotif.params.skills[0].name, "code-review");

    const invokedNotif = capturedNotifications.find(
      (n) => n.method === "session.skill_invoked"
    );
    assert.ok(invokedNotif, "expected session.skill_invoked notification");
    assert.equal(invokedNotif.params.name, "code-review");
    assert.equal(invokedNotif.params.trigger, "agent-invoked");
    assert.deepEqual(invokedNotif.params.allowed_tools, ["view"]);

    // Live RPCs operate on resident sessions without restart
    const listed = await handleSkillsList({ session_id: "sess-skills-1" });
    assert.equal(listed.session_id, "sess-skills-1");
    assert.equal(listed.skills.length, 1);
    assert.equal(listed.skills[0].name, "code-review");

    const reloaded = await handleSkillsReload({});
    assert.deepEqual(reloaded.reloaded_sessions, ["sess-skills-1"]);
    assert.deepEqual(reloaded.warnings, ["warn-1"]);
    assert.deepEqual(reloadCalls, ["sess-skills-1"]);

    const toggled = await handleSkillsToggle({
      name: "code-review",
      enabled: false,
    });
    assert.deepEqual(toggled.updated_sessions, ["sess-skills-1"]);
    assert.deepEqual(toggleCalls, [
      { sid: "sess-skills-1", name: "code-review", enabled: false },
    ]);

    // Changing skill_directories invalidates configMatches and reconfigures session
    await handleSessionSend(
      "req-skills-2",
      {
        session_id: "sess-skills-1",
        model: "gpt-4.1",
        prompt: "Review again",
        skill_directories: ["/abs/skills", "/abs/extra-skills"],
      },
      deps
    );
    assert.equal(client.createConfigs.length, 2);
    assert.deepEqual(client.createConfigs[1].skills, {
      directories: ["/abs/skills", "/abs/extra-skills"],
    });
  });
});
