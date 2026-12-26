import assert from "node:assert/strict";
import { describe, it } from "node:test";
import {
  buildPermissionRequestPayload,
  buildSessionApprovalDecision,
  createPermissionRequestHandler,
  derivePermissionReason,
  deriveToolName,
  extractAdvisoryJudge,
  isOutsideWorkspacePrompt,
  normalizeApprovalScope,
  normalizePermissionMode,
} from "../dist/permissions.js";

describe("copilot-bridge permission helpers", () => {
  it("normalizes permission modes and approval scopes", () => {
    assert.equal(normalizePermissionMode("allow-all"), "allow-all");
    assert.equal(normalizePermissionMode("allow_all"), "allow-all");
    assert.equal(normalizePermissionMode("autopilot"), "allow-all");
    assert.equal(normalizePermissionMode("assisted"), "assisted");
    assert.equal(normalizePermissionMode("manual"), "manual");
    assert.equal(normalizePermissionMode("ask"), "manual");
    assert.equal(normalizePermissionMode(undefined), "manual");

    assert.equal(normalizeApprovalScope("session"), "session");
    assert.equal(normalizeApprovalScope("agent_tool"), "session");
    assert.equal(normalizeApprovalScope("approve-for-session"), "session");
    assert.equal(normalizeApprovalScope("once"), "once");
    assert.equal(normalizeApprovalScope(undefined), "once");
  });

  it("derives canonical tool names across platforms and request kinds", () => {
    assert.equal(deriveToolName({ kind: "shell" }, "win32"), "powershell");
    assert.equal(deriveToolName({ kind: "shell" }, "linux"), "bash");
    assert.equal(deriveToolName({ kind: "write" }), "edit");
    assert.equal(deriveToolName({ kind: "read" }), "view");
    assert.equal(deriveToolName({ kind: "url" }), "web_fetch");
    assert.equal(
      deriveToolName({ kind: "mcp", serverName: "github", toolName: "list_prs" }),
      "github/list_prs"
    );
    assert.equal(
      deriveToolName({ kind: "mcp", toolName: "search" }),
      "search"
    );
    assert.equal(
      deriveToolName({ kind: "memory", action: "vote", fact: "x" }),
      "vote_memory"
    );
    assert.equal(
      deriveToolName({ kind: "memory", action: "store", fact: "x" }),
      "store_memory"
    );
  });

  it("extracts outside-workspace flags and advisory judge metadata", () => {
    assert.equal(isOutsideWorkspacePrompt(undefined), false);
    assert.equal(
      isOutsideWorkspacePrompt({ promptRequest: { kind: "path", paths: ["/etc/hosts"] } }),
      true
    );

    assert.equal(extractAdvisoryJudge(undefined), null);
    assert.equal(extractAdvisoryJudge({ assistedApprovalAssessment: {} }), null);
    assert.deepEqual(
      extractAdvisoryJudge({
        assistedApprovalAssessment: {
          status: "completed",
          recommendation: "approve",
          rationale: "Safe workspace file read",
        },
      }),
      {
        status: "completed",
        recommendation: "approve",
        rationale: "Safe workspace file read",
      }
    );

    const reason = derivePermissionReason(
      { kind: "write", fileName: "/outside/file.txt" },
      {
        promptRequest: { kind: "path", paths: ["/outside/file.txt"] },
        assistedApprovalAssessment: {
          status: "completed",
          recommendation: "approve",
          rationale: "Looks benign",
        },
      }
    );
    assert.match(reason, /Modify file: \/outside\/file\.txt/);
    assert.match(reason, /\(outside working folder\)/);
    assert.match(reason, /Safety check: Looks benign/);
  });

  it("builds session approval decisions for each permission kind", () => {
    assert.deepEqual(
      buildSessionApprovalDecision(
        { kind: "write", fileName: "a.ts" },
        { kind: "path", paths: ["/tmp/a.ts"] }
      ),
      { kind: "approve-for-session" }
    );
    assert.deepEqual(buildSessionApprovalDecision({ kind: "write" }), {
      kind: "approve-for-session",
      approval: { kind: "write" },
    });
    assert.deepEqual(buildSessionApprovalDecision({ kind: "read" }), {
      kind: "approve-for-session",
      approval: { kind: "read" },
    });
    assert.deepEqual(
      buildSessionApprovalDecision({ kind: "url", url: "https://api.github.com/repos" }),
      { kind: "approve-for-session", domain: "api.github.com" }
    );
    assert.deepEqual(
      buildSessionApprovalDecision({
        kind: "shell",
        commands: [{ identifier: "git status" }, { identifier: "git status" }],
      }),
      {
        kind: "approve-for-session",
        approval: { kind: "commands", commandIdentifiers: ["git status"] },
      }
    );
  });
});

