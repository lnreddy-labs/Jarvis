import assert from "node:assert/strict";
import { describe, it } from "node:test";
import {
  cancelPendingForTarget,
  normalizeAgentMode,
  sha256,
  stableStringify,
  truncatePreview,
} from "../dist/protocol.js";

describe("copilot-bridge protocol helpers", () => {
  it("produces deterministic stableStringify output and matching sha256 digests", () => {
    assert.equal(stableStringify({ b: 2, a: 1 }), '{"a":1,"b":2}');
    assert.equal(
      stableStringify({ z: [2, { d: 4, c: 3 }], a: null }),
      '{"a":null,"z":[2,{"c":3,"d":4}]}'
    );

    const h1 = sha256(stableStringify({ x: 1, y: { b: true, a: false } }));
    const h2 = sha256(stableStringify({ y: { a: false, b: true }, x: 1 }));
    assert.equal(h1, h2);
    assert.equal(h1.length, 64);
  });

  it("truncates previews cleanly and ignores blank input", () => {
    assert.equal(truncatePreview(null), null);
    assert.equal(truncatePreview(undefined), null);
    assert.equal(truncatePreview("   \n\t  "), null);
    assert.equal(truncatePreview("  hello world  ", 20), "hello world");
    assert.equal(truncatePreview("abcdef", 4), "abcd…");
  });

  it("normalizes agent modes with interactive fallback", () => {
    assert.equal(normalizeAgentMode("plan"), "plan");
    assert.equal(normalizeAgentMode("  PLAN "), "plan");
    assert.equal(normalizeAgentMode("autopilot"), "autopilot");
    assert.equal(normalizeAgentMode("interactive"), "interactive");
    assert.equal(normalizeAgentMode("unknown"), "interactive");
    assert.equal(normalizeAgentMode(undefined), "interactive");
  });

  it("cancels only matching pending entries by requestId or sessionId", () => {
    const resolvedPermissions = [];
    const resolvedInputs = [];
    const resolvedTools = [];

    const maps = {
      pendingPermissions: new Map([
        [
          "appr-1",
          {
            approvalId: "appr-1",
            sessionId: "sess-1",
            requestId: "req-1",
            request: { kind: "read" },
            resolve: (r) => resolvedPermissions.push(["appr-1", r]),
          },
        ],
        [
          "appr-2",
          {
            approvalId: "appr-2",
            sessionId: "sess-2",
            requestId: "req-2",
            request: { kind: "read" },
            resolve: (r) => resolvedPermissions.push(["appr-2", r]),
          },
        ],
      ]),
      pendingUserInputs: new Map([
        [
          "clar-1",
          {
            clarificationId: "clar-1",
            sessionId: "sess-1",
            requestId: "req-1",
            resolve: (r) => resolvedInputs.push(["clar-1", r]),
          },
        ],
        [
          "clar-2",
          {
            clarificationId: "clar-2",
            sessionId: "sess-2",
            requestId: "req-2",
            resolve: (r) => resolvedInputs.push(["clar-2", r]),
          },
        ],
      ]),
      pendingToolInvocations: new Map([
        [
          "inv-1",
          {
            invocationId: "inv-1",
            sessionId: "sess-1",
            requestId: "req-1",
            resolve: (r) => resolvedTools.push(["inv-1", r]),
          },
        ],
        [
          "inv-2",
          {
            invocationId: "inv-2",
            sessionId: "sess-2",
            requestId: "req-2",
            resolve: (r) => resolvedTools.push(["inv-2", r]),
          },
        ],
      ]),
    };

    cancelPendingForTarget({ requestId: "req-1" }, maps);

    assert.equal(maps.pendingPermissions.has("appr-1"), false);
    assert.equal(maps.pendingPermissions.has("appr-2"), true);
    assert.equal(maps.pendingUserInputs.has("clar-1"), false);
    assert.equal(maps.pendingUserInputs.has("clar-2"), true);
    assert.equal(maps.pendingToolInvocations.has("inv-1"), false);
    assert.equal(maps.pendingToolInvocations.has("inv-2"), true);

    assert.deepEqual(resolvedPermissions, [
      ["appr-1", { kind: "reject", feedback: "Session canceled" }],
    ]);
    assert.deepEqual(resolvedInputs, [
      ["clar-1", { answer: "Session canceled by user.", wasFreeform: true }],
    ]);
    assert.deepEqual(resolvedTools, [
      [
        "inv-1",
        {
          textResultForLlm: "Tool call canceled by Jarvis host.",
          resultType: "rejected",
          error: "Session canceled",
        },
      ],
    ]);

    cancelPendingForTarget({ sessionId: "sess-2" }, maps);
    assert.equal(maps.pendingPermissions.size, 0);
    assert.equal(maps.pendingUserInputs.size, 0);
    assert.equal(maps.pendingToolInvocations.size, 0);
  });
});
