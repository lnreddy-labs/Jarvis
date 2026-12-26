import assert from "node:assert/strict";
import path from "node:path";
import { after, before, beforeEach, describe, it } from "node:test";
import { fileURLToPath } from "node:url";
import { createServer } from "vite";

const appRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

// Track every timer created through `window.setTimeout` / `window.setInterval`
// so tests never leak open handles or timers into Node's event loop.
const activeTimeouts = new Set();
const activeIntervals = new Set();
const windowEvents = new EventTarget();
const storageMap = new Map();
const createdNotifications = [];

const mockLocalStorage = {
  getItem: (key) => (storageMap.has(String(key)) ? storageMap.get(String(key)) : null),
  setItem: (key, value) => {
    storageMap.set(String(key), String(value));
  },
  removeItem: (key) => {
    storageMap.delete(String(key));
  },
  clear: () => {
    storageMap.clear();
  },
};

class MockNotification {
  static permission = "granted";
  static async requestPermission() {
    return "granted";
  }

  constructor(title, options = {}) {
    this.title = title;
    this.options = options;
    this.onclick = null;
    this.closed = false;
    createdNotifications.push(this);
  }

  close() {
    this.closed = true;
  }
}

const originalFetch = globalThis.fetch;
const originalWindow = globalThis.window;
const originalDocument = globalThis.document;
const originalLocalStorage = globalThis.localStorage;
const originalNotification = globalThis.Notification;

