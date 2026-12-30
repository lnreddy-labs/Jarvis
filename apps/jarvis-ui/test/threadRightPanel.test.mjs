import assert from "node:assert/strict";
import path from "node:path";
import { after, before, beforeEach, describe, it } from "node:test";
import { fileURLToPath } from "node:url";
import { createServer } from "vite";

const appRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

const activeTimeouts = new Set();
const activeIntervals = new Set();
const windowEvents = new EventTarget();
const localStorageMap = new Map();
const sessionStorageMap = new Map();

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

const originalFetch = globalThis.fetch;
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
    focus: () => {},
    addEventListener: windowEvents.addEventListener.bind(windowEvents),
    removeEventListener: windowEvents.removeEventListener.bind(windowEvents),
    dispatchEvent: windowEvents.dispatchEvent.bind(windowEvents),
    setTimeout: (fn, ms, ...args) => {
      const handle = globalThis.setTimeout(() => {
        activeTimeouts.delete(handle);
        fn(...args);
      }, ms);
      if (typeof handle?.unref === "function") handle.unref();
      activeTimeouts.add(handle);
      return handle;
    },
    clearTimeout: (handle) => {
      activeTimeouts.delete(handle);
      globalThis.clearTimeout(handle);
    },
    setInterval: (fn, ms, ...args) => {
      const handle = globalThis.setInterval(fn, ms, ...args);
      if (typeof handle?.unref === "function") handle.unref();
      activeIntervals.add(handle);
      return handle;
    },
    clearInterval: (handle) => {
      activeIntervals.delete(handle);
      globalThis.clearInterval(handle);
    },
  };
  globalThis.document = {
    hidden: false,
    documentElement: {
      dataset: {},
      style: {},
    },
  };
  globalThis.fetch = async () => Promise.reject(new Error("network disabled in unit tests"));
}

function clearTrackedTimers() {
  for (const h of activeTimeouts) globalThis.clearTimeout(h);
  activeTimeouts.clear();
  for (const h of activeIntervals) globalThis.clearInterval(h);
  activeIntervals.clear();
}

