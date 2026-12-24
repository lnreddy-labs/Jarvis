import React, { useEffect, useMemo, useRef, useState } from "react";
import type { ResolvedTheme, ThemePreference } from "../lib/theme";
import { browserActions, useBrowserStore } from "../state/browserStore";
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
  const {
    stageOpen: browserStageOpen,
    status: browserStatus,
    controlOwner: browserControlOwner,
    autoOpenOnAgentBrowse,
  } = useBrowserStore();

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
        id: "nav-home",
        group: "Navigation",
        label: "Open Home (Daily Command Center)",
        hint: "Briefing, tasks & missions",
        run: () => onNavigate("today"),
      },
      {
        id: "nav-chat",
        group: "Navigation",
        label: "Open Chat",
        hint: "Jarvis threads",
        run: () => onNavigate("chat"),
      },
      {
        id: "nav-missions",
        group: "Navigation",
        label: "Open Missions (Active, Swarms & Deliverables)",
        hint: "Async work & budgets",
        run: () => onNavigate("subagents"),
      },
      {
        id: "nav-automations",
        group: "Navigation",
        label: "Open Schedule & Tasks",
        hint: "One-time, recurring & reminders",
        run: () => onNavigate("automations"),
      },
      {
        id: "nav-workforce",
        group: "Navigation",
        label: "Open Workforce (Specialists & Templates)",
        hint: "AGENT.md & Dry-Run",
        run: () => onNavigate("studio"),
      },
      {
        id: "nav-memory",
        group: "Navigation",
        label: "Open Workforce → Knowledge Base & Playbooks",
        hint: "raw / wiki / playbooks",
        run: () => onNavigate("memory"),
      },
      {
        id: "nav-approvals",
        group: "Navigation",
        label: `Open Activity → Approvals (${pendingApprovals.length} pending)`,
        hint: "Triage & standing rules",
        run: () => onNavigate("approvals"),
      },
      {
        id: "nav-traces",
        group: "Navigation",
        label: "Open Activity → Workflow Traces",
        hint: "Multi-agent hops & audit",
        run: () => onNavigate("traces"),
      },
      {
        id: "nav-usage",
        group: "Navigation",
        label: "Open Activity → Usage & Quota",
        hint: "Tokens, credits & missions",
        run: () => onNavigate("usage"),
      },
      {
        id: "nav-integrations",
        group: "Navigation",
        label: "Open Settings → MCP Servers",
        hint: "mcp.json & health checks",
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
        id: "browser-open-stage",
        group: "Browser",
        label: browserStageOpen ? "Close Live Browser" : "Open Live Browser",
        hint: "Ctrl/Cmd + Shift + B",
        run: () => browserActions.toggleStage(),
      },
      ...(browserStatus?.running
        ? [
            browserControlOwner === "human"
              ? {
                  id: "browser-handback",
                  group: "Browser",
                  label: "Hand Back Control to Jarvis",
                  hint: "You're in control",
                  run: () => void browserActions.handBack(),
                }
              : {
                  id: "browser-take-control",
                  group: "Browser",
                  label: "Take Control of Browser",
                  hint: "Pause agent & interact",
                  run: () => void browserActions.takeControl(),
                },
            {
              id: "browser-popout",
              group: "Browser",
              label: browserStatus.headed
                ? "Return Browser to Background"
                : "Pop Out Native Browser Window",
              hint: browserStatus.headed ? "Native window open" : "Passkeys & SSO",
              run: () => void browserActions.togglePopout(),
            },
          ]
        : []),
      {
        id: "browser-toggle-auto-open",
        group: "Browser",
        label: "Toggle Auto-Open Browser",
        hint: autoOpenOnAgentBrowse ? "On (auto-open)" : "Off (ambient)",
        run: () => browserActions.setAutoOpen(!autoOpenOnAgentBrowse),
      },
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
    onOpenSettings,
    onToggleInspector,
    onToggleSplitView,
    browserStageOpen,
    browserStatus?.running,
    browserStatus?.headed,
    browserControlOwner,
    autoOpenOnAgentBrowse,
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
