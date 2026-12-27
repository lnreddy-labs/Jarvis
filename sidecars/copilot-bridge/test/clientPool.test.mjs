import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, beforeEach, describe, it } from "node:test";
import {
  getCurrentSharedClient,
  getCurrentSharedClientMode,
  getSharedClient,
  handleCopilotAuthStatus,
  handleCopilotHealth,
  handleCopilotModels,
  handleCopilotQuota,
  setCopilotSdkForTests,
  stopSharedClient,
} from "../dist/clientPool.js";
import { dispatchRpc } from "../dist/index.js";
import {
  activeRequests,
  activeSessions,
  pendingPermissions,
  pendingToolInvocations,
  pendingUserInputs,
  sessionInitPromises,
} from "../dist/protocol.js";
import { handleSessionSend } from "../dist/sessions.js";

function delay(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

function createFakeSdk(options = {}) {
  const createdClients = [];
  const lifecycleEvents = [];
  let inFlightStarts = 0;
  let maxConcurrentStarts = 0;

  class FakeCopilotClient {
    constructor(opts = {}) {
      this.id = createdClients.length + 1;
      this.opts = opts;
      assert.equal(opts.mode, "coding-agent", "v2 CopilotClient must set explicit mode");
      assert.ok(opts.observability?.logLevel, "v2 CopilotClient must set observability.logLevel");
      this.mode = opts.github?.useLoggedInUser === false ? "byok" : "github";
      this.startCalls = 0;
      this.stopCalls = 0;
      this.authStatusCalls = 0;
      this.quotaCalls = 0;
      this.listModelsCalls = 0;
      this.createSessionCalls = 0;
      this.rpc = {
        account: {
          getQuota: async () => {
            this.quotaCalls += 1;
            if (options.failQuota) {
              throw new Error("quota query failed");
            }
            return {
              quotaSnapshots: {
                premium_interactions: {
                  isUnlimitedEntitlement: false,
                  entitlementRequests: 300,
                  usedRequests: 42,
                  remainingPercentage: 86,
                  overage: 0,
                  overageAllowedWithExhaustedQuota: false,
                  usageAllowedWithExhaustedQuota: false,
                  resetDate: "2027-01-01",
                },
              },
            };
          },
        },
        tools: {
          list: async () => ({ tools: [{ name: "view", description: "View file" }] }),
        },
      };
      createdClients.push(this);
    }

    async start() {
      this.startCalls += 1;
      inFlightStarts += 1;
      maxConcurrentStarts = Math.max(maxConcurrentStarts, inFlightStarts);
      lifecycleEvents.push(`start:begin:${this.id}:${this.mode}`);
      const startDelay =
        typeof options.startDelayMs === "function"
          ? options.startDelayMs(this)
          : (options.startDelayMs ?? 0);
      if (startDelay > 0) {
        await delay(startDelay);
      }
      inFlightStarts -= 1;
      lifecycleEvents.push(`start:end:${this.id}:${this.mode}`);
    }

    async stop() {
      this.stopCalls += 1;
      lifecycleEvents.push(`stop:${this.id}:${this.mode}`);
    }

    async getAuthStatus() {
      this.authStatusCalls += 1;
      if (options.failAuthStatus) {
        throw new Error("auth status failed");
      }
      return {
        isAuthenticated: true,
        authType: "user",
        host: "github.com",
        login: "octocat",
        statusMessage: "Signed in",
      };
    }

    async listModels() {
      this.listModelsCalls += 1;
      return [
        {
          id: "gpt-4.1",
          name: "GPT-4.1",
          policy: { state: "enabled" },
          billing: { multiplier: 0 },
          capabilities: { supports: { vision: true, reasoningEffort: false } },
        },
      ];
    }

    async resumeSession() {
      throw new Error("session not found");
    }

    async createSession(config) {
      this.createSessionCalls += 1;
      if (typeof options.onCreateSession === "function") {
        return await options.onCreateSession(this, config);
      }
      return {
        sessionId: config.sessionId,
        rpc: {
          permissions: { setMode: async () => {} },
          mode: { set: async () => {} },
          agent: { select: async () => {}, deselect: async () => {} },
        },
        on() {
          return () => {};
        },
        async sendAndWait(payload) {
          if (typeof options.onSendAndWait === "function") {
            return await options.onSendAndWait(this, payload);
          }
          return {
            type: "assistant.message",
            data: { messageId: "m-1", content: `ok:${payload.prompt}` },
          };
        },
        async setModel() {},
        async abort() {},
        async disconnect() {},
      };
    }

    async deleteSession() {}
  }

  return {
    sdk: { CopilotClient: FakeCopilotClient },
    createdClients,
    lifecycleEvents,
    get maxConcurrentStarts() {
      return maxConcurrentStarts;
    },
  };
}

describe("copilot-bridge P1-7 & P1-14 clientPool, health, and diagnostics", () => {
  const originalStdoutWrite = process.stdout.write.bind(process.stdout);
  const originalStderrWrite = process.stderr.write.bind(process.stderr);
  const originalMockEnv = process.env.JARVIS_COPILOT_MOCK;
  let capturedStdoutFrames = [];
  let capturedStderrLines = [];

  beforeEach(async () => {
    delete process.env.JARVIS_COPILOT_MOCK;
    capturedStdoutFrames = [];
    capturedStderrLines = [];
    process.stdout.write = (chunk, encoding, cb) => {
      const text = typeof chunk === "string" ? chunk : chunk.toString("utf8");
      if (text.trimStart().startsWith('{"jsonrpc":"2.0"')) {
        try {
          capturedStdoutFrames.push(JSON.parse(text));
        } catch {
          // ignore non-json fragments
        }
        if (typeof encoding === "function") encoding();
        else if (typeof cb === "function") cb();
        return true;
      }
      return originalStdoutWrite(chunk, encoding, cb);
    };
    process.stderr.write = (chunk, encoding, cb) => {
      const text = typeof chunk === "string" ? chunk : chunk.toString("utf8");
      if (text.includes("[copilot-bridge]")) {
        capturedStderrLines.push(text.trim());
        if (typeof encoding === "function") encoding();
        else if (typeof cb === "function") cb();
        return true;
      }
      return originalStderrWrite(chunk, encoding, cb);
    };
    await stopSharedClient();
    activeSessions.clear();
    activeRequests.clear();
    sessionInitPromises.clear();
    pendingPermissions.clear();
    pendingUserInputs.clear();
    pendingToolInvocations.clear();
  });

  afterEach(async () => {
    process.stdout.write = originalStdoutWrite;
    process.stderr.write = originalStderrWrite;
    if (originalMockEnv === undefined) {
      delete process.env.JARVIS_COPILOT_MOCK;
    } else {
      process.env.JARVIS_COPILOT_MOCK = originalMockEnv;
    }
    await stopSharedClient();
    setCopilotSdkForTests(null);
    activeSessions.clear();
    activeRequests.clear();
    sessionInitPromises.clear();
    pendingPermissions.clear();
    pendingUserInputs.clear();
    pendingToolInvocations.clear();
  });

  it("P1-7: serializes concurrent getSharedClient(true) and getSharedClient(false) without returning wrong auth mode", async () => {
    const fake = createFakeSdk({ startDelayMs: 30 });
    setCopilotSdkForTests(fake.sdk);

    const [byokRes, githubRes] = await Promise.all([
      getSharedClient(true),
      getSharedClient(false),
    ]);

    assert.equal(fake.maxConcurrentStarts, 1, "client starts must never overlap");
    assert.equal(byokRes.client.mode, "byok", "BYOK caller must receive a BYOK client");
    assert.equal(
      githubRes.client.mode,
      "github",
      "GitHub caller must receive a GitHub client"
    );
    assert.notEqual(byokRes.client, githubRes.client);
    assert.equal(byokRes.client.stopCalls, 1, "old BYOK client must be stopped on mode switch");
    assert.equal(githubRes.client.stopCalls, 0);
    assert.equal(getCurrentSharedClient(), githubRes.client);
    assert.equal(getCurrentSharedClientMode(), "github");
    assert.deepEqual(fake.lifecycleEvents, [
      "start:begin:1:byok",
      "start:end:1:byok",
      "stop:1:byok",
      "start:begin:2:github",
      "start:end:2:github",
    ]);
  });

  it("P1-7: deduplicates concurrent same-mode getSharedClient calls and serializes stopSharedClient cleanly", async () => {
    const fake = createFakeSdk({ startDelayMs: 25 });
    setCopilotSdkForTests(fake.sdk);

    const [r1, r2, r3] = await Promise.all([
      getSharedClient(true),
      getSharedClient(true),
      getSharedClient(true),
    ]);

    assert.equal(fake.createdClients.length, 1);
    assert.equal(r1.client, r2.client);
    assert.equal(r2.client, r3.client);
    assert.equal(getCurrentSharedClientMode(), "byok");

    // Concurrent switch + stop must settle cleanly with stopped client
    const switchPromise = getSharedClient(false);
    const stopPromise = stopSharedClient();
    await Promise.all([switchPromise, stopPromise]);

    assert.equal(getCurrentSharedClient(), null);
    assert.equal(getCurrentSharedClientMode(), null);
    assert.equal(fake.createdClients[1].stopCalls, 1);
  });

  it("P1-7: handleCopilotAuthStatus, handleCopilotQuota, and handleCopilotModels do NOT kill active BYOK sessions", async () => {
    const fake = createFakeSdk({ startDelayMs: 5 });
    setCopilotSdkForTests(fake.sdk);

    const { client: byokClient } = await getSharedClient(true);
    let byokDisconnectCalls = 0;
    activeSessions.set("byok-sess-1", {
      session: {
        sessionId: "byok-sess-1",
        disconnect: async () => {
          byokDisconnectCalls += 1;
        },
      },
      sessionId: "byok-sess-1",
      model: "gemini-4-hydrogen",
      workingDirectory: "/tmp",
      additionalDirectoriesHash: "h",
      systemInstructionHash: "h",
      mcpHash: "h",
      toolsHash: "h",
      customAgentsHash: "h",
      selectedAgent: null,
      providerHash: "h",
      isByok: true,
      lastActivityAt: Date.now(),
      state: {
        sessionId: "byok-sess-1",
        permissionMode: "manual",
        agentMode: "interactive",
        currentTurn: null,
        approvedPathToolCalls: new Map(),
      },
    });

    const auth = await handleCopilotAuthStatus();
    assert.equal(auth.is_authenticated, true);
    assert.equal(auth.login, "octocat");

    const quota = await handleCopilotQuota();
    assert.equal(quota.available, true);
    assert.equal(quota.snapshots.length, 1);

    const models = await handleCopilotModels();
    assert.equal(models.models.length, 1);
    assert.equal(models.models[0].id, "gpt-4.1");

    // Active BYOK client and session must be 100% untouched
    assert.equal(byokClient.stopCalls, 0, "BYOK sharedClient must NOT be stopped");
    assert.equal(byokDisconnectCalls, 0, "active BYOK session must NOT be disconnected");
    assert.equal(activeSessions.has("byok-sess-1"), true);
    assert.equal(getCurrentSharedClient(), byokClient);
    assert.equal(getCurrentSharedClientMode(), "byok");

    // All 3 isolated temporary GitHub clients must have been started & stopped cleanly
    const tempClients = fake.createdClients.slice(1);
    assert.equal(tempClients.length, 3);
    for (const temp of tempClients) {
      assert.equal(temp.mode, "github");
      assert.equal(temp.startCalls, 1);
      assert.equal(temp.stopCalls, 1, "isolated temporary client must be stopped in finally");
    }
  });

  it("P1-7: isolated temporary client is still stopped when auth status query throws during BYOK mode", async () => {
    const fake = createFakeSdk({ failAuthStatus: true });
    setCopilotSdkForTests(fake.sdk);

    const { client: byokClient } = await getSharedClient(true);
    await assert.rejects(() => handleCopilotAuthStatus(), /auth status failed/);

    assert.equal(byokClient.stopCalls, 0);
    assert.equal(getCurrentSharedClient(), byokClient);
    assert.equal(fake.createdClients.length, 2);
    assert.equal(fake.createdClients[1].stopCalls, 1);
  });

  it("P1-7: client disconnect error in handleSessionSend triggers stopSharedClient so next call creates a fresh client", async () => {
    let sendAttempt = 0;
    const fake = createFakeSdk({
      onSendAndWait: async (_session, payload) => {
        sendAttempt += 1;
        if (sendAttempt === 1) {
          throw new Error("Copilot CLI client disconnected: connection lost");
        }
        return {
          type: "assistant.message",
          data: { messageId: "msg-recovered", content: `recovered:${payload.prompt}` },
        };
      },
    });
    setCopilotSdkForTests(fake.sdk);

    await assert.rejects(
      () =>
        handleSessionSend("req-disc-1", {
          session_id: "sess-disc-1",
          run_id: "run-disc-1",
          correlation_id: "corr-disc-1",
          model: "gpt-4.1",
          prompt: "first attempt",
          provider: null,
        }),
      /disconnected/
    );

    assert.equal(activeSessions.has("sess-disc-1"), false);
    assert.equal(
      getCurrentSharedClient(),
      null,
      "sharedClient must be cleared via stopSharedClient() after disconnect error"
    );
    assert.equal(getCurrentSharedClientMode(), null);
    assert.equal(fake.createdClients.length, 1);
    assert.equal(fake.createdClients[0].stopCalls, 1);
    assert.ok(
      capturedStderrLines.some(
        (line) =>
          line.includes("event=session.connection_reset") &&
          line.includes("correlation_id=corr-disc-1") &&
          line.includes("run_id=run-disc-1")
      ),
      `expected correlation_id & run_id in stderr reset log, got: ${capturedStderrLines.join(" | ")}`
    );

    // Next call transparently spins up a brand new client and succeeds
    const res = await handleSessionSend("req-disc-2", {
      session_id: "sess-disc-1",
      run_id: "run-disc-2",
      correlation_id: "corr-disc-2",
      model: "gpt-4.1",
      prompt: "second attempt",
      provider: null,
    });
    assert.equal(res.content, "recovered:second attempt");
    assert.equal(fake.createdClients.length, 2, "must transparently create fresh client #2");
    assert.notEqual(fake.createdClients[0], fake.createdClients[1]);
    assert.equal(getCurrentSharedClient(), fake.createdClients[1]);
  });

  it("P1-7 & P1-14: copilot.health returns { ok: true, mode, active_sessions } via handleCopilotHealth and dispatchRpc", async () => {
    const fake = createFakeSdk();
    setCopilotSdkForTests(fake.sdk);

    const idleHealth = handleCopilotHealth();
    assert.equal(idleHealth.ok, true);
    assert.equal(idleHealth.mode, null);
    assert.equal(idleHealth.active_sessions, 0);

    await getSharedClient(true);
    await dispatchRpc({
      jsonrpc: "2.0",
      id: "health-rpc-1",
      method: "copilot.health",
    });

    assert.equal(capturedStdoutFrames.length, 1);
    assert.equal(capturedStdoutFrames[0].id, "health-rpc-1");
    assert.equal(capturedStdoutFrames[0].result.ok, true);
    assert.equal(capturedStdoutFrames[0].result.mode, "byok");
    assert.equal(capturedStdoutFrames[0].result.active_sessions, 0);
  });

  it("P1-14: dispatchRpc logs correlation_id and run_id on session.send error", async () => {
    await dispatchRpc({
      jsonrpc: "2.0",
      id: "err-rpc-1",
      method: "session.send",
      params: {
        session_id: "sess-empty-prompt",
        run_id: "run-obs-42",
        correlation_id: "corr-obs-99",
        prompt: "   ",
      },
    });

    assert.equal(capturedStdoutFrames.length, 1);
    assert.equal(capturedStdoutFrames[0].error.code, -32000);
    assert.ok(
      capturedStderrLines.some(
        (line) =>
          line.includes("event=rpc.session_send_error") &&
          line.includes("correlation_id=corr-obs-99") &&
          line.includes("run_id=run-obs-42")
      ),
      `expected correlation_id & run_id in stderr log, got: ${capturedStderrLines.join(" | ")}`
    );
  });

  it("P1-7: spawning dist/index.js over stdio responds to copilot.health with { ok: true }", async () => {
    const __dirname = path.dirname(fileURLToPath(import.meta.url));
    const entryPath = path.resolve(__dirname, "../dist/index.js");

    const child = spawn(process.execPath, [entryPath], {
      stdio: ["pipe", "pipe", "pipe"],
      env: { ...process.env, JARVIS_COPILOT_MOCK: "1" },
    });

    const response = await new Promise((resolve, reject) => {
      let stdoutBuf = "";
      const timer = setTimeout(() => {
        child.kill();
        reject(new Error("Timed out waiting for copilot.health response"));
      }, 5000);

      child.stdout.on("data", (chunk) => {
        stdoutBuf += chunk.toString("utf8");
        const nl = stdoutBuf.indexOf("\n");
        if (nl !== -1) {
          clearTimeout(timer);
          resolve(JSON.parse(stdoutBuf.slice(0, nl)));
        }
      });
      child.on("error", (err) => {
        clearTimeout(timer);
        reject(err);
      });

      child.stdin.write(
        `${JSON.stringify({ jsonrpc: "2.0", id: 7, method: "copilot.health" })}\n`
      );
      child.stdin.end();
    });

    assert.equal(response.id, 7);
    assert.equal(response.result.ok, true);
    assert.equal(response.result.mode, null);
    assert.equal(response.result.active_sessions, 0);
  });
});
