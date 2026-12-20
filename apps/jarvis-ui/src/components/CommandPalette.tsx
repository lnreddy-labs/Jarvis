import React, { useEffect, useMemo, useRef, useState } from "react";
import type { ResolvedTheme, ThemePreference } from "../lib/theme";
import type { AgentSummary, ApprovalRecord, ThreadRecord, WorkspaceTab } from "../types/jarvis";

export interface CommandItem {
  id: string;
  group: string;
  label: string;
  hint?: string;
  run: () => void;
}

interface CommandPaletteProps {
  open: boolean;
  onClose: () => void;
  agents: AgentSummary[];
  threads: ThreadRecord[];
  pendingApprovals: ApprovalRecord[];
  onNavigate: (tab: WorkspaceTab) => void;
  onSelectThread: (threadId: string) => void;
  onTriggerAgent: (agentId: string, dryRun?: boolean) => void;
  onApproveNext: (approvalId: string) => void;
  onOpenSettings?: () => void;
  onToggleInspector: () => void;
  onToggleSplitView: () => void;
  themePreference: ThemePreference;
  resolvedTheme: ResolvedTheme;
  onSetTheme: (theme: ThemePreference) => void;
  onToggleTheme: () => void;
}

export const CommandPalette: React.FC<CommandPaletteProps> = ({
  open,
  onClose,
  agents,
  threads,
  pendingApprovals,
  onNavigate,
  onSelectThread,
  onTriggerAgent,
  onApproveNext,
  onOpenSettings,
  onToggleInspector,
  onToggleSplitView,
  themePreference,
  resolvedTheme,
  onSetTheme,
  onToggleTheme,
}) => {
  const [query, setQuery] = useState("");
  const [selectedIndex, setSelectedIndex] = useState(0);
  const inputRef = useRef<HTMLInputElement>(null);

  const items = useMemo<CommandItem[]>(() => {
    const list: CommandItem[] = [];

    if (pendingApprovals.length > 0) {
      const next = pendingApprovals[0];
      list.push({
        id: `approve-next-${next.id}`,
        group: "Urgent Triage",
        label: `Approve next gated action: ${next.tool_name}`,
        hint: next.agent_id,
        run: () => onApproveNext(next.id),
      });
    }

    list.push(
      {
        id: "nav-chat",
        group: "Navigation",
        label: "Open Agent Sessions",
        hint: "Threads",
        run: () => onNavigate("chat"),
      },
      {
        id: "nav-automations",
        group: "Navigation",
        label: "Open Automations & Schedules",
        hint: "Cron, intervals & run history",
        run: () => onNavigate("automations"),
      },
      {
        id: "nav-subagents",
        group: "Navigation",
        label: "Open Subagent Monitor",
        hint: "Live subagents & logs",
        run: () => onNavigate("subagents"),
      },
      {
        id: "nav-approvals",
        group: "Navigation",
        label: `Open Global Approval Queue (${pendingApprovals.length} pending)`,
        hint: "Triage",
        run: () => onNavigate("approvals"),
      },
      {
        id: "nav-traces",
        group: "Navigation",
        label: "Open Workflow Trace DAG",
        hint: "Multi-agent hops",
        run: () => onNavigate("traces"),
      },
      {
        id: "nav-usage",
        group: "Navigation",
        label: "Open Usage & Quota",
        hint: "Tokens, credits & Copilot quota",
        run: () => onNavigate("usage"),
      },
      {
        id: "nav-studio",
        group: "Navigation",
        label: "Open AGENT.md Studio / Create New Agent",
        hint: "Hot reload",
        run: () => onNavigate("studio"),
      },
      {
        id: "nav-memory",
        group: "Navigation",
        label: "Open Personal Knowledge Base (LLM Wiki)",
        hint: "raw / wiki / index",
        run: () => onNavigate("memory"),
      },
      {
        id: "nav-integrations",
        group: "Navigation",
        label: "Open MCP Servers (mcp.json) & Evaluators",
        hint: "Add / Test / Replay",
        run: () => onNavigate("integrations"),
      },
      ...(onOpenSettings
        ? [
            {
              id: "open-settings",
              group: "Workspace",
              label: "Open Settings",
              hint: "Ctrl/Cmd + ,",
              run: onOpenSettings,
            },
          ]
        : []),
      {
        id: "layout-inspector",
        group: "Workspace",
        label: "Toggle Right Inspector Panel",
        hint: "Ctrl/Cmd + \\",
        run: onToggleInspector,
      },
      {
        id: "layout-split",
        group: "Workspace",
        label: "Toggle Side-by-Side Split Thread View",
        hint: "Multi-session",
        run: onToggleSplitView,
      },
      {
        id: "theme-toggle",
        group: "Appearance",
        label:
          resolvedTheme === "dark"
            ? "Switch to Light Theme"
            : "Switch to Dark Theme",
        hint: `Current: ${resolvedTheme}`,
        run: onToggleTheme,
      },
      {
        id: "theme-light",
        group: "Appearance",
        label: "Use Light Theme",
        hint: themePreference === "light" ? "Active" : "Daylight",
        run: () => onSetTheme("light"),
      },
      {
        id: "theme-dark",
        group: "Appearance",
        label: "Use Dark Theme",
        hint: themePreference === "dark" ? "Active" : "Obsidian",
        run: () => onSetTheme("dark"),
      },
      {
        id: "theme-system",
        group: "Appearance",
        label: "Use System Theme (Auto)",
        hint: themePreference === "system" ? `Active (${resolvedTheme})` : "Match OS",
        run: () => onSetTheme("system"),
      }
    );

    for (const agent of agents) {
      const thread = threads.find((t) => t.agent_id === agent.id);
      if (thread) {
        list.push({
          id: `open-thread-${agent.id}`,
          group: "Switch Session",
          label: agent.name,
          hint: agent.id,
          run: () => onSelectThread(thread.id),
        });
      }
      list.push({
        id: `run-live-${agent.id}`,
        group: "Run Agent",
        label: `Run ${agent.name}`,
        hint: "Live",
        run: () => onTriggerAgent(agent.id, false),
      });
      list.push({
        id: `run-dry-${agent.id}`,
        group: "Dry Run Agent",
        label: `Dry Run ${agent.name}`,
        hint: "Simulated",
        run: () => onTriggerAgent(agent.id, true),
      });
    }

    return list;
  }, [
    agents,
    threads,
    pendingApprovals,
    onApproveNext,
    onNavigate,
    onSelectThread,
    onTriggerAgent,
    onToggleInspector,
    onToggleSplitView,
    themePreference,
    resolvedTheme,
    onSetTheme,
    onToggleTheme,
  ]);

  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q) return items.slice(0, 14);
    return items
      .filter(
        (item) =>
          item.label.toLowerCase().includes(q) ||
          item.group.toLowerCase().includes(q) ||
          (item.hint ?? "").toLowerCase().includes(q)
      )
      .slice(0, 14);
  }, [items, query]);

  useEffect(() => {
    if (open) {
      setQuery("");
      setSelectedIndex(0);
      setTimeout(() => inputRef.current?.focus(), 20);
    }
  }, [open]);

  useEffect(() => {
    setSelectedIndex(0);
  }, [query]);

  if (!open) return null;

  const handleKeyDown = (e: React.KeyboardEvent) => {
    if (e.key === "Escape") {
      e.preventDefault();
      onClose();
    } else if (e.key === "ArrowDown") {
      e.preventDefault();
      setSelectedIndex((prev) => (filtered.length > 0 ? (prev + 1) % filtered.length : 0));
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      setSelectedIndex((prev) =>
        filtered.length > 0 ? (prev - 1 + filtered.length) % filtered.length : 0
      );
    } else if (e.key === "Enter" && filtered[selectedIndex]) {
      e.preventDefault();
      filtered[selectedIndex].run();
      onClose();
    }
  };

  return (
    <div className="palette-backdrop" onClick={onClose} role="dialog" aria-modal="true" aria-label="Command Palette">
      <div className="palette-modal" onClick={(e) => e.stopPropagation()} onKeyDown={handleKeyDown}>
        <div className="palette-input-row">
          <input
            ref={inputRef}
            type="text"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder="Type a command, agent name, or view..."
          />
          <span className="kbd-hint">ESC</span>
        </div>

        <div className="palette-list">
          {filtered.length === 0 ? (
            <div className="empty-hint" style={{ padding: "12px 14px" }}>
              No matching commands.
            </div>
          ) : (
            filtered.map((item, idx) => (
              <button
                key={item.id}
                type="button"
                className={`palette-item ${idx === selectedIndex ? "selected" : ""}`}
                onMouseEnter={() => setSelectedIndex(idx)}
                onClick={() => {
                  item.run();
                  onClose();
                }}
              >
                <div className="palette-item-main">
                  <span className="palette-group">{item.group}</span>
                  <span>{item.label}</span>
                </div>
                {item.hint && <span className="muted">{item.hint}</span>}
              </button>
            ))
          )}
        </div>
      </div>
    </div>
  );
};
