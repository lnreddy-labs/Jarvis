import crypto from "node:crypto";
import type {
  CustomAgentConfig,
  MCPHTTPServerConfig,
  MCPServerConfig,
  MCPStdioServerConfig,
  Tool,
  ToolInvocation,
  ToolResultObject,
} from "@microsoft/copilot-sdk";
import {
  pendingToolInvocations,
  sendNotification,
  type IncomingCustomAgentConfig,
  type IncomingCustomToolSpec,
  type IncomingMcpServerConfig,
  type ManagedSessionState,
} from "./protocol.js";

// ---------------------------------------------------------------------------
// MCP Server Normalization
// ---------------------------------------------------------------------------

export function normalizeMcpServers(
  incoming?: Record<string, IncomingMcpServerConfig>
): Record<string, MCPServerConfig> | undefined {
  if (!incoming || typeof incoming !== "object") {
    return undefined;
  }

  const out: Record<string, MCPServerConfig> = {};

  for (const [rawName, cfg] of Object.entries(incoming)) {
    const name = rawName.trim();
    if (!name || !cfg || typeof cfg !== "object") continue;

    const rawType = (cfg.type ?? "").trim().toLowerCase();
    const tools = Array.isArray(cfg.tools) ? cfg.tools.map(String) : ["*"];
    const timeout =
      typeof cfg.timeout === "number" && cfg.timeout > 0 ? cfg.timeout : undefined;

    const isHttpLike =
      rawType === "http" ||
      rawType === "sse" ||
      (!cfg.command?.trim() && Boolean(cfg.url?.trim()));

    if (isHttpLike) {
      const url = cfg.url?.trim();
      if (!url) continue;
      const httpCfg: MCPHTTPServerConfig = {
        type: rawType === "sse" ? "sse" : "http",
        url,
        tools,
      };
      if (cfg.headers && typeof cfg.headers === "object") {
        httpCfg.headers = cfg.headers;
      }
      if (timeout !== undefined) {
        httpCfg.timeout = timeout;
      }
      out[name] = httpCfg;
    } else {
      const command = cfg.command?.trim();
      if (!command) continue;
      const stdioCfg: MCPStdioServerConfig = {
        type: rawType === "local" ? "local" : "stdio",
        command,
        tools,
      };
      if (Array.isArray(cfg.args)) {
        stdioCfg.args = cfg.args.map(String);
      }
      if (cfg.env && typeof cfg.env === "object") {
        stdioCfg.env = cfg.env;
      }
      const cwd = (cfg.cwd ?? cfg.workingDirectory)?.trim();
      if (cwd) {
        stdioCfg.workingDirectory = cwd;
      }
      if (timeout !== undefined) {
        stdioCfg.timeout = timeout;
      }
      out[name] = stdioCfg;
    }
  }

  return Object.keys(out).length > 0 ? out : undefined;
}

// ---------------------------------------------------------------------------
// Custom Agent Normalization
// ---------------------------------------------------------------------------

export function normalizeCustomAgents(
  raw?: IncomingCustomAgentConfig[]
): CustomAgentConfig[] | undefined {
  if (!Array.isArray(raw) || raw.length === 0) {
    return undefined;
  }

  const out: CustomAgentConfig[] = [];
  for (const item of raw) {
    if (!item || typeof item !== "object") continue;
    const name = typeof item.name === "string" ? item.name.trim() : "";
    const prompt = typeof item.prompt === "string" ? item.prompt.trim() : "";
    if (!name || !prompt) continue;

    const cfg: CustomAgentConfig = {
      name,
      prompt,
    };

    const displayName =
      typeof item.display_name === "string" ? item.display_name.trim() : "";
    if (displayName) {
      cfg.displayName = displayName;
    }

    const description =
      typeof item.description === "string" ? item.description.trim() : "";
    if (description) {
      cfg.description = description;
    }

    if (item.tools === null) {
      cfg.tools = null;
    } else if (Array.isArray(item.tools)) {
      cfg.tools = item.tools
        .map((t) => String(t).trim())
        .filter((t) => t.length > 0);
    }

    if (Array.isArray(item.skills)) {
      const normalizedSkills = item.skills
        .map((s) => String(s).trim())
        .filter((s) => s.length > 0);
      if (normalizedSkills.length > 0) {
        cfg.skills = normalizedSkills;
      }
    }

    const mcpServers = normalizeMcpServers(item.mcp_servers);
    if (mcpServers) {
      cfg.mcpServers = mcpServers;
    }

    const model = typeof item.model === "string" ? item.model.trim() : "";
    if (model) {
      cfg.model = model;
    }

    if (typeof item.infer === "boolean") {
      cfg.infer = item.infer;
    }

    out.push(cfg);
  }

  return out.length > 0 ? out : undefined;
}

// ---------------------------------------------------------------------------
// Custom / Control-Plane Tool Registration
// ---------------------------------------------------------------------------

export function buildSdkCustomTools(
  specs: IncomingCustomToolSpec[] | undefined,
  state: ManagedSessionState
): Tool<Record<string, unknown>>[] | undefined {
  if (!Array.isArray(specs) || specs.length === 0) {
    return undefined;
  }

  const tools: Tool<Record<string, unknown>>[] = [];
  for (const spec of specs) {
    const name = spec?.name?.trim();
    if (!name) continue;
    const parameters =
      spec.parameters && typeof spec.parameters === "object"
        ? spec.parameters
        : { type: "object", properties: {} };

    tools.push({
      name,
      title: spec.title?.trim() || name,
      description: spec.description?.trim() || `Jarvis control-plane tool ${name}`,
      parameters,
      skipPermission: Boolean(spec.skip_permission),
      idempotent: Boolean(spec.idempotent),
      defer: "auto",
      handler: async (
        args: Record<string, unknown>,
        invocation: ToolInvocation
      ): Promise<ToolResultObject> => {
        const turn = state.currentTurn;
        const invocationId = crypto.randomUUID();
        const requestId = turn?.requestId ?? "";

        return await new Promise<ToolResultObject>((resolve) => {
          const onAbort = () => {
            if (pendingToolInvocations.delete(invocationId)) {
              resolve({
                textResultForLlm: "Tool call aborted.",
                resultType: "rejected",
                error: "Aborted",
              });
            }
          };

          if (invocation.signal?.aborted) {
            onAbort();
            return;
          }
          invocation.signal?.addEventListener("abort", onAbort, { once: true });

          pendingToolInvocations.set(invocationId, {
            invocationId,
            sessionId: state.sessionId,
            requestId,
            resolve: (result) => {
              invocation.signal?.removeEventListener("abort", onAbort);
              resolve(result);
            },
          });

          sendNotification("session.tool_invoke", {
            request_id: requestId,
            session_id: state.sessionId,
            thread_id: turn?.threadId ?? null,
            run_id: turn?.runId ?? null,
            invocation_id: invocationId,
            tool_call_id: invocation.toolCallId ?? "",
            tool_name: name,
            arguments: args ?? {},
          });
        });
      },
    });
  }

  return tools.length > 0 ? tools : undefined;
}