describe("copilot-bridge F-03 permission routing", () => {
  function makeHarness(permissionMode) {
    const sent = [];
    const pendingPermissions = new Map();
    let idSeq = 0;
    const state = {
      sessionId: "sess-1",
      permissionMode,
      currentTurn: {
        requestId: "req-1",
        sessionId: "sess-1",
        threadId: "thread-1",
        runId: "run-1",
      },
      approvedPathToolCalls: new Map(),
    };
    const handler = createPermissionRequestHandler({
      state,
      pendingPermissions,
      sendPermissionRequest: (payload) => sent.push(payload),
      generateApprovalId: () => `appr-${++idSeq}`,
      platform: "linux",
    });
    return { sent, pendingPermissions, state, handler };
  }

  it("routes assisted-mode SDK judge approvals through jarvisd instead of short-circuiting", async () => {
    const { sent, pendingPermissions, handler } = makeHarness("assisted");
    const request = {
      kind: "shell",
      fullCommandText: "rm -rf /tmp/scratch",
      intention: "Clean scratch folder",
      toolCallId: "tc-assisted-1",
    };
    const invocation = {
      assistedApprovalAssessment: {
        status: "completed",
        recommendation: "approve",
        rationale: "Appears confined to temp directory",
      },
    };

    const promise = handler(request, invocation);

    assert.equal(sent.length, 1);
    assert.equal(sent[0].approval_id, "appr-1");
    assert.equal(sent[0].permission_mode, "assisted");
    assert.equal(sent[0].kind, "shell");
    assert.equal(sent[0].tool_name, "bash");
    assert.equal(sent[0].outside_workspace, false);
    assert.deepEqual(sent[0].advisory_judge, {
      status: "completed",
      recommendation: "approve",
      rationale: "Appears confined to temp directory",
    });

    // Simulate jarvisd PolicyEngine overriding the advisory judge (e.g. denied_tools / dry_run)
    const pending = pendingPermissions.get("appr-1");
    assert.ok(pending);
    pending.resolve({ kind: "reject", feedback: "Blocked by PolicyEngine denied_tools" });

    const result = await promise;
    assert.deepEqual(result, {
      kind: "reject",
      feedback: "Blocked by PolicyEngine denied_tools",
    });
  });

  it("routes read permission requests through jarvisd so denied_tools and audit logs apply", async () => {
    const { sent, pendingPermissions, handler } = makeHarness("manual");
    const request = {
      kind: "read",
      path: ".env",
      intention: "Inspect environment file",
      toolCallId: "tc-read-1",
    };

    const promise = handler(request, {});

    assert.equal(sent.length, 1);
    assert.equal(sent[0].approval_id, "appr-1");
    assert.equal(sent[0].kind, "read");
    assert.equal(sent[0].tool_name, "view");
    assert.equal(sent[0].permission_mode, "manual");
    assert.equal(sent[0].advisory_judge, null);

    pendingPermissions.get("appr-1").resolve({
      kind: "approve-once",
      approvedInteractively: true,
    });

    const result = await promise;
    assert.deepEqual(result, {
      kind: "approve-once",
      approvedInteractively: true,
    });
  });

  it("routes allow-all fallback invocations through jarvisd for policy & audit visibility", async () => {
    const { sent, pendingPermissions, handler } = makeHarness("allow-all");
    const request = {
      kind: "write",
      fileName: "README.md",
      toolCallId: "tc-write-1",
    };

    const promise = handler(request, {});

    assert.equal(sent.length, 1);
    assert.equal(sent[0].permission_mode, "allow-all");
    assert.equal(sent[0].tool_name, "edit");

    pendingPermissions.get("appr-1").resolve({ kind: "approve-once" });
    const result = await promise;
    assert.deepEqual(result, { kind: "approve-once" });
  });

  it("deduplicates back-to-back outside-workspace path + write prompts for the same toolCallId only after jarvisd approves", async () => {
    const { sent, pendingPermissions, handler } = makeHarness("manual");

    // 1. First prompt is the outside-workspace `path` check
    const pathPromise = handler(
      { kind: "write", fileName: "/outside/a.txt", toolCallId: "tc-path-1" },
      { promptRequest: { kind: "path", paths: ["/outside/a.txt"] } }
    );
    assert.equal(sent.length, 1);
    assert.equal(sent[0].outside_workspace, true);

    pendingPermissions.get("appr-1").resolve({ kind: "approve-for-session" });
    assert.deepEqual(await pathPromise, { kind: "approve-for-session" });

    // 2. Immediately following write check for the exact same toolCallId reuses prior approval
    const secondResult = await handler(
      { kind: "write", fileName: "/outside/a.txt", toolCallId: "tc-path-1" },
      {}
    );
    assert.equal(sent.length, 1);
    assert.deepEqual(secondResult, {
      kind: "approve-for-session",
      approval: { kind: "write" },
    });

    // 3. A different toolCallId still routes through jarvisd
    const thirdPromise = handler(
      { kind: "write", fileName: "/outside/b.txt", toolCallId: "tc-path-2" },
      {}
    );
    assert.equal(sent.length, 2);
    pendingPermissions.get("appr-2").resolve({ kind: "approve-once" });
    assert.deepEqual(await thirdPromise, { kind: "approve-once" });
  });

  it("POL-06 / F6.9: does not skip jarvisd PolicyEngine on follow-up write or shell checks after a path or read approval for the same toolCallId", async () => {
    const { sent, pendingPermissions, handler } = makeHarness("manual");

    // 1. Approving a kind:"path" check for tc-1 must NOT auto-approve write or shell on tc-1
    const pathPromise = handler(
      { kind: "path", path: "/outside/secret.txt", toolCallId: "tc-1" },
      { promptRequest: { kind: "path", paths: ["/outside/secret.txt"] } }
    );
    assert.equal(sent.length, 1);
    assert.equal(sent[0].kind, "path");
    assert.equal(sent[0].outside_workspace, true);
    pendingPermissions.get("appr-1").resolve({ kind: "approve-once", approvedInteractively: true });
    assert.deepEqual(await pathPromise, { kind: "approve-once", approvedInteractively: true });

    const writePromise = handler(
      { kind: "write", fileName: "/outside/secret.txt", toolCallId: "tc-1" },
      {}
    );
    assert.equal(
      sent.length,
      2,
      "follow-up write check on tc-1 must route through jarvisd after path approval"
    );
    assert.equal(sent[1].kind, "write");
    assert.equal(sent[1].tool_name, "edit");
    pendingPermissions.get("appr-2").resolve({ kind: "reject", feedback: "Denied write" });
    assert.deepEqual(await writePromise, { kind: "reject", feedback: "Denied write" });

    const shellPromise = handler(
      { kind: "shell", fullCommandText: "rm -rf /outside/secret.txt", toolCallId: "tc-1" },
      {}
    );
    assert.equal(
      sent.length,
      3,
      "follow-up shell check on tc-1 must route through jarvisd after path approval"
    );
    assert.equal(sent[2].kind, "shell");
    assert.equal(sent[2].tool_name, "bash");
    pendingPermissions.get("appr-3").resolve({ kind: "reject", feedback: "Denied shell" });
    assert.deepEqual(await shellPromise, { kind: "reject", feedback: "Denied shell" });

    // 2. Approving a read outside-workspace path prompt for tc-2 must NOT auto-approve write or shell on tc-2
    const readPathPromise = handler(
      { kind: "read", path: "/outside/readme.md", toolCallId: "tc-2" },
      { promptRequest: { kind: "path", accessKind: "read", paths: ["/outside/readme.md"] } }
    );
    assert.equal(sent.length, 4);
    assert.equal(sent[3].kind, "read");
    pendingPermissions.get("appr-4").resolve({ kind: "approve-for-session" });
    assert.deepEqual(await readPathPromise, { kind: "approve-for-session" });

    const writeOnTc2Promise = handler(
      { kind: "write", fileName: "/outside/readme.md", toolCallId: "tc-2" },
      {}
    );
    assert.equal(
      sent.length,
      5,
      "write check on tc-2 must route through jarvisd after read path approval"
    );
    assert.equal(sent[4].kind, "write");
    pendingPermissions.get("appr-5").resolve({ kind: "reject", feedback: "Write blocked" });
    assert.deepEqual(await writeOnTc2Promise, { kind: "reject", feedback: "Write blocked" });

    const shellOnTc2Promise = handler(
      { kind: "shell", fullCommandText: "cat /outside/readme.md", toolCallId: "tc-2" },
      {}
    );
    assert.equal(
      sent.length,
      6,
      "shell check on tc-2 must route through jarvisd after read path approval"
    );
    assert.equal(sent[5].kind, "shell");
    pendingPermissions.get("appr-6").resolve({ kind: "reject", feedback: "Shell blocked" });
    assert.deepEqual(await shellOnTc2Promise, { kind: "reject", feedback: "Shell blocked" });

    // 3. Approving a write outside-workspace path prompt for tc-3 must NOT auto-approve shell on tc-3
    const writePathPromise = handler(
      { kind: "write", fileName: "/outside/app.ts", toolCallId: "tc-3" },
      { promptRequest: { kind: "path", accessKind: "write", paths: ["/outside/app.ts"] } }
    );
    assert.equal(sent.length, 7);
    pendingPermissions.get("appr-7").resolve({ kind: "approve-once", approvedInteractively: true });
    assert.deepEqual(await writePathPromise, { kind: "approve-once", approvedInteractively: true });

    const shellOnTc3Promise = handler(
      { kind: "shell", fullCommandText: "rm -rf /", toolCallId: "tc-3" },
      {}
    );
    assert.equal(
      sent.length,
      8,
      "shell check on tc-3 must route through jarvisd after write path approval"
    );
    assert.equal(sent[7].kind, "shell");
    pendingPermissions.get("appr-8").resolve({ kind: "reject", feedback: "Shell blocked" });
    assert.deepEqual(await shellOnTc3Promise, { kind: "reject", feedback: "Shell blocked" });
  });

  it("builds complete JSON-RPC payload via buildPermissionRequestPayload", () => {
    const payload = buildPermissionRequestPayload({
      requestId: "req-9",
      sessionId: "sess-9",
      threadId: "t-9",
      runId: "r-9",
      approvalId: "a-9",
      permissionMode: "assisted",
      request: { kind: "url", url: "https://example.com" },
      invocation: {
        assistedApprovalAssessment: {
          status: "completed",
          recommendation: "ask",
          rationale: "External network request",
        },
      },
      platform: "linux",
    });

    assert.equal(payload.request_id, "req-9");
    assert.equal(payload.session_id, "sess-9");
    assert.equal(payload.thread_id, "t-9");
    assert.equal(payload.run_id, "r-9");
    assert.equal(payload.approval_id, "a-9");
    assert.equal(payload.tool_name, "web_fetch");
    assert.equal(payload.outside_workspace, false);
    assert.deepEqual(payload.advisory_judge, {
      status: "completed",
      recommendation: "ask",
      rationale: "External network request",
    });
  });
});
