import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { jarvisClient } from "../lib/client";
import { emitToast } from "../lib/toast";
import type {
  AgentSummary,
  MemoryRecord,
  WikiLintReport,
  WikiOverview,
  WikiPageDetail,
  WikiPageSummary,
  WikiSearchHit,
} from "../types/jarvis";
import { ContinuityPanel } from "./ContinuityPanel";
import { MarkdownBody } from "./MarkdownBody";

interface MemoryPanelProps {
  agents: AgentSummary[];
  memories: MemoryRecord[];
  kbRevision?: number;
  onRefresh: () => Promise<void>;
  onOpenThread?: (threadId: string) => void;
  /** Open this exact wiki/raw page (e.g. jumped from Today View). */
  initialPath?: string | null;
  /** Bump to re-open `initialPath` even if the value is unchanged. */
  pathNonce?: number;
}

type ActiveModal = null | "new-page" | "ingest" | "ask" | "lint";

const CATEGORIES = ["concepts", "entities", "projects", "preferences", "syntheses", "playbooks", "general"];

type CategoryFilter = "all" | "projects" | "entities" | "concepts" | "syntheses" | "preferences" | "playbooks" | "raw";

const FILTER_PILLS: Array<{ id: CategoryFilter; label: string }> = [
  { id: "all", label: "All" },
  { id: "projects", label: "Projects" },
  { id: "entities", label: "Entities" },
  { id: "concepts", label: "Concepts" },
  { id: "syntheses", label: "Syntheses" },
  { id: "preferences", label: "Preferences" },
  { id: "playbooks", label: "Playbooks" },
  { id: "raw", label: "Raw Inbox" },
];

function normalizeWikiKey(input: string): string {
  return input
    .trim()
    .replace(/\\/g, "/")
    .replace(/^\/+/, "")
    .replace(/\.md$/i, "")
    .toLowerCase();
}