function installBrowserGlobals() {
  globalThis.localStorage = mockLocalStorage;
  globalThis.window = {
    localStorage: mockLocalStorage,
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
  globalThis.Notification = MockNotification;
  // Reject background refresh fetches deterministically so async store refreshes
  // never race with or overwrite synchronous eventDispatcher state updates.
  globalThis.fetch = async () => Promise.reject(new Error("network disabled in unit tests"));
}

function clearTrackedTimers() {
  for (const h of activeTimeouts) globalThis.clearTimeout(h);
  activeTimeouts.clear();
  for (const h of activeIntervals) globalThis.clearInterval(h);
  activeIntervals.clear();
}

function makeEvent(overrides) {
  return {
    id: `evt-${Math.random().toString(36).slice(2, 10)}`,
    topic: "test.topic",
    kind: "custom_topic",
    agent_id: "jarvis",
    thread_id: null,
    run_id: null,
    mission_id: null,
    correlation: null,
    payload: null,
    created_at: "2026-12-26T00:00:00Z",
    ...overrides,
  };
}

let viteServer;
let eventDispatcherMod;
let chatStoreMod;
let activityStoreMod;
let missionsStoreMod;
let navigationStoreMod;
let browserStoreMod;
let homeStoreMod;
let connectionStoreMod;
let workforceStoreMod;
let toastMod;

describe("eventDispatcher", () => {
  before(async () => {
    // Reject background refresh fetches deterministically before loading modules
    // so async store refreshes never race with or overwrite synchronous updates.
    globalThis.fetch = async () => Promise.reject(new Error("network disabled in unit tests"));

    // Load the Vite SSR module graph while `window` is still undefined so
    // `browserStore`'s top-level `initBrowserEventSubscription()` safely no-ops
    // during circular store initialization (`activityStore -> missionsStore -> navigationStore -> browserStore`).
    viteServer = await createServer({
      root: appRoot,
      configFile: false,
      server: { middlewareMode: true, ws: false, hmr: false, watch: null },
      appType: "custom",
      logLevel: "silent",
      optimizeDeps: { noDiscovery: true },
    });

    eventDispatcherMod = await viteServer.ssrLoadModule("/src/state/eventDispatcher.ts");
    chatStoreMod = await viteServer.ssrLoadModule("/src/state/chatStore.ts");
    activityStoreMod = await viteServer.ssrLoadModule("/src/state/activityStore.ts");
    missionsStoreMod = await viteServer.ssrLoadModule("/src/state/missionsStore.ts");
    navigationStoreMod = await viteServer.ssrLoadModule("/src/state/navigationStore.ts");
    browserStoreMod = await viteServer.ssrLoadModule("/src/state/browserStore.ts");
    homeStoreMod = await viteServer.ssrLoadModule("/src/state/homeStore.ts");
    connectionStoreMod = await viteServer.ssrLoadModule("/src/state/connectionStore.ts");
    workforceStoreMod = await viteServer.ssrLoadModule("/src/state/workforceStore.ts");
    toastMod = await viteServer.ssrLoadModule("/src/lib/toast.ts");

    installBrowserGlobals();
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
    globalThis.Notification = originalNotification;
  });

  beforeEach(() => {
    storageMap.clear();
    createdNotifications.length = 0;
    globalThis.document.hidden = false;

    chatStoreMod.chatStore.setState({
      threads: [],
      selectedThreadId: null,
      secondaryThreadId: null,
      messages: [],
      secondaryMessages: [],
      threadUsageById: {},
      streamingByThread: {},
      reasoningByThread: {},
    });
    activityStoreMod.activityStore.setState({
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
    missionsStoreMod.missionsStore.setState({
      missions: [],
      missionDetailById: {},
      selectedMissionId: null,
      deliverables: [],
      swarms: [],
      swarmRevision: 0,
    });
    navigationStoreMod.navigationStore.setState({
      activeSurface: "chat",
      previousSurface: "chat",
      missionsSubTab: "active",
      activitySubTab: "approvals",
      splitMode: false,
    });
    browserStoreMod.browserStore.setState({
      stageOpen: false,
    });
    homeStoreMod.homeStore.setState({ todayRevision: 0 });
    connectionStoreMod.connectionStore.setState({ voiceRevision: 0 });
    workforceStoreMod.workforceStore.setState({ kbRevision: 0 });
  });

  it("normalizes notification source kinds and builds dedupe keys", () => {
    const { normalizeNotificationSourceKind, buildNotificationDedupeKey } = eventDispatcherMod;

    assert.equal(normalizeNotificationSourceKind("approval"), "approval_requested");
    assert.equal(normalizeNotificationSourceKind("clarification"), "clarification_requested");
    assert.equal(normalizeNotificationSourceKind("waiting_auth"), "agent_waiting_for_auth");
    assert.equal(normalizeNotificationSourceKind("run_failed"), "agent_run_failed");
    assert.equal(normalizeNotificationSourceKind("budget"), "mission_budget_exceeded");
    assert.equal(normalizeNotificationSourceKind("  "), "notification");
    assert.equal(normalizeNotificationSourceKind(null), "notification");

    assert.equal(
      buildNotificationDedupeKey("approval", "t-1", "r-1", "e-1"),
      "approval_requested:t-1"
    );
    assert.equal(
      buildNotificationDedupeKey("failed", null, "r-2", "e-2"),
      "agent_run_failed:r-2"
    );
    assert.equal(
      buildNotificationDedupeKey(undefined, null, null, undefined),
      "notification:global"
    );
  });

  it("routes navigateFromNotification targets to the right surfaces and stores", () => {
    const { navigateFromNotification } = eventDispatcherMod;

    navigateFromNotification("agent_waiting_for_auth", "thread-auth");
    assert.equal(chatStoreMod.chatStore.getState().selectedThreadId, "thread-auth");
    assert.equal(navigationStoreMod.navigationStore.getState().activeSurface, "chat");
    assert.equal(browserStoreMod.browserStore.getState().stageOpen, true);

    navigateFromNotification("mission_budget_exceeded", null, "missions", "mission-42");
    assert.equal(missionsStoreMod.missionsStore.getState().selectedMissionId, "mission-42");
    assert.equal(navigationStoreMod.navigationStore.getState().activeSurface, "missions");
    assert.equal(navigationStoreMod.navigationStore.getState().missionsSubTab, "active");

    navigateFromNotification("approval_requested", "thread-appr");
    assert.equal(chatStoreMod.chatStore.getState().selectedThreadId, "thread-appr");
    assert.equal(navigationStoreMod.navigationStore.getState().activeSurface, "activity");
    assert.equal(navigationStoreMod.navigationStore.getState().activitySubTab, "approvals");

    navigateFromNotification("agent_run_failed", null);
    assert.equal(navigationStoreMod.navigationStore.getState().activeSurface, "activity");
    assert.equal(navigationStoreMod.navigationStore.getState().activitySubTab, "traces");
  });

  it("handles streaming message and reasoning deltas without polluting durable event ring", () => {
    const { handleEvent, dispose } = eventDispatcherMod.createEventDispatcher();

    handleEvent(
      makeEvent({
        kind: "message_delta",
        thread_id: "t-1",
        payload: { delta: "Hello " },
      })
    );
    handleEvent(
      makeEvent({
        kind: "message_delta",
        thread_id: "t-1",
        payload: { delta: "Jarvis!" },
      })
    );
    assert.equal(chatStoreMod.chatStore.getState().streamingByThread["t-1"], "Hello Jarvis!");

    handleEvent(
      makeEvent({
        kind: "assistant_stream_delta",
        thread_id: "t-1",
        payload: { full_text: "Replaced text" },
      })
    );
    assert.equal(chatStoreMod.chatStore.getState().streamingByThread["t-1"], "Replaced text");

    handleEvent(
      makeEvent({
        kind: "reasoning_delta",
        thread_id: "t-1",
        payload: { text: "Thinking step 1" },
      })
    );
    assert.equal(chatStoreMod.chatStore.getState().reasoningByThread["t-1"], "Thinking step 1");

    // Subagent streaming and reasoning route to activityStore
    handleEvent(
      makeEvent({
        kind: "message_delta",
        thread_id: "t-1",
        payload: { subagent_record_id: "sub-1", delta: "Sub output" },
      })
    );
    handleEvent(
      makeEvent({
        kind: "reasoning_delta",
        thread_id: "t-1",
        payload: { subagent_record_id: "sub-1", text: "Sub thought" },
      })
    );
    assert.equal(activityStoreMod.activityStore.getState().subagentStreamingById["sub-1"], "Sub output");
    assert.equal(activityStoreMod.activityStore.getState().subagentReasoningById["sub-1"], "Sub thought");

    // Clear stream buffers on done/clear
    handleEvent(makeEvent({ kind: "message_delta", thread_id: "t-1", payload: { done: true } }));
    handleEvent(makeEvent({ kind: "reasoning_delta", thread_id: "t-1", payload: { clear: true } }));
    assert.equal("t-1" in chatStoreMod.chatStore.getState().streamingByThread, false);
    assert.equal("t-1" in chatStoreMod.chatStore.getState().reasoningByThread, false);

    // Ephemeral deltas must not bump todayRevision or enter durable activity events
    assert.equal(homeStoreMod.homeStore.getState().todayRevision, 0);
    assert.equal(activityStoreMod.activityStore.getState().events.length, 0);

    dispose();
  });

  it("posts messages to selected and split-pane threads and clears assistant streams", () => {
    const { handleEvent, dispose } = eventDispatcherMod.createEventDispatcher();

    chatStoreMod.chatStore.setState({
      selectedThreadId: "t-primary",
      secondaryThreadId: "t-secondary",
      streamingByThread: { "t-primary": "partial...", "t-secondary": "partial 2..." },
      reasoningByThread: { "t-primary": "thought..." },
    });
    navigationStoreMod.navigationStore.setState({ splitMode: true });

    const msgPrimary = {
      id: "m-1",
      thread_id: "t-primary",
      role: "assistant",
      content: "Done!",
      created_at: "2026-12-26T00:01:00Z",
    };
    handleEvent(
      makeEvent({
        kind: "message_posted",
        thread_id: "t-primary",
        payload: { message: msgPrimary },
      })
    );
    // Duplicate message_posted is deduplicated
    handleEvent(
      makeEvent({
        kind: "message_posted",
        thread_id: "t-primary",
        payload: { message: msgPrimary },
      })
    );
    assert.equal(chatStoreMod.chatStore.getState().messages.length, 1);
    assert.equal(chatStoreMod.chatStore.getState().messages[0].id, "m-1");
    assert.equal("t-primary" in chatStoreMod.chatStore.getState().streamingByThread, false);
    assert.equal("t-primary" in chatStoreMod.chatStore.getState().reasoningByThread, false);

    const msgSecondary = {
      id: "m-2",
      thread_id: "t-secondary",
      role: "user",
      content: "Follow up",
      created_at: "2026-12-26T00:02:00Z",
    };
    handleEvent(
      makeEvent({
        kind: "message_posted",
        thread_id: "t-secondary",
        payload: { message: msgSecondary },
      })
    );
    assert.equal(chatStoreMod.chatStore.getState().secondaryMessages.length, 1);
    assert.equal(chatStoreMod.chatStore.getState().secondaryMessages[0].id, "m-2");

    dispose();
  });

  it("tracks agent run lifecycle, clears streams on failure, and notifies when hidden", () => {
    const { handleEvent, dispose } = eventDispatcherMod.createEventDispatcher();

    chatStoreMod.chatStore.setState({
      streamingByThread: { "t-run": "in progress" },
    });

    handleEvent(
      makeEvent({
        kind: "agent_run_started",
        agent_id: "engineer",
        thread_id: "t-run",
        run_id: "run-99",
      })
    );
    assert.equal(activityStoreMod.activityStore.getState().runs.length, 1);
    assert.equal(activityStoreMod.activityStore.getState().runs[0].status, "running");
    assert.equal(homeStoreMod.homeStore.getState().todayRevision, 1);

    globalThis.document.hidden = true;
    handleEvent(
      makeEvent({
        kind: "agent_run_failed",
        agent_id: "engineer",
        thread_id: "t-run",
        run_id: "run-99",
        payload: { error: "Command exited with 1" },
      })
    );
    const updatedRun = activityStoreMod.activityStore.getState().runs[0];
    assert.equal(updatedRun.status, "failed");
    assert.equal(updatedRun.error, "Command exited with 1");
    assert.equal("t-run" in chatStoreMod.chatStore.getState().streamingByThread, false);
    assert.equal(createdNotifications.length, 1);
    assert.match(createdNotifications[0].title, /engineer/);
    assert.equal(createdNotifications[0].options.body, "Command exited with 1");

    dispose();
  });

  it("upserts approvals, reconciles mission pending approvals on decision, and notifies when hidden", () => {
    const { handleEvent, dispose } = eventDispatcherMod.createEventDispatcher();

    missionsStoreMod.missionsStore.setState({
      missions: [
        {
          id: "m-1",
          title: "Deploy checks",
          status: "waiting_approval",
          pending_approval_count: 1,
          deliverable_count: 0,
        },
      ],
    });

    globalThis.document.hidden = true;
    handleEvent(
      makeEvent({
        kind: "approval_requested",
        thread_id: "t-appr",
        run_id: "r-appr",
        mission_id: "m-1",
        payload: {
          approval: {
            id: "appr-1",
            agent_id: "jarvis",
            thread_id: "t-appr",
            run_id: "r-appr",
            mission_id: "m-1",
            tool_name: "bash",
            reason: "Run test suite",
            status: "pending",
          },
        },
      })
    );

    assert.equal(activityStoreMod.activityStore.getState().approvals.length, 1);
    assert.equal(activityStoreMod.activityStore.getState().approvals[0].id, "appr-1");
    assert.equal(createdNotifications.length, 1);
    assert.equal(createdNotifications[0].title, "Approval required: bash");

    handleEvent(
      makeEvent({
        kind: "approval_decided",
        thread_id: "t-appr",
        run_id: "r-appr",
        mission_id: "m-1",
        payload: { approval_id: "appr-1", approved: true },
      })
    );

    assert.equal(activityStoreMod.activityStore.getState().approvals[0].status, "approved");
    assert.equal(missionsStoreMod.missionsStore.getState().missions[0].pending_approval_count, 0);

    dispose();
  });

  it("updates policy_decision_recorded audit log and emits toast on deny", () => {
    const { handleEvent, dispose } = eventDispatcherMod.createEventDispatcher();
    const toasts = [];
    const unsubscribeToasts = toastMod.subscribeToasts((t) => toasts.push(t));

    handleEvent(
      makeEvent({
        id: "evt-pol-1",
        kind: "policy_decision_recorded",
        agent_id: "researcher",
        run_id: "run-p1",
        mission_id: "m-p1",
        payload: {
          tool_name: "bash",
          category: "shell_exec",
          decision: {
            outcome: "deny",
            reason: "Blocked by permissions.denied_tools",
          },
        },
      })
    );

    const audits = activityStoreMod.activityStore.getState().policyAuditEvents;
    assert.equal(audits.length, 1);
    assert.equal(audits[0].tool_name, "bash");
    assert.equal(audits[0].decision, "deny");
    assert.equal(audits[0].reason, "Blocked by permissions.denied_tools");

    assert.equal(toasts.length, 1);
    assert.equal(toasts[0].title, "Blocked by policy: bash");
    assert.equal(toasts[0].detail, "Blocked by permissions.denied_tools");

    unsubscribeToasts();
    dispose();
  });

  it("handles custom_topic thread renames, KB/memory/voice revisions, and task reminders", () => {
    const { handleEvent, dispose } = eventDispatcherMod.createEventDispatcher();
    const toasts = [];
    const unsubscribeToasts = toastMod.subscribeToasts((t) => toasts.push(t));

    chatStoreMod.chatStore.setState({
      threads: [{ id: "t-rename", title: "New Chat" }],
    });
    handleEvent(
      makeEvent({
        kind: "custom_topic",
        thread_id: "t-rename",
        payload: { thread_title: "Architecture Audit" },
      })
    );
    assert.equal(chatStoreMod.chatStore.getState().threads[0].title, "Architecture Audit");

    handleEvent(makeEvent({ kind: "custom_topic", topic: "control_plane.kb_updated" }));
    assert.equal(workforceStoreMod.workforceStore.getState().kbRevision, 1);
    assert.equal(homeStoreMod.homeStore.getState().todayRevision, 1);

    handleEvent(makeEvent({ kind: "custom_topic", topic: "control_plane.voice_updated" }));
    assert.equal(connectionStoreMod.connectionStore.getState().voiceRevision, 1);

    handleEvent(
      makeEvent({
        id: "evt-rem-1",
        kind: "task_reminder_due",
        payload: {
          task: {
            id: "task-7",
            title: "Submit timesheet",
            notes: "Friday 5pm deadline",
            source_thread_id: "t-rename",
          },
        },
      })
    );
    assert.equal(homeStoreMod.homeStore.getState().todayRevision, 2);
    assert.equal(toasts.length, 1);
    assert.equal(toasts[0].title, "Reminder: Submit timesheet");
    assert.equal(createdNotifications.length, 1);
    assert.equal(createdNotifications[0].title, "Reminder: Submit timesheet");

    // Clicking the notification routes to home surface
    createdNotifications[0].onclick();
    assert.equal(navigationStoreMod.navigationStore.getState().activeSurface, "home");

    unsubscribeToasts();
    dispose();
  });
});
