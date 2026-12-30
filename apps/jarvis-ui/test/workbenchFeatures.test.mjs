import assert from "node:assert/strict";
import path from "node:path";
import { after, before, beforeEach, describe, it } from "node:test";
import { fileURLToPath } from "node:url";
import { createServer } from "vite";

const appRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

const localStorageMap = new Map();
const sessionStorageMap = new Map();
const windowEvents = new EventTarget();

function createMockStorage(map) {
  return {
    getItem: (key) => (map.has(String(key)) ? map.get(String(key)) : null),
    setItem: (key, value) => {
      map.set(String(key), String(value));
    },
    removeItem: (key) => {
      map.delete(String(key));
    },
    clear: () => {
      map.clear();
    },
  };
}

const mockLocalStorage = createMockStorage(localStorageMap);
const mockSessionStorage = createMockStorage(sessionStorageMap);

const originalWindow = globalThis.window;
const originalDocument = globalThis.document;
const originalLocalStorage = globalThis.localStorage;
const originalSessionStorage = globalThis.sessionStorage;

function installBrowserGlobals() {
  globalThis.localStorage = mockLocalStorage;
  globalThis.sessionStorage = mockSessionStorage;
  globalThis.window = {
    localStorage: mockLocalStorage,
    sessionStorage: mockSessionStorage,
    location: {
      search: "",
      origin: "http://127.0.0.1:3000",
      href: "http://127.0.0.1:3000/",
      protocol: "http:",
      host: "127.0.0.1:3000",
      hostname: "127.0.0.1",
      port: "3000",
      pathname: "/",
    },
    innerWidth: 1440,
    matchMedia: () => ({
      matches: false,
      addEventListener() {},
      removeEventListener() {},
    }),
    addEventListener: windowEvents.addEventListener.bind(windowEvents),
    removeEventListener: windowEvents.removeEventListener.bind(windowEvents),
    dispatchEvent: windowEvents.dispatchEvent.bind(windowEvents),
  };
  globalThis.document = {
    hidden: false,
    documentElement: {
      dataset: {},
      style: {},
    },
  };
}

