import assert from "node:assert/strict";
import { describe, it } from "node:test";
import { formatQuotaLabel, resolveByokProvider } from "../dist/clientPool.js";
import { normalizeCustomAgents, normalizeMcpServers } from "../dist/tools.js";

describe("copilot-bridge tool, agent, and provider helpers", () => {
  it("normalizes stdio, local, http, and sse MCP server configs", () => {
    assert.equal(normalizeMcpServers(undefined), undefined);
    assert.equal(normalizeMcpServers({}), undefined);

    const normalized = normalizeMcpServers({
      " local-fs ": {
        type: "local",
        command: "npx",
        args: ["-y", "fs-server"],
        cwd: "/workspace",
        timeout: 15_000,
      },
      remote: {
        url: "https://mcp.example.com/rpc",
        headers: { Authorization: "Bearer test" },
        tools: ["search", "fetch"],
      },
      sse_srv: {
        type: "sse",
        url: "https://mcp.example.com/sse",
      },
      invalid: {
        command: "   ",
      },
    });

    assert.deepEqual(normalized, {
      "local-fs": {
        type: "local",
        command: "npx",
        args: ["-y", "fs-server"],
        workingDirectory: "/workspace",
        tools: ["*"],
        timeout: 15_000,
      },
      remote: {
        type: "http",
        url: "https://mcp.example.com/rpc",
        headers: { Authorization: "Bearer test" },
        tools: ["search", "fetch"],
      },
      sse_srv: {
        type: "sse",
        url: "https://mcp.example.com/sse",
        tools: ["*"],
      },
    });
  });

  it("normalizes custom agents and filters incomplete entries", () => {
    assert.equal(normalizeCustomAgents([]), undefined);

    const agents = normalizeCustomAgents([
      { name: "  ", prompt: "ignored" },
      { name: "no-prompt", prompt: "  " },
      {
        name: "reviewer",
        display_name: "Code Reviewer",
        description: "Reviews PRs",
        prompt: "Review carefully.",
        tools: ["view", "  grep  ", ""],
        skills: ["security-scan", "  code-review  ", ""],
        model: "gpt-5",
        infer: true,
        mcp_servers: {
          gh: { url: "https://mcp.github.test" },
        },
      },
      {
        name: "unrestricted",
        prompt: "Use all tools.",
        tools: null,
        skills: [],
      },
    ]);

    assert.deepEqual(agents, [
      {
        name: "reviewer",
        displayName: "Code Reviewer",
        description: "Reviews PRs",
        prompt: "Review carefully.",
        tools: ["view", "grep"],
        skills: ["security-scan", "code-review"],
        model: "gpt-5",
        infer: true,
        mcpServers: {
          gh: {
            type: "http",
            url: "https://mcp.github.test",
            tools: ["*"],
          },
        },
      },
      {
        name: "unrestricted",
        prompt: "Use all tools.",
        tools: null,
      },
    ]);
  });

  it("resolves BYOK provider configs and respects explicit null native mode", () => {
    const byokEnvKeys = [
      "JARVIS_COPILOT_BYOK_BASE_URL",
      "JARVIS_COPILOT_BYOK_TYPE",
      "JARVIS_COPILOT_BYOK_WIRE_API",
      "JARVIS_COPILOT_BYOK_API_KEY",
      "JARVIS_COPILOT_BYOK_API_KEY_ENV",
      "JARVIS_COPILOT_BYOK_BEARER_TOKEN",
      "JARVIS_COPILOT_BYOK_AZURE_API_VERSION",
    ];
    const saved = new Map(byokEnvKeys.map((k) => [k, process.env[k]]));
    for (const k of byokEnvKeys) delete process.env[k];

    try {
      assert.equal(resolveByokProvider(null), undefined);
      assert.equal(resolveByokProvider(undefined), undefined);

      assert.deepEqual(
        resolveByokProvider({
          type: "openai",
          base_url: "https://api.example.test/v1",
          api_key: "sk-123",
          wire_api: "responses",
        }),
        {
          name: "jarvis-byok",
          type: "openai",
          baseUrl: "https://api.example.test/v1",
          wireApi: "responses",
          apiKey: "sk-123",
        }
      );

      assert.deepEqual(
        resolveByokProvider({
          type: "anthropic",
          baseUrl: "https://anthropic.example.test",
          bearerToken: "tok-abc",
          apiKey: "ignored-when-bearer-present",
        }),
        {
          name: "jarvis-byok",
          type: "anthropic",
          baseUrl: "https://anthropic.example.test",
          bearerToken: "tok-abc",
        }
      );

      assert.deepEqual(
        resolveByokProvider({
          type: "azure",
          base_url: "https://my-azure.openai.azure.com",
          api_key: "az-key",
          azure: { api_version: "2024-10-21" },
        }),
        {
          name: "jarvis-byok",
          type: "azure",
          baseUrl: "https://my-azure.openai.azure.com",
          wireApi: "completions",
          apiKey: "az-key",
          azure: { apiVersion: "2024-10-21" },
        }
      );
    } finally {
      for (const [k, v] of saved.entries()) {
        if (v === undefined) delete process.env[k];
        else process.env[k] = v;
      }
    }
  });

  it("formats Copilot quota labels cleanly", () => {
    assert.equal(formatQuotaLabel("premium_interactions"), "Premium Requests");
    assert.equal(formatQuotaLabel("chat"), "Chat");
    assert.equal(formatQuotaLabel("completions"), "Code Completions");
    assert.equal(formatQuotaLabel("custom_quota_type"), "Custom Quota Type");
  });
});
