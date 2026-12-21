import React, { useEffect, useMemo, useRef, useState } from "react";
import { jarvisClient } from "../lib/client";
import type { AgentSummary, WorkspaceEntry } from "../types/jarvis";
import "./Attachments.css";

export interface AtMentionMatch {
  query: string;
  start: number;
  end: number;
}

export type WorkspaceMentionSelection =
  | {
      kind: "agent";
      agentId: string;
      name: string;
      description?: string;
    }
  | {
      kind: "file" | "directory";
      path: string;
      name: string;
    };

export interface WorkspaceMentionPopoverProps {
  open: boolean;
  query: string;
  workingDirectory?: string | null;
  agents?: AgentSummary[];
  onSelect: (item: WorkspaceMentionSelection) => void;
  onClose: () => void;
  maxResults?: number;
}

interface IndexedWorkspaceItem {
  kind: "file" | "directory";
  name: string;
  relPath: string;
  fullPath: string;
  size: number;
  gitStatus: string | null;
}

interface CacheEntry {
  root: string;
  fetchedAt: number;
  items: IndexedWorkspaceItem[];
  fetchedSubdirs: Set<string>;
}

const CACHE_TTL_MS = 30_000;
const MAX_CRAWL_SUBDIRS = 14;
const SKIP_DIR_NAMES = new Set([
  "node_modules",
  ".git",
  "target",
  "dist",
  "build",
  ".next",
  ".nuxt",
  ".turbo",
  ".cache",
  "__pycache__",
  ".venv",
  "venv",
  ".idea",
  ".vscode",
  "coverage",
  "vendor",
]);

const workspaceCache = new Map<string, CacheEntry>();

export function clearWorkspaceMentionCache(workingDirectory?: string): void {
  if (workingDirectory) {
    workspaceCache.delete(workingDirectory);
  } else {
    workspaceCache.clear();
  }
}

/**
 * Extracts an active `@mention` token immediately preceding `cursorPos`.
 * Returns `null` when the cursor is not inside a mention token or when `@`
 * is part of an email/identifier (preceded by a non-boundary character).
 */
