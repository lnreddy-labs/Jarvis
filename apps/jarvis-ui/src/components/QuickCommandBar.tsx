import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { jarvisClient } from "../lib/client";
import type { AgentSummary, CaptureToWikiResponse } from "../types/jarvis";
import { DictationMicButton } from "./VoiceModeOverlay";
import "./QuickCommandBar.css";

export type QuickCommandMode = "ask" | "capture" | "jump";
type NavTab =
  | "today"
  | "chat"
  | "automations"
  | "subagents"
  | "approvals"
  | "memory"
  | "studio"
  | "settings";

export interface QuickCommandBarProps {
  open: boolean;
  initialMode?: "ask" | "capture";
  agents: AgentSummary[];
  activeThreadId?: string | null;
  voiceRevision?: number;
  onClose: () => void;
  onAskNewThread: (prompt: string, targetAgentId?: string | null, asSwarm?: boolean) => Promise<void>;
  onNavigate: (tab: NavTab) => void;
  onTriggerAgent: (agentId: string) => Promise<void>;
  onCapturedToWiki?: (res: CaptureToWikiResponse) => void;
}

const MODES: { id: QuickCommandMode; label: string }[] = [
  { id: "ask", label: "Ask Jarvis" },
  { id: "capture", label: "Capture to Wiki" },
  { id: "jump", label: "Jump & Run" },
];

const CATEGORIES = ["projects", "entities", "concepts", "syntheses", "preferences"] as const;

interface JumpAction {
  id: string;
  label: string;
  hint: string;
  keywords: string;
  run: () => Promise<void> | void;
}

function slug(s: string): string {
  return s.toLowerCase().replace(/[^a-z0-9]+/g, "");
}

/** Parse `/swarm ...` and `@agent ...` prefixes out of an Ask prompt. */
function parseAskInput(
  raw: string,
  agents: AgentSummary[]
): { prompt: string; agentId: string | null; swarm: boolean } {
  let text = raw.trim();
  let swarm = false;
  let agentId: string | null = null;

  if (/^\/swarm(\s|$)/i.test(text)) {
    swarm = true;
    text = text.replace(/^\/swarm\s*/i, "");
  }
  const m = /^@([\w.-]+)\s*/.exec(text);
  if (m) {
    const key = slug(m[1]);
    const hit = agents.find((a) => slug(a.id) === key || slug(a.name) === key);
    if (hit) {
      agentId = hit.id;
      text = text.slice(m[0].length);
    }
  }
  return { prompt: text.trim(), agentId, swarm };
}