describe("right workbench power features", () => {
  let viteServer;
  let navigationMod;
  let threadPanelMod;
  let routeResolverMod;
  let workbenchHelpersMod;

  before(async () => {
    installBrowserGlobals();
    viteServer = await createServer({
      root: appRoot,
      logLevel: "error",
      server: { middlewareMode: true, hmr: false, ws: false },
      optimizeDeps: { noDiscovery: true },
    });

    navigationMod = await viteServer.ssrLoadModule("/src/state/navigationStore.ts");
    threadPanelMod = await viteServer.ssrLoadModule("/src/state/navigation/threadPanel.ts");
    routeResolverMod = await viteServer.ssrLoadModule("/src/state/navigation/routeResolver.ts");
    workbenchHelpersMod = await viteServer.ssrLoadModule("/src/components/workbench/helpers.ts");
  });

  after(async () => {
    if (viteServer) {
      await viteServer.close();
    }
    globalThis.window = originalWindow;
    globalThis.document = originalDocument;
    globalThis.localStorage = originalLocalStorage;
    globalThis.sessionStorage = originalSessionStorage;
  });

  beforeEach(() => {
    localStorageMap.clear();
    sessionStorageMap.clear();
    globalThis.window.innerWidth = 1440;
    navigationMod.registerActiveThreadResolver(() => "thread-primary");
    navigationMod.navigationStore.setState({
      activeSurface: "chat",
      previousSurface: "chat",
      isMobile: false,
      isCompact: false,
      sidebarOpen: true,
      splitMode: false,
      focusedPane: "primary",
      rightPanelByThread: {},
      rightPanelWidthByMode: { browser: 540, workbench: 410 },
      inspectorOpen: false,
      rightPanelTab: "files",
      rightPanelWidth: 410,
      rightPanelMaximized: false,
    });
  });

  describe("split-view focusedPane binding", () => {
    it("switches between primary and secondary panes when splitMode is active and auto-resets when splitMode turns off", () => {
      const { navigationActions, navigationStore, getActiveWorkbenchThreadId } = navigationMod;

      // Cannot focus secondary while splitMode is off
      navigationActions.setFocusedPane("secondary", "thread-secondary");
      assert.equal(navigationStore.getState().focusedPane, "primary");
      assert.equal(
        getActiveWorkbenchThreadId(
          navigationStore.getState(),
          "thread-primary",
          "thread-secondary"
        ),
        "thread-primary"
      );

      // Enable splitMode -> switching to secondary binds workbench to secondary thread
      navigationActions.setSplitMode(true);
      navigationActions.setFocusedPane("secondary", "thread-secondary");
      assert.equal(navigationStore.getState().splitMode, true);
      assert.equal(navigationStore.getState().focusedPane, "secondary");
      assert.equal(
        getActiveWorkbenchThreadId(
          navigationStore.getState(),
          "thread-primary",
          "thread-secondary"
        ),
        "thread-secondary"
      );

      // If secondaryThreadId is null, getActiveWorkbenchThreadId falls back to primary
      assert.equal(
        getActiveWorkbenchThreadId(navigationStore.getState(), "thread-primary", null),
        "thread-primary"
      );

      // Explicitly passing null secondaryThreadId to setFocusedPane auto-resets to primary
      navigationActions.setFocusedPane("secondary", null);
      assert.equal(navigationStore.getState().focusedPane, "primary");

      // Focus secondary again, then turn off splitMode -> automatically resets to primary
      navigationActions.setFocusedPane("secondary", "thread-secondary");
      assert.equal(navigationStore.getState().focusedPane, "secondary");
      navigationActions.setSplitMode(false);
      assert.equal(navigationStore.getState().splitMode, false);
      assert.equal(navigationStore.getState().focusedPane, "primary");
      assert.equal(
        getActiveWorkbenchThreadId(
          navigationStore.getState(),
          "thread-primary",
          "thread-secondary"
        ),
        "thread-primary"
      );
    });

    it("resets focusedPane to primary when viewport switches to mobile", () => {
      const { navigationActions, navigationStore } = navigationMod;

      navigationActions.setSplitMode(true);
      navigationActions.setFocusedPane("secondary", "thread-secondary");
      assert.equal(navigationStore.getState().focusedPane, "secondary");

      navigationActions.syncViewport(true, true);
      assert.equal(navigationStore.getState().splitMode, false);
      assert.equal(navigationStore.getState().focusedPane, "primary");
    });
  });

  describe("openThreadFileInRightPanel", () => {
    it("opens the target thread's RightPanel to files with selectedFilePath, parent relDir, and highlightLine", () => {
      const {
        openThreadFileInRightPanel,
        navigationStore,
        getThreadRightPanelState,
      } = navigationMod;

      const ok = openThreadFileInRightPanel(
        "thread-primary",
        "crates/jarvisd/src/browser.rs",
        42
      );
      assert.equal(ok, true);

      const panel = getThreadRightPanelState(navigationStore.getState(), "thread-primary");
      assert.equal(panel.open, true);
      assert.equal(panel.activeTab, "files");
      assert.equal(panel.selectedFilePath, "crates/jarvisd/src/browser.rs");
      assert.equal(panel.relDir, "crates/jarvisd/src");
      assert.equal(panel.highlightLine, 42);
      assert.equal(panel.viewerMode, "file");
      assert.equal(navigationStore.getState().inspectorOpen, true);
      assert.equal(navigationStore.getState().rightPanelTab, "files");
    });

    it("extracts inline :line from filePath when line arg is omitted and isolates per thread", () => {
      const {
        navigationActions,
        navigationStore,
        getThreadRightPanelState,
      } = navigationMod;

      // Open file on thread-secondary without affecting thread-primary
      const ok = navigationActions.openThreadFileInRightPanel(
        "thread-secondary",
        "./apps/jarvis-ui/src/components/RightPanel.tsx:128"
      );
      assert.equal(ok, true);

      const primaryPanel = getThreadRightPanelState(navigationStore.getState(), "thread-primary");
      const secondaryPanel = getThreadRightPanelState(
        navigationStore.getState(),
        "thread-secondary"
      );

      assert.equal(primaryPanel.open, false);
      assert.equal(primaryPanel.selectedFilePath, null);
      assert.equal(secondaryPanel.open, true);
      assert.equal(secondaryPanel.activeTab, "files");
      assert.equal(secondaryPanel.selectedFilePath, "apps/jarvis-ui/src/components/RightPanel.tsx");
      assert.equal(secondaryPanel.relDir, "apps/jarvis-ui/src/components");
      assert.equal(secondaryPanel.highlightLine, 128);
    });

    it("clears highlightLine when line is omitted and rejects traversal or URLs safely", () => {
      const { openThreadFileInRightPanel, navigationStore, getThreadRightPanelState } =
        navigationMod;

      assert.equal(openThreadFileInRightPanel("thread-primary", "README.md"), true);
      let panel = getThreadRightPanelState(navigationStore.getState(), "thread-primary");
      assert.equal(panel.selectedFilePath, "README.md");
      assert.equal(panel.relDir, "");
      assert.equal(panel.highlightLine, null);

      // Path traversal, absolute paths, and URLs must be rejected without clobbering state
      assert.equal(openThreadFileInRightPanel("thread-primary", "../secret.env", 3), false);
      assert.equal(openThreadFileInRightPanel("thread-primary", "src/../../etc/passwd"), false);
      assert.equal(openThreadFileInRightPanel("thread-primary", "/etc/passwd"), false);
      assert.equal(
        openThreadFileInRightPanel("thread-primary", "https://example.com/foo/bar.ts"),
        false
      );

      panel = getThreadRightPanelState(navigationStore.getState(), "thread-primary");
      assert.equal(panel.selectedFilePath, "README.md");
    });
  });

  describe("parseWorkspaceFileRef", () => {
    it("parses valid workspace-relative file paths with optional :line, :line:col, and #L<n>", () => {
      const { parseWorkspaceFileRef } = navigationMod;

      assert.deepEqual(parseWorkspaceFileRef("src/foo/bar.ts"), {
        path: "src/foo/bar.ts",
        line: null,
        column: null,
      });
      assert.deepEqual(parseWorkspaceFileRef("./src/foo/bar.ts"), {
        path: "src/foo/bar.ts",
        line: null,
        column: null,
      });
      assert.deepEqual(parseWorkspaceFileRef("crates/jarvisd/src/browser.rs:42"), {
        path: "crates/jarvisd/src/browser.rs",
        line: 42,
        column: null,
      });
      assert.deepEqual(parseWorkspaceFileRef("crates/jarvisd/src/browser.rs:42:10"), {
        path: "crates/jarvisd/src/browser.rs",
        line: 42,
        column: 10,
      });
      assert.deepEqual(
        parseWorkspaceFileRef("apps/jarvis-ui/src/components/RightPanel.tsx#L120"),
        {
          path: "apps/jarvis-ui/src/components/RightPanel.tsx",
          line: 120,
          column: null,
        }
      );
      assert.deepEqual(
        parseWorkspaceFileRef("apps/jarvis-ui/src/components/RightPanel.tsx#L120-L145"),
        {
          path: "apps/jarvis-ui/src/components/RightPanel.tsx",
          line: 120,
          column: null,
        }
      );
      assert.deepEqual(parseWorkspaceFileRef("src\\foo\\bar.ts:7"), {
        path: "src/foo/bar.ts",
        line: 7,
        column: null,
      });
      assert.deepEqual(parseWorkspaceFileRef("Cargo.toml:12"), {
        path: "Cargo.toml",
        line: 12,
        column: null,
      });
      assert.deepEqual(parseWorkspaceFileRef("Makefile"), {
        path: "Makefile",
        line: null,
        column: null,
      });
      assert.deepEqual(parseWorkspaceFileRef(".github/workflows/ci.yml"), {
        path: ".github/workflows/ci.yml",
        line: null,
        column: null,
      });
    });

    it("rejects URLs, absolute paths, traversal sequences, and non-path code tokens", () => {
      const { parseWorkspaceFileRef } = navigationMod;

      const invalidInputs = [
        "",
        "   ",
        "https://github.com/org/repo/blob/main/src/app.ts",
        "http://localhost:3000/src/index.ts",
        "file:///home/user/app.rs",
        "javascript:alert(1)",
        "mailto:test@example.com",
        "../secrets.env",
        "src/../../etc/passwd",
        "a/b/..",
        "/etc/passwd",
        "/api/workspace/file",
        "C:\\Windows\\System32\\cmd.exe",
        "D:/Projects/app.ts",
        "~/notes.md",
        "console.log",
        "window.localStorage",
        "application/json",
        "v1.2.3",
        "npm run build",
        "foo/bar",
        "@types/react",
        "github.com/org/repo.git",
        "example.com/src/app.ts",
        "crates/jarvisd/src/browser.rs:0",
        "crates/jarvisd/src/browser.rs:abc",
        "src/app.ts#L0",
        "src/app.ts#invalid",
        "src/foo/bar.ts/",
      ];

      for (const sample of invalidInputs) {
        assert.equal(
          parseWorkspaceFileRef(sample),
          null,
          `Expected "${sample}" to be rejected`
        );
      }
    });
  });

  describe("computeDiffStats", () => {
    it("counts added lines, removed lines, and hunks while ignoring file headers", () => {
      const { computeDiffStats } = navigationMod;

      const sampleDiff = [
        "diff --git a/src/app.ts b/src/app.ts",
        "--- a/src/app.ts",
        "+++ b/src/app.ts",
        "@@ -10,4 +10,5 @@",
        " const a = 1;",
        "-const b = 2;",
        "+const b = 3;",
        "+const c = 4;",
        "@@ -30,2 +31,1 @@",
        "-oldCall();",
        " keep();",
      ].join("\n");

      assert.deepEqual(computeDiffStats(sampleDiff), {
        additions: 2,
        deletions: 2,
        hunks: 2,
      });
      assert.deepEqual(computeDiffStats(""), {
        additions: 0,
        deletions: 0,
        hunks: 0,
      });
    });

    it("handles null, undefined, header-only, and multi-hunk diff edge cases via workbench/helpers", () => {
      const { computeDiffStats } = workbenchHelpersMod;

      assert.deepEqual(computeDiffStats(null), { additions: 0, deletions: 0, hunks: 0 });
      assert.deepEqual(computeDiffStats(undefined), { additions: 0, deletions: 0, hunks: 0 });
      assert.deepEqual(
        computeDiffStats(["diff --git a/x.ts b/x.ts", "--- a/x.ts", "+++ b/x.ts"].join("\n")),
        { additions: 0, deletions: 0, hunks: 0 }
      );
      assert.deepEqual(
        computeDiffStats(
          [
            "@@ -1,2 +1,3 @@",
            "+++ b/should-ignore",
            "--- a/should-ignore",
            "++not-a-header",
            "--also-not-a-header",
            "+added",
            "-removed",
            "@@ -10,1 +11,1 @@",
            "+second-hunk-add",
          ].join("\n")
        ),
        { additions: 3, deletions: 2, hunks: 2 }
      );
    });
  });

  describe("navigation/threadPanel submodule", () => {
    it("evicts least-recently-used thread panels when exceeding maxEntries and refreshes touched keys", () => {
      const {
        capThreadPanelMap,
        upsertThreadPanelLRU,
        createDefaultThreadRightPanelState,
        MAX_STORED_THREAD_PANELS,
      } = threadPanelMod;

      let map = {};
      for (let i = 1; i <= 5; i += 1) {
        map = upsertThreadPanelLRU(
          map,
          `thread-${i}`,
          { ...createDefaultThreadRightPanelState("files"), relDir: `dir-${i}` },
          3
        );
      }
      assert.deepEqual(Object.keys(map), ["thread-3", "thread-4", "thread-5"]);

      // Re-touching thread-3 promotes it to MRU so thread-4 gets evicted next
      map = upsertThreadPanelLRU(
        map,
        "thread-3",
        { ...map["thread-3"], activeTab: "work" },
        3
      );
      map = upsertThreadPanelLRU(
        map,
        "thread-6",
        { ...createDefaultThreadRightPanelState("browser"), open: true },
        3
      );
      assert.deepEqual(Object.keys(map), ["thread-5", "thread-3", "thread-6"]);
      assert.equal(map["thread-3"].activeTab, "work");
      assert.deepEqual(Object.keys(capThreadPanelMap(map, 0)), []);

      // Verify store actions enforce MAX_STORED_THREAD_PANELS LRU cap end-to-end
      for (let i = 1; i <= MAX_STORED_THREAD_PANELS + 5; i += 1) {
        navigationMod.navigationActions.openThreadRightPanel(`lru-thread-${i}`, "files");
      }
      const storedKeys = Object.keys(navigationMod.navigationStore.getState().rightPanelByThread);
      assert.equal(storedKeys.length, MAX_STORED_THREAD_PANELS);
      assert.equal(storedKeys.includes("lru-thread-1"), false);
      assert.equal(storedKeys.includes(`lru-thread-${MAX_STORED_THREAD_PANELS + 5}`), true);
    });

    it("normalizes persisted thread panel entries and clamps panel widths safely", () => {
      const {
        normalizeStoredThreadPanelEntry,
        clampRightPanelWidth,
        migrateDefaultThreadPanel,
        DEFAULT_THREAD_PANEL_KEY,
        createDefaultThreadRightPanelState,
      } = threadPanelMod;

      const normalized = normalizeStoredThreadPanelEntry({
        open: true,
        activeTab: "tasks",
        maximized: true,
        highlightLine: -5,
        browserDrawerTab: "network",
        browserTabScope: "all",
      });
      assert.equal(normalized.open, true);
      assert.equal(normalized.activeTab, "work");
      assert.equal(normalized.maximized, false);
      assert.equal(normalized.highlightLine, null);
      assert.equal(normalized.browserDrawerTab, "network");
      assert.equal(normalized.browserTabScope, "all");

      // Width clamping respects min bounds and leaves >=420px for chat canvas
      assert.equal(
        clampRightPanelWidth(100, { tab: "files", sidebarOpen: true, viewportWidth: 1440 }),
        320
      );
      assert.equal(
        clampRightPanelWidth(100, { tab: "browser", sidebarOpen: true, viewportWidth: 1440 }),
        360
      );
      assert.equal(
        clampRightPanelWidth(1200, { tab: "files", sidebarOpen: true, viewportWidth: 1440 }),
        744
      );
      assert.equal(
        clampRightPanelWidth(Number.NaN, { tab: "files", sidebarOpen: true, viewportWidth: 1440 }),
        410
      );

      // Default panel key migrates once to first selected thread without overwriting existing
      const seeded = {
        [DEFAULT_THREAD_PANEL_KEY]: {
          ...createDefaultThreadRightPanelState("browser"),
          open: true,
        },
      };
      const migrated = migrateDefaultThreadPanel(seeded, "thread-first");
      assert.ok(migrated);
      assert.equal(DEFAULT_THREAD_PANEL_KEY in migrated, false);
      assert.equal(migrated["thread-first"].activeTab, "browser");
      assert.equal(migrateDefaultThreadPanel(migrated, "thread-second"), null);
    });
  });

  describe("navigation/routeResolver submodule", () => {
    it("resolves canonical surfaces, colon sub-tabs, and legacy tab migrations", () => {
      const { resolveTargetString, parseInitialDeepLink } = routeResolverMod;

      assert.deepEqual(resolveTargetString("today"), { surface: "home", threadId: null });
      assert.deepEqual(resolveTargetString("browser", { threadId: "t-9" }), {
        surface: "chat",
        threadId: "t-9",
        openBrowser: true,
      });
      assert.deepEqual(resolveTargetString("missions:schedules"), {
        surface: "schedule",
        subTab: "automations",
      });
      assert.deepEqual(resolveTargetString("tasks"), {
        surface: "schedule",
        subTab: "tasks",
      });
      assert.deepEqual(resolveTargetString("swarm", { view: "subagents" }), {
        surface: "activity",
        subTab: "subagents",
      });
      assert.deepEqual(resolveTargetString("kb", { kbPath: "notes/plan.md" }), {
        surface: "workforce",
        subTab: "knowledge",
        kbPath: "notes/plan.md",
      });
      assert.deepEqual(resolveTargetString("mcp"), {
        surface: "settings",
        subTab: "mcp",
      });
      assert.deepEqual(resolveTargetString("settings:unknown"), {
        surface: "settings",
        subTab: "general",
      });
      assert.deepEqual(resolveTargetString("nonexistent-target", { threadId: "t-1" }), {
        surface: "chat",
        threadId: "t-1",
      });

      const prevSearch = globalThis.window.location.search;
      try {
        globalThis.window.location.search = "?tab=browser&thread=t-deep";
        assert.deepEqual(parseInitialDeepLink(), {
          surface: "chat",
          threadId: "t-deep",
          openBrowser: true,
        });
        globalThis.window.location.search =
          "?surface=workforce&sub=knowledge&path=docs/guide.md";
        assert.deepEqual(parseInitialDeepLink(), {
          surface: "workforce",
          subTab: "knowledge",
          agentId: null,
          kbPath: "docs/guide.md",
        });
      } finally {
        globalThis.window.location.search = prevSearch;
      }
    });
  });

  describe("workbench/helpers submodule", () => {
    it("formats paths, sizes, breadcrumbs, language labels, and quick-search results", () => {
      const {
        getBasename,
        formatBytes,
        gitStatusTone,
        getLanguageLabel,
        isImageFilePath,
        buildBreadcrumbs,
        getParentRelDir,
        filterQuickSearchItems,
      } = workbenchHelpersMod;

      assert.equal(getBasename("/home/user/Jarvis/"), "Jarvis");
      assert.equal(getBasename(""), "Workspace");
      assert.equal(formatBytes(512), "512 B");
      assert.equal(formatBytes(2048), "2.0 KB");
      assert.equal(formatBytes(3 * 1024 * 1024), "3.0 MB");
      assert.equal(gitStatusTone("M"), "git-m");
      assert.equal(gitStatusTone("U"), "git-a");
      assert.equal(gitStatusTone("D"), "git-d");
      assert.equal(gitStatusTone("R"), "git-r");
      assert.equal(gitStatusTone("?"), "");
      assert.equal(getLanguageLabel("src/main.rs"), "Rust");
      assert.equal(getLanguageLabel("RightPanel.tsx"), "TSX");
      assert.equal(isImageFilePath("assets/logo.png"), true);
      assert.equal(isImageFilePath("src/app.ts"), false);
      assert.deepEqual(buildBreadcrumbs("apps/jarvis-ui/src"), [
        { label: "apps", path: "apps" },
        { label: "jarvis-ui", path: "apps/jarvis-ui" },
        { label: "src", path: "apps/jarvis-ui/src" },
      ]);
      assert.equal(getParentRelDir("apps/jarvis-ui/src/App.tsx"), "apps/jarvis-ui/src");
      assert.equal(getParentRelDir("README.md"), "");

      const entries = {
        "src/app.ts": { rel_path: "src/app.ts", name: "app.ts", is_dir: false, git_status: "M" },
        "src/app.test.ts": { rel_path: "src/app.test.ts", name: "app.test.ts", is_dir: false },
        "src/app": { rel_path: "src/app", name: "app", is_dir: true },
      };
      const results = filterQuickSearchItems("app.ts:42", entries);
      assert.equal(results[0].rel_path, "src/app.ts");
      assert.equal(results[0].line, 42);

      // Direct-open synthetic entry appended when valid workspace path is not in cache
      const directResults = filterQuickSearchItems("crates/jarvisd/src/main.rs:15", entries);
      assert.equal(directResults.length, 1);
      assert.equal(directResults[0].directOpen, true);
      assert.equal(directResults[0].rel_path, "crates/jarvisd/src/main.rs");
      assert.equal(directResults[0].line, 15);
    });
  });
});

