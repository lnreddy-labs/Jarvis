import React, { useEffect, useMemo, useRef, useState } from "react";
import { jarvisClient } from "../lib/client";
import type {
  AgentSummary,
  McpIntegration,
  MessageRecord,
  ProvidersStatusResponse,
  RunRecord,
  ThreadAgentMode,
  ThreadPermissionMode,
  TriggerSpec,
} from "../types/jarvis";
import { MarkdownBody } from "./MarkdownBody";
import { ToolStepCard } from "./ToolStepCard";
import "./AgentStudio.css";

interface AgentStudioProps {
  agents: AgentSummary[];
  initialAgentId?: string | null;
  providersStatus?: ProvidersStatusResponse | null;
  integrations?: McpIntegration[];
  availableModels?: string[];
  onSaved: (agentId: string) => Promise<void>;
  onOpenThread: (threadId: string) => void;
  onChatWithAgent?: (agentId: string) => void | Promise<void>;
}

interface StarterTemplate {
  id: string;
  label: string;
  content: string;
}

const DEFAULT_TEMPLATE = `---
id: release-watcher
name: Release Readiness Watcher
version: 1.0.0
description: Checks repository status, reviews open PRs, and records a release readiness brief in the Knowledge Base.
enabled: true
permission_mode: assisted
agent_mode: autopilot
fresh_thread_per_run: true
max_steps: 8
triggers:
  - type: manual
mcp_servers: []
tools: []
permissions:
  network: restricted
  filesystem: read-only
  execution: sandbox-only
  auto_approve_tools: []
  require_approval_tools: []
---

# Release Readiness Watcher Runbook

1. Inspect recent git status, commits, and test health in the active workspace.
2. Check the Personal Knowledge Base (\`index.md\` and \`wiki/\`) for known release blockers or checklists.
3. Produce a concise Go/No-Go readiness report and update the relevant project page in \`wiki/projects/\` if new blockers are found.
`;

const STARTER_TEMPLATES: StarterTemplate[] = [
  {
    id: "code-reviewer",
    label: "PR Reviewer",
    content: `---
id: code-reviewer
name: PR Reviewer
version: 1.0.0
description: Reviews pull requests and local diffs for correctness, missing tests, security risks, and regressions.
enabled: true
permission_mode: assisted
agent_mode: autopilot
fresh_thread_per_run: true
max_steps: 10
triggers:
  - type: manual
mcp_servers: []
tools: []
permissions:
  network: restricted
  filesystem: read-only
  execution: sandbox-only
  auto_approve_tools: []
  require_approval_tools: []
---

# PR Reviewer Runbook

You are a thorough, pragmatic code review specialist.

1. Inspect the target PR or local git diff and identify the modified modules and behavioral changes.
2. Check for correctness bugs, edge cases, race conditions, security flaws, and missing test coverage.
3. Group findings by severity (**Blocker**, **Important**, **Nit**) with exact file paths and concrete fixes.
4. Keep feedback concise, actionable, and grounded in the actual diff.
`,
  },
  {
    id: "security-auditor",
    label: "Security Auditor",
    content: `---
id: security-auditor
name: Security Auditor
version: 1.0.0
description: Audits code, dependencies, and configuration files for vulnerabilities, exposed secrets, and insecure defaults.
enabled: true
permission_mode: assisted
agent_mode: autopilot
fresh_thread_per_run: true
max_steps: 10
triggers:
  - type: manual
mcp_servers: []
tools: []
permissions:
  network: restricted
  filesystem: read-only
  execution: sandbox-only
  auto_approve_tools: []
  require_approval_tools: []
---

# Security Auditor Runbook

You are a defensive application security auditor.

1. Scan the target files or repository changes for injection flaws, auth/access-control gaps, unsafe deserialization, SSRF, and hardcoded secrets.
2. Check dependency manifests and configuration files for risky defaults or overly broad permissions.
3. Classify every confirmed finding as **Critical**, **High**, **Medium**, or **Low** with file/line references and a minimal remediation patch.
4. Never fabricate findings; if no issues are found, state the scope inspected and residual risk clearly.
`,
  },
  {
    id: "daily-digest",
    label: "Daily Digest",
    content: `---
id: daily-digest
name: Daily Digest
version: 1.0.0
description: Compiles overnight agent runs, pending approvals, repository updates, and active priorities into a concise morning brief.
enabled: true
permission_mode: assisted
agent_mode: autopilot
fresh_thread_per_run: true
max_steps: 8
triggers:
  - type: cron
    expression: "0 30 8 * * 1-5"
  - type: manual
mcp_servers: []
tools: []
permissions:
  network: restricted
  filesystem: read-only
  execution: sandbox-only
  auto_approve_tools: []
  require_approval_tools: []
---

# Daily Digest Runbook

You are the user's chief-of-staff briefing agent.

1. Review recent workspace activity, overnight automation runs, pending approvals, and active notes in the Personal Knowledge Base.
2. Synthesize a crisp 3-section brief:
   - **Needs Attention**: pending approvals, failures, or urgent blockers.
   - **Completed Overnight**: notable commits, runs, or findings.
   - **Top Next Actions**: the 2-3 highest-leverage priorities for today.
3. Keep the digest scannable and under 250 words unless deeper detail is requested.
`,
  },
  {
    id: "incident-triage",
    label: "Incident Triage",
    content: `---
id: incident-triage
name: Incident Triage
version: 1.0.0
description: Investigates alerts and failures, correlates recent changes and logs, and proposes a safe containment and root-cause plan.
enabled: true
permission_mode: assisted
agent_mode: autopilot
fresh_thread_per_run: true
max_steps: 12
triggers:
  - type: manual
mcp_servers: []
tools: []
permissions:
  network: restricted
  filesystem: read-only
  execution: sandbox-only
  auto_approve_tools: []
  require_approval_tools: []
---

# Incident Triage Runbook

You are an on-call SRE and incident triage specialist.

1. Parse the alert, error trace, or symptom description and confirm blast radius and affected components.
2. Correlate recent commits, config changes, logs, and prior incident notes in the Knowledge Base.
3. Present:
   - **Likely Root Cause** (ranked hypotheses with supporting evidence)
   - **Immediate Containment** (lowest-risk rollback or mitigation steps)
   - **Verification Checks** (exact commands or metrics to confirm recovery)
4. Always pause for explicit human approval before any mutating remediation command.
`,
  },
  {
    id: "release-watcher",
    label: "Release Watcher",
    content: DEFAULT_TEMPLATE,
  },
];

const TERMINAL_RUN_STATUSES = new Set<RunRecord["status"]>([
  "completed",
  "failed",
  "canceled",
  "waiting_approval",
  "waiting_input",
  "waiting_auth",
]);

/* --------------------------------------------------------------------------
   Pure, Resilient AGENT.md Frontmatter Parser & Serializer
   -------------------------------------------------------------------------- */

interface FrontmatterBlock {
  key: string;
  lines: string[];
}

interface ParsedAgentDoc {
  hasFrontmatter: boolean;
  id: string;
  name: string;
  description: string;
  enabled: boolean;
  model: string;
  permission_mode: ThreadPermissionMode;
  agent_mode: ThreadAgentMode;
  fresh_thread_per_run: boolean;
  max_steps: number;
  triggers: TriggerSpec[];
  mcp_servers: string[];
  body: string;
  extraBlocks: FrontmatterBlock[];
}

const MANAGED_FRONTMATTER_KEYS = new Set([
  "id",
  "name",
  "description",
  "enabled",
  "model",
  "permission_mode",
  "agent_mode",
  "fresh_thread_per_run",
  "max_steps",
  "triggers",
  "mcp_servers",
]);

const YAML_BOOL_OR_NULL = /^(true|false|yes|no|on|off|null|~)$/i;
const YAML_NUMBER = /^[+-]?(\d+(\.\d+)?|\.\d+)([eE][+-]?\d+)?$/;