function deriveTitle(content: string): string {
  const first = content.split(/\r?\n/).find((l) => l.trim().length > 0) ?? "";
  const cleaned = first.replace(/^[#>\-*\s]+/, "").trim();
  const base = cleaned || `Quick note ${new Date().toLocaleString()}`;
  return base.length > 80 ? `${base.slice(0, 77)}…` : base;
}

const QuickCommandBarInner: React.FC<QuickCommandBarProps> = ({
  initialMode = "ask",
  agents,
  activeThreadId,
  voiceRevision = 0,
  onClose,
  onAskNewThread,
  onNavigate,
  onTriggerAgent,
  onCapturedToWiki,
}) => {
  const [mode, setMode] = useState<QuickCommandMode>(initialMode);
  const [askText, setAskText] = useState("");
  const [swarm, setSwarm] = useState(false);
  const [title, setTitle] = useState("");
  const [content, setContent] = useState("");
  const [category, setCategory] = useState<string>("concepts");
  const [compile, setCompile] = useState(true);
  const [filter, setFilter] = useState("");
  const [cursor, setCursor] = useState(0);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [flash, setFlash] = useState<string | null>(null);

  const askRef = useRef<HTMLInputElement | null>(null);
  const contentRef = useRef<HTMLTextAreaElement | null>(null);
  const filterRef = useRef<HTMLInputElement | null>(null);

  useEffect(() => {
    const t = window.setTimeout(() => {
      if (mode === "ask") askRef.current?.focus();
      else if (mode === "capture") contentRef.current?.focus();
      else filterRef.current?.focus();
    }, 0);
    return () => window.clearTimeout(t);
  }, [mode, voiceRevision]);

  const cycleMode = useCallback((dir: 1 | -1) => {
    setError(null);
    setMode((cur) => {
      const idx = MODES.findIndex((m) => m.id === cur);
      return MODES[(idx + dir + MODES.length) % MODES.length].id;
    });
  }, []);

  const parsed = useMemo(() => parseAskInput(askText, agents), [askText, agents]);
  const effectiveSwarm = swarm || parsed.swarm;
  const targetAgent = parsed.agentId ? agents.find((a) => a.id === parsed.agentId) : undefined;

  const submitAsk = useCallback(
    async (override?: string) => {
      const p = override !== undefined ? parseAskInput(override, agents) : parsed;
      if (!p.prompt || busy) return;
      setBusy(true);
      setError(null);
      try {
        await onAskNewThread(p.prompt, p.agentId, swarm || p.swarm);
        onClose();
      } catch (e) {
        setError(e instanceof Error ? e.message : String(e));
        setBusy(false);
      }
    },
    [agents, parsed, busy, swarm, onAskNewThread, onClose]
  );

  const submitCapture = useCallback(async () => {
    const body = content.trim();
    if (!body || busy) return;
    setBusy(true);
    setError(null);
    try {
      const res = await jarvisClient.captureToWiki({
        title: title.trim() || deriveTitle(body),
        content: body,
        source: "quick-capture",
        category,
        thread_id: activeThreadId ?? null,
        compile,
      });
      onCapturedToWiki?.(res);
      setFlash(`Saved to ${res.saved_path}${res.compiled ? " · compiling" : ""}`);
      window.setTimeout(onClose, 1100);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      setBusy(false);
    }
  }, [content, busy, title, category, activeThreadId, compile, onCapturedToWiki, onClose]);

  const pasteClipboard = useCallback(async () => {
    try {
      const text = await navigator.clipboard.readText();
      if (text) setContent((prev) => (prev ? `${prev}\n${text}` : text));
    } catch {
      setError("Clipboard access was denied — paste with Ctrl+V instead.");
    }
  }, []);

  const jumpActions = useMemo<JumpAction[]>(() => {
    const nav = (id: string, label: string, hint: string, tab: NavTab, keywords: string): JumpAction => ({
      id,
      label,
      hint,
      keywords,
      run: () => {
        onNavigate(tab);
        onClose();
      },
    });
    const base: JumpAction[] = [
      nav("home", "Home (Today Briefing)", "Surface", "today", "home today briefing command center"),
      nav("chat", "Chat", "Surface", "chat", "chat threads conversation jarvis"),
      nav("missions", "Missions & Swarm Board", "Surface", "subagents", "missions swarm board deliverables"),
      nav("schedules", "Schedule & Tasks", "Surface", "automations", "automations schedules cron tasks reminders"),
      nav("workforce", "Workforce & Specialists", "Surface", "studio", "workforce agent studio specialists templates"),
      nav("kb", "Workforce → Knowledge & Playbooks", "Go to", "memory", "knowledge base wiki memory playbooks"),
      nav("activity", "Activity → Approvals", "Surface", "approvals", "activity approvals traces usage"),
      nav("settings", "Settings", "Surface", "settings", "settings guardrails budgets autonomy mcp"),
    ];
    const runs: JumpAction[] = agents
      .filter((a) => a.enabled)
      .map((a) => ({
        id: `run:${a.id}`,
        label: `Run ${a.name} now`,
        hint: "Automation",
        keywords: `run trigger ${a.name} ${a.id} ${a.description}`.toLowerCase(),
        run: async () => {
          await onTriggerAgent(a.id);
          onClose();
        },
      }));
    return [...base, ...runs];
  }, [agents, onNavigate, onClose, onTriggerAgent]);

  const filteredJump = useMemo(() => {
    const terms = filter.toLowerCase().split(/\s+/).filter(Boolean);
    if (terms.length === 0) return jumpActions;
    return jumpActions.filter((a) => {
      const hay = `${a.label} ${a.keywords}`.toLowerCase();
      return terms.every((t) => hay.includes(t));
    });
  }, [jumpActions, filter]);

  const safeCursor = Math.min(cursor, Math.max(0, filteredJump.length - 1));

  const runJump = useCallback(
    async (action: JumpAction | undefined) => {
      if (!action || busy) return;
      setBusy(true);
      setError(null);
      try {
        await action.run();
      } catch (e) {
        setError(e instanceof Error ? e.message : String(e));
        setBusy(false);
      }
    },
    [busy]
  );

  const onKeyDown = (e: React.KeyboardEvent<HTMLDivElement>) => {
    if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      onClose();
      return;
    }
    if (e.key === "Tab" && mode !== "capture") {
      e.preventDefault();
      cycleMode(e.shiftKey ? -1 : 1);
      return;
    }
    if (e.altKey && /^[1-3]$/.test(e.key)) {
      e.preventDefault();
      setMode(MODES[Number(e.key) - 1].id);
      return;
    }
    if (mode === "capture" && e.key === "Enter" && (e.ctrlKey || e.metaKey)) {
      e.preventDefault();
      void submitCapture();
    }
  };

  const agentHints = useMemo(
    () => agents.filter((a) => a.enabled).slice(0, 5),
    [agents]
  );

  return (
    <div className="qcb-backdrop" onMouseDown={(e) => e.target === e.currentTarget && onClose()}>
      <div
        className="qcb-panel"
        role="dialog"
        aria-modal="true"
        aria-label="Quick command"
        onKeyDown={onKeyDown}
      >
        <div className="qcb-tabs" role="tablist">
          {MODES.map((m) => (
            <button
              key={m.id}
              type="button"
              role="tab"
              aria-selected={mode === m.id}
              className={`qcb-tab ${mode === m.id ? "active" : ""}`}
              onClick={() => {
                setError(null);
                setMode(m.id);
              }}
            >
              {m.label}
            </button>
          ))}
          <span className="qcb-tabs-hint">Tab to switch · Esc to close</span>
        </div>

        {mode === "ask" && (
          <div className="qcb-body">
            <div className="qcb-ask-row">
              <input
                ref={askRef}
                className="qcb-input"
                value={askText}
                placeholder="Ask Jarvis anything, type @agent or /swarm…"
                onChange={(e) => setAskText(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter" && !e.shiftKey) {
                    e.preventDefault();
                    void submitAsk();
                  }
                }}
                disabled={busy}
                autoComplete="off"
                spellCheck={false}
              />
              <button
                type="button"
                className={`qcb-pill ${effectiveSwarm ? "active" : ""}`}
                aria-pressed={effectiveSwarm}
                onClick={() => setSwarm((v) => !v)}
                title="Run as a multi-agent swarm"
              >
                Swarm
              </button>
              <DictationMicButton
                className="qcb-mic"
                disabled={busy}
                onTranscript={(text) => setAskText((prev) => (prev ? `${prev} ${text}` : text))}
                onAutoSend={(text) => submitAsk(text)}
                onError={(msg) => setError(msg)}
              />
            </div>
            <div className="qcb-meta">
              {targetAgent ? (
                <span className="qcb-chip">→ {targetAgent.name}</span>
              ) : (
                agentHints.map((a) => (
                  <button
                    key={a.id}
                    type="button"
                    className="qcb-chip qcb-chip-btn"
                    onClick={() => {
                      setAskText((prev) => `@${slug(a.id)} ${prev.replace(/^@[\w.-]+\s*/, "")}`);
                      askRef.current?.focus();
                    }}
                  >
                    @{slug(a.id)}
                  </button>
                ))
              )}
              <span className="qcb-spacer" />
              <span className="qcb-hint">
                <kbd>Enter</kbd> to send
              </span>
            </div>
          </div>
        )}

        {mode === "capture" && (
          <div className="qcb-body">
            <input
              className="qcb-input qcb-input-sm"
              value={title}
              placeholder="Title (optional — derived from the first line)"
              onChange={(e) => setTitle(e.target.value)}
              disabled={busy}
            />
            <textarea
              ref={contentRef}
              className="qcb-textarea"
              value={content}
              placeholder="Paste or type a note to save into your wiki…"
              onChange={(e) => setContent(e.target.value)}
              disabled={busy}
              rows={7}
            />
            <div className="qcb-capture-row">
              <select
                className="qcb-select"
                value={category}
                onChange={(e) => setCategory(e.target.value)}
                disabled={busy}
                aria-label="Category"
              >
                {CATEGORIES.map((c) => (
                  <option key={c} value={c}>
                    {c}
                  </option>
                ))}
              </select>
              <label className="qcb-check">
                <input type="checkbox" checked={compile} onChange={(e) => setCompile(e.target.checked)} disabled={busy} />
                Compile into Wiki with Jarvis
              </label>
              <span className="qcb-spacer" />
              <button type="button" className="btn-ghost btn-xs" onClick={() => void pasteClipboard()} disabled={busy}>
                Paste clipboard
              </button>
              <button
                type="button"
                className="btn-primary btn-xs"
                onClick={() => void submitCapture()}
                disabled={busy || !content.trim()}
              >
                {busy ? "Saving…" : "Save to Wiki"}
              </button>
            </div>
            <div className="qcb-meta">
              <span className="qcb-hint">
                <kbd>Ctrl</kbd>+<kbd>Enter</kbd> to save
              </span>
            </div>
          </div>
        )}

        {mode === "jump" && (
          <div className="qcb-body">
            <input
              ref={filterRef}
              className="qcb-input"
              value={filter}
              placeholder="Jump to a screen or run an automation…"
              onChange={(e) => {
                setFilter(e.target.value);
                setCursor(0);
              }}
              onKeyDown={(e) => {
                if (e.key === "ArrowDown") {
                  e.preventDefault();
                  setCursor(Math.min(filteredJump.length - 1, safeCursor + 1));
                } else if (e.key === "ArrowUp") {
                  e.preventDefault();
                  setCursor(Math.max(0, safeCursor - 1));
                } else if (e.key === "Enter") {
                  e.preventDefault();
                  void runJump(filteredJump[safeCursor]);
                }
              }}
              autoComplete="off"
              spellCheck={false}
            />
            <ul className="qcb-list" role="listbox">
              {filteredJump.length === 0 && <li className="qcb-empty">No matching actions.</li>}
              {filteredJump.map((a, i) => (
                <li key={a.id} role="option" aria-selected={i === safeCursor}>
                  <button
                    type="button"
                    className={`qcb-item ${i === safeCursor ? "active" : ""}`}
                    onMouseEnter={() => setCursor(i)}
                    onClick={() => void runJump(a)}
                  >
                    <span className="qcb-item-label">{a.label}</span>
                    <span className="qcb-item-hint">{a.hint}</span>
                  </button>
                </li>
              ))}
            </ul>
          </div>
        )}

        {flash && <div className="qcb-flash" role="status">{flash}</div>}
        {error && <div className="qcb-error" role="alert">{error}</div>}
      </div>
    </div>
  );
};

export const QuickCommandBar: React.FC<QuickCommandBarProps> = (props) => {
  if (!props.open) return null;
  // Keyed on initialMode so each open starts from a fresh state.
  return <QuickCommandBarInner {...props} />;
};

export default QuickCommandBar;