/** Resolve a `[[wikilink]]` target to a page path by exact path, slug, or basename (case-insensitive). */
export function resolveWikiTarget(target: string, overview: WikiOverview): string | null {
  const key = normalizeWikiKey(target.split("|")[0].split("#")[0]);
  if (!key) return null;
  const pages = [...overview.wiki_pages, ...overview.raw_sources];
  const withoutWikiPrefix = key.replace(/^wiki\//, "");
  for (const p of pages) {
    const pathKey = normalizeWikiKey(p.path);
    if (pathKey === key || pathKey.replace(/^wiki\//, "") === withoutWikiPrefix) return p.path;
  }
  for (const p of pages) {
    if (p.slug && p.slug.toLowerCase() === key) return p.path;
  }
  const base = key.split("/").pop() ?? key;
  for (const p of pages) {
    const pathBase = normalizeWikiKey(p.path).split("/").pop();
    if (pathBase === base || (p.slug && p.slug.toLowerCase() === base)) return p.path;
  }
  return null;
}

function deriveCaptureTitle(text: string): string {
  const first = text.trim().split(/\r?\n/)[0] ?? "";
  const clean = first.replace(/^#+\s*/, "").trim();
  const base = clean.length > 64 ? `${clean.slice(0, 61).trimEnd()}…` : clean;
  return base || `Quick capture ${new Date().toLocaleString()}`;
}

function slugifyTitle(input: string): string {
  return (
    input
      .trim()
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, "-")
      .replace(/^-+|-+$/g, "")
      .slice(0, 48) || "untitled"
  );
}

function stripFrontmatterForDisplay(md: string): string {
  const norm = md.replace(/\r\n/g, "\n");
  if (!norm.startsWith("---\n")) return md;
  const end = norm.indexOf("\n---\n", 4);
  if (end === -1) return md;
  return norm.slice(end + 5).trimStart();
}

export const MemoryPanel: React.FC<MemoryPanelProps> = ({
  kbRevision = 0,
  onRefresh,
  onOpenThread,
  initialPath = null,
  pathNonce = 0,
}) => {
  const [topTab, setTopTab] = useState<"wiki" | "continuity">(
    initialPath === "__continuity__" ? "continuity" : "wiki"
  );
  const [overview, setOverview] = useState<WikiOverview | null>(null);
  const [loading, setLoading] = useState(true);
  // `initialPath` may be a full path ("wiki/projects/jarvis.md") or a raw [[wikilink]] target
  // ("projects/jarvis"); bare targets are resolved against the overview before opening.
  const initialWikiPath = initialPath && initialPath !== "__continuity__" ? initialPath : null;
  const initialIsFullPath = !!initialWikiPath && /\.md$/i.test(initialWikiPath);
  const [selectedPath, setSelectedPath] = useState<string>(
    initialIsFullPath ? (initialWikiPath as string) : "wiki/overview.md"
  );
  const requestedPathRef = useRef<string | null>(initialIsFullPath ? initialWikiPath : null);
  const pendingTargetRef = useRef<string | null>(initialIsFullPath ? null : initialWikiPath);
  const [resolveTick, setResolveTick] = useState(0);
  const [categoryFilter, setCategoryFilter] = useState<CategoryFilter>("all");

  // Quick capture strip
  const [captureText, setCaptureText] = useState("");
  const [captureCompile, setCaptureCompile] = useState(true);
  const [capturing, setCapturing] = useState(false);
  const [captureNote, setCaptureNote] = useState<{ kind: "ok" | "err"; text: string } | null>(null);
  const [pageDetail, setPageDetail] = useState<WikiPageDetail | null>(null);
  const [loadingPage, setLoadingPage] = useState(false);

  const [editing, setEditing] = useState(false);
  const editingRef = useRef(false);
  editingRef.current = editing;
  const [draftContent, setDraftContent] = useState("");
  const [savingPage, setSavingPage] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState(false);

  const [searchQuery, setSearchQuery] = useState("");
  const [searching, setSearching] = useState(false);
  const [searchHits, setSearchHits] = useState<WikiSearchHit[] | null>(null);

  const [activeModal, setActiveModal] = useState<ActiveModal>(null);
  const [feedback, setFeedback] = useState<{ kind: "ok" | "err"; text: string; threadId?: string } | null>(null);

  // New Wiki Page form
  const [newCategory, setNewCategory] = useState("concepts");
  const [newTitle, setNewTitle] = useState("");
  const [newSummary, setNewSummary] = useState("");
  const [newTags, setNewTags] = useState("");
  const [newBody, setNewBody] = useState("");
  const [creatingPage, setCreatingPage] = useState(false);

  // Ingest Raw Source form
  const [rawTitle, setRawTitle] = useState("");
  const [rawSource, setRawSource] = useState("");
  const [rawContent, setRawContent] = useState("");
  const [compileWithJarvis, setCompileWithJarvis] = useState(true);
  const [ingesting, setIngesting] = useState(false);

  // Ask Wiki form
  const [askQuestion, setAskQuestion] = useState("");
  const [fileBack, setFileBack] = useState(false);
  const [asking, setAsking] = useState(false);

  // Lint report
  const [lintReport, setLintReport] = useState<WikiLintReport | null>(null);
  const [linting, setLinting] = useState(false);
  const [runningLibrarian, setRunningLibrarian] = useState(false);

  const loadOverview = useCallback(async () => {
    try {
      const ov = await jarvisClient.getKbOverview();
      setOverview(ov);
      setSelectedPath((prev) => {
        if (prev === "index.md" || prev === "log.md" || prev === "SCHEMA.md") return prev;
        if (requestedPathRef.current && prev === requestedPathRef.current) return prev;
        const allPaths = [...ov.wiki_pages, ...ov.raw_sources].map((p) => p.path);
        if (allPaths.includes(prev)) return prev;
        return ov.wiki_pages[0]?.path ?? "index.md";
      });
    } catch (err) {
      setFeedback({
        kind: "err",
        text: err instanceof Error ? err.message : "Failed to load Knowledge Base.",
      });
    } finally {
      setLoading(false);
    }
  }, []);

  const loadPage = useCallback(async (path: string) => {
    setLoadingPage(true);
    setEditing(false);
    setConfirmDelete(false);
    try {
      const detail = await jarvisClient.getKbPage(path);
      setPageDetail(detail);
      setDraftContent(detail.content);
    } catch (err) {
      setPageDetail(null);
      setFeedback({
        kind: "err",
        text: err instanceof Error ? err.message : `Could not open ${path}`,
      });
    } finally {
      setLoadingPage(false);
    }
  }, []);

  useEffect(() => {
    void loadOverview();
  }, [loadOverview, kbRevision]);

  useEffect(() => {
    if (!initialPath) return;
    if (initialPath === "__continuity__") {
      setTopTab("continuity");
      return;
    }
    setTopTab("wiki");
    setEditing(false);
    setSearchHits(null);
    if (/\.md$/i.test(initialPath)) {
      pendingTargetRef.current = null;
      requestedPathRef.current = initialPath;
      setSelectedPath(initialPath);
    } else {
      pendingTargetRef.current = initialPath;
      setResolveTick((n) => n + 1);
    }
  }, [initialPath, pathNonce]);

  useEffect(() => {
    const target = pendingTargetRef.current;
    if (!target || !overview) return;
    pendingTargetRef.current = null;
    const resolved = resolveWikiTarget(target, overview);
    if (resolved) {
      requestedPathRef.current = resolved;
      setSelectedPath(resolved);
    } else {
      setFeedback({ kind: "err", text: `No page found for [[${target}]].` });
    }
  }, [overview, resolveTick]);

  useEffect(() => {
    if (selectedPath && !editingRef.current) {
      void loadPage(selectedPath);
    }
  }, [selectedPath, loadPage, kbRevision]);

  const filterCounts = useMemo(() => {
    const counts: Record<CategoryFilter, number> = {
      all: (overview?.wiki_pages.length ?? 0) + (overview?.raw_sources.length ?? 0),
      projects: 0,
      entities: 0,
      concepts: 0,
      syntheses: 0,
      preferences: 0,
      playbooks: 0,
      raw: overview?.raw_sources.length ?? 0,
    };
    for (const p of overview?.wiki_pages ?? []) {
      const cat = (p.category || "general").toLowerCase() as CategoryFilter;
      if (cat in counts && cat !== "all" && cat !== "raw") counts[cat] += 1;
    }
    return counts;
  }, [overview]);

  const visibleRawSources = useMemo(
    () => (categoryFilter === "all" || categoryFilter === "raw" ? (overview?.raw_sources ?? []) : []),
    [overview, categoryFilter]
  );

  const groupedWikiPages = useMemo(() => {
    const map = new Map<string, WikiPageSummary[]>();
    if (categoryFilter === "raw") return [];
    for (const p of overview?.wiki_pages ?? []) {
      const cat = p.category || "general";
      if (categoryFilter !== "all" && cat.toLowerCase() !== categoryFilter) continue;
      const list = map.get(cat) ?? [];
      list.push(p);
      map.set(cat, list);
    }
    return Array.from(map.entries()).sort((a, b) => a[0].localeCompare(b[0]));
  }, [overview, categoryFilter]);

  const handleOpenWikiLink = useCallback(
    (target: string) => {
      if (!overview) return;
      const resolved = resolveWikiTarget(target, overview);
      if (resolved) {
        setSelectedPath(resolved);
      } else {
        setFeedback({ kind: "err", text: `No page found for [[${target}]].` });
      }
    },
    [overview]
  );

  const handleQuickCapture = async (e: React.FormEvent) => {
    e.preventDefault();
    const text = captureText.trim();
    if (!text || capturing) return;
    setCapturing(true);
    setCaptureNote(null);
    try {
      const res = await jarvisClient.ingestKbRaw({
        title: deriveCaptureTitle(text),
        content: text,
        source: "quick-capture",
        compile_with_jarvis: captureCompile,
      });
      setCaptureText("");
      await loadOverview();
      await onRefresh();
      setCaptureNote({
        kind: "ok",
        text: res.run
          ? `Captured to ${res.page.path} — Jarvis is compiling it into the wiki.`
          : `Captured to ${res.page.path}.`,
      });
      window.setTimeout(() => setCaptureNote(null), 6000);
    } catch (err) {
      setCaptureNote({ kind: "err", text: err instanceof Error ? err.message : String(err) });
    } finally {
      setCapturing(false);
    }
  };

  const handleSearch = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!searchQuery.trim() || searching) return;
    setSearching(true);
    setFeedback(null);
    try {
      const res = await jarvisClient.searchKb(searchQuery.trim(), 25);
      setSearchHits(res.results);
    } catch (err) {
      setFeedback({ kind: "err", text: err instanceof Error ? err.message : String(err) });
    } finally {
      setSearching(false);
    }
  };

  const handleSaveEdit = async () => {
    if (!pageDetail || savingPage) return;
    setSavingPage(true);
    setFeedback(null);
    try {
      const updated = await jarvisClient.saveKbPage(pageDetail.path, draftContent);
      setPageDetail(updated);
      setDraftContent(updated.content);
      setEditing(false);
      await loadOverview();
      await onRefresh();
      setFeedback({ kind: "ok", text: `Saved ${updated.path} and updated index.md & log.md.` });
    } catch (err) {
      setFeedback({ kind: "err", text: err instanceof Error ? err.message : String(err) });
    } finally {
      setSavingPage(false);
    }
  };

  const handleDeleteCurrent = async () => {
    if (!pageDetail) return;
    if (!confirmDelete) {
      setConfirmDelete(true);
      return;
    }
    setFeedback(null);
    try {
      const deletedPath = pageDetail.path;
      await jarvisClient.deleteKbPage(deletedPath);
      setConfirmDelete(false);
      await loadOverview();
      await onRefresh();
      setSelectedPath("index.md");
      setFeedback({ kind: "ok", text: `Deleted ${deletedPath}.` });
    } catch (err) {
      setFeedback({ kind: "err", text: err instanceof Error ? err.message : String(err) });
    }
  };

  const handleCreateWikiPage = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!newTitle.trim() || creatingPage) return;
    setCreatingPage(true);
    setFeedback(null);
    try {
      const slug = slugifyTitle(newTitle);
      const path = newCategory === "general" ? `wiki/${slug}.md` : `wiki/${newCategory}/${slug}.md`;
      const tagList = newTags
        .split(",")
        .map((t) => t.trim())
        .filter(Boolean);
      const tagsLine = tagList.length > 0 ? `tags: [${tagList.join(", ")}]\n` : "";
      const summaryLine = newSummary.trim()
        ? `summary: "${newSummary.trim().replace(/"/g, "'")}"\n`
        : "";
      const md = `---\ntitle: "${newTitle.trim().replace(/"/g, "'")}"\n${summaryLine}${tagsLine}---\n\n# ${newTitle.trim()}\n\n${newBody.trim() || "Write notes here and cross-link with `[[wikilinks]]`."}\n`;
      const created = await jarvisClient.saveKbPage(path, md, "created in Knowledge Base UI");
      setActiveModal(null);
      setNewTitle("");
      setNewSummary("");
      setNewTags("");
      setNewBody("");
      await loadOverview();
      await onRefresh();
      setSelectedPath(created.path);
      setFeedback({ kind: "ok", text: `Created ${created.path} and updated index.md.` });
    } catch (err) {
      setFeedback({ kind: "err", text: err instanceof Error ? err.message : String(err) });
    } finally {
      setCreatingPage(false);
    }
  };

  const handleCreateFromBrokenLink = (target: string) => {
    const clean = target.trim().replace(/^wiki\//i, "").replace(/\.md$/i, "");
    const parts = clean.split("/");
    if (parts.length > 1 && CATEGORIES.includes(parts[0].toLowerCase())) {
      setNewCategory(parts[0].toLowerCase());
      setNewTitle(parts.slice(1).join(" ").replace(/[-_]/g, " "));
    } else {
      setNewCategory("concepts");
      setNewTitle(clean.replace(/[-_]/g, " "));
    }
    setNewSummary("");
    setNewTags("");
    setNewBody("");
    setActiveModal("new-page");
  };

  const handleIngestRaw = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!rawTitle.trim() || !rawContent.trim() || ingesting) return;
    setIngesting(true);
    setFeedback(null);
    try {
      const res = await jarvisClient.ingestKbRaw({
        title: rawTitle.trim(),
        source: rawSource.trim() || undefined,
        content: rawContent.trim(),
        compile_with_jarvis: compileWithJarvis,
      });
      setActiveModal(null);
      setRawTitle("");
      setRawSource("");
      setRawContent("");
      await loadOverview();
      await onRefresh();
      setSelectedPath(res.page.path);
      setFeedback({
        kind: "ok",
        text: res.run
          ? `Saved raw source ${res.page.path} and started Jarvis to compile it into wiki pages.`
          : `Saved immutable raw source ${res.page.path}.`,
        threadId: res.run?.thread_id,
      });
    } catch (err) {
      setFeedback({ kind: "err", text: err instanceof Error ? err.message : String(err) });
    } finally {
      setIngesting(false);
    }
  };

  const handleCompileExistingRaw = async (rawPath: string, title: string) => {
    setFeedback(null);
    try {
      const res = await jarvisClient.queryKb(
        `Compile the raw source \`${rawPath}\` ("${title}") into interlinked wiki pages under \`wiki/\`, update \`index.md\`, and append an ingest entry to \`log.md\`. Do not edit \`raw/\`.`,
        false
      );
      await onRefresh();
      setFeedback({
        kind: "ok",
        text: `Jarvis is compiling ${rawPath} into the wiki.`,
        threadId: res.run.thread_id,
      });
    } catch (err) {
      setFeedback({ kind: "err", text: err instanceof Error ? err.message : String(err) });
    }
  };

  const handleAskWiki = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!askQuestion.trim() || asking) return;
    setAsking(true);
    setFeedback(null);
    try {
      const res = await jarvisClient.queryKb(askQuestion.trim(), fileBack);
      setActiveModal(null);
      setAskQuestion("");
      await onRefresh();
      if (onOpenThread) {
        onOpenThread(res.run.thread_id);
      } else {
        setFeedback({
          kind: "ok",
          text: "Started Knowledge Base query with Jarvis.",
          threadId: res.run.thread_id,
        });
      }
    } catch (err) {
      setFeedback({ kind: "err", text: err instanceof Error ? err.message : String(err) });
    } finally {
      setAsking(false);
    }
  };

  const handleOpenLint = async (fixWithJarvis = false) => {
    setActiveModal("lint");
    setLinting(true);
    setFeedback(null);
    try {
      const res = await jarvisClient.lintKb(fixWithJarvis);
      setLintReport(res.report);
      if (res.run) {
        await onRefresh();
        setFeedback({
          kind: "ok",
          text: "Jarvis started a deep Knowledge Base lint & repair pass.",
          threadId: res.run.thread_id,
        });
      }
    } catch (err) {
      setFeedback({ kind: "err", text: err instanceof Error ? err.message : String(err) });
    } finally {
      setLinting(false);
    }
  };

  const handleRebuildIndex = async () => {
    setFeedback(null);
    try {
      await jarvisClient.rebuildKbIndex();
      await loadOverview();
      if (selectedPath === "index.md") {
        await loadPage("index.md");
      }
      setFeedback({ kind: "ok", text: "Rebuilt index.md from all wiki pages." });
    } catch (err) {
      setFeedback({ kind: "err", text: err instanceof Error ? err.message : String(err) });
    }
  };

  const uncompiledRawCount = useMemo(() => {
    if (lintReport) return lintReport.uncompiled_raw_sources.length;
    if (!overview) return 0;
    return overview.raw_sources.filter((r) => r.backlink_count === 0).length;
  }, [lintReport, overview]);

  const handleRunLibrarian = async () => {
    if (runningLibrarian) return;
    setRunningLibrarian(true);
    setFeedback(null);
    try {
      const res = await jarvisClient.runWikiLibrarian();
      emitToast({
        kind: res.triggered ? "ok" : "info",
        title: res.triggered ? "Wiki Librarian started" : "Wiki Librarian",
        detail: res.message,
      });
      setFeedback({
        kind: "ok",
        text: res.message,
        threadId: res.thread_id ?? undefined,
      });
      await loadOverview();
      await onRefresh();
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      emitToast({ kind: "err", title: "Wiki Librarian failed", detail: msg });
      setFeedback({ kind: "err", text: msg });
    } finally {
      setRunningLibrarian(false);
    }
  };

  const isCoreFile =
    selectedPath === "index.md" || selectedPath === "log.md" || selectedPath === "SCHEMA.md";

  return (
    <div className="workspace-view">
      <div className="kb-top-switch-bar">
        <div className="kb-top-switch-tabs" role="tablist" aria-label="Knowledge and Continuity views">
          <button
            type="button"
            role="tab"
            aria-selected={topTab === "wiki"}
            className={`kb-top-switch-tab ${topTab === "wiki" ? "active" : ""}`}
            onClick={() => setTopTab("wiki")}
          >
            <span>Knowledge Wiki</span>
            {overview && (
              <span className="kb-top-switch-badge">{overview.stats.wiki_count}</span>
            )}
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={topTab === "continuity"}
            className={`kb-top-switch-tab ${topTab === "continuity" ? "active" : ""}`}
            onClick={() => setTopTab("continuity")}
          >
            <span>Continuity</span>
          </button>
        </div>
        <span className="kb-top-switch-hint">
          {topTab === "continuity"
            ? "Structured cross-session memory, open loops, entities & context resolver"
            : "Obsidian-compatible Markdown wiki & raw source inbox"}
        </span>
      </div>

      {topTab === "continuity" ? (
        <ContinuityPanel
          revision={kbRevision}
          onOpenThread={onOpenThread}
          onOpenWikiPage={(path) => {
            requestedPathRef.current = path;
            setSelectedPath(path);
            setTopTab("wiki");
          }}
        />
      ) : (
        <>
          <div className="view-header view-header-row">
        <div>
          <h2>Personal Knowledge Base (LLM Wiki)</h2>
          <p className="muted">
            Persistent, Obsidian-compatible Markdown wiki maintained by you and Jarvis — immutable <code>raw/</code> sources compiled into interlinked <code>wiki/</code> pages, cataloged in <code>index.md</code> &amp; <code>log.md</code>.
          </p>
        </div>
        <div className="btn-row">
          <button
            type="button"
            className="btn-secondary"
            onClick={() => setActiveModal(activeModal === "new-page" ? null : "new-page")}
          >
            + New Page
          </button>
          <button
            type="button"
            className="btn-primary"
            onClick={() => setActiveModal(activeModal === "ingest" ? null : "ingest")}
          >
            + Ingest Source
          </button>
          <button
            type="button"
            className="btn-secondary"
            onClick={() => setActiveModal(activeModal === "ask" ? null : "ask")}
          >
            Ask Wiki
          </button>
          <button
            type="button"
            className="btn-secondary"
            disabled={runningLibrarian}
            title="Compile uncompiled raw sources into interlinked wiki pages"
            onClick={() => void handleRunLibrarian()}
          >
            {runningLibrarian ? "Running Librarian..." : "Run Wiki Librarian"}
            {!runningLibrarian && uncompiledRawCount > 0 && (
              <span className="kb-lint-dot" title={`${uncompiledRawCount} uncompiled raw source(s)`}>
                {uncompiledRawCount}
              </span>
            )}
          </button>
          <button
            type="button"
            className="btn-ghost"
            onClick={() => void handleOpenLint(false)}
          >
            Lint
            {overview && (overview.stats.broken_link_count + overview.stats.orphan_count) > 0 && (
              <span className="kb-lint-dot" title="Lint findings">
                {overview.stats.broken_link_count + overview.stats.orphan_count}
              </span>
            )}
          </button>
        </div>
      </div>

      {/* Stats Strip + Root Path */}
      {overview && (
        <div className="kb-stats-bar">
          <div className="kb-stat-pill">
            <span className="muted">Wiki Pages</span>
            <strong>{overview.stats.wiki_count}</strong>
          </div>
          <div className="kb-stat-pill">
            <span className="muted">Raw Sources</span>
            <strong>{overview.stats.raw_count}</strong>
          </div>
          <div className="kb-stat-pill">
            <span className="muted">Wikilinks</span>
            <strong>{overview.stats.link_count}</strong>
          </div>
          <div className="kb-stat-pill">
            <span className="muted">Words</span>
            <strong>{overview.stats.total_words.toLocaleString()}</strong>
          </div>
          <div className="kb-path-chip mono-id" title={overview.root_dir}>
            {overview.root_dir}
          </div>
        </div>
      )}

      {/* Quick Capture Strip */}
      <form
        className="studio-generator"
        style={{ alignItems: "center", gap: 8 }}
        onSubmit={handleQuickCapture}
      >
        <input
          type="text"
          aria-label="Quick capture"
          placeholder="Quick capture a decision, meeting note, or fact into your Knowledge Base…"
          value={captureText}
          onChange={(e) => setCaptureText(e.target.value)}
          disabled={capturing}
        />
        <label className="kb-checkbox-label" style={{ whiteSpace: "nowrap" }}>
          <input
            type="checkbox"
            checked={captureCompile}
            onChange={(e) => setCaptureCompile(e.target.checked)}
          />
          <span>Compile</span>
        </label>
        <button type="submit" className="btn-primary" disabled={capturing || !captureText.trim()}>
          {capturing ? "Saving..." : "Save"}
        </button>
      </form>
      {captureNote && (
        <div
          className={`feedback-banner ${captureNote.kind === "ok" ? "feedback-ok" : "feedback-err"}`}
          role="status"
        >
          {captureNote.text}
        </div>
      )}

      {/* Category Filter Pills */}
      <div className="kb-link-pills" role="tablist" aria-label="Filter knowledge base" style={{ margin: "6px 0" }}>
        {FILTER_PILLS.map((pill) => (
          <button
            key={pill.id}
            type="button"
            role="tab"
            aria-selected={categoryFilter === pill.id}
            className={`kb-link-pill exists ${categoryFilter === pill.id ? "active" : ""}`}
            style={categoryFilter === pill.id ? { fontWeight: 600, outline: "1px solid currentColor" } : undefined}
            onClick={() => setCategoryFilter(pill.id)}
          >
            {pill.label} <span className="muted">{filterCounts[pill.id]}</span>
          </button>
        ))}
      </div>

      {/* Search Bar */}
      <form className="studio-generator" onSubmit={handleSearch}>
        <input
          type="text"
          placeholder="Search wiki pages, raw sources, titles, and tags..."
          value={searchQuery}
          onChange={(e) => setSearchQuery(e.target.value)}
        />
        <button type="submit" className="btn-secondary" disabled={searching || !searchQuery.trim()}>
          {searching ? "Searching..." : "Search KB"}
        </button>
        {searchHits && (
          <button
            type="button"
            className="btn-ghost"
            onClick={() => {
              setSearchHits(null);
              setSearchQuery("");
            }}
          >
            Clear
          </button>
        )}
      </form>

      {feedback && (
        <div
          className={`feedback-banner ${feedback.kind === "ok" ? "feedback-ok" : "feedback-err"}`}
          style={{ display: "flex", justifyContent: "space-between", alignItems: "center", gap: 10 }}
        >
          <span>{feedback.text}</span>
          {feedback.threadId && onOpenThread && (
            <button
              type="button"
              className="btn-ghost btn-xs"
              onClick={() => onOpenThread(feedback.threadId!)}
            >
              Open Jarvis Thread ↗
            </button>
          )}
        </div>
      )}

      {/* Action Drawers: New Page / Ingest Source / Ask Wiki / Lint */}
      {activeModal === "new-page" && (
        <form className="kb-drawer" onSubmit={handleCreateWikiPage}>
          <div className="kb-drawer-head">
            <strong>New Wiki Page</strong>
            <button type="button" className="btn-ghost btn-xs" onClick={() => setActiveModal(null)}>
              Close
            </button>
          </div>
          <div className="kb-form-grid">
            <div className="studio-selector-group">
              <label className="field-label">Category Folder</label>
              <select value={newCategory} onChange={(e) => setNewCategory(e.target.value)}>
                {CATEGORIES.map((c) => (
                  <option key={c} value={c}>
                    wiki/{c}/
                  </option>
                ))}
              </select>
            </div>
            <div className="studio-selector-group" style={{ flex: 1 }}>
              <label className="field-label">Page Title</label>
              <input
                type="text"
                placeholder="e.g., Architecture Decisions"
                value={newTitle}
                onChange={(e) => setNewTitle(e.target.value)}
                required
              />
            </div>
            <div className="studio-selector-group" style={{ flex: 1 }}>
              <label className="field-label">Tags (comma-separated)</label>
              <input
                type="text"
                placeholder="architecture, jarvis, rust"
                value={newTags}
                onChange={(e) => setNewTags(e.target.value)}
              />
            </div>
          </div>
          <div className="studio-selector-group">
            <label className="field-label">One-line Summary (shown in index.md)</label>
            <input
              type="text"
              placeholder="Concise summary of what this page covers..."
              value={newSummary}
              onChange={(e) => setNewSummary(e.target.value)}
            />
          </div>
          <div className="studio-selector-group">
            <label className="field-label">Markdown Content (supports [[wikilinks]])</label>
            <textarea
              className="kb-textarea"
              rows={6}
              placeholder="Write structured notes and cross-link related pages using [[concepts/example]]..."
              value={newBody}
              onChange={(e) => setNewBody(e.target.value)}
            />
          </div>
          <div className="btn-row">
            <button type="submit" className="btn-primary" disabled={creatingPage || !newTitle.trim()}>
              {creatingPage ? "Creating..." : "Create Wiki Page"}
            </button>
            <button type="button" className="btn-ghost" onClick={() => setActiveModal(null)}>
              Cancel
            </button>
          </div>
        </form>
      )}

      {activeModal === "ingest" && (
        <form className="kb-drawer" onSubmit={handleIngestRaw}>
          <div className="kb-drawer-head">
            <div>
              <strong>Ingest Raw Source (<code>raw/</code>)</strong>
              <div className="muted" style={{ fontSize: 11.5 }}>
                Stored immutably in <code>raw/</code>. Jarvis compiles it into cross-linked <code>wiki/</code> pages and updates <code>index.md</code> &amp; <code>log.md</code>.
              </div>
            </div>
            <button type="button" className="btn-ghost btn-xs" onClick={() => setActiveModal(null)}>
              Close
            </button>
          </div>
          <div className="kb-form-grid">
            <div className="studio-selector-group" style={{ flex: 1 }}>
              <label className="field-label">Source Title</label>
              <input
                type="text"
                placeholder="e.g., Q4 Architecture Meeting Notes or Karpathy LLM Wiki Gist"
                value={rawTitle}
                onChange={(e) => setRawTitle(e.target.value)}
                required
              />
            </div>
            <div className="studio-selector-group" style={{ flex: 1 }}>
              <label className="field-label">Origin / URL (optional)</label>
              <input
                type="text"
                placeholder="https://... or Slack / Meeting"
                value={rawSource}
                onChange={(e) => setRawSource(e.target.value)}
              />
            </div>
          </div>
          <div className="studio-selector-group">
            <label className="field-label">Raw Source Text / Markdown</label>
            <textarea
              className="kb-textarea"
              rows={7}
              placeholder="Paste article text, meeting transcript, design spec, or personal notes..."
              value={rawContent}
              onChange={(e) => setRawContent(e.target.value)}
              required
            />
          </div>
          <div className="kb-drawer-footer">
            <label className="kb-checkbox-label">
              <input
                type="checkbox"
                checked={compileWithJarvis}
                onChange={(e) => setCompileWithJarvis(e.target.checked)}
              />
              <span>Compile into living <code>wiki/</code> pages with Jarvis right away</span>
            </label>
            <div className="btn-row">
              <button
                type="submit"
                className="btn-primary"
                disabled={ingesting || !rawTitle.trim() || !rawContent.trim()}
              >
                {ingesting
                  ? "Saving..."
                  : compileWithJarvis
                    ? "Save & Compile with Jarvis"
                    : "Save to raw/"}
              </button>
              <button type="button" className="btn-ghost" onClick={() => setActiveModal(null)}>
                Cancel
              </button>
            </div>
          </div>
        </form>
      )}

      {activeModal === "ask" && (
        <form className="kb-drawer" onSubmit={handleAskWiki}>
          <div className="kb-drawer-head">
            <div>
              <strong>Query Personal Knowledge Base with Jarvis</strong>
              <div className="muted" style={{ fontSize: 11.5 }}>
                Jarvis reads <code>index.md</code>, traverses linked <code>wiki/</code> pages, and synthesizes a cited answer.
              </div>
            </div>
            <button type="button" className="btn-ghost btn-xs" onClick={() => setActiveModal(null)}>
              Close
            </button>
          </div>
          <div className="studio-selector-group">
            <input
              type="text"
              placeholder="Ask a question across your knowledge base (e.g., What decisions have we made about MCP config and security?)"
              value={askQuestion}
              onChange={(e) => setAskQuestion(e.target.value)}
              required
            />
          </div>
          <div className="kb-drawer-footer">
            <label className="kb-checkbox-label">
              <input
                type="checkbox"
                checked={fileBack}
                onChange={(e) => setFileBack(e.target.checked)}
              />
              <span>File Jarvis&apos;s synthesis back into <code>wiki/syntheses/</code></span>
            </label>
            <div className="btn-row">
              <button type="submit" className="btn-primary" disabled={asking || !askQuestion.trim()}>
                {asking ? "Asking Jarvis..." : "Ask Jarvis"}
              </button>
              <button type="button" className="btn-ghost" onClick={() => setActiveModal(null)}>
                Cancel
              </button>
            </div>
          </div>
        </form>
      )}

      {activeModal === "lint" && (
        <div className="kb-drawer">
          <div className="kb-drawer-head">
            <div>
              <strong>Wiki Health &amp; Lint Report</strong>
              <div className="muted" style={{ fontSize: 11.5 }}>
                Checks broken <code>[[wikilinks]]</code>, orphan pages, stubs, and uncompiled <code>raw/</code> sources.
              </div>
            </div>
            <div className="btn-row">
              <button
                type="button"
                className="btn-primary btn-xs"
                disabled={linting}
                onClick={() => void handleOpenLint(true)}
              >
                Deep Lint &amp; Fix with Jarvis
              </button>
              <button type="button" className="btn-ghost btn-xs" onClick={() => setActiveModal(null)}>
                Close
              </button>
            </div>
          </div>

          {linting && !lintReport ? (
            <div className="empty-hint">Scanning wiki graph...</div>
          ) : lintReport ? (
            <div className="kb-lint-grid">
              <div className="kb-lint-card">
                <div className="section-label">BROKEN WIKILINKS ({lintReport.broken_links.length})</div>
                {lintReport.broken_links.length === 0 ? (
                  <div className="muted">All [[wikilinks]] resolve cleanly.</div>
                ) : (
                  <ul className="kb-lint-list">
                    {lintReport.broken_links.map((b, idx) => (
                      <li key={`${b.source_path}-${b.target}-${idx}`}>
                        <span>
                          <code>[[{b.target}]]</code> in{" "}
                          <button
                            type="button"
                            className="kb-inline-link"
                            onClick={() => {
                              setSelectedPath(b.source_path);
                              setActiveModal(null);
                            }}
                          >
                            {b.source_title}
                          </button>
                        </span>
                        <button
                          type="button"
                          className="btn-ghost btn-xs"
                          onClick={() => handleCreateFromBrokenLink(b.target)}
                        >
                          Create
                        </button>
                      </li>
                    ))}
                  </ul>
                )}
              </div>

              <div className="kb-lint-card">
                <div className="section-label">ORPHAN PAGES ({lintReport.orphan_pages.length})</div>
                {lintReport.orphan_pages.length === 0 ? (
                  <div className="muted">No orphan wiki pages.</div>
                ) : (
                  <ul className="kb-lint-list">
                    {lintReport.orphan_pages.map((o) => (
                      <li key={o.path}>
                        <button
                          type="button"
                          className="kb-inline-link"
                          onClick={() => {
                            setSelectedPath(o.path);
                            setActiveModal(null);
                          }}
                        >
                          {o.title}
                        </button>
                        <span className="muted">{o.path}</span>
                      </li>
                    ))}
                  </ul>
                )}
              </div>

              <div className="kb-lint-card">
                <div className="section-label">
                  UNCOMPILED RAW SOURCES ({lintReport.uncompiled_raw_sources.length})
                </div>
                {lintReport.uncompiled_raw_sources.length === 0 ? (
                  <div className="muted">All raw sources are referenced in the wiki.</div>
                ) : (
                  <ul className="kb-lint-list">
                    {lintReport.uncompiled_raw_sources.map((r) => (
                      <li key={r.path}>
                        <button
                          type="button"
                          className="kb-inline-link"
                          onClick={() => {
                            setSelectedPath(r.path);
                            setActiveModal(null);
                          }}
                        >
                          {r.title}
                        </button>
                        <button
                          type="button"
                          className="btn-secondary btn-xs"
                          onClick={() => void handleCompileExistingRaw(r.path, r.title)}
                        >
                          Compile
                        </button>
                      </li>
                    ))}
                  </ul>
                )}
              </div>
            </div>
          ) : null}
        </div>
      )}

      {/* Search Results */}
      {searchHits && (
        <section className="memory-section">
          <div className="section-label">SEARCH MATCHES ({searchHits.length})</div>
          {searchHits.length === 0 ? (
            <div className="empty-hint">No matching pages found in wiki/ or raw/.</div>
          ) : (
            <div className="memory-grid">
              {searchHits.map((hit) => (
                <button
                  key={hit.path}
                  type="button"
                  className="memory-card kb-search-hit-card"
                  onClick={() => {
                    setSelectedPath(hit.path);
                    setSearchHits(null);
                  }}
                >
                  <div className="memory-card-top">
                    <strong>{hit.title}</strong>
                    <span className="kb-mini-tag">{hit.layer === "raw" ? "raw" : hit.category}</span>
                  </div>
                  <div className="meta-line">
                    <span className="mono-id" style={{ fontSize: 11 }}>{hit.path}</span>
                  </div>
                  <p className="memory-value">{hit.excerpt || hit.summary}</p>
                </button>
              ))}
            </div>
          )}
        </section>
      )}

      {/* Main 2-Column Wiki Workspace */}
      {loading ? (
        <div className="empty-hint">Loading Personal Knowledge Base...</div>
      ) : (
        <div className="kb-layout">
          {/* Left Knowledge Tree */}
          <aside className="kb-sidebar">
            <div className="kb-nav-section">
              <div className="section-label">CORE LEDGER</div>
              {(
                [
                  ["index.md", "index.md", "Catalog"],
                  ["log.md", "log.md", "Activity Log"],
                  ["SCHEMA.md", "SCHEMA.md", "Schema"],
                ] as const
              ).map(([path, label, badge]) => (
                <button
                  key={path}
                  type="button"
                  className={`kb-nav-item ${selectedPath === path ? "active" : ""}`}
                  onClick={() => setSelectedPath(path)}
                >
                  <span className="truncate">{label}</span>
                  <span className="kb-mini-tag">{badge}</span>
                </button>
              ))}
            </div>

            <div className="kb-nav-section">
              <div className="section-label">
                LIVING WIKI ({groupedWikiPages.reduce((n, [, pages]) => n + pages.length, 0)})
              </div>
              {groupedWikiPages.length === 0 && (
                <div className="muted" style={{ fontSize: 11.5, padding: "4px 6px" }}>
                  No wiki pages in this category.
                </div>
              )}
              {groupedWikiPages.map(([cat, pages]) => (
                <div key={cat} className="kb-cat-group">
                  <div className="kb-cat-label">{cat}</div>
                  {pages.map((p) => (
                    <button
                      key={p.path}
                      type="button"
                      className={`kb-nav-item ${selectedPath === p.path ? "active" : ""}`}
                      onClick={() => setSelectedPath(p.path)}
                      title={p.summary || p.path}
                    >
                      <span className="truncate">{p.title}</span>
                      {p.backlink_count > 0 && (
                        <span className="kb-mini-tag" title={`${p.backlink_count} backlink(s)`}>
                          ←{p.backlink_count}
                        </span>
                      )}
                    </button>
                  ))}
                </div>
              ))}
            </div>

            <div className="kb-nav-section">
              <div className="section-label">
                RAW SOURCES ({visibleRawSources.length})
              </div>
              {visibleRawSources.length === 0 ? (
                <div className="muted" style={{ fontSize: 11.5, padding: "4px 6px" }}>
                  {categoryFilter === "all" || categoryFilter === "raw"
                    ? <>No raw sources yet. Use <strong>+ Ingest Source</strong> or Quick Capture to drop notes or articles.</>
                    : "Raw sources are hidden by the current filter."}
                </div>
              ) : (
                visibleRawSources.map((r) => (
                  <button
                    key={r.path}
                    type="button"
                    className={`kb-nav-item ${selectedPath === r.path ? "active" : ""}`}
                    onClick={() => setSelectedPath(r.path)}
                    title={r.source || r.path}
                  >
                    <span className="truncate">{r.title}</span>
                    <span className="kb-mini-tag">raw</span>
                  </button>
                ))
              )}
            </div>
          </aside>

          {/* Right Reader / Editor Pane */}
          <div className="kb-reader">
            {loadingPage && !pageDetail ? (
              <div className="empty-hint">Loading page...</div>
            ) : pageDetail ? (
              <>
                <div className="kb-reader-head">
                  <div style={{ minWidth: 0 }}>
                    <div className="meta-line" style={{ marginBottom: 4 }}>
                      <span className="mono-id" style={{ fontSize: 11 }}>{pageDetail.path}</span>
                      <span>·</span>
                      <span>{pageDetail.word_count} words</span>
                      <span>·</span>
                      <span>Updated {new Date(pageDetail.updated_at).toLocaleString()}</span>
                      {pageDetail.readonly && (
                        <>
                          <span>·</span>
                          <span className="kb-mini-tag">immutable</span>
                        </>
                      )}
                    </div>
                    <h3 className="kb-page-title">{pageDetail.title}</h3>
                    {(pageDetail.tags.length > 0 || pageDetail.source) && (
                      <div className="meta-line" style={{ marginTop: 4 }}>
                        {pageDetail.tags.map((tag) => (
                          <span key={tag} className="kb-mini-tag">
                            #{tag}
                          </span>
                        ))}
                        {pageDetail.source && (
                          <span className="muted">Source: {pageDetail.source}</span>
                        )}
                      </div>
                    )}
                  </div>

                  <div className="btn-row" style={{ flexShrink: 0 }}>
                    {pageDetail.path === "index.md" && (
                      <button
                        type="button"
                        className="btn-secondary btn-xs"
                        onClick={() => void handleRebuildIndex()}
                      >
                        Rebuild Index
                      </button>
                    )}
                    {pageDetail.layer === "raw" && (
                      <button
                        type="button"
                        className="btn-primary btn-xs"
                        onClick={() =>
                          void handleCompileExistingRaw(pageDetail.path, pageDetail.title)
                        }
                      >
                        Compile with Jarvis
                      </button>
                    )}
                    {!pageDetail.readonly && pageDetail.path !== "index.md" && (
                      editing ? (
                        <>
                          <button
                            type="button"
                            className="btn-primary btn-xs"
                            disabled={savingPage}
                            onClick={() => void handleSaveEdit()}
                          >
                            {savingPage ? "Saving..." : "Save"}
                          </button>
                          <button
                            type="button"
                            className="btn-ghost btn-xs"
                            onClick={() => {
                              setEditing(false);
                              setDraftContent(pageDetail.content);
                            }}
                          >
                            Cancel
                          </button>
                        </>
                      ) : (
                        <button
                          type="button"
                          className="btn-secondary btn-xs"
                          onClick={() => setEditing(true)}
                        >
                          Edit Markdown
                        </button>
                      )
                    )}
                    {!isCoreFile && (
                      confirmDelete ? (
                        <>
                          <button
                            type="button"
                            className="btn-danger-ghost btn-xs"
                            onClick={() => void handleDeleteCurrent()}
                          >
                            Confirm Delete
                          </button>
                          <button
                            type="button"
                            className="btn-ghost btn-xs"
                            onClick={() => setConfirmDelete(false)}
                          >
                            Cancel
                          </button>
                        </>
                      ) : (
                        <button
                          type="button"
                          className="btn-danger-ghost btn-xs"
                          onClick={() => void handleDeleteCurrent()}
                        >
                          Delete
                        </button>
                      )
                    )}
                  </div>
                </div>

                <div className="kb-reader-body">
                  {editing ? (
                    <textarea
                      className="studio-editor kb-editor"
                      value={draftContent}
                      onChange={(e) => setDraftContent(e.target.value)}
                      spellCheck={false}
                    />
                  ) : (
                    <MarkdownBody
                      content={stripFrontmatterForDisplay(pageDetail.content)}
                      onOpenWikiLink={handleOpenWikiLink}
                    />
                  )}
                </div>

                {/* Graph Links Footer: Outbound [[wikilinks]] & Backlinks */}
                {(pageDetail.outbound_links.length > 0 || pageDetail.backlinks.length > 0) && (
                  <div className="kb-links-footer">
                    {pageDetail.outbound_links.length > 0 && (
                      <div className="kb-links-group">
                        <div className="section-label">
                          OUTBOUND LINKS ({pageDetail.outbound_links.length})
                        </div>
                        <div className="kb-link-pills">
                          {pageDetail.outbound_links.map((link, i) => (
                            <button
                              key={`${link.raw_target}-${i}`}
                              type="button"
                              className={`kb-link-pill ${link.exists ? "exists" : "missing"}`}
                              title={
                                link.exists
                                  ? `Open ${link.resolved_path}`
                                  : `Broken link — click to create [[${link.raw_target}]]`
                              }
                              onClick={() => {
                                if (link.exists && link.resolved_path) {
                                  setSelectedPath(link.resolved_path);
                                } else {
                                  handleCreateFromBrokenLink(link.raw_target);
                                }
                              }}
                            >
                              {link.exists ? "→" : "+"} {link.display}
                            </button>
                          ))}
                        </div>
                      </div>
                    )}

                    {pageDetail.backlinks.length > 0 && (
                      <div className="kb-links-group">
                        <div className="section-label">
                          BACKLINKS ({pageDetail.backlinks.length})
                        </div>
                        <div className="kb-link-pills">
                          {pageDetail.backlinks.map((bl) => (
                            <button
                              key={bl.path}
                              type="button"
                              className="kb-link-pill exists"
                              onClick={() => setSelectedPath(bl.path)}
                            >
                              ← {bl.title}
                            </button>
                          ))}
                        </div>
                      </div>
                    )}
                  </div>
                )}
              </>
            ) : (
              <div className="empty-state-box">
                Select a page from the Knowledge Base tree or create a new page above.
              </div>
            )}
          </div>
        </div>
      )}
        </>
      )}
    </div>
  );
};