export function extractAtMentionQuery(
  draft: string,
  cursorPos: number
): AtMentionMatch | null {
  if (!draft) return null;
  const end = Math.max(0, Math.min(cursorPos, draft.length));
  if (end === 0) return null;

  let i = end - 1;
  while (i >= 0) {
    const ch = draft[i];
    if (ch === "@") {
      // Ensure `@` is at start of text or preceded by whitespace / opening delimiter
      if (i > 0) {
        const prev = draft[i - 1];
        if (!/[\s([{"'`,;:]/.test(prev)) {
          return null;
        }
      }
      const query = draft.slice(i + 1, end);
      if (/\s/.test(query)) return null;
      return { query, start: i, end };
    }
    if (/\s/.test(ch)) {
      return null;
    }
    i -= 1;
  }

  return null;
}

function joinWorkspacePath(root: string, relPath: string): string {
  const cleanRel = relPath.replace(/^[\\/]+/, "");
  if (!root) return cleanRel;
  if (!cleanRel) return root;
  const sep = root.includes("\\") ? "\\" : "/";
  const trimmedRoot = root.replace(/[\\/]+$/, "");
  const normalizedRel = cleanRel.replace(/[\\/]+/g, sep);
  return `${trimmedRoot}${sep}${normalizedRel}`;
}

function getDirBasename(dirPath?: string | null): string {
  if (!dirPath) return "Workspace";
  const trimmed = dirPath.trim().replace(/[\\/]+$/, "");
  if (!trimmed) return "Workspace";
  const parts = trimmed.split(/[\\/]/).filter(Boolean);
  return parts[parts.length - 1] || trimmed;
}

function entryToIndexed(
  root: string,
  entry: WorkspaceEntry
): IndexedWorkspaceItem {
  const normalizedRel = entry.rel_path.replace(/\\/g, "/");
  return {
    kind: entry.is_dir ? "directory" : "file",
    name: entry.name,
    relPath: normalizedRel,
    fullPath: joinWorkspacePath(root, normalizedRel),
    size: entry.size,
    gitStatus: entry.git_status,
  };
}

function mergeIndexedItems(
  existing: IndexedWorkspaceItem[],
  incoming: IndexedWorkspaceItem[]
): IndexedWorkspaceItem[] {
  const byRel = new Map<string, IndexedWorkspaceItem>();
  for (const item of existing) {
    byRel.set(item.relPath.toLowerCase(), item);
  }
  for (const item of incoming) {
    const key = item.relPath.toLowerCase();
    const prev = byRel.get(key);
    if (!prev || (!prev.gitStatus && item.gitStatus)) {
      byRel.set(key, item);
    }
  }
  return Array.from(byRel.values());
}

async function fetchWorkspaceIndex(
  workingDirectory: string
): Promise<CacheEntry> {
  const cached = workspaceCache.get(workingDirectory);
  if (cached && Date.now() - cached.fetchedAt < CACHE_TTL_MS) {
    return cached;
  }

  const rootTree = await jarvisClient.getWorkspaceTree(workingDirectory);
  const resolvedRoot = rootTree.root || workingDirectory;
  const fetchedSubdirs = new Set<string>([""]);

  let items: IndexedWorkspaceItem[] = rootTree.entries.map((entry) =>
    entryToIndexed(resolvedRoot, entry)
  );

  // Include git-changed files immediately so deeply nested active files are always discoverable
  if (Array.isArray(rootTree.changed_files) && rootTree.changed_files.length > 0) {
    const changedItems: IndexedWorkspaceItem[] = rootTree.changed_files.map((cf) => {
      const normalizedRel = cf.path.replace(/\\/g, "/").replace(/^\/+/, "");
      const parts = normalizedRel.split("/").filter(Boolean);
      const name = parts[parts.length - 1] || normalizedRel;
      return {
        kind: "file",
        name,
        relPath: normalizedRel,
        fullPath: joinWorkspacePath(resolvedRoot, normalizedRel),
        size: 0,
        gitStatus: cf.status,
      };
    });
    items = mergeIndexedItems(items, changedItems);
  }

  // Shallowly index top-level non-ignored directories in parallel for fast fuzzy search
  const topDirs = rootTree.entries
    .filter((e) => e.is_dir && !SKIP_DIR_NAMES.has(e.name.toLowerCase()) && !e.name.startsWith("."))
    .slice(0, MAX_CRAWL_SUBDIRS);

  if (topDirs.length > 0) {
    const subResults = await Promise.allSettled(
      topDirs.map(async (dir) => {
        const subTree = await jarvisClient.getWorkspaceTree(
          workingDirectory,
          dir.rel_path
        );
        fetchedSubdirs.add(dir.rel_path.replace(/\\/g, "/").toLowerCase());
        return subTree.entries.map((e) => entryToIndexed(resolvedRoot, e));
      })
    );
    for (const res of subResults) {
      if (res.status === "fulfilled") {
        items = mergeIndexedItems(items, res.value);
      }
    }
  }

  const entry: CacheEntry = {
    root: resolvedRoot,
    fetchedAt: Date.now(),
    items,
    fetchedSubdirs,
  };
  workspaceCache.set(workingDirectory, entry);
  return entry;
}

async function ensureSubdirLoaded(
  workingDirectory: string,
  subdir: string
): Promise<IndexedWorkspaceItem[] | null> {
  const cleanSubdir = subdir.replace(/\\/g, "/").replace(/^\/+|\/+$/g, "");
  if (!cleanSubdir) return null;
  const cached = workspaceCache.get(workingDirectory);
  if (!cached) return null;
  const key = cleanSubdir.toLowerCase();
  if (cached.fetchedSubdirs.has(key)) return null;

  cached.fetchedSubdirs.add(key);
  try {
    const subTree = await jarvisClient.getWorkspaceTree(
      workingDirectory,
      cleanSubdir
    );
    const added = subTree.entries.map((e) => entryToIndexed(cached.root, e));
    cached.items = mergeIndexedItems(cached.items, added);
    cached.fetchedAt = Date.now();
    return cached.items;
  } catch {
    return null;
  }
}

interface ScoredItem {
  item: IndexedWorkspaceItem;
  score: number;
}

interface ScoredAgent {
  agent: AgentSummary;
  score: number;
}

type UnifiedMentionOption =
  | { kind: "agent"; agent: AgentSummary }
  | { kind: "workspace"; item: IndexedWorkspaceItem };

function scoreAgentSummary(agent: AgentSummary, rawQuery: string): number {
  const q = rawQuery.trim().toLowerCase();
  const isSpecialist = agent.id !== "jarvis";
  const specialistBonus = isSpecialist ? 20 : 0;

  if (!q) {
    return 100 + specialistBonus;
  }

  const idLower = agent.id.toLowerCase();
  const nameLower = agent.name.toLowerCase();
  const descLower = (agent.description || "").toLowerCase();

  if (idLower === q) return 1000 + specialistBonus;
  if (nameLower === q) return 960 + specialistBonus;
  if (idLower.startsWith(q)) return 860 + specialistBonus - idLower.length * 0.2;
  if (nameLower.startsWith(q)) return 800 + specialistBonus - nameLower.length * 0.2;

  const idContains = idLower.indexOf(q);
  if (idContains >= 0) return 680 + specialistBonus - idContains * 2 - idLower.length * 0.1;

  const nameContains = nameLower.indexOf(q);
  if (nameContains >= 0) return 600 + specialistBonus - nameContains * 2 - nameLower.length * 0.1;

  const descContains = descLower.indexOf(q);
  if (descContains >= 0) return 460 + specialistBonus - Math.min(descContains, 120) * 0.5;

  const idFuzzy = fuzzySubsequenceScore(idLower, q);
  if (idFuzzy >= 0) return 380 + specialistBonus + idFuzzy;

  const nameFuzzy = fuzzySubsequenceScore(nameLower, q);
  if (nameFuzzy >= 0) return 320 + specialistBonus + nameFuzzy;

  return -1;
}

function fuzzySubsequenceScore(haystack: string, needle: string): number {
  let hIdx = 0;
  let score = 0;
  let consecutive = 0;

  for (let nIdx = 0; nIdx < needle.length; nIdx += 1) {
    const ch = needle[nIdx];
    const found = haystack.indexOf(ch, hIdx);
    if (found < 0) return -1;

    if (found === hIdx) {
      consecutive += 1;
      score += 8 + consecutive * 4;
    } else {
      consecutive = 0;
      score += 2;
      // Bonus for matching right after a path or word separator
      if (found === 0 || "/\\._- ".includes(haystack[found - 1])) {
        score += 10;
      }
    }
    hIdx = found + 1;
  }

  // Favor shorter paths when tie-breaking
  return score - haystack.length * 0.05;
}

function scoreWorkspaceItem(
  item: IndexedWorkspaceItem,
  rawQuery: string
): number {
  const q = rawQuery.trim().toLowerCase().replace(/\\/g, "/");
  if (!q) {
    // Empty query: prioritize git-modified files and top-level directories/files
    const depth = item.relPath.split("/").length - 1;
    let base = 100 - depth * 18;
    if (item.gitStatus) base += 25;
    if (item.kind === "directory" && depth === 0) base += 8;
    return base;
  }

  const nameLower = item.name.toLowerCase();
  const relLower = item.relPath.toLowerCase();

  if (nameLower === q) return 1000;
  if (relLower === q) return 960;
  if (nameLower.startsWith(q)) return 820 - nameLower.length * 0.2;
  if (relLower.startsWith(q)) return 760 - relLower.length * 0.2;

  const nameContains = nameLower.indexOf(q);
  if (nameContains >= 0) return 640 - nameContains * 2 - nameLower.length * 0.1;

  const relContains = relLower.indexOf(q);
  if (relContains >= 0) return 540 - relContains - relLower.length * 0.1;

  const nameFuzzy = fuzzySubsequenceScore(nameLower, q);
  if (nameFuzzy >= 0) return 380 + nameFuzzy;

  const relFuzzy = fuzzySubsequenceScore(relLower, q);
  if (relFuzzy >= 0) return 260 + relFuzzy;

  return -1;
}

function renderHighlightedText(text: string, query: string): React.ReactNode {
  const q = query.trim().toLowerCase();
  if (!q) return text;

  const lower = text.toLowerCase();
  const directIdx = lower.indexOf(q);
  if (directIdx >= 0) {
    return (
      <>
        {text.slice(0, directIdx)}
        <mark className="ws-mention-mark">
          {text.slice(directIdx, directIdx + q.length)}
        </mark>
        {text.slice(directIdx + q.length)}
      </>
    );
  }

  // Highlight subsequence match
  const parts: React.ReactNode[] = [];
  let qIdx = 0;
  for (let i = 0; i < text.length; i += 1) {
    if (qIdx < q.length && lower[i] === q[qIdx]) {
      parts.push(
        <mark key={i} className="ws-mention-mark">
          {text[i]}
        </mark>
      );
      qIdx += 1;
    } else {
      parts.push(text[i]);
    }
  }
  return qIdx === q.length ? parts : text;
}

export const WorkspaceMentionPopover: React.FC<WorkspaceMentionPopoverProps> = ({
  open,
  query,
  workingDirectory,
  agents = [],
  onSelect,
  onClose,
  maxResults = 30,
}) => {
  const [items, setItems] = useState<IndexedWorkspaceItem[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [activeIndex, setActiveIndex] = useState(0);
  const listRef = useRef<HTMLDivElement | null>(null);
  const activeRowRef = useRef<HTMLButtonElement | null>(null);

  const normalizedDir = workingDirectory?.trim() || "";

  // Load workspace tree when opened or when workingDirectory changes
  useEffect(() => {
    if (!open) return;
    if (!normalizedDir) {
      setItems([]);
      setError(null);
      setLoading(false);
      return;
    }

    let cancelled = false;
    const cached = workspaceCache.get(normalizedDir);
    if (cached && Date.now() - cached.fetchedAt < CACHE_TTL_MS) {
      setItems(cached.items);
      setError(null);
      setLoading(false);
      return;
    }

    setLoading(true);
    setError(null);

    void fetchWorkspaceIndex(normalizedDir)
      .then((entry) => {
        if (!cancelled) {
          setItems(entry.items);
          setLoading(false);
        }
      })
      .catch((err: unknown) => {
        if (!cancelled) {
          setError(
            err instanceof Error
              ? err.message
              : "Unable to read workspace files"
          );
          setLoading(false);
        }
      });

    return () => {
      cancelled = true;
    };
  }, [open, normalizedDir]);

  // If user types a nested path prefix like `crates/jarvisd/`, lazily index that subdir too
  useEffect(() => {
    if (!open || !normalizedDir) return;
    const clean = query.replace(/\\/g, "/");
    const lastSlash = clean.lastIndexOf("/");
    if (lastSlash <= 0) return;

    const parentDir = clean.slice(0, lastSlash);
    let cancelled = false;
    void ensureSubdirLoaded(normalizedDir, parentDir).then((updated) => {
      if (!cancelled && updated) {
        setItems([...updated]);
      }
    });
    return () => {
      cancelled = true;
    };
  }, [open, normalizedDir, query]);

  const filteredAgents = useMemo(() => {
    if (!open || agents.length === 0) return [];
    const scored: ScoredAgent[] = [];
    for (const agent of agents) {
      if (!agent.enabled) continue;
      const score = scoreAgentSummary(agent, query);
      if (score >= 0) {
        scored.push({ agent, score });
      }
    }
    scored.sort((a, b) => {
      if (b.score !== a.score) return b.score - a.score;
      const aSpec = a.agent.id !== "jarvis" ? 0 : 1;
      const bSpec = b.agent.id !== "jarvis" ? 0 : 1;
      if (aSpec !== bSpec) return aSpec - bSpec;
      return a.agent.id.localeCompare(b.agent.id);
    });
    return scored.slice(0, Math.min(maxResults, 16)).map((s) => s.agent);
  }, [open, agents, query, maxResults]);

  const filteredItems = useMemo(() => {
    const scored: ScoredItem[] = [];
    for (const item of items) {
      const score = scoreWorkspaceItem(item, query);
      if (score >= 0) {
        scored.push({ item, score });
      }
    }
    scored.sort((a, b) => {
      if (b.score !== a.score) return b.score - a.score;
      if (a.item.kind !== b.item.kind) {
        return a.item.kind === "directory" ? -1 : 1;
      }
      return a.item.relPath.localeCompare(b.item.relPath);
    });
    return scored.slice(0, maxResults).map((s) => s.item);
  }, [items, query, maxResults]);

  const unifiedOptions = useMemo<UnifiedMentionOption[]>(() => {
    const out: UnifiedMentionOption[] = [];
    for (const agent of filteredAgents) {
      out.push({ kind: "agent", agent });
    }
    for (const item of filteredItems) {
      out.push({ kind: "workspace", item });
    }
    return out;
  }, [filteredAgents, filteredItems]);

  // Reset highlighted index whenever query or result list changes
  useEffect(() => {
    setActiveIndex(0);
  }, [query, unifiedOptions.length, open]);

  // Keep active row scrolled into view
  useEffect(() => {
    if (!open) return;
    activeRowRef.current?.scrollIntoView({ block: "nearest" });
  }, [activeIndex, open]);

  // Capture keyboard navigation while popover is open so Enter/Tab/Arrows don't submit chat
  useEffect(() => {
    if (!open) return;

    const handleKeyDown = (e: KeyboardEvent) => {
      if (e.isComposing) return;

      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        onClose();
        return;
      }

      if (unifiedOptions.length === 0) return;

      if (e.key === "ArrowDown") {
        e.preventDefault();
        e.stopPropagation();
        setActiveIndex((cur) => (cur + 1) % unifiedOptions.length);
      } else if (e.key === "ArrowUp") {
        e.preventDefault();
        e.stopPropagation();
        setActiveIndex(
          (cur) => (cur - 1 + unifiedOptions.length) % unifiedOptions.length
        );
      } else if (e.key === "Enter" || e.key === "Tab") {
        const chosen = unifiedOptions[activeIndex] ?? unifiedOptions[0];
        if (!chosen) return;
        e.preventDefault();
        e.stopPropagation();
        if (chosen.kind === "agent") {
          onSelect({
            kind: "agent",
            agentId: chosen.agent.id,
            name: chosen.agent.name,
            description: chosen.agent.description,
          });
        } else {
          onSelect({
            kind: chosen.item.kind,
            path: chosen.item.fullPath,
            name: chosen.item.name,
          });
        }
      }
    };

    window.addEventListener("keydown", handleKeyDown, true);
    return () => window.removeEventListener("keydown", handleKeyDown, true);
  }, [open, unifiedOptions, activeIndex, onSelect, onClose]);

  if (!open) return null;

  const hasEnabledAgents = agents.some((a) => a.enabled);
  const totalMatches = unifiedOptions.length;
  const headerTitle =
    hasEnabledAgents && normalizedDir
      ? `Agents & ${getDirBasename(normalizedDir)}`
      : hasEnabledAgents
        ? "Mention an agent"
        : `Attach from ${getDirBasename(normalizedDir)}`;

  const showWorkspaceSection =
    Boolean(normalizedDir) && (filteredItems.length > 0 || loading || Boolean(error));

  return (
    <div
      className="ws-mention-popover"
      role="listbox"
      aria-label="Mention agents and workspace files"
      onMouseDown={(e) => {
        // Keep focus inside composer textarea when clicking items
        e.preventDefault();
      }}
    >
      <div className="ws-mention-header">
        <span className="ws-mention-header-title">
          <span className="ws-mention-at">@</span>
          <span>{headerTitle}</span>
        </span>
        <span className="ws-mention-header-meta">
          {loading && totalMatches === 0
            ? "Scanning…"
            : totalMatches > 0
              ? `${totalMatches} match${totalMatches === 1 ? "" : "es"}${loading ? " · scanning…" : ""}`
              : "0 matches"}
        </span>
      </div>

      <div className="ws-mention-list" ref={listRef}>
        {filteredAgents.length > 0 && (
          <div className="ws-mention-section" role="group" aria-label="Agents">
            <div className="ws-mention-section-label">
              <span>Agents</span>
              <span className="ws-mention-section-count">{filteredAgents.length}</span>
            </div>
            {filteredAgents.map((agent, agentIdx) => {
              const isActive = agentIdx === activeIndex;
              const isSpecialist = agent.id !== "jarvis";
              const showSeparateName =
                Boolean(agent.name) &&
                agent.name.trim().toLowerCase() !== agent.id.trim().toLowerCase();

              return (
                <button
                  key={`agent:${agent.id}`}
                  ref={isActive ? activeRowRef : undefined}
                  type="button"
                  role="option"
                  aria-selected={isActive}
                  className={`ws-mention-row ws-mention-row-agent ${isActive ? "is-active" : ""}`}
                  onMouseEnter={() => setActiveIndex(agentIdx)}
                  onClick={() =>
                    onSelect({
                      kind: "agent",
                      agentId: agent.id,
                      name: agent.name,
                      description: agent.description,
                    })
                  }
                >
                  <span className="ws-mention-icon is-agent" aria-hidden="true">
                    <svg
                      width="13"
                      height="13"
                      viewBox="0 0 24 24"
                      fill="none"
                      stroke="currentColor"
                      strokeWidth="1.9"
                      strokeLinecap="round"
                      strokeLinejoin="round"
                    >
                      <path d="M12 2.5L20.5 7.4V16.6L12 21.5L3.5 16.6V7.4L12 2.5Z" />
                      <circle cx="12" cy="12" r="2.8" fill="currentColor" stroke="none" />
                    </svg>
                  </span>

                  <span className="ws-mention-text">
                    <span className="ws-mention-agent-line">
                      <span className="ws-mention-agent-handle">
                        @{renderHighlightedText(agent.id, query)}
                      </span>
                      {showSeparateName && (
                        <span className="ws-mention-agent-name">
                          {renderHighlightedText(agent.name, query)}
                        </span>
                      )}
                    </span>
                    {agent.description && (
                      <span className="ws-mention-agent-desc">
                        {renderHighlightedText(agent.description, query)}
                      </span>
                    )}
                  </span>

                  <span className="ws-mention-trailing">
                    <span className="ws-mention-kind is-agent">
                      {isSpecialist ? "agent" : "default"}
                    </span>
                  </span>
                </button>
              );
            })}
          </div>
        )}

        {showWorkspaceSection && (
          <div
            className="ws-mention-section"
            role="group"
            aria-label="Workspace Files & Folders"
          >
            {(filteredAgents.length > 0 || hasEnabledAgents) && (
              <div className="ws-mention-section-label">
                <span>Workspace Files &amp; Folders</span>
                {filteredItems.length > 0 && (
                  <span className="ws-mention-section-count">{filteredItems.length}</span>
                )}
              </div>
            )}

            {error ? (
              <div className="ws-mention-empty is-error">{error}</div>
            ) : loading && filteredItems.length === 0 ? (
              <div className="ws-mention-empty">
                <span className="att-spinner" />
                <span>Loading workspace tree…</span>
              </div>
            ) : (
              filteredItems.map((item, fileIdx) => {
                const optionIdx = filteredAgents.length + fileIdx;
                const isActive = optionIdx === activeIndex;
                const lastSlash = item.relPath.lastIndexOf("/");
                const parentPath = lastSlash > 0 ? item.relPath.slice(0, lastSlash) : "";

                return (
                  <button
                    key={`${item.kind}:${item.relPath}`}
                    ref={isActive ? activeRowRef : undefined}
                    type="button"
                    role="option"
                    aria-selected={isActive}
                    className={`ws-mention-row ${isActive ? "is-active" : ""}`}
                    onMouseEnter={() => setActiveIndex(optionIdx)}
                    onClick={() =>
                      onSelect({
                        kind: item.kind,
                        path: item.fullPath,
                        name: item.name,
                      })
                    }
                  >
                    <span
                      className={`ws-mention-icon ${
                        item.kind === "directory" ? "is-dir" : "is-file"
                      }`}
                      aria-hidden="true"
                    >
                      {item.kind === "directory" ? (
                        <svg
                          width="14"
                          height="14"
                          viewBox="0 0 24 24"
                          fill="none"
                          stroke="currentColor"
                          strokeWidth="1.9"
                          strokeLinecap="round"
                          strokeLinejoin="round"
                        >
                          <path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z" />
                        </svg>
                      ) : (
                        <svg
                          width="14"
                          height="14"
                          viewBox="0 0 24 24"
                          fill="none"
                          stroke="currentColor"
                          strokeWidth="1.9"
                          strokeLinecap="round"
                          strokeLinejoin="round"
                        >
                          <path d="M13 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V9z" />
                          <polyline points="13 2 13 9 20 9" />
                        </svg>
                      )}
                    </span>

                    <span className="ws-mention-text">
                      <span className="ws-mention-name">
                        {renderHighlightedText(item.name, query)}
                        {item.kind === "directory" && (
                          <span className="ws-mention-slash">/</span>
                        )}
                      </span>
                      {parentPath && (
                        <span className="ws-mention-parent">
                          {renderHighlightedText(parentPath, query)}
                        </span>
                      )}
                    </span>

                    <span className="ws-mention-trailing">
                      {item.gitStatus && (
                        <span className="ws-mention-git">{item.gitStatus}</span>
                      )}
                      <span className="ws-mention-kind">
                        {item.kind === "directory" ? "folder" : "file"}
                      </span>
                    </span>
                  </button>
                );
              })
            )}
          </div>
        )}

        {totalMatches === 0 && !loading && !error && (
          <div className="ws-mention-empty">
            {!normalizedDir && !hasEnabledAgents
              ? "Set a working directory in the thread header to mention files."
              : query.trim()
                ? `No ${hasEnabledAgents ? "agents, files, or folders" : "files or folders"} match "${query.trim()}"`
                : !normalizedDir
                  ? "Set a working directory in the thread header to also mention files."
                  : "No files or folders found in this workspace."}
          </div>
        )}
      </div>

      <div className="ws-mention-footer">
        <span>
          <kbd>↑</kbd>
          <kbd>↓</kbd> navigate
        </span>
        <span>
          <kbd>Enter</kbd> / <kbd>Tab</kbd> select
        </span>
        <span>
          <kbd>Esc</kbd> close
        </span>
      </div>
    </div>
  );
};
