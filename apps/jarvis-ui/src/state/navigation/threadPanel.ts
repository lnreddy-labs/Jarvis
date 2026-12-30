import type {
  FocusedChatPane,
  LegacyRightPanelTab,
  RightPanelTab,
  ThreadRightPanelState,
  WorkspaceFileRef,
} from "../../types/jarvis";
import {
  readDefaultRightPanelTab,
  readRawStoredThreadPanels,
  readStoredNumericWidth,
  writeStoredThreadPanels,
} from "./storage";

export const DEFAULT_THREAD_PANEL_KEY = "__default__";
export const DEFAULT_WORKBENCH_WIDTH = 410;
export const DEFAULT_BROWSER_WIDTH = 540;
export const MIN_RIGHT_PANEL_WIDTH = 320;
export const MIN_BROWSER_PANEL_WIDTH = 360;
export const MAX_STORED_THREAD_PANELS = 40;

let activeThreadResolver: () => string | null = () => null;

export function registerActiveThreadResolver(fn: () => string | null): void {
  activeThreadResolver = fn;
}

export function resolveActiveThreadId(explicitThreadId?: string | null): string | null {
  if (explicitThreadId && explicitThreadId.trim()) return explicitThreadId.trim();
  const resolved = activeThreadResolver();
  return resolved && resolved.trim() ? resolved.trim() : null;
}

export function panelKeyFor(threadId?: string | null): string {
  return threadId && threadId.trim() ? threadId.trim() : DEFAULT_THREAD_PANEL_KEY;
}

export function normalizeRightPanelTab(raw?: string | null): RightPanelTab {
  if (raw === "browser") return "browser";
  if (raw === "work" || raw === "tasks") return "work";
  return "files";
}

const KNOWN_EXTENSIONLESS_FILES = new Set([
  "Makefile",
  "Dockerfile",
  "Justfile",
  "Procfile",
  "README",
  "LICENSE",
  "Gemfile",
  "Rakefile",
  "Vagrantfile",
  "Caddyfile",
  "Brewfile",
]);

const KNOWN_DOTFILES = new Set([
  ".gitignore",
  ".gitattributes",
  ".editorconfig",
  ".npmrc",
  ".nvmrc",
  ".prettierrc",
  ".eslintrc",
  ".dockerignore",
  ".env.example",
]);

const ROOT_FILE_EXTENSIONS = new Set([
  "ts",
  "tsx",
  "jsx",
  "mjs",
  "cjs",
  "rs",
  "py",
  "go",
  "rb",
  "java",
  "kt",
  "swift",
  "cpp",
  "hpp",
  "cc",
  "hh",
  "css",
  "scss",
  "less",
  "html",
  "htm",
  "toml",
  "yaml",
  "yml",
  "json",
  "jsonc",
  "md",
  "mdx",
  "sql",
  "sh",
  "bash",
  "zsh",
  "ps1",
  "lock",
  "svg",
  "vue",
  "svelte",
  "astro",
  "graphql",
  "gql",
  "proto",
  "tf",
  "hcl",
  "xml",
  "ini",
  "cfg",
  "conf",
  "env",
  "txt",
  "csv",
]);

const DOMAIN_SEGMENT_RE =
  /^[a-z0-9-]+(?:\.[a-z0-9-]+)*\.(?:com|org|net|io|dev|ai|gov|edu|co|app|gg|xyz|me|tv|uk|de|fr|jp)$/i;

/**
 * Parses a workspace-relative file reference with optional `:line`, `:line:col`,
 * or `#L<line>` / `#L<start>-L<end>` suffix. Rejects URLs, absolute paths,
 * path traversal (`..`), and non-file code tokens like `console.log`.
 */