describe("thread-aware right panel & browser workbench", () => {
  let viteServer;
  let navigationMod;
  let browserMod;
  let chatMod;
  let activityMod;

  before(async () => {
    installBrowserGlobals();
    viteServer = await createServer({
      root: appRoot,
      logLevel: "error",
      server: { middlewareMode: true, hmr: false, ws: false },
      optimizeDeps: { noDiscovery: true },
    });

    navigationMod = await viteServer.ssrLoadModule("/src/state/navigationStore.ts");
    chatMod = await viteServer.ssrLoadModule("/src/state/chatStore.ts");
    activityMod = await viteServer.ssrLoadModule("/src/state/activityStore.ts");
    browserMod = await viteServer.ssrLoadModule("/src/state/browserStore.ts");
  });

  after(async () => {
    clearTrackedTimers();
    if (viteServer) {
      await viteServer.close();
    }
    globalThis.fetch = originalFetch;
    globalThis.window = originalWindow;
    globalThis.document = originalDocument;
    globalThis.localStorage = originalLocalStorage;
    globalThis.sessionStorage = originalSessionStorage;
  });

  beforeEach(() => {
    clearTrackedTimers();
    localStorageMap.clear();
    sessionStorageMap.clear();
    globalThis.window.innerWidth = 1440;

    chatMod.chatStore.setState({
      threads: [
        {
          id: "thread-a",
          title: "Billing Flow",
          agent_id: "jarvis",
          created_at: new Date().toISOString(),
          updated_at: new Date().toISOString(),
        },
        {
          id: "thread-b",
          title: "Refactor API",
          agent_id: "jarvis",
          created_at: new Date().toISOString(),
          updated_at: new Date().toISOString(),
        },
      ],
      selectedThreadId: "thread-a",
      secondaryThreadId: null,
      messages: [],
      secondaryMessages: [],
      threadUsageById: {},
      streamingByThread: {},
      reasoningByThread: {},
    });

    navigationMod.navigationStore.setState({
      activeSurface: "chat",
      previousSurface: "chat",
      sidebarOpen: true,
      rightPanelByThread: {},
      rightPanelWidthByMode: { browser: 520, workbench: 410 },
      inspectorOpen: false,
      rightPanelTab: "files",
      rightPanelWidth: 410,
      rightPanelMaximized: false,
    });

    activityMod.activityStore.setState({
      approvals: [],
      clarifications: [],
      rules: [],
      runs: [],
      subagents: [],
      subagentStreamingById: {},
      subagentReasoningById: {},
      a2aTasks: [],
      events: [],
      policyAuditEvents: [],
    });

    browserMod.browserStore.setState({
      stageOpen: false,
      stageWidth: 520,
      stageMaximized: false,
      autoOpenOnAgentBrowse: true,
      pipDismissed: false,
      pipDismissedKey: null,
      status: null,
      isAgentBrowsing: false,
      controlOwner: "agent",
      needsHumanControl: false,
      handoffReason: null,
      handoffUrl: null,
      handoffAgentId: null,
      handoffThreadId: null,
      handoffTabId: null,
      handoffs: [],
      tabControlOwners: {},
      isolatedThreads: [],
      activeDomain: null,
      liveActionLabel: null,
      liveActionAgent: null,
      liveActionUpdatedAt: 0,
      byThread: {},
      controlBusy: false,
      popoutBusy: false,
      isolationBusy: false,
      pendingChatScreenshot: null,
    });
  });

  it("isolates open/closed, active tab, browser tab ID, and file state per thread", () => {
    const { navigationActions, navigationStore, getThreadRightPanelState } = navigationMod;
    const { chatActions } = chatMod;

    // Thread A: open Browser tab pointing to tab-1
    navigationActions.openThreadRightPanel("thread-a", "browser", {
      browserTabId: "tab-1",
      fromUser: true,
    });
    navigationActions.patchThreadRightPanelState("thread-a", {
      filesViewMode: "diff",
      selectedFilePath: "src/billing.ts",
    });

    assert.equal(navigationStore.getState().inspectorOpen, true);
    assert.equal(navigationStore.getState().rightPanelTab, "browser");
    assert.equal(browserMod.browserStore.getState().stageOpen, true);

    // Switch to Thread B: panel starts closed and does NOT inherit Thread A's Browser stage
    chatActions.setSelectedThreadId("thread-b");
    assert.equal(navigationStore.getState().inspectorOpen, false);
    assert.equal(browserMod.browserStore.getState().stageOpen, false);

    // Open Work tab in Thread B
    navigationActions.openThreadRightPanel("thread-b", "work", { fromUser: true });
    navigationActions.patchThreadRightPanelState("thread-b", {
      selectedFilePath: "src/api.ts",
    });

    assert.equal(navigationStore.getState().inspectorOpen, true);
    assert.equal(navigationStore.getState().rightPanelTab, "work");
    assert.equal(browserMod.browserStore.getState().stageOpen, false);

    // Switch back to Thread A: restores Browser tab, tab-1, and billing.ts diff state
    chatActions.setSelectedThreadId("thread-a");
    const panelA = getThreadRightPanelState(navigationStore.getState(), "thread-a");
    assert.equal(panelA.open, true);
    assert.equal(panelA.activeTab, "browser");
    assert.equal(panelA.browserTabId, "tab-1");
    assert.equal(panelA.filesViewMode, "diff");
    assert.equal(panelA.selectedFilePath, "src/billing.ts");
    assert.equal(navigationStore.getState().inspectorOpen, true);
    assert.equal(navigationStore.getState().rightPanelTab, "browser");
    assert.equal(browserMod.browserStore.getState().stageOpen, true);
  });

  it("never hijacks the active thread when a background thread requests browser open or handoff", () => {
    const { navigationStore, getThreadRightPanelState } = navigationMod;
    const { browserStore, selectBackgroundBrowserPiP, selectThreadBrowserView } = browserMod;
    const { activityStore } = activityMod;
    const { chatActions } = chatMod;

    // User is actively working in Thread B with Files open
    chatActions.setSelectedThreadId("thread-b");
    navigationMod.navigationActions.openThreadRightPanel("thread-b", "files", { fromUser: true });

    // Background Thread A emits browser.open_requested and browser.handoff_requested
    const nowIso = new Date().toISOString();
    activityStore.setState({
      events: [
        {
          id: "evt-handoff-a",
          seq: 2,
          topic: "browser.handoff_requested",
          kind: "browser.handoff_requested",
          agent_id: "jarvis",
          thread_id: "thread-a",
          created_at: nowIso,
          payload: {
            thread_id: "thread-a",
            tab_id: "tab-auth-a",
            reason: "Complete OAuth sign-in",
            url: "https://accounts.example.com/login",
          },
        },
        {
          id: "evt-open-a",
          seq: 1,
          topic: "browser.open_requested",
          kind: "browser.open_requested",
          agent_id: "jarvis",
          thread_id: "thread-a",
          created_at: nowIso,
          payload: {
            thread_id: "thread-a",
            tab_id: "tab-auth-a",
            url: "https://accounts.example.com/login",
          },
        },
      ],
    });

    // Active Thread B must NOT be hijacked to Browser!
    assert.equal(chatMod.chatStore.getState().selectedThreadId, "thread-b");
    const panelB = getThreadRightPanelState(navigationStore.getState(), "thread-b");
    assert.equal(panelB.open, true);
    assert.equal(panelB.activeTab, "files");
    assert.equal(browserStore.getState().stageOpen, false);

    // Background Thread A has its browser panel staged for when the user switches to it
    const panelA = getThreadRightPanelState(navigationStore.getState(), "thread-a");
    assert.equal(panelA.open, true);
    assert.equal(panelA.activeTab, "browser");
    assert.equal(panelA.browserTabId, "tab-auth-a");

    // Thread B's browser view does NOT show Thread A's handoff banner
    const viewB = selectThreadBrowserView(
      browserStore.getState(),
      navigationStore.getState(),
      "thread-b"
    );
    assert.equal(viewB.needsHumanControl, false);

    // Thread A's browser view DOES show the handoff
    const viewA = selectThreadBrowserView(
      browserStore.getState(),
      navigationStore.getState(),
      "thread-a"
    );
    assert.equal(viewA.needsHumanControl, true);
    assert.equal(viewA.handoffReason, "Complete OAuth sign-in");

    // Background BrowserPiP surfaces Thread A's handoff while user is in Thread B
    const pip = selectBackgroundBrowserPiP(
      browserStore.getState(),
      navigationStore.getState(),
      "thread-b"
    );
    assert.equal(pip.visible, true);
    assert.equal(pip.targetThreadId, "thread-a");
    assert.equal(pip.targetTabId, "tab-auth-a");
    assert.equal(pip.isHandoff, true);
    assert.equal(pip.activeDomain, "accounts.example.com");
  });

  it("isolates thread browser tabs and local snapshots per thread", () => {
    const { browserActions, browserStore, selectThreadBrowserView } = browserMod;
    const { navigationStore } = navigationMod;

    browserStore.setState({
      status: {
        running: true,
        managed: true,
        cdp_port: 9222,
        cdp_url: "http://127.0.0.1:9222",
        active_target_id: "tab-a1",
        tabs: [
          {
            id: "tab-a1",
            title: "Stripe",
            url: "https://dashboard.stripe.com",
            owner_thread_id: "thread-a",
            is_agent_tab: true,
          },
          {
            id: "tab-b1",
            title: "GitHub PR",
            url: "https://github.com/org/repo/pull/1",
            owner_thread_id: "thread-b",
            is_agent_tab: false,
          },
        ],
      },
    });

    browserActions.addLocalSnapshot("thread-a", {
      data_url: "data:image/png;base64,AAA",
      mime_type: "image/png",
      label: "Stripe shot",
    });

    const viewA = selectThreadBrowserView(browserStore.getState(), navigationStore.getState(), "thread-a");
    const viewB = selectThreadBrowserView(browserStore.getState(), navigationStore.getState(), "thread-b");

    assert.equal(viewA.threadTabCount, 1);
    assert.equal(viewA.localSnapshots.length, 1);
    assert.equal(viewA.localSnapshots[0].label, "Stripe shot");

    assert.equal(viewB.threadTabCount, 1);
    assert.equal(viewB.localSnapshots.length, 0);
  });

  it("clamps right panel width cleanly against viewport and sidebar width without crushing Chat", () => {
    const { clampRightPanelWidth } = navigationMod;

    // 1440px viewport with sidebar open (276px) + min Chat (420px) => max 744px
    globalThis.window.innerWidth = 1440;
    assert.equal(clampRightPanelWidth(1200, { tab: "browser", sidebarOpen: true }), 744);
    assert.equal(clampRightPanelWidth(100, { tab: "browser", sidebarOpen: true }), 360);

    // With sidebar collapsed on 1440px => max min(floor(1440*0.72)=1036, 1440 - 420 = 1020) = 1020px
    assert.equal(clampRightPanelWidth(1200, { tab: "browser", sidebarOpen: false }), 1020);

    // On narrower 1150px desktop window with sidebar open => max 1150 - 276 - 420 = 454px
    globalThis.window.innerWidth = 1150;
    assert.equal(clampRightPanelWidth(700, { tab: "files", sidebarOpen: true }), 454);
  });

  it("prunes thread right panel and browser activity when a thread is cleaned up", () => {
    const { navigationActions, navigationStore } = navigationMod;
    const { browserActions, browserStore } = browserMod;

    navigationActions.openThreadRightPanel("thread-a", "browser", {
      browserTabId: "tab-a1",
      fromUser: true,
    });
    browserActions.addLocalSnapshot("thread-a", {
      data_url: "data:image/png;base64,BBB",
      mime_type: "image/png",
      label: "Shot",
    });

    assert.ok(navigationStore.getState().rightPanelByThread["thread-a"]);
    assert.ok(browserStore.getState().byThread["thread-a"]);

    navigationActions.pruneThreadRightPanel("thread-a");
    browserActions.pruneThreadBrowser("thread-a");

    assert.equal(navigationStore.getState().rightPanelByThread["thread-a"], undefined);
    assert.equal(browserStore.getState().byThread["thread-a"], undefined);
  });

  it("isolates Thread A human handoff from concurrent Thread B live browsing and supports targeted handback", () => {
    const {
      browserActions,
      browserStore,
      handleBrowserBusEvent,
      selectBackgroundBrowserPiP,
      selectBrowserControlForView,
      selectThreadBrowserView,
    } = browserMod;
    const { navigationStore } = navigationMod;
    const now = Date.now();
    const nowIso = new Date(now).toISOString();

    // Seed shared Chromium with tabs owned by Thread A (2 tabs) and Thread B (1 tab)
    browserActions.setStatus({
      running: true,
      managed: true,
      cdp_endpoint: "http://127.0.0.1:9333",
      browser_binary: "/usr/bin/chromium",
      profile_dir: "/tmp/profile",
      viewport_width: 1280,
      viewport_height: 840,
      active_target_id: "tab-b1",
      control_owner: "agent",
      handoff_reason: null,
      handoff_url: null,
      handoff_agent_id: null,
      handoff_thread_id: null,
      handoff_tab_id: null,
      handoffs: [],
      tab_control_owners: {},
      tabs: [
        {
          id: "tab-a1",
          title: "Okta SSO",
          url: "https://sso.example.com/login",
          owner_thread_id: "thread-a",
          is_agent_tab: true,
          control_owner: "agent",
        },
        {
          id: "tab-a2",
          title: "Billing Docs",
          url: "https://docs.example.com/billing",
          owner_thread_id: "thread-a",
          is_agent_tab: true,
          control_owner: "agent",
        },
        {
          id: "tab-b1",
          title: "docs.rs",
          url: "https://docs.rs/tokio",
          owner_thread_id: "thread-b",
          is_agent_tab: true,
          control_owner: "agent",
        },
      ],
    });

    // Thread B begins actively browsing docs.rs
    handleBrowserBusEvent({
      id: "evt-b-action-1",
      topic: "browser.action",
      kind: "custom_topic",
      agent_id: "researcher",
      thread_id: "thread-b",
      created_at: nowIso,
      payload: {
        tool: "browser_navigate",
        label: "Navigating to docs.rs",
        url: "https://docs.rs/tokio",
        agent_id: "researcher",
        thread_id: "thread-b",
        tab_id: "tab-b1",
        timestamp_ms: now,
      },
    });

    // Thread A pauses for human SSO handoff on tab-a1
    handleBrowserBusEvent({
      id: "evt-a-handoff-1",
      topic: "browser.handoff_requested",
      kind: "browser.handoff_requested",
      agent_id: "jarvis",
      thread_id: "thread-a",
      created_at: nowIso,
      payload: {
        thread_id: "thread-a",
        tab_id: "tab-a1",
        agent_id: "jarvis",
        reason: "Complete Okta SSO",
        url: "https://sso.example.com/login",
      },
    });

    // Thread A shows human control + handoff banner, while Thread B stays live browsing!
    const viewA = selectThreadBrowserView(
      browserStore.getState(),
      navigationStore.getState(),
      "thread-a"
    );
    const viewB = selectThreadBrowserView(
      browserStore.getState(),
      navigationStore.getState(),
      "thread-b"
    );

    assert.equal(viewA.controlOwner, "human");
    assert.equal(viewA.needsHumanControl, true);
    assert.equal(viewA.handoffReason, "Complete Okta SSO");
    assert.equal(viewA.handoffTabId, "tab-a1");
    assert.equal(viewA.isAgentBrowsing, false);

    assert.equal(viewB.controlOwner, "agent");
    assert.equal(viewB.needsHumanControl, false);
    assert.equal(viewB.handoffReason, null);
    assert.equal(viewB.isAgentBrowsing, true);
    assert.equal(viewB.liveActionLabel, "Navigating to docs.rs");

    // Per-tab control resolution isolates tab-a1 from sibling tab-a2 and Thread B's tab-b1
    assert.equal(
      selectBrowserControlForView(browserStore.getState(), "thread-a", "tab-a1").controlOwner,
      "human"
    );
    assert.equal(
      selectBrowserControlForView(browserStore.getState(), "thread-a", "tab-a2").controlOwner,
      "agent"
    );
    assert.equal(
      selectBrowserControlForView(browserStore.getState(), "thread-b", "tab-b1").controlOwner,
      "agent"
    );

    // Subsequent status poll with Thread A's handoff + Thread B's fresh action preserves Thread B browsing
    browserActions.setStatus({
      running: true,
      managed: true,
      cdp_endpoint: "http://127.0.0.1:9333",
      browser_binary: "/usr/bin/chromium",
      profile_dir: "/tmp/profile",
      viewport_width: 1280,
      viewport_height: 840,
      active_target_id: "tab-b1",
      control_owner: "human",
      handoff_reason: "Complete Okta SSO",
      handoff_url: "https://sso.example.com/login",
      handoff_agent_id: "jarvis",
      handoff_thread_id: "thread-a",
      handoff_tab_id: "tab-a1",
      handoffs: [
        {
          scope_key: "tab:tab-a1",
          tab_id: "tab-a1",
          thread_id: "thread-a",
          agent_id: "jarvis",
          reason: "Complete Okta SSO",
          url: "https://sso.example.com/login",
          started_at_ms: now,
        },
      ],
      tab_control_owners: { "tab-a1": "human" },
      last_action: {
        tool: "browser_click",
        label: 'Clicking "Runtime"',
        url: "https://docs.rs/tokio",
        agent_id: "researcher",
        thread_id: "thread-b",
        timestamp_ms: Date.now(),
      },
      tabs: [
        {
          id: "tab-a1",
          title: "Okta SSO",
          url: "https://sso.example.com/login",
          owner_thread_id: "thread-a",
          is_agent_tab: true,
          control_owner: "human",
          handoff_reason: "Complete Okta SSO",
        },
        {
          id: "tab-a2",
          title: "Billing Docs",
          url: "https://docs.example.com/billing",
          owner_thread_id: "thread-a",
          is_agent_tab: true,
          control_owner: "agent",
        },
        {
          id: "tab-b1",
          title: "docs.rs",
          url: "https://docs.rs/tokio",
          owner_thread_id: "thread-b",
          is_agent_tab: true,
          control_owner: "agent",
        },
      ],
    });

    const viewBAfterPoll = selectThreadBrowserView(
      browserStore.getState(),
      navigationStore.getState(),
      "thread-b"
    );
    assert.equal(viewBAfterPoll.controlOwner, "agent");
    assert.equal(viewBAfterPoll.isAgentBrowsing, true);
    assert.equal(viewBAfterPoll.liveActionLabel, 'Clicking "Runtime"');

    // Now Thread B ALSO requests human handoff concurrently on tab-b1
    handleBrowserBusEvent({
      id: "evt-b-handoff-2",
      topic: "browser.handoff_requested",
      kind: "browser.handoff_requested",
      agent_id: "researcher",
      thread_id: "thread-b",
      created_at: nowIso,
      payload: {
        thread_id: "thread-b",
        tab_id: "tab-b1",
        agent_id: "researcher",
        reason: "Approve GitHub MFA",
        url: "https://github.com/sessions/two-factor",
      },
    });
    assert.equal(browserStore.getState().handoffs.length, 2);

    // Targeted handback of ONLY Thread A (tab-a1) leaves Thread B's handoff intact
    handleBrowserBusEvent({
      id: "evt-a-handback-3",
      topic: "browser.control_changed",
      kind: "custom_topic",
      agent_id: "jarvis",
      thread_id: "thread-a",
      created_at: nowIso,
      payload: {
        control_owner: "human",
        target_control_owner: "agent",
        handoff_thread_id: "thread-a",
        tab_id: "tab-a1",
      },
    });

    const viewAResumed = selectThreadBrowserView(
      browserStore.getState(),
      navigationStore.getState(),
      "thread-a"
    );
    const viewBStillPaused = selectThreadBrowserView(
      browserStore.getState(),
      navigationStore.getState(),
      "thread-b"
    );
    assert.equal(viewAResumed.controlOwner, "agent");
    assert.equal(viewAResumed.needsHumanControl, false);
    assert.equal(viewBStillPaused.controlOwner, "human");
    assert.equal(viewBStillPaused.needsHumanControl, true);
    assert.equal(viewBStillPaused.handoffReason, "Approve GitHub MFA");

    // While user is on Thread A, BrowserPiP surfaces Thread B's remaining pending handoff
    const pipOnA = selectBackgroundBrowserPiP(
      browserStore.getState(),
      navigationStore.getState(),
      "thread-a"
    );
    assert.equal(pipOnA.visible, true);
    assert.equal(pipOnA.targetThreadId, "thread-b");
    assert.equal(pipOnA.targetTabId, "tab-b1");
    assert.equal(pipOnA.isHandoff, true);
    assert.equal(pipOnA.caption, "Approve GitHub MFA");
  });

  it("hydrates isolated_threads from BrowserStatus and scopes isThreadIsolated per thread", () => {
    const { browserActions, browserStore, selectThreadBrowserView } = browserMod;
    const { navigationStore } = navigationMod;

    browserActions.setStatus({
      running: true,
      managed: true,
      cdp_endpoint: "http://127.0.0.1:9333",
      browser_binary: "/usr/bin/chromium",
      profile_dir: "/tmp/profile",
      viewport_width: 1280,
      viewport_height: 840,
      active_target_id: "tab-iso-a",
      isolated_threads: ["thread-a"],
      tabs: [
        {
          id: "tab-iso-a",
          title: "Account A",
          url: "https://mail.example.com",
          owner_thread_id: "thread-a",
          browser_context_id: "ctx-a-001",
          isolated: true,
        },
        {
          id: "tab-shared-b",
          title: "Shared Docs",
          url: "https://docs.example.com",
          owner_thread_id: "thread-b",
          isolated: false,
        },
      ],
    });

    assert.deepEqual(browserStore.getState().isolatedThreads, ["thread-a"]);

    const viewA = selectThreadBrowserView(
      browserStore.getState(),
      navigationStore.getState(),
      "thread-a"
    );
    const viewB = selectThreadBrowserView(
      browserStore.getState(),
      navigationStore.getState(),
      "thread-b"
    );
    const viewNone = selectThreadBrowserView(
      browserStore.getState(),
      navigationStore.getState(),
      null
    );

    assert.equal(viewA.isThreadIsolated, true);
    assert.equal(viewA.threadTabs[0].isolated, true);
    assert.equal(viewA.threadTabs[0].browser_context_id, "ctx-a-001");
    assert.equal(viewB.isThreadIsolated, false);
    assert.equal(viewNone.isThreadIsolated, false);

    // Stopping Chromium preserves isolated_threads preferences reported by backend
    browserActions.setStatus({
      running: false,
      managed: true,
      cdp_endpoint: "http://127.0.0.1:9333",
      browser_binary: "/usr/bin/chromium",
      profile_dir: "/tmp/profile",
      viewport_width: 1280,
      viewport_height: 840,
      active_target_id: null,
      isolated_threads: ["thread-a"],
      tabs: [],
    });

    assert.equal(
      selectThreadBrowserView(browserStore.getState(), navigationStore.getState(), "thread-a")
        .isThreadIsolated,
      true
    );
    assert.equal(
      selectThreadBrowserView(browserStore.getState(), navigationStore.getState(), "thread-b")
        .isThreadIsolated,
      false
    );

    // Pruning thread-a clears its isolated flag from store
    browserActions.pruneThreadBrowser("thread-a");
    assert.deepEqual(browserStore.getState().isolatedThreads, []);
    assert.equal(
      selectThreadBrowserView(browserStore.getState(), navigationStore.getState(), "thread-a")
        .isThreadIsolated,
      false
    );
  });

  it("toggles per-thread isolation via POST /api/browser/isolation and rolls back cleanly on error", async () => {
    const { browserActions, browserStore, handleBrowserBusEvent, selectThreadBrowserView } =
      browserMod;
    const { navigationStore } = navigationMod;
    const clientMod = await viteServer.ssrLoadModule("/src/lib/client.ts");

    const calls = [];
    const prevFetch = globalThis.fetch;
    try {
      globalThis.fetch = async (url, init = {}) => {
        const parsedBody = init.body ? JSON.parse(String(init.body)) : null;
        calls.push({ url: String(url), method: init.method ?? "GET", body: parsedBody });

        if (String(url).endsWith("/api/browser/isolation")) {
          if (parsedBody.thread_id === "thread-fail") {
            return new Response(JSON.stringify({ error: "cdp unavailable" }), {
              status: 500,
              headers: { "content-type": "application/json" },
            });
          }
          const nextThreads = parsedBody.isolated ? [parsedBody.thread_id] : [];
          return new Response(
            JSON.stringify({
              ok: true,
              thread_id: parsedBody.thread_id,
              isolated: parsedBody.isolated,
              status: {
                running: true,
                managed: true,
                cdp_endpoint: "http://127.0.0.1:9333",
                browser_binary: "/usr/bin/chromium",
                profile_dir: "/tmp/profile",
                viewport_width: 1280,
                viewport_height: 840,
                active_target_id: "tab-a1",
                isolated_threads: nextThreads,
                tabs: [],
              },
            }),
            { status: 200, headers: { "content-type": "application/json" } }
          );
        }

        if (String(url).endsWith("/api/browser/tabs")) {
          return new Response(
            JSON.stringify({
              id: "tab-new-iso",
              title: "New Tab",
              url: parsedBody.url || "about:blank",
              owner_thread_id: parsedBody.thread_id,
              isolated: Boolean(parsedBody.isolated),
              browser_context_id: parsedBody.isolated ? "ctx-thread-a" : null,
            }),
            { status: 200, headers: { "content-type": "application/json" } }
          );
        }

        return new Response(JSON.stringify({}), {
          status: 200,
          headers: { "content-type": "application/json" },
        });
      };

      // Enable isolation for Thread A only
      const statusOn = await browserActions.setThreadIsolation("thread-a", true);
      assert.ok(statusOn);
      assert.equal(calls[0].method, "POST");
      assert.ok(calls[0].url.endsWith("/api/browser/isolation"));
      assert.deepEqual(calls[0].body, { thread_id: "thread-a", isolated: true });

      assert.equal(
        selectThreadBrowserView(browserStore.getState(), navigationStore.getState(), "thread-a")
          .isThreadIsolated,
        true
      );
      assert.equal(
        selectThreadBrowserView(browserStore.getState(), navigationStore.getState(), "thread-b")
          .isThreadIsolated,
        false
      );
      assert.equal(browserStore.getState().isolationBusy, false);

      // newBrowserTab forwards `isolated` flag when provided
      const createdTab = await clientMod.jarvisClient.newBrowserTab("https://app.example.com", {
        thread_id: "thread-a",
        label: "Billing Flow",
        isolated: true,
      });
      assert.equal(createdTab.isolated, true);
      assert.equal(createdTab.browser_context_id, "ctx-thread-a");
      assert.deepEqual(calls[1].body, {
        url: "https://app.example.com",
        thread_id: "thread-a",
        label: "Billing Flow",
        isolated: true,
      });

      // Server failure rolls back optimistic isolation state cleanly
      const failedRes = await browserActions.setThreadIsolation("thread-fail", true);
      assert.equal(failedRes, null);
      assert.deepEqual(browserStore.getState().isolatedThreads, ["thread-a"]);
      assert.equal(browserStore.getState().isolationBusy, false);

      // Bus event `browser.isolation_changed` updates state in real time
      handleBrowserBusEvent({
        id: "evt-iso-b",
        topic: "browser.isolation_changed",
        kind: "custom_topic",
        thread_id: "thread-b",
        created_at: new Date().toISOString(),
        payload: {
          thread_id: "thread-b",
          isolated: true,
        },
      });
      assert.equal(
        selectThreadBrowserView(browserStore.getState(), navigationStore.getState(), "thread-b")
          .isThreadIsolated,
        true
      );

      // Disable isolation for Thread A leaves Thread B unaffected if backend returns updated list
      const statusOff = await browserActions.setThreadIsolation("thread-a", false);
      assert.ok(statusOff);
      assert.deepEqual(calls[3].body, { thread_id: "thread-a", isolated: false });
      assert.equal(
        selectThreadBrowserView(browserStore.getState(), navigationStore.getState(), "thread-a")
          .isThreadIsolated,
        false
      );
    } finally {
      globalThis.fetch = prevFetch;
    }
  });
});