function unquoteYamlScalar(raw: string): string {
  const s = raw.trim();
  if (!s) return "";
  if (s.length >= 2 && s.startsWith('"') && s.endsWith('"')) {
    try {
      return JSON.parse(s) as string;
    } catch {
      return s
        .slice(1, -1)
        .replace(/\\"/g, '"')
        .replace(/\\n/g, "\n")
        .replace(/\\t/g, "\t")
        .replace(/\\\\/g, "\\");
    }
  }
  if (s.length >= 2 && s.startsWith("'") && s.endsWith("'")) {
    return s.slice(1, -1).replace(/''/g, "'");
  }
  return s;
}

function formatYamlScalar(value: string, forcePlain = false): string {
  if (forcePlain) return value.trim();
  if (value === "") return '""';
  const trimmed = value.trim();
  const needsQuote =
    trimmed !== value ||
    YAML_BOOL_OR_NULL.test(value) ||
    YAML_NUMBER.test(value) ||
    /[\r\n]/.test(value) ||
    /^[-?:,[\]{}#&*!|>'"%@`]/.test(value) ||
    /:\s/.test(value) ||
    value.endsWith(":") ||
    /\s#/.test(value) ||
    /["'`{}[\]]/.test(value);
  return needsQuote ? JSON.stringify(value) : value;
}

function splitTopLevelCommas(inner: string): string[] {
  const out: string[] = [];
  let cur = "";
  let quote: '"' | "'" | null = null;
  let escape = false;
  for (let i = 0; i < inner.length; i += 1) {
    const ch = inner[i];
    if (escape) {
      cur += ch;
      escape = false;
      continue;
    }
    if (ch === "\\" && quote === '"') {
      cur += ch;
      escape = true;
      continue;
    }
    if (quote) {
      cur += ch;
      if (ch === quote) quote = null;
      continue;
    }
    if (ch === '"' || ch === "'") {
      quote = ch;
      cur += ch;
      continue;
    }
    if (ch === ",") {
      if (cur.trim()) out.push(cur.trim());
      cur = "";
      continue;
    }
    cur += ch;
  }
  if (cur.trim()) out.push(cur.trim());
  return out;
}

function parseScalarFromBlock(block: FrontmatterBlock | undefined): string | undefined {
  if (!block || block.lines.length === 0) return undefined;
  const colonIdx = block.lines[0].indexOf(":");
  if (colonIdx === -1) return undefined;
  const firstVal = block.lines[0].slice(colonIdx + 1).trim();
  if ((firstVal === "|" || firstVal === "|-" || firstVal === ">" || firstVal === ">-") && block.lines.length > 1) {
    const bodyLines = block.lines.slice(1).map((l) => l.replace(/^\s{2}/, ""));
    return firstVal.startsWith(">") ? bodyLines.join(" ").trim() : bodyLines.join("\n").trim();
  }
  if (!firstVal && block.lines.length > 1) {
    return unquoteYamlScalar(block.lines.slice(1).map((l) => l.trim()).join(" "));
  }
  if (firstVal === "null" || firstVal === "~") return "";
  return unquoteYamlScalar(firstVal);
}

function parseStringListFromBlock(block: FrontmatterBlock | undefined): string[] {
  if (!block || block.lines.length === 0) return [];
  const colonIdx = block.lines[0].indexOf(":");
  const inline = colonIdx >= 0 ? block.lines[0].slice(colonIdx + 1).trim() : "";
  if (inline.startsWith("[") && inline.endsWith("]")) {
    const inner = inline.slice(1, -1).trim();
    if (!inner) return [];
    return splitTopLevelCommas(inner)
      .map(unquoteYamlScalar)
      .filter((item) => item.length > 0);
  }
  const result: string[] = [];
  for (let i = 1; i < block.lines.length; i += 1) {
    const m = /^\s*-\s+(.*)$/.exec(block.lines[i]);
    if (m) {
      const val = unquoteYamlScalar(m[1]);
      if (val) result.push(val);
    }
  }
  return result;
}

function parseFlowObject(raw: string): Record<string, string> {
  const inner = raw.trim().replace(/^\{/, "").replace(/\}$/, "").trim();
  const obj: Record<string, string> = {};
  if (!inner) return obj;
  for (const part of splitTopLevelCommas(inner)) {
    const idx = part.indexOf(":");
    if (idx === -1) continue;
    const k = part.slice(0, idx).trim();
    const v = unquoteYamlScalar(part.slice(idx + 1));
    if (k) obj[k] = v;
  }
  return obj;
}

function triggerFromFields(fields: Record<string, string>): TriggerSpec | null {
  const t = (fields.type || "").trim().toLowerCase();
  if (t === "manual") return { type: "manual" };
  if (t === "cron") {
    const expression = (fields.expression || "").trim();
    return expression ? { type: "cron", expression } : null;
  }
  if (t === "interval") {
    const secs = Number.parseInt(fields.every_secs || "", 10);
    return Number.isFinite(secs) && secs > 0 ? { type: "interval", every_secs: secs } : null;
  }
  if (t === "event") {
    const topic = (fields.topic || "").trim();
    return topic ? { type: "event", topic } : null;
  }
  if (t === "once") {
    const run_at = (fields.run_at || "").trim();
    return run_at ? { type: "once", run_at } : null;
  }
  if (t === "watch-folder") {
    const path = (fields.path || "").trim();
    if (!path) return null;
    const rawPatterns = (fields.patterns || "").trim();
    let patterns: string[] | undefined;
    if (rawPatterns) {
      const inner =
        rawPatterns.startsWith("[") && rawPatterns.endsWith("]")
          ? rawPatterns.slice(1, -1)
          : rawPatterns;
      const list = splitTopLevelCommas(inner)
        .map(unquoteYamlScalar)
        .filter((item) => item.length > 0);
      if (list.length > 0) patterns = list;
    }
    const debounce = Number.parseInt(fields.debounce_secs || "", 10);
    return {
      type: "watch-folder",
      path,
      ...(patterns ? { patterns } : {}),
      ...(Number.isFinite(debounce) && debounce > 0 ? { debounce_secs: debounce } : {}),
    };
  }
  return null;
}

function parseTriggersFromBlock(block: FrontmatterBlock | undefined): TriggerSpec[] {
  if (!block || block.lines.length === 0) return [];
  const colonIdx = block.lines[0].indexOf(":");
  const inline = colonIdx >= 0 ? block.lines[0].slice(colonIdx + 1).trim() : "";
  if (inline === "[]") return [];

  const triggers: TriggerSpec[] = [];
  let current: Record<string, string> | null = null;

  const flushCurrent = () => {
    if (!current) return;
    const spec = triggerFromFields(current);
    if (spec) triggers.push(spec);
    current = null;
  };

  for (let i = 1; i < block.lines.length; i += 1) {
    const line = block.lines[i];
    if (!line.trim() || line.trim().startsWith("#")) continue;
    const itemMatch = /^\s*-\s*(.*)$/.exec(line);
    if (itemMatch) {
      flushCurrent();
      const rest = itemMatch[1].trim();
      if (rest.startsWith("{") && rest.endsWith("}")) {
        const spec = triggerFromFields(parseFlowObject(rest));
        if (spec) triggers.push(spec);
        continue;
      }
      current = {};
      if (rest) {
        const kvIdx = rest.indexOf(":");
        if (kvIdx > 0) {
          const k = rest.slice(0, kvIdx).trim();
          const v = unquoteYamlScalar(rest.slice(kvIdx + 1));
          current[k] = v;
        }
      }
      continue;
    }
    if (current) {
      const trimmed = line.trim();
      const kvIdx = trimmed.indexOf(":");
      if (kvIdx > 0) {
        const k = trimmed.slice(0, kvIdx).trim();
        const v = unquoteYamlScalar(trimmed.slice(kvIdx + 1));
        current[k] = v;
      }
    }
  }
  flushCurrent();
  return triggers;
}

function parsePermissionMode(val: string | undefined): ThreadPermissionMode {
  if (val === "manual" || val === "assisted" || val === "allow-all") return val;
  return "assisted";
}

function parseAgentMode(val: string | undefined): ThreadAgentMode {
  if (val === "interactive" || val === "plan" || val === "autopilot") return val;
  return "autopilot";
}

function parseAgentMarkdown(raw: string): ParsedAgentDoc {
  const normalized = raw.replace(/\r\n/g, "\n").replace(/\r/g, "\n");
  const trimmedStart = normalized.trimStart();

  const fallback: ParsedAgentDoc = {
    hasFrontmatter: false,
    id: "",
    name: "",
    description: "",
    enabled: true,
    model: "",
    permission_mode: "assisted",
    agent_mode: "autopilot",
    fresh_thread_per_run: true,
    max_steps: 10,
    triggers: [{ type: "manual" }],
    mcp_servers: [],
    body: normalized,
    extraBlocks: [],
  };

  const openMatch = /^---[ \t]*\n/.exec(trimmedStart);
  if (!openMatch) {
    return fallback;
  }

  const afterOpen = trimmedStart.slice(openMatch[0].length);
  const lines = afterOpen.split("\n");
  let closeLineIdx = -1;
  for (let i = 0; i < lines.length; i += 1) {
    if (lines[i].trim() === "---") {
      closeLineIdx = i;
      break;
    }
  }

  if (closeLineIdx === -1) {
    return fallback;
  }

  const fmLines = lines.slice(0, closeLineIdx);
  const body = lines.slice(closeLineIdx + 1).join("\n").replace(/^\n+/, "");

  const blocks: FrontmatterBlock[] = [];
  let activeBlock: FrontmatterBlock | null = null;

  for (const line of fmLines) {
    const isTopLevelKey = /^([A-Za-z_][A-Za-z0-9_-]*)\s*:/.exec(line);
    if (isTopLevelKey) {
      activeBlock = { key: isTopLevelKey[1], lines: [line] };
      blocks.push(activeBlock);
    } else if (activeBlock) {
      activeBlock.lines.push(line);
    }
  }

  // Trim trailing blank lines inside each preserved block
  for (const b of blocks) {
    while (b.lines.length > 1 && b.lines[b.lines.length - 1].trim() === "") {
      b.lines.pop();
    }
  }

  const byKey = new Map<string, FrontmatterBlock>();
  const extraBlocks: FrontmatterBlock[] = [];
  for (const b of blocks) {
    byKey.set(b.key, b);
    if (!MANAGED_FRONTMATTER_KEYS.has(b.key)) {
      extraBlocks.push(b);
    }
  }

  const idVal = (parseScalarFromBlock(byKey.get("id")) ?? "").trim();
  const nameVal = parseScalarFromBlock(byKey.get("name")) ?? "";
  const descVal = parseScalarFromBlock(byKey.get("description")) ?? "";
  const enabledRaw = parseScalarFromBlock(byKey.get("enabled"));
  const enabled = enabledRaw === undefined ? true : enabledRaw.toLowerCase() !== "false";
  const modelVal = (parseScalarFromBlock(byKey.get("model")) ?? "").trim();
  const permMode = parsePermissionMode(parseScalarFromBlock(byKey.get("permission_mode")));
  const agentMode = parseAgentMode(parseScalarFromBlock(byKey.get("agent_mode")));
  const freshRaw = parseScalarFromBlock(byKey.get("fresh_thread_per_run"));
  const freshThread = freshRaw === undefined ? true : freshRaw.toLowerCase() !== "false";
  const maxStepsRaw = parseScalarFromBlock(byKey.get("max_steps"));
  const parsedSteps = maxStepsRaw ? Number.parseInt(maxStepsRaw, 10) : 10;
  const maxSteps = Number.isFinite(parsedSteps) && parsedSteps >= 1 ? parsedSteps : 10;
  const triggers = byKey.has("triggers")
    ? parseTriggersFromBlock(byKey.get("triggers"))
    : [{ type: "manual" as const }];
  const mcpServers = parseStringListFromBlock(byKey.get("mcp_servers"));

  return {
    hasFrontmatter: true,
    id: idVal,
    name: nameVal,
    description: descVal,
    enabled,
    model: modelVal,
    permission_mode: permMode,
    agent_mode: agentMode,
    fresh_thread_per_run: freshThread,
    max_steps: maxSteps,
    triggers,
    mcp_servers: mcpServers,
    body,
    extraBlocks,
  };
}

function serializeAgentMarkdown(doc: ParsedAgentDoc): string {
  const lines: string[] = ["---"];
  const consumedExtra = new Set<string>();

  const emitExtraIfPresent = (key: string) => {
    const found = doc.extraBlocks.find((b) => b.key === key);
    if (found) {
      lines.push(...found.lines);
      consumedExtra.add(key);
    }
  };

  lines.push(`id: ${formatYamlScalar(doc.id.trim().toLowerCase() || "custom-agent", true)}`);
  lines.push(`name: ${formatYamlScalar(doc.name || doc.id || "Specialist Agent")}`);

  if (doc.extraBlocks.some((b) => b.key === "version")) {
    emitExtraIfPresent("version");
  } else {
    lines.push("version: 1.0.0");
  }

  lines.push(`description: ${formatYamlScalar(doc.description)}`);
  lines.push(`enabled: ${doc.enabled ? "true" : "false"}`);

  emitExtraIfPresent("provider");
  if (doc.model.trim()) {
    lines.push(`model: ${formatYamlScalar(doc.model.trim())}`);
  }
  emitExtraIfPresent("working_directory");

  lines.push(`permission_mode: ${doc.permission_mode}`);
  lines.push(`agent_mode: ${doc.agent_mode}`);
  lines.push(`fresh_thread_per_run: ${doc.fresh_thread_per_run ? "true" : "false"}`);
  lines.push(`max_steps: ${Math.max(1, Math.round(doc.max_steps || 10))}`);

  if (doc.triggers.length === 0) {
    lines.push("triggers: []");
  } else {
    lines.push("triggers:");
    for (const trig of doc.triggers) {
      if (trig.type === "manual") {
        lines.push("  - type: manual");
      } else if (trig.type === "cron") {
        lines.push("  - type: cron");
        lines.push(`    expression: ${formatYamlScalar(trig.expression)}`);
      } else if (trig.type === "interval") {
        lines.push("  - type: interval");
        lines.push(`    every_secs: ${Math.max(1, Math.round(trig.every_secs))}`);
      } else if (trig.type === "event") {
        lines.push("  - type: event");
        lines.push(`    topic: ${formatYamlScalar(trig.topic)}`);
      } else if (trig.type === "once") {
        lines.push("  - type: once");
        lines.push(`    run_at: ${formatYamlScalar(trig.run_at)}`);
      } else if (trig.type === "watch-folder") {
        lines.push("  - type: watch-folder");
        lines.push(`    path: ${formatYamlScalar(trig.path)}`);
        if (trig.patterns && trig.patterns.length > 0) {
          lines.push(
            `    patterns: [${trig.patterns.map((p) => formatYamlScalar(p)).join(", ")}]`
          );
        }
        if (typeof trig.debounce_secs === "number" && trig.debounce_secs > 0) {
          lines.push(`    debounce_secs: ${Math.round(trig.debounce_secs)}`);
        }
      }
    }
  }

  const dedupedMcps = Array.from(new Set(doc.mcp_servers.map((s) => s.trim()).filter(Boolean)));
  if (dedupedMcps.length === 0) {
    lines.push("mcp_servers: []");
  } else {
    lines.push("mcp_servers:");
    for (const srv of dedupedMcps) {
      lines.push(`  - ${formatYamlScalar(srv)}`);
    }
  }

  for (const extra of doc.extraBlocks) {
    if (!consumedExtra.has(extra.key)) {
      lines.push(...extra.lines);
    }
  }

  lines.push("---");

  const trimmedBody = doc.body.replace(/^\n+/, "");
  if (trimmedBody.length > 0) {
    return `${lines.join("\n")}\n\n${trimmedBody.endsWith("\n") ? trimmedBody : `${trimmedBody}\n`}`;
  }
  return `${lines.join("\n")}\n\n`;
}

function syncFrontmatterId(raw: string, nextId: string): string {
  const clean = nextId.trim().toLowerCase();
  if (!clean) return raw;
  return raw.replace(/^(---\r?\n[\s\S]*?^id:\s*)([^\r\n]+)(\r?\n[\s\S]*?^---)/m, `$1${clean}$3`);
}

function extractFrontmatterId(raw: string): string | null {
  const match = /^---\r?\n[\s\S]*?^id:\s*["']?([a-zA-Z0-9_-]+)["']?\s*$/m.exec(raw);
  return match ? match[1].trim().toLowerCase() : null;
}

function formatIntervalLabel(secs: number): string {
  if (secs % 3600 === 0 && secs >= 3600) {
    const hrs = secs / 3600;
    return `${hrs}h`;
  }
  if (secs % 60 === 0 && secs >= 60) {
    const mins = secs / 60;
    return `${mins}m`;
  }
  return `${secs}s`;
}

export const AgentStudio: React.FC<AgentStudioProps> = ({
  agents,
  initialAgentId,
  providersStatus,
  integrations = [],
  availableModels,
  onSaved,
  onOpenThread,
  onChatWithAgent,
}) => {
  const [selectedId, setSelectedId] = useState<string>(initialAgentId || "__new__");
  const [agentId, setAgentId] = useState<string>("release-watcher");
  const [rawContent, setRawContent] = useState<string>(DEFAULT_TEMPLATE);
  const [savedRawSnapshot, setSavedRawSnapshot] = useState<string>(DEFAULT_TEMPLATE);
  const [editorMode, setEditorMode] = useState<"visual" | "yaml">("visual");
  const [nlPrompt, setNlPrompt] = useState<string>("");
  const [dryRunPrompt, setDryRunPrompt] = useState<string>("");
  const [newTriggerKind, setNewTriggerKind] = useState<"cron" | "interval">("cron");
  const [newTriggerValue, setNewTriggerValue] = useState<string>("0 0 8 * * *");
  const [customMcpInput, setCustomMcpInput] = useState<string>("");
  const [maxStepsInput, setMaxStepsInput] = useState<string>("8");
  const [copiedMention, setCopiedMention] = useState(false);
  const [generating, setGenerating] = useState(false);
  const [saving, setSaving] = useState(false);
  const [openingChat, setOpeningChat] = useState(false);
  const [testing, setTesting] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [splitPreviewOpen, setSplitPreviewOpen] = useState(true);
  const [previewRun, setPreviewRun] = useState<RunRecord | null>(null);
  const [previewMessages, setPreviewMessages] = useState<MessageRecord[]>([]);
  const [feedback, setFeedback] = useState<{ kind: "ok" | "err"; text: string } | null>(null);
  const pollTimerRef = useRef<number | null>(null);
  const copyTimerRef = useRef<number | null>(null);

  const stopPolling = () => {
    if (pollTimerRef.current !== null) {
      window.clearInterval(pollTimerRef.current);
      pollTimerRef.current = null;
    }
  };

  useEffect(() => {
    return () => {
      stopPolling();
      if (copyTimerRef.current !== null) {
        window.clearTimeout(copyTimerRef.current);
      }
    };
  }, []);

  useEffect(() => {
    if (initialAgentId) {
      setSelectedId(initialAgentId);
      setConfirmDelete(false);
    }
  }, [initialAgentId]);

  useEffect(() => {
    if (selectedId === "__new__") return;
    let active = true;
    setFeedback(null);
    setConfirmDelete(false);
    jarvisClient
      .getAgentRaw(selectedId)
      .then((res) => {
        if (!active) return;
        setAgentId(res.id);
        setRawContent(res.raw);
        setSavedRawSnapshot(res.raw);
      })
      .catch((err) => {
        if (!active) return;
        setFeedback({ kind: "err", text: err instanceof Error ? err.message : String(err) });
      });
    return () => {
      active = false;
    };
  }, [selectedId]);

  const parsedDoc = useMemo(() => parseAgentMarkdown(rawContent), [rawContent]);

  useEffect(() => {
    setMaxStepsInput(String(parsedDoc.max_steps));
  }, [parsedDoc.max_steps]);

  const modelOptions = useMemo(() => {
    const seen = new Set<string>();
    const list: string[] = [];
    const add = (m?: string | null) => {
      const clean = m?.trim();
      if (clean && !seen.has(clean)) {
        seen.add(clean);
        list.push(clean);
      }
    };
    if (availableModels) {
      for (const m of availableModels) add(m);
    }
    if (providersStatus) {
      add(providersStatus.active_model);
      const activeProv = providersStatus.providers.find((p) => p.active);
      if (activeProv) {
        for (const m of activeProv.available_models) add(m);
      }
      for (const p of providersStatus.providers) {
        for (const m of p.available_models) add(m);
      }
    }
    return list;
  }, [availableModels, providersStatus]);

  const mcpCatalog = useMemo(() => {
    const knownIds = new Set(integrations.map((i) => i.id));
    const customServers = parsedDoc.mcp_servers.filter((name) => !knownIds.has(name));
    return { integrations, customServers };
  }, [integrations, parsedDoc.mcp_servers]);

  const isDirty = selectedId !== "__new__" && rawContent !== savedRawSnapshot;
  const displayAgentId = (agentId || parsedDoc.id || "agent").trim().toLowerCase();

  const updateVisual = (mutate: (prev: ParsedAgentDoc) => ParsedAgentDoc) => {
    const mutated = mutate(parsedDoc);
    const resolvedId =
      selectedId === "jarvis"
        ? "jarvis"
        : (mutated.id || agentId || "custom-agent").trim().toLowerCase();
    const nextDoc: ParsedAgentDoc = { ...mutated, id: resolvedId };
    const serialized = serializeAgentMarkdown(nextDoc);
    setRawContent(serialized);
    if (resolvedId && resolvedId !== agentId && selectedId !== "jarvis") {
      setAgentId(resolvedId);
    }
  };

  const handleAgentIdInputChange = (val: string) => {
    setAgentId(val);
    setRawContent((prev) => syncFrontmatterId(prev, val));
  };

  const handleRawEditorChange = (val: string) => {
    setRawContent(val);
    const parsedId = extractFrontmatterId(val);
    if (parsedId && selectedId === "__new__") {
      setAgentId(parsedId);
    }
  };

  const handleApplyStarterTemplate = (tpl: StarterTemplate) => {
    setSelectedId("__new__");
    setAgentId(tpl.id);
    setRawContent(tpl.content);
    setConfirmDelete(false);
    setFeedback(null);
  };

  const handleToggleManualTrigger = () => {
    updateVisual((prev) => {
      const hasManual = prev.triggers.some((t) => t.type === "manual");
      const nextTriggers = hasManual
        ? prev.triggers.filter((t) => t.type !== "manual")
        : [...prev.triggers, { type: "manual" as const }];
      return { ...prev, triggers: nextTriggers };
    });
  };

  const handleAddTrigger = () => {
    const val = newTriggerValue.trim();
    if (!val) return;
    if (newTriggerKind === "cron") {
      updateVisual((prev) => ({
        ...prev,
        triggers: [...prev.triggers, { type: "cron", expression: val }],
      }));
      setNewTriggerValue("");
    } else {
      const secs = Number.parseInt(val, 10);
      if (!Number.isFinite(secs) || secs < 1) {
        setFeedback({ kind: "err", text: "Interval trigger must be a positive number of seconds." });
        return;
      }
      setFeedback(null);
      updateVisual((prev) => ({
        ...prev,
        triggers: [...prev.triggers, { type: "interval", every_secs: secs }],
      }));
      setNewTriggerValue("");
    }
  };

  const handleRemoveTriggerAt = (idx: number) => {
    updateVisual((prev) => ({
      ...prev,
      triggers: prev.triggers.filter((_, i) => i !== idx),
    }));
  };

  const handleToggleMcpServer = (serverId: string) => {
    updateVisual((prev) => {
      const exists = prev.mcp_servers.includes(serverId);
      const nextServers = exists
        ? prev.mcp_servers.filter((s) => s !== serverId)
        : [...prev.mcp_servers, serverId];
      return { ...prev, mcp_servers: nextServers };
    });
  };

  const handleAddCustomMcp = () => {
    const clean = customMcpInput.trim();
    if (!clean) return;
    updateVisual((prev) => ({
      ...prev,
      mcp_servers: prev.mcp_servers.includes(clean)
        ? prev.mcp_servers
        : [...prev.mcp_servers, clean],
    }));
    setCustomMcpInput("");
  };

  const handleCopyMention = () => {
    const handle = `@${displayAgentId}`;
    if (typeof navigator !== "undefined" && navigator.clipboard?.writeText) {
      void navigator.clipboard.writeText(handle);
    }
    setCopiedMention(true);
    if (copyTimerRef.current !== null) {
      window.clearTimeout(copyTimerRef.current);
    }
    copyTimerRef.current = window.setTimeout(() => {
      setCopiedMention(false);
    }, 1500);
  };

  const handleGenerate = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!nlPrompt.trim() || generating) return;
    setGenerating(true);
    setFeedback(null);
    try {
      const res = await jarvisClient.generateAgent(nlPrompt.trim());
      setSelectedId("__new__");
      setAgentId(res.id);
      setRawContent(res.raw);
      setConfirmDelete(false);
      setFeedback({
        kind: "ok",
        text: `Jarvis generated AGENT.md for "${res.id}". Review on the left and click Save & Dry Run to test side-by-side.`,
      });
    } catch (err) {
      setFeedback({ kind: "err", text: err instanceof Error ? err.message : String(err) });
    } finally {
      setGenerating(false);
    }
  };

  const handleSave = async (): Promise<string | null> => {
    const cleanId = agentId.trim().toLowerCase();
    if (!cleanId || !rawContent.trim() || saving) return null;
    setSaving(true);
    setFeedback(null);
    try {
      const syncedRaw = syncFrontmatterId(rawContent, cleanId);
      setRawContent(syncedRaw);
      const res = await jarvisClient.saveAgent(cleanId, syncedRaw);
      setSelectedId(res.id);
      setAgentId(res.id);
      setSavedRawSnapshot(syncedRaw);
      await onSaved(res.id);
      setFeedback({
        kind: "ok",
        text: `Saved ./agents/${res.id}/AGENT.md and hot-reloaded the runtime.`,
      });
      return res.id;
    } catch (err) {
      setFeedback({ kind: "err", text: err instanceof Error ? err.message : String(err) });
      return null;
    } finally {
      setSaving(false);
    }
  };

  const handleChatClick = async () => {
    if (!onChatWithAgent || selectedId === "__new__" || openingChat) return;
    setOpeningChat(true);
    setFeedback(null);
    try {
      let targetId = selectedId;
      if (isDirty) {
        const savedId = await handleSave();
        if (!savedId) return;
        targetId = savedId;
      }
      await onChatWithAgent(targetId);
    } catch (err) {
      setFeedback({ kind: "err", text: err instanceof Error ? err.message : String(err) });
    } finally {
      setOpeningChat(false);
    }
  };

  const handleSplitDryRun = async () => {
    const cleanId = agentId.trim().toLowerCase();
    if (!cleanId || testing) return;
    stopPolling();
    setTesting(true);
    setSplitPreviewOpen(true);
    setFeedback(null);
    try {
      const syncedRaw = syncFrontmatterId(rawContent, cleanId);
      setRawContent(syncedRaw);
      const saved = await jarvisClient.saveAgent(cleanId, syncedRaw);
      setSelectedId(saved.id);
      setAgentId(saved.id);
      setSavedRawSnapshot(syncedRaw);
      await onSaved(saved.id);

      const run = await jarvisClient.triggerAgent(
        saved.id,
        dryRunPrompt.trim() || undefined,
        undefined,
        true,
        undefined,
        true
      );
      setPreviewRun(run);
      const initialMsgs = await jarvisClient.listMessages(run.thread_id);
      setPreviewMessages(initialMsgs.slice(-12));

      let attempts = 0;
      const pollOnce = async () => {
        attempts += 1;
        try {
          const [runsList, msgs] = await Promise.all([
            jarvisClient.listRuns(),
            jarvisClient.listMessages(run.thread_id),
          ]);
          const latest = runsList.find((r) => r.id === run.id);
          if (latest) setPreviewRun(latest);
          setPreviewMessages(msgs.slice(-16));

          if ((latest && TERMINAL_RUN_STATUSES.has(latest.status)) || attempts >= 90) {
            stopPolling();
            setTesting(false);
            await onSaved(saved.id);
          }
        } catch {
          if (attempts >= 90) {
            stopPolling();
            setTesting(false);
          }
        }
      };

      pollTimerRef.current = window.setInterval(() => {
        void pollOnce();
      }, 1200);
    } catch (err) {
      stopPolling();
      setTesting(false);
      setFeedback({ kind: "err", text: err instanceof Error ? err.message : String(err) });
    }
  };

  const handleCancelDryRun = async () => {
    if (!previewRun) return;
    try {
      await jarvisClient.cancelRun(previewRun.id, "Stopped from Agent Studio");
      stopPolling();
      setTesting(false);
      const [runsList, msgs] = await Promise.all([
        jarvisClient.listRuns(),
        jarvisClient.listMessages(previewRun.thread_id),
      ]);
      const latest = runsList.find((r) => r.id === previewRun.id);
      if (latest) setPreviewRun(latest);
      setPreviewMessages(msgs.slice(-16));
    } catch (err) {
      setFeedback({ kind: "err", text: err instanceof Error ? err.message : String(err) });
    }
  };

  const handleDelete = async () => {
    if (selectedId === "__new__" || selectedId === "jarvis") return;
    if (!confirmDelete) {
      setConfirmDelete(true);
      return;
    }
    setFeedback(null);
    try {
      await jarvisClient.deleteAgent(selectedId);
      const deletedName = selectedId;
      setSelectedId("__new__");
      setAgentId("release-watcher");
      setRawContent(DEFAULT_TEMPLATE);
      setSavedRawSnapshot(DEFAULT_TEMPLATE);
      setPreviewRun(null);
      setPreviewMessages([]);
      setConfirmDelete(false);
      await onSaved("");
      setFeedback({ kind: "ok", text: `Deleted agent "${deletedName}".` });
    } catch (err) {
      setFeedback({ kind: "err", text: err instanceof Error ? err.message : String(err) });
    }
  };

  const activeModelHint = providersStatus?.active_model
    ? `Active model: ${providersStatus.active_model}`
    : null;

  const hasManualTrigger = parsedDoc.triggers.some((t) => t.type === "manual");

  return (
    <div className="workspace-view">
      <div className="view-header view-header-row">
        <div>
          <h2>AGENT.md Studio &amp; Live Dry-Run</h2>
          <p className="muted">
            Build specialist agents visually or in raw YAML, hot-reload to disk, and stream dry runs side-by-side.
            {activeModelHint ? ` (${activeModelHint})` : ""}
          </p>
        </div>
        <div className="studio-header-right">
          <button
            type="button"
            className="studio-mention-badge"
            onClick={handleCopyMention}
            title={`Invoke this agent in any chat by typing @${displayAgentId}`}
          >
            <span className="studio-mention-badge-label">
              {copiedMention ? "Copied" : "Invoke in chat:"}
            </span>
            <code>@{displayAgentId}</code>
          </button>
          <button
            type="button"
            className="btn-ghost"
            onClick={() => setSplitPreviewOpen((prev) => !prev)}
          >
            {splitPreviewOpen ? "Hide Dry-Run Pane" : "Show Dry-Run Pane"}
          </button>
        </div>
      </div>

      <form className="studio-generator" onSubmit={handleGenerate}>
        <input
          type="text"
          placeholder="Describe an agent for Jarvis to draft (e.g., Audit PRs for missing tests and summarize risks into the Knowledge Base)..."
          value={nlPrompt}
          onChange={(e) => setNlPrompt(e.target.value)}
          disabled={generating}
        />
        <button
          type="submit"
          className="btn-primary"
          disabled={generating || !nlPrompt.trim()}
          title={
            activeModelHint
              ? `Draft AGENT.md using Jarvis (${activeModelHint})`
              : "Draft AGENT.md with Jarvis"
          }
        >
          {generating ? "Drafting..." : "Generate with Jarvis"}
        </button>
      </form>

      {selectedId === "__new__" && (
        <div className="studio-templates-bar" aria-label="Starter agent templates">
          <span className="studio-templates-label">Starter Templates</span>
          <div className="studio-templates-list">
            {STARTER_TEMPLATES.map((tpl) => {
              const isSelected = agentId.trim().toLowerCase() === tpl.id;
              return (
                <button
                  key={tpl.id}
                  type="button"
                  className={`studio-template-chip ${isSelected ? "active" : ""}`}
                  onClick={() => handleApplyStarterTemplate(tpl)}
                  title={`Load ${tpl.label} (${tpl.id}) template`}
                >
                  <span>{tpl.label}</span>
                  <span className="studio-template-chip-id">{tpl.id}</span>
                </button>
              );
            })}
          </div>
        </div>
      )}

      <div className="studio-toolbar">
        <div className="studio-selector-group">
          <label className="field-label" htmlFor="studio-agent-select">
            Loaded Agent
          </label>
          <select
            id="studio-agent-select"
            value={selectedId}
            onChange={(e) => {
              const val = e.target.value;
              setSelectedId(val);
              setConfirmDelete(false);
              if (val === "__new__") {
                setAgentId("release-watcher");
                setRawContent(DEFAULT_TEMPLATE);
                setSavedRawSnapshot(DEFAULT_TEMPLATE);
              }
            }}
          >
            <option value="__new__">+ New AGENT.md</option>
            {agents.map((a) => (
              <option key={a.id} value={a.id}>
                {a.name} ({a.id})
              </option>
            ))}
          </select>
        </div>

        <div className="studio-selector-group">
          <label className="field-label" htmlFor="studio-agent-id">
            Agent ID
          </label>
          <input
            id="studio-agent-id"
            type="text"
            value={agentId}
            disabled={selectedId === "jarvis"}
            onChange={(e) => handleAgentIdInputChange(e.target.value)}
            placeholder="kebab-case-id"
          />
        </div>

        <div className="studio-selector-group">
          <span className="field-label">Editor Mode</span>
          <div className="studio-mode-toggle" role="tablist" aria-label="Agent editor mode">
            <button
              type="button"
              role="tab"
              aria-selected={editorMode === "visual"}
              className={`studio-mode-btn ${editorMode === "visual" ? "active" : ""}`}
              onClick={() => setEditorMode("visual")}
            >
              Visual
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={editorMode === "yaml"}
              className={`studio-mode-btn ${editorMode === "yaml" ? "active" : ""}`}
              onClick={() => setEditorMode("yaml")}
            >
              YAML
            </button>
          </div>
        </div>

        <div className="studio-actions">
          {selectedId !== "__new__" && onChatWithAgent && (
            <button
              type="button"
              className="btn-secondary studio-chat-btn"
              disabled={openingChat || saving}
              onClick={() => void handleChatClick()}
              title={
                isDirty
                  ? `Save changes and open a chat thread with ${displayAgentId}`
                  : `Open a direct chat thread with ${displayAgentId}`
              }
            >
              <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
                <path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z" />
              </svg>
              {openingChat ? "Opening..." : "Chat with Agent"}
            </button>
          )}
          <button
            type="button"
            className="btn-secondary"
            disabled={saving}
            onClick={() => void handleSave()}
          >
            {saving ? "Saving..." : "Save & Hot Reload"}
            {isDirty && !saving && <span className="studio-dirty-dot" title="Unsaved changes" />}
          </button>
          <button
            type="button"
            className="btn-primary"
            disabled={testing}
            onClick={() => void handleSplitDryRun()}
          >
            {testing ? "Running Dry Run..." : "Save & Dry Run"}
          </button>
          {selectedId !== "__new__" && selectedId !== "jarvis" && (
            confirmDelete ? (
              <>
                <button type="button" className="btn-danger-ghost" onClick={() => void handleDelete()}>
                  Confirm Delete
                </button>
                <button type="button" className="btn-ghost" onClick={() => setConfirmDelete(false)}>
                  Cancel
                </button>
              </>
            ) : (
              <button type="button" className="btn-danger-ghost" onClick={() => void handleDelete()}>
                Delete
              </button>
            )
          )}
          {selectedId === "jarvis" && (
            <span className="muted" style={{ fontSize: 11.5 }}>
              Primary assistant (protected)
            </span>
          )}
        </div>
      </div>

      {feedback && (
        <div className={`feedback-banner ${feedback.kind === "ok" ? "feedback-ok" : "feedback-err"}`}>
          {feedback.text}
        </div>
      )}

      <div className={`studio-split ${splitPreviewOpen ? "with-preview" : ""}`}>
        {editorMode === "yaml" ? (
          <textarea
            className="studio-editor"
            value={rawContent}
            onChange={(e) => handleRawEditorChange(e.target.value)}
            spellCheck={false}
          />
        ) : (
          <div className="studio-visual-editor">
            {!parsedDoc.hasFrontmatter && (
              <div className="studio-parse-warn">
                No valid YAML frontmatter block (<code>---</code>) detected. Editing any field below will generate clean frontmatter, or switch to <strong>YAML</strong> to fix manually.
              </div>
            )}

            {/* Identity & Delegation */}
            <div className="studio-section">
              <div className="studio-section-head">
                <span className="studio-section-title">Identity</span>
                <span className="studio-section-sub">./agents/{displayAgentId}/AGENT.md</span>
              </div>

              <div className="studio-grid-2">
                <div className="studio-field">
                  <label className="field-label" htmlFor="visual-agent-id">
                    Agent ID
                  </label>
                  <input
                    id="visual-agent-id"
                    type="text"
                    className="studio-mono-input"
                    value={agentId}
                    disabled={selectedId === "jarvis"}
                    onChange={(e) => handleAgentIdInputChange(e.target.value)}
                    placeholder="kebab-case-id"
                  />
                </div>
                <div className="studio-field">
                  <label className="field-label" htmlFor="visual-agent-name">
                    Display Name
                  </label>
                  <input
                    id="visual-agent-name"
                    type="text"
                    value={parsedDoc.name}
                    onChange={(e) =>
                      updateVisual((prev) => ({
                        ...prev,
                        id: agentId.trim().toLowerCase() || prev.id,
                        name: e.target.value,
                      }))
                    }
                    placeholder="e.g. PR Reviewer"
                  />
                </div>
              </div>

              <div className="studio-field">
                <label className="field-label" htmlFor="visual-agent-desc">
                  Description
                </label>
                <textarea
                  id="visual-agent-desc"
                  rows={2}
                  value={parsedDoc.description}
                  onChange={(e) =>
                    updateVisual((prev) => ({
                      ...prev,
                      id: agentId.trim().toLowerCase() || prev.id,
                      description: e.target.value,
                    }))
                  }
                  placeholder="What does this specialist handle?"
                />
                <span className="studio-field-hint">
                  Used by Jarvis to decide when to auto-delegate to this agent
                </span>
              </div>

              <div className="studio-check-row">
                <label className="studio-check-pill">
                  <input
                    type="checkbox"
                    checked={parsedDoc.enabled}
                    onChange={(e) =>
                      updateVisual((prev) => ({
                        ...prev,
                        id: agentId.trim().toLowerCase() || prev.id,
                        enabled: e.target.checked,
                      }))
                    }
                  />
                  <span>Enabled</span>
                </label>
                <label className="studio-check-pill">
                  <input
                    type="checkbox"
                    checked={parsedDoc.fresh_thread_per_run}
                    onChange={(e) =>
                      updateVisual((prev) => ({
                        ...prev,
                        id: agentId.trim().toLowerCase() || prev.id,
                        fresh_thread_per_run: e.target.checked,
                      }))
                    }
                  />
                  <span>Fresh Thread Per Run</span>
                </label>
              </div>
            </div>

            {/* Runtime & Model */}
            <div className="studio-section">
              <div className="studio-section-head">
                <span className="studio-section-title">Model &amp; Execution</span>
              </div>

              <div className="studio-field">
                <label className="field-label" htmlFor="visual-agent-model">
                  Model Override
                </label>
                <div className="studio-model-input-wrap">
                  <input
                    id="visual-agent-model"
                    type="text"
                    className="studio-mono-input"
                    list="studio-model-options"
                    value={parsedDoc.model}
                    onChange={(e) =>
                      updateVisual((prev) => ({
                        ...prev,
                        id: agentId.trim().toLowerCase() || prev.id,
                        model: e.target.value,
                      }))
                    }
                    placeholder="Inherit default model"
                  />
                  {parsedDoc.model && (
                    <button
                      type="button"
                      className="studio-input-clear"
                      title="Clear model override"
                      aria-label="Clear model override"
                      onClick={() =>
                        updateVisual((prev) => ({
                          ...prev,
                          id: agentId.trim().toLowerCase() || prev.id,
                          model: "",
                        }))
                      }
                    >
                      ×
                    </button>
                  )}
                </div>
                <datalist id="studio-model-options">
                  {modelOptions.map((m) => (
                    <option key={m} value={m} />
                  ))}
                </datalist>
              </div>

              <div className="studio-grid-3">
                <div className="studio-field">
                  <label className="field-label" htmlFor="visual-perm-mode">
                    Permission Mode
                  </label>
                  <select
                    id="visual-perm-mode"
                    value={parsedDoc.permission_mode}
                    onChange={(e) =>
                      updateVisual((prev) => ({
                        ...prev,
                        id: agentId.trim().toLowerCase() || prev.id,
                        permission_mode: e.target.value as ThreadPermissionMode,
                      }))
                    }
                  >
                    <option value="manual">manual</option>
                    <option value="assisted">assisted</option>
                    <option value="allow-all">allow-all</option>
                  </select>
                </div>

                <div className="studio-field">
                  <label className="field-label" htmlFor="visual-agent-mode">
                    Agent Mode
                  </label>
                  <select
                    id="visual-agent-mode"
                    value={parsedDoc.agent_mode}
                    onChange={(e) =>
                      updateVisual((prev) => ({
                        ...prev,
                        id: agentId.trim().toLowerCase() || prev.id,
                        agent_mode: e.target.value as ThreadAgentMode,
                      }))
                    }
                  >
                    <option value="interactive">interactive</option>
                    <option value="plan">plan</option>
                    <option value="autopilot">autopilot</option>
                  </select>
                </div>

                <div className="studio-field">
                  <label className="field-label" htmlFor="visual-max-steps">
                    Max Steps
                  </label>
                  <input
                    id="visual-max-steps"
                    type="number"
                    min={1}
                    max={100}
                    value={maxStepsInput}
                    onChange={(e) => {
                      const val = e.target.value;
                      setMaxStepsInput(val);
                      const next = Number.parseInt(val, 10);
                      if (Number.isFinite(next) && next >= 1) {
                        updateVisual((prev) => ({
                          ...prev,
                          max_steps: Math.min(100, next),
                        }));
                      }
                    }}
                    onBlur={() => {
                      const next = Number.parseInt(maxStepsInput, 10);
                      const clamped = Number.isFinite(next) ? Math.max(1, Math.min(100, next)) : parsedDoc.max_steps;
                      setMaxStepsInput(String(clamped));
                      if (clamped !== parsedDoc.max_steps) {
                        updateVisual((prev) => ({ ...prev, max_steps: clamped }));
                      }
                    }}
                  />
                </div>
              </div>
            </div>

            {/* Triggers */}
            <div className="studio-section">
              <div className="studio-section-head">
                <span className="studio-section-title">Triggers</span>
                <span className="studio-section-sub">
                  {parsedDoc.triggers.length === 0
                    ? "No triggers configured"
                    : `${parsedDoc.triggers.length} active`}
                </span>
              </div>

              <div className="studio-chip-wrap">
                <button
                  type="button"
                  className={`studio-trigger-chip toggleable ${hasManualTrigger ? "active" : ""}`}
                  onClick={handleToggleManualTrigger}
                  title="Toggle manual trigger"
                >
                  <span>{hasManualTrigger ? "✓ Manual" : "+ Manual"}</span>
                </button>

                {parsedDoc.triggers.map((trig, idx) => {
                  if (trig.type === "manual") return null;
                  if (trig.type === "cron") {
                    return (
                      <span key={`cron-${idx}-${trig.expression}`} className="studio-trigger-chip kind-cron">
                        <span>cron</span>
                        <code>{trig.expression}</code>
                        <button
                          type="button"
                          className="studio-chip-remove"
                          aria-label={`Remove cron trigger ${trig.expression}`}
                          onClick={() => handleRemoveTriggerAt(idx)}
                        >
                          ×
                        </button>
                      </span>
                    );
                  }
                  if (trig.type === "interval") {
                    return (
                      <span key={`interval-${idx}-${trig.every_secs}`} className="studio-trigger-chip kind-interval">
                        <span>interval</span>
                        <code>
                          every {formatIntervalLabel(trig.every_secs)} ({trig.every_secs}s)
                        </code>
                        <button
                          type="button"
                          className="studio-chip-remove"
                          aria-label={`Remove interval trigger ${trig.every_secs}s`}
                          onClick={() => handleRemoveTriggerAt(idx)}
                        >
                          ×
                        </button>
                      </span>
                    );
                  }
                  if (trig.type === "once") {
                    return (
                      <span key={`once-${idx}-${trig.run_at}`} className="studio-trigger-chip kind-cron">
                        <span>once</span>
                        <code>{trig.run_at}</code>
                        <button
                          type="button"
                          className="studio-chip-remove"
                          aria-label={`Remove one-time trigger ${trig.run_at}`}
                          onClick={() => handleRemoveTriggerAt(idx)}
                        >
                          ×
                        </button>
                      </span>
                    );
                  }
                  if (trig.type === "watch-folder") {
                    const patLabel =
                      trig.patterns && trig.patterns.length > 0
                        ? ` (${trig.patterns.join(", ")})`
                        : "";
                    return (
                      <span
                        key={`watch-${idx}-${trig.path}`}
                        className="studio-trigger-chip kind-event"
                      >
                        <span>watch</span>
                        <code>
                          {trig.path}
                          {patLabel}
                        </code>
                        <button
                          type="button"
                          className="studio-chip-remove"
                          aria-label={`Remove watched folder trigger ${trig.path}`}
                          onClick={() => handleRemoveTriggerAt(idx)}
                        >
                          ×
                        </button>
                      </span>
                    );
                  }
                  return (
                    <span key={`event-${idx}-${trig.topic}`} className="studio-trigger-chip kind-event">
                      <span>event</span>
                      <code>{trig.topic}</code>
                      <button
                        type="button"
                        className="studio-chip-remove"
                        aria-label={`Remove event trigger ${trig.topic}`}
                        onClick={() => handleRemoveTriggerAt(idx)}
                      >
                        ×
                      </button>
                    </span>
                  );
                })}
              </div>

              <div className="studio-trigger-add-row">
                <select
                  aria-label="New trigger type"
                  value={newTriggerKind}
                  onChange={(e) => {
                    const nextKind = e.target.value as "cron" | "interval";
                    setNewTriggerKind(nextKind);
                    setNewTriggerValue(nextKind === "cron" ? "0 0 8 * * *" : "900");
                  }}
                >
                  <option value="cron">Cron (UTC)</option>
                  <option value="interval">Interval (s)</option>
                </select>
                <input
                  type="text"
                  value={newTriggerValue}
                  onChange={(e) => setNewTriggerValue(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") {
                      e.preventDefault();
                      handleAddTrigger();
                    }
                  }}
                  placeholder={
                    newTriggerKind === "cron"
                      ? "0 0 8 * * * (sec min hr dom mon dow)"
                      : "Seconds (e.g. 900)"
                  }
                />
                <button
                  type="button"
                  className="btn-secondary btn-xs"
                  disabled={!newTriggerValue.trim()}
                  onClick={handleAddTrigger}
                >
                  + Add
                </button>
              </div>
            </div>

            {/* MCP Servers */}
            <div className="studio-section">
              <div className="studio-section-head">
                <span className="studio-section-title">MCP Servers</span>
                <span className="studio-section-sub">
                  {parsedDoc.mcp_servers.length} selected
                </span>
              </div>

              {(mcpCatalog.integrations.length > 0 || mcpCatalog.customServers.length > 0) ? (
                <div className="studio-mcp-grid">
                  {mcpCatalog.integrations.map((mcp) => {
                    const checked = parsedDoc.mcp_servers.includes(mcp.id);
                    return (
                      <label
                        key={mcp.id}
                        className={`studio-mcp-chip ${checked ? "selected" : ""}`}
                        title={mcp.description || mcp.name}
                      >
                        <input
                          type="checkbox"
                          checked={checked}
                          onChange={() => handleToggleMcpServer(mcp.id)}
                        />
                        <span className={`studio-mcp-dot status-${mcp.status}`} />
                        <span>{mcp.name || mcp.id}</span>
                        {mcp.name && mcp.name !== mcp.id && (
                          <span className="studio-mcp-tag">{mcp.id}</span>
                        )}
                      </label>
                    );
                  })}
                  {mcpCatalog.customServers.map((srv) => (
                    <label key={`custom-${srv}`} className="studio-mcp-chip selected">
                      <input
                        type="checkbox"
                        checked
                        onChange={() => handleToggleMcpServer(srv)}
                      />
                      <span className="studio-mcp-dot" />
                      <span>{srv}</span>
                      <span className="studio-mcp-tag">custom</span>
                    </label>
                  ))}
                </div>
              ) : (
                <span className="studio-field-hint">
                  No MCP servers configured yet. Add a server name below or connect one in Integrations.
                </span>
              )}

              <div className="studio-custom-mcp-row">
                <input
                  type="text"
                  value={customMcpInput}
                  onChange={(e) => setCustomMcpInput(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") {
                      e.preventDefault();
                      handleAddCustomMcp();
                    }
                  }}
                  placeholder="Add custom MCP server ID..."
                />
                <button
                  type="button"
                  className="btn-secondary btn-xs"
                  disabled={!customMcpInput.trim()}
                  onClick={handleAddCustomMcp}
                >
                  + Add
                </button>
              </div>
            </div>

            {/* Runbook / System Instructions */}
            <div className="studio-section">
              <div className="studio-section-head">
                <label className="studio-section-title" htmlFor="visual-runbook">
                  Runbook / System Instructions
                </label>
                <span className="studio-section-sub">Markdown body below ---</span>
              </div>
              <div className="studio-field">
                <textarea
                  id="visual-runbook"
                  className="studio-runbook-textarea"
                  value={parsedDoc.body}
                  onChange={(e) =>
                    updateVisual((prev) => ({
                      ...prev,
                      id: agentId.trim().toLowerCase() || prev.id,
                      body: e.target.value,
                    }))
                  }
                  placeholder="# Agent Runbook&#10;&#10;Write step-by-step instructions for this specialist..."
                  spellCheck={false}
                />
              </div>
            </div>
          </div>
        )}

        {splitPreviewOpen && (
          <div className="studio-preview-pane">
            <div className="studio-preview-head">
              <div>
                <div className="section-label" style={{ marginBottom: 2 }}>
                  LIVE DRY-RUN OUTPUT
                </div>
                {previewRun ? (
                  <div className="meta-line">
                    <span className={`status-text status-text-${previewRun.status}`}>
                      {previewRun.status.replace("_", " ")}
                    </span>
                    <span>·</span>
                    <span>{previewRun.steps_taken} steps</span>
                    {typeof previewRun.duration_ms === "number" && (
                      <>
                        <span>·</span>
                        <span>{(previewRun.duration_ms / 1000).toFixed(1)}s</span>
                      </>
                    )}
                    {previewRun.dry_run && (
                      <>
                        <span>·</span>
                        <span>dry run</span>
                      </>
                    )}
                  </div>
                ) : (
                  <span className="muted">Simulated — mutating actions never fire externally</span>
                )}
              </div>
              <div className="btn-row">
                {testing && previewRun && (
                  <button
                    type="button"
                    className="btn-danger-ghost btn-xs"
                    onClick={() => void handleCancelDryRun()}
                  >
                    Stop
                  </button>
                )}
                {previewRun && (
                  <button
                    type="button"
                    className="btn-ghost btn-xs"
                    onClick={() => onOpenThread(previewRun.thread_id)}
                  >
                    Open Full Thread ↗
                  </button>
                )}
              </div>
            </div>

            <div className="studio-dryrun-prompt-bar">
              <input
                type="text"
                className="studio-dryrun-prompt-input"
                value={dryRunPrompt}
                onChange={(e) => setDryRunPrompt(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter" && !testing && agentId.trim()) {
                    e.preventDefault();
                    void handleSplitDryRun();
                  }
                }}
                placeholder="Optional test prompt for this dry run…"
                disabled={testing}
              />
              {dryRunPrompt && !testing && (
                <button
                  type="button"
                  className="btn-ghost btn-xs"
                  onClick={() => setDryRunPrompt("")}
                  title="Clear test prompt"
                >
                  Clear
                </button>
              )}
            </div>

            <div className="studio-preview-body">
              {testing && (
                <div className="empty-hint">
                  Live polling dry-run output for <strong>{agentId}</strong>…
                </div>
              )}
              {!testing && previewMessages.length === 0 && (
                <div className="empty-state-box">
                  Click <strong>Save &amp; Dry Run</strong> to test this <code>AGENT.md</code> live right here without leaving the editor.
                </div>
              )}
              {previewRun?.error && (
                <div className="feedback-banner feedback-err">{previewRun.error}</div>
              )}
              {previewMessages.map((m) =>
                m.role === "tool" ? (
                  <ToolStepCard key={m.id} message={m} />
                ) : (
                  <div key={m.id} className={`msg msg-${m.role}`}>
                    <div className="msg-meta">
                      <strong>{m.role === "user" ? "Trigger" : agentId}</strong>
                      <span>{new Date(m.created_at).toLocaleTimeString()}</span>
                    </div>
                    {m.role === "assistant" ? (
                      <MarkdownBody content={m.content} />
                    ) : (
                      <div className="msg-user-text">{m.content}</div>
                    )}
                  </div>
                )
              )}
            </div>
          </div>
        )}
      </div>
    </div>
  );
};