export function parseWorkspaceFileRef(raw: string): WorkspaceFileRef | null {
  if (typeof raw !== "string") return null;
  const trimmed = raw.trim();
  if (!trimmed || trimmed.length > 260) return null;
  if (/[\s"'<>?*|{}()[\]$;&=]/.test(trimmed)) return null;
  // Reject URLs, schemes, Windows drive paths, UNC paths, home paths, and POSIX absolute paths
  if (
    /^[a-z][a-z0-9+.-]*:\/\//i.test(trimmed) ||
    /^(?:mailto|javascript|vbscript|data|tel):/i.test(trimmed) ||
    /^[a-z]:[\\/]/i.test(trimmed) ||
    trimmed.startsWith("\\\\") ||
    trimmed.startsWith("~/") ||
    trimmed.startsWith("/") ||
    trimmed.startsWith("@")
  ) {
    return null;
  }

  let candidate = trimmed.replace(/\\/g, "/");
  let line: number | null = null;
  let column: number | null = null;

  // Support GitHub-style `#L42` or `#L42-L55`
  if (candidate.includes("#")) {
    const hashMatch = candidate.match(/^([^#]+)#L(\d+)(?:-L?\d+)?$/);
    if (!hashMatch) return null;
    const parsedLine = Number(hashMatch[2]);
    if (!Number.isInteger(parsedLine) || parsedLine < 1) return null;
    candidate = hashMatch[1];
    line = parsedLine;
  }

  // Support editor-style `path:line` or `path:line:col`
  if (candidate.includes(":")) {
    if (line !== null) return null;
    const colonMatch = candidate.match(/^([^:]+):(\d+)(?::(\d+))?$/);
    if (!colonMatch) return null;
    const parsedLine = Number(colonMatch[2]);
    if (!Number.isInteger(parsedLine) || parsedLine < 1) return null;
    const parsedCol = colonMatch[3] ? Number(colonMatch[3]) : null;
    if (parsedCol !== null && (!Number.isInteger(parsedCol) || parsedCol < 1)) return null;
    candidate = colonMatch[1];
    line = parsedLine;
    column = parsedCol;
  }

  // Strip leading `./` prefixes
  while (candidate.startsWith("./")) {
    candidate = candidate.slice(2);
  }

  if (!candidate || candidate.endsWith("/")) return null;

  const segments = candidate.split("/");
  if (segments.some((seg) => !seg || seg === "." || seg === "..")) {
    return null;
  }

  // Reject domain-prefixed paths such as `github.com/org/repo.git`
  if (segments.length > 1 && DOMAIN_SEGMENT_RE.test(segments[0])) {
    return null;
  }

  const fileName = segments[segments.length - 1];
  const isKnownNamed =
    KNOWN_EXTENSIONLESS_FILES.has(fileName) || KNOWN_DOTFILES.has(fileName);

  if (!isKnownNamed) {
    const lastDot = fileName.lastIndexOf(".");
    if (lastDot <= 0 || lastDot === fileName.length - 1) {
      return null;
    }
    const ext = fileName.slice(lastDot + 1).toLowerCase();
    if (!/^[a-z0-9]{1,12}$/.test(ext) || /^\d+$/.test(ext)) {
      return null;
    }
    if (segments.length === 1) {
      const allowRootJs = ext === "js" && line !== null;
      if (!ROOT_FILE_EXTENSIONS.has(ext) && !allowRootJs) {
        return null;
      }
    }
  }

  return {
    path: segments.join("/"),
    line,
    column,
  };
}

export function sanitizeWorkspaceRelativePath(raw: string): string | null {
  if (typeof raw !== "string") return null;
  let candidate = raw.trim().replace(/\\/g, "/");
  if (!candidate || candidate.length > 260) return null;
  if (
    /[\r\n\0]/.test(candidate) ||
    /^[a-z][a-z0-9+.-]*:\/\//i.test(candidate) ||
    /^[a-z]:\//i.test(candidate) ||
    candidate.startsWith("/") ||
    candidate.startsWith("~/")
  ) {
    return null;
  }
  while (candidate.startsWith("./")) {
    candidate = candidate.slice(2);
  }
  candidate = candidate.replace(/\/+$/, "");
  if (!candidate) return null;
  const segments = candidate.split("/");
  if (segments.some((seg) => !seg || seg === "." || seg === "..")) {
    return null;
  }
  return segments.join("/");
}

export function createDefaultThreadRightPanelState(
  initialTab?: LegacyRightPanelTab
): ThreadRightPanelState {
  return {
    open: false,
    activeTab: normalizeRightPanelTab(initialTab ?? readDefaultRightPanelTab()),
    maximized: false,
    workAutoOpenDismissed: false,
    filesSubMode: "explorer",
    relDir: "",
    fileFilter: "",
    selectedFilePath: null,
    highlightLine: null,
    viewerMode: "file",
    selectedSubagentId: null,
    showRawEvents: false,
    browserTabId: null,
    browserDrawerTab: "none",
    browserTabScope: "thread",
  };
}

export function normalizeStoredThreadPanelEntry(
  entry: Partial<ThreadRightPanelState>
): ThreadRightPanelState {
  const base = createDefaultThreadRightPanelState();
  const restoredLine =
    typeof entry.highlightLine === "number" &&
    Number.isInteger(entry.highlightLine) &&
    entry.highlightLine > 0
      ? entry.highlightLine
      : null;
  return {
    ...base,
    open: Boolean(entry.open),
    activeTab: normalizeRightPanelTab(entry.activeTab),
    maximized: false, // never restore stuck maximized across page reloads
    workAutoOpenDismissed: Boolean(entry.workAutoOpenDismissed),
    filesSubMode: entry.filesSubMode === "changes" ? "changes" : "explorer",
    relDir: typeof entry.relDir === "string" ? entry.relDir : "",
    fileFilter: typeof entry.fileFilter === "string" ? entry.fileFilter : "",
    selectedFilePath:
      typeof entry.selectedFilePath === "string" ? entry.selectedFilePath : null,
    highlightLine: restoredLine,
    viewerMode: entry.viewerMode === "diff" ? "diff" : "file",
    selectedSubagentId:
      typeof entry.selectedSubagentId === "string" ? entry.selectedSubagentId : null,
    showRawEvents: Boolean(entry.showRawEvents),
    browserTabId: typeof entry.browserTabId === "string" ? entry.browserTabId : null,
    browserDrawerTab:
      entry.browserDrawerTab === "console" ||
      entry.browserDrawerTab === "network" ||
      entry.browserDrawerTab === "captures"
        ? entry.browserDrawerTab
        : "none",
    browserTabScope: entry.browserTabScope === "all" ? "all" : "thread",
  };
}

/**
 * Caps a thread-panel map to the most recently updated `maxEntries` entries.
 */
export function capThreadPanelMap(
  map: Record<string, ThreadRightPanelState>,
  maxEntries = MAX_STORED_THREAD_PANELS
): Record<string, ThreadRightPanelState> {
  const limit = Math.max(0, Math.floor(maxEntries));
  const keys = Object.keys(map);
  if (keys.length <= limit) return map;
  if (limit === 0) return {};
  return Object.fromEntries(keys.slice(-limit).map((k) => [k, map[k]]));
}

/**
 * Updates `key` in LRU order (moving it to the most-recently-used tail) and caps
 * the resulting map to `maxEntries`.
 */
export function upsertThreadPanelLRU(
  map: Record<string, ThreadRightPanelState>,
  key: string,
  nextPanel: ThreadRightPanelState,
  maxEntries = MAX_STORED_THREAD_PANELS
): Record<string, ThreadRightPanelState> {
  const nextMap: Record<string, ThreadRightPanelState> = {};
  for (const existingKey of Object.keys(map)) {
    if (existingKey !== key) {
      nextMap[existingKey] = map[existingKey];
    }
  }
  nextMap[key] = nextPanel;
  return capThreadPanelMap(nextMap, maxEntries);
}

export function getViewportMode() {
  if (typeof window === "undefined") {
    return { isMobile: false, isCompact: false };
  }
  return {
    isMobile: window.innerWidth < 768,
    isCompact: window.innerWidth < 1100,
  };
}

/**
 * Clamps the right workbench width safely to the current viewport while
 * preserving at least 420px for the Chat canvas on desktop.
 */
export function clampRightPanelWidth(
  width: number,
  opts?: { tab?: RightPanelTab; sidebarOpen?: boolean; viewportWidth?: number }
): number {
  const minWidth = opts?.tab === "browser" ? MIN_BROWSER_PANEL_WIDTH : MIN_RIGHT_PANEL_WIDTH;
  const vw =
    opts?.viewportWidth ?? (typeof window !== "undefined" ? window.innerWidth : 1440);
  const sidebarW = opts?.sidebarOpen === false ? 0 : 276;
  const availableForPanel = vw - sidebarW - 420;
  const ratioMax = Math.floor(vw * 0.72);
  const maxWidth = Math.max(minWidth, Math.min(ratioMax, Math.max(minWidth, availableForPanel)));
  const numeric = Number.isFinite(width) ? Math.round(width) : DEFAULT_WORKBENCH_WIDTH;
  return Math.max(minWidth, Math.min(maxWidth, numeric));
}

export function readStoredWidth(key: string, fallback: number, tab: RightPanelTab): number {
  if (typeof window === "undefined") return fallback;
  const saved = readStoredNumericWidth(key);
  if (saved !== null && saved >= MIN_RIGHT_PANEL_WIDTH) {
    return clampRightPanelWidth(saved, { tab, sidebarOpen: true });
  }
  return clampRightPanelWidth(fallback, { tab, sidebarOpen: true });
}

export function readStoredThreadPanels(): Record<string, ThreadRightPanelState> {
  const parsed = readRawStoredThreadPanels();
  const out: Record<string, ThreadRightPanelState> = {};
  for (const [tid, entry] of Object.entries(parsed).slice(0, MAX_STORED_THREAD_PANELS)) {
    if (!entry || typeof entry !== "object") continue;
    out[tid] = normalizeStoredThreadPanelEntry(entry);
  }
  return out;
}

export function persistThreadPanels(map: Record<string, ThreadRightPanelState>): void {
  writeStoredThreadPanels(capThreadPanelMap(map, MAX_STORED_THREAD_PANELS));
}

export function getActiveWorkbenchThreadId(
  state: { splitMode: boolean; focusedPane: FocusedChatPane; isMobile?: boolean },
  selectedThreadId: string | null | undefined,
  secondaryThreadId?: string | null
): string | null {
  const primary = selectedThreadId?.trim() || null;
  const secondary = secondaryThreadId?.trim() || null;
  if (state.splitMode && !state.isMobile && state.focusedPane === "secondary" && secondary) {
    return secondary;
  }
  return primary;
}

export function getThreadRightPanelState(
  state: {
    rightPanelByThread: Record<string, ThreadRightPanelState>;
    rightPanelTab: RightPanelTab;
  },
  threadId?: string | null
): ThreadRightPanelState {
  const key = panelKeyFor(threadId);
  return (
    state.rightPanelByThread[key] ??
    createDefaultThreadRightPanelState(state.rightPanelTab)
  );
}

export function getWidthForRightPanelTab(
  state: {
    rightPanelWidthByMode: { browser: number; workbench: number };
    sidebarOpen: boolean;
  },
  tab: RightPanelTab
): number {
  const raw =
    tab === "browser"
      ? state.rightPanelWidthByMode.browser
      : state.rightPanelWidthByMode.workbench;
  return clampRightPanelWidth(raw, { tab, sidebarOpen: state.sidebarOpen });
}

export function migrateDefaultThreadPanel(
  map: Record<string, ThreadRightPanelState>,
  threadId: string | null
): Record<string, ThreadRightPanelState> | null {
  const defaultEntry = map[DEFAULT_THREAD_PANEL_KEY];
  if (!threadId || !defaultEntry || map[threadId]) return null;
  const nextMap = { ...map };
  nextMap[threadId] = defaultEntry;
  delete nextMap[DEFAULT_THREAD_PANEL_KEY];
  return nextMap;
}

export function closePanelInMapIfOpen(
  map: Record<string, ThreadRightPanelState>,
  threadId?: string | null
): Record<string, ThreadRightPanelState> | null {
  const key = panelKeyFor(threadId);
  const curPanel = map[key];
  if (!curPanel?.open) return null;
  return {
    ...map,
    [key]: { ...curPanel, open: false, maximized: false },
  };
}

export function resolveFileOpenTarget(
  filePath: string,
  line?: number | null
): { cleanedPath: string; parentDir: string; resolvedLine: number | null } | null {
  const parsed = parseWorkspaceFileRef(filePath);
  const cleanedPath = parsed?.path ?? sanitizeWorkspaceRelativePath(filePath);
  if (!cleanedPath) return null;
  const resolvedLine =
    typeof line === "number" && Number.isInteger(line) && line > 0
      ? line
      : parsed?.line ?? null;
  const lastSlash = cleanedPath.lastIndexOf("/");
  const parentDir = lastSlash > 0 ? cleanedPath.slice(0, lastSlash) : "";
  return { cleanedPath, parentDir, resolvedLine };
}

export function resolveFocusedPaneUpdate(
  state: { splitMode: boolean; isMobile: boolean; focusedPane: FocusedChatPane },
  pane: FocusedChatPane,
  secondaryThreadId?: string | null
): { normalized: FocusedChatPane; targetThreadId: string | null; noOp: boolean } {
  const hasMissingSecondary =
    pane === "secondary" &&
    secondaryThreadId !== undefined &&
    !(secondaryThreadId && secondaryThreadId.trim());
  const normalized: FocusedChatPane =
    !state.splitMode || state.isMobile || hasMissingSecondary ? "primary" : pane;
  const targetThreadId =
    normalized === "secondary" && secondaryThreadId && secondaryThreadId.trim()
      ? secondaryThreadId.trim()
      : resolveActiveThreadId();
  return {
    normalized,
    targetThreadId,
    noOp: state.focusedPane === normalized && normalized === "primary",
  };
}

export function bootstrapInitialThreadPanels(opts: {
  openBrowser?: boolean;
  threadId?: string | null;
  workbenchWidthKey: string;
  browserWidthKey: string;
}) {
  const defaultTab = readDefaultRightPanelTab();
  const workbenchWidth = readStoredWidth(opts.workbenchWidthKey, DEFAULT_WORKBENCH_WIDTH, "files");
  const browserWidth = readStoredWidth(opts.browserWidthKey, DEFAULT_BROWSER_WIDTH, "browser");
  const threadPanels = readStoredThreadPanels();

  if (opts.openBrowser) {
    const key = panelKeyFor(opts.threadId);
    threadPanels[key] = {
      ...(threadPanels[key] ?? createDefaultThreadRightPanelState("browser")),
      open: true,
      activeTab: "browser",
    };
  }

  const activePanel =
    threadPanels[panelKeyFor(opts.threadId)] ?? createDefaultThreadRightPanelState(defaultTab);

  return {
    rightPanelByThread: threadPanels,
    rightPanelWidthByMode: { browser: browserWidth, workbench: workbenchWidth },
    inspectorOpen: activePanel.open,
    rightPanelTab: activePanel.activeTab,
    rightPanelWidth: activePanel.activeTab === "browser" ? browserWidth : workbenchWidth,
    rightPanelMaximized: activePanel.open && activePanel.maximized,
  };
}


