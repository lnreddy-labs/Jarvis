import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { AgentStudio } from "./components/AgentStudio";
import { ApprovalQueue } from "./components/ApprovalQueue";
import { AutomationsView } from "./components/AutomationsView";
import { CommandPalette } from "./components/CommandPalette";
import { IntegrationsPanel } from "./components/IntegrationsPanel";
import { MemoryPanel } from "./components/MemoryPanel";
import { RightPanel } from "./components/RightPanel";
import { SettingsModal } from "./components/SettingsModal";
import { Sidebar } from "./components/Sidebar";
import { QuickCommandBar } from "./components/QuickCommandBar";
import { SubagentMonitor } from "./components/SubagentMonitor";
import { TodayView } from "./components/TodayView";
import { ToastHost } from "./components/ToastHost";
import { ThreadChat } from "./components/ThreadChat";
import { ThemeToggleButton } from "./components/ThemeToggleButton";
import { TraceGraph } from "./components/TraceGraph";
import { UsageDashboard } from "./components/UsageDashboard";
import { jarvisClient, type ApprovalDecisionPayload } from "./lib/client";
import {
  extractPreferredNameFromMemories,
  persistStoredPreferredName,
  PREFERRED_NAME_MEMORY_KEY,
  readStoredPreferredName,
  sanitizePreferredName,
} from "./lib/greetings";
import {
  applyDomTheme,
  persistThemePreference,
  readStoredThemePreference,
  resolveTheme,
  syncNativeWindowTheme,
  type ResolvedTheme,
  type ThemePreference,
} from "./lib/theme";
import {
  notifyJarvisEvent,
  requestNotificationPermissionIfNeeded,
} from "./lib/notifications";
import { emitToast } from "./lib/toast";
import type {
  A2ATaskRecord,
  AccountQuotaResponse,
  AgentSummary,
  ApprovalRecord,
  AttachmentRecord,
  AutomationRecord,
  BusEvent,
  ClarificationRecord,
  ContextUsageSnapshot,
  CorrelationTrace,
  EvaluatorMetrics,
  GlobalUsageResponse,
  HarnessStatusResponse,
  McpIntegration,
  MemoryRecord,
  MessageRecord,
  NewThreadDefaults,
  ProvidersStatusResponse,
  RightPanelTab,
  RunRecord,
  StandingRule,
  SubagentRunRecord,
  SwarmRecord,
  TaskRecord,
  ThreadRecord,
  ThreadUsageResponse,
  ThreadWorkspacePatch,
  UsageSummary,
  WorkspaceTab,
} from "./types/jarvis";

function getViewportMode() {
  if (typeof window === "undefined") {
    return { isMobile: false, isCompact: false };
  }
  return {
    isMobile: window.innerWidth < 768,
    isCompact: window.innerWidth < 1100,
  };
}

const ACTIVE_RUN_STATUSES = new Set<RunRecord["status"]>([
  "running",
  "waiting_approval",
  "waiting_input",
  "waiting_auth",
]);

function isActiveRunStatus(status: RunRecord["status"]): boolean {
  return ACTIVE_RUN_STATUSES.has(status);
}

function isLegacyOrphanedSwarmWorkerThread(thread: ThreadRecord): boolean {
  return thread.title.startsWith("[Swarm] ") && thread.title.includes(" · @");
}

const TAB_LABELS: Record<WorkspaceTab, string> = {
  today: "Today",
  chat: "Sessions",
  automations: "Automations",
  subagents: "Swarm",
  approvals: "Approvals",
  studio: "Agent Studio",
  memory: "Knowledge Base",
  integrations: "MCP Servers",
  traces: "Workflow Traces",
  usage: "Usage & Quota",
};

const VALID_WORKSPACE_TABS = new Set<WorkspaceTab>([
  "today",
  "chat",
  "automations",
  "subagents",
  "approvals",
  "traces",
  "usage",
  "studio",
  "memory",
  "integrations",
]);

interface InitialDeepLink {
  activeTab: WorkspaceTab;
  threadId: string | null;
  openBrowser: boolean;
}

function parseInitialDeepLink(): InitialDeepLink {
  if (typeof window === "undefined") {
    return { activeTab: "chat", threadId: null, openBrowser: false };
  }
  const params = new URLSearchParams(window.location.search);
  const threadParam = params.get("thread")?.trim() || null;
  const tabParam = params.get("tab")?.trim().toLowerCase() || null;

  if (tabParam === "browser") {
    return {
      activeTab: "chat",
      threadId: threadParam,
      openBrowser: true,
    };
  }

  if (tabParam && VALID_WORKSPACE_TABS.has(tabParam as WorkspaceTab)) {
    return {
      activeTab: tabParam as WorkspaceTab,
      threadId: threadParam,
      openBrowser: false,
    };
  }

  return {
    activeTab: "chat",
    threadId: threadParam,
    openBrowser: false,
  };
}

function normalizeNotificationSourceKind(raw?: string | null): string {
  const normalized = (raw ?? "").trim().toLowerCase();
  switch (normalized) {
    case "approval":
    case "approval_requested":
      return "approval_requested";
    case "clarification":
    case "clarification_requested":
      return "clarification_requested";
    case "auth":
    case "waiting_auth":
    case "agent_waiting_for_auth":
      return "agent_waiting_for_auth";
    case "failed":
    case "run_failed":
    case "agent_run_failed":
      return "agent_run_failed";
    default:
      return normalized || "notification";
  }
}

function buildNotificationDedupeKey(
  sourceKind?: string | null,
  threadId?: string | null,
  runId?: string | null,
  fallbackId?: string
): string {
  const kind = normalizeNotificationSourceKind(sourceKind);
  const target = threadId || runId || fallbackId || "global";
  return `${kind}:${target}`;
}

const NEW_THREAD_DEFAULTS_KEY = "jarvis.newThreadDefaults.v1";

function readNewThreadDefaults(): NewThreadDefaults {
  try {
    const raw = window.localStorage.getItem(NEW_THREAD_DEFAULTS_KEY);
    if (!raw) return { permission_mode: "manual", agent_mode: "interactive" };
    const parsed = JSON.parse(raw) as Partial<NewThreadDefaults>;
    const perm =
      parsed.permission_mode === "assisted" || parsed.permission_mode === "allow-all"
        ? parsed.permission_mode
        : "manual";
    const mode =
      parsed.agent_mode === "plan" || parsed.agent_mode === "autopilot"
        ? parsed.agent_mode
        : "interactive";
    return { permission_mode: perm, agent_mode: mode };
  } catch {
    return { permission_mode: "manual", agent_mode: "interactive" };
  }
}

export const App: React.FC = () => {
  const initialVp = getViewportMode();
  const initialDeepLinkRef = useRef<InitialDeepLink | null>(null);
  if (initialDeepLinkRef.current === null) {
    initialDeepLinkRef.current = parseInitialDeepLink();
  }
  const initialDeepLink = initialDeepLinkRef.current;

  const [isMobile, setIsMobile] = useState(initialVp.isMobile);
  const [isCompact, setIsCompact] = useState(initialVp.isCompact);

  const [activeTab, setActiveTab] = useState<WorkspaceTab>(initialDeepLink.activeTab);
  const [sidebarOpen, setSidebarOpen] = useState(!initialVp.isMobile);
  const [inspectorOpen, setInspectorOpen] = useState(initialDeepLink.openBrowser);
  const [rightPanelTab, setRightPanelTab] = useState<RightPanelTab>(() => {
    if (initialDeepLink.openBrowser) {
      return "browser";
    }
    try {
      const saved = window.localStorage.getItem("jarvis.rightPanel.tab");
      if (saved === "files" || saved === "browser" || saved === "tasks") {
        return saved;
      }
    } catch {
      // ignore
    }
    return "files";
  });
  const [rightPanelWidth, setRightPanelWidth] = useState<number>(() => {
    try {
      const saved = Number(window.localStorage.getItem("jarvis.rightPanel.width"));
      const maxWidth = Math.max(720, Math.floor(window.innerWidth * 0.78));
      if (saved >= 320 && saved <= maxWidth) return saved;
      if (saved > maxWidth) return maxWidth;
    } catch {
      // ignore
    }
    return 410;
  });
  const [rightPanelMaximized, setRightPanelMaximized] = useState(false);
  const [splitMode, setSplitMode] = useState(false);
  const [paletteOpen, setPaletteOpen] = useState(false);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [newThreadDefaults, setNewThreadDefaults] = useState<NewThreadDefaults>(() =>
    readNewThreadDefaults()
  );
  const [themePreference, setThemePreference] = useState<ThemePreference>(() =>
    readStoredThemePreference()
  );
  const [resolvedTheme, setResolvedTheme] = useState<ResolvedTheme>(() =>
    resolveTheme(readStoredThemePreference())
  );

  const [connected, setConnected] = useState(false);
  const [providerName, setProviderName] = useState("...");
  const [providersStatus, setProvidersStatus] = useState<ProvidersStatusResponse | null>(null);
  const [switchingProvider, setSwitchingProvider] = useState(false);
  const [refreshingProviders, setRefreshingProviders] = useState(false);
  const [agents, setAgents] = useState<AgentSummary[]>([]);
  const [automations, setAutomations] = useState<AutomationRecord[]>([]);
  const [studioSelectedAgentId, setStudioSelectedAgentId] = useState<string | null>(null);
  const [threads, setThreads] = useState<ThreadRecord[]>([]);
  const [selectedThreadId, setSelectedThreadId] = useState<string | null>(
    initialDeepLink.threadId
  );
  const [secondaryThreadId, setSecondaryThreadId] = useState<string | null>(null);
  const [messages, setMessages] = useState<MessageRecord[]>([]);
  const [secondaryMessages, setSecondaryMessages] = useState<MessageRecord[]>([]);
  const [threadUsageById, setThreadUsageById] = useState<Record<string, ThreadUsageResponse>>({});
  const [todayUsage, setTodayUsage] = useState<GlobalUsageResponse | null>(null);
  const [accountQuota, setAccountQuota] = useState<AccountQuotaResponse | null>(null);

  const [approvals, setApprovals] = useState<ApprovalRecord[]>([]);
  const [clarifications, setClarifications] = useState<ClarificationRecord[]>([]);
  const [streamingByThread, setStreamingByThread] = useState<Record<string, string>>({});
  const [reasoningByThread, setReasoningByThread] = useState<Record<string, string>>({});
  const [harnessStatus, setHarnessStatus] = useState<HarnessStatusResponse | null>(null);
  const [rules, setRules] = useState<StandingRule[]>([]);
  const [events, setEvents] = useState<BusEvent[]>([]);
  const [runs, setRuns] = useState<RunRecord[]>([]);
  const [subagents, setSubagents] = useState<SubagentRunRecord[]>([]);
  const [subagentStreamingById, setSubagentStreamingById] = useState<Record<string, string>>({});
  const [subagentReasoningById, setSubagentReasoningById] = useState<Record<string, string>>({});
  const [selectedSubagentId, setSelectedSubagentId] = useState<string | null>(null);
  const [a2aTasks, setA2aTasks] = useState<A2ATaskRecord[]>([]);
  const [traces, setTraces] = useState<CorrelationTrace[]>([]);
  const [memories, setMemories] = useState<MemoryRecord[]>([]);
  const [preferredName, setPreferredName] = useState<string | null>(() =>
    readStoredPreferredName()
  );
  const [kbRevision, setKbRevision] = useState(0);
  const [quickCmdOpen, setQuickCmdOpen] = useState(false);
  const [quickCmdMode, setQuickCmdMode] = useState<"ask" | "capture">("ask");
  const [todayRevision, setTodayRevision] = useState(0);
  const [memoryInitialPath, setMemoryInitialPath] = useState<string | null>(null);
  const [memoryPathNonce, setMemoryPathNonce] = useState(0);
  const [voiceRevision, setVoiceRevision] = useState(0);
  const [swarmRevision, setSwarmRevision] = useState(0);
  const [swarms, setSwarms] = useState<SwarmRecord[]>([]);
  const [subagentView, setSubagentView] = useState<"subagents" | "swarm">("swarm");
  const [subagentViewNonce, setSubagentViewNonce] = useState(0);
  const [selectedSwarmId, setSelectedSwarmId] = useState<string | null>(null);
  const [integrations, setIntegrations] = useState<McpIntegration[]>([]);
  const [metrics, setMetrics] = useState<EvaluatorMetrics | null>(null);
  const [sendingThreadId, setSendingThreadId] = useState<string | null>(null);
  const [cancellingRunId, setCancellingRunId] = useState<string | null>(null);
  const [replayingRunId, setReplayingRunId] = useState<string | null>(null);

  const selectedThreadIdRef = useRef<string | null>(initialDeepLink.threadId);
  const secondaryThreadIdRef = useRef<string | null>(null);
  const splitModeRef = useRef<boolean>(false);
  const threadsRef = useRef<ThreadRecord[]>([]);
  const swarmsRef = useRef<SwarmRecord[]>([]);

  useEffect(() => {
    selectedThreadIdRef.current = selectedThreadId;
  }, [selectedThreadId]);

  useEffect(() => {
    secondaryThreadIdRef.current = secondaryThreadId;
  }, [secondaryThreadId]);

  useEffect(() => {
    splitModeRef.current = splitMode;
  }, [splitMode]);

  // Desktop (Tauri) global hotkey / tray events. Browser-safe: failures are ignored.
  useEffect(() => {
    let disposed = false;
    const unlisteners: Array<() => void> = [];
    void (async () => {
      try {
        const { listen } = await import("@tauri-apps/api/event");
        const offQuick = await listen("jarvis:quick-command", () => {
          setQuickCmdMode("ask");
          setQuickCmdOpen(true);
        });
        const offNav = await listen<string>("jarvis:navigate", (event) => {
          const target = String(event.payload ?? "").trim().toLowerCase();
          if (VALID_WORKSPACE_TABS.has(target as WorkspaceTab)) {
            setActiveTab(target as WorkspaceTab);
          }
        });
        if (disposed) {
          offQuick();
          offNav();
        } else {
          unlisteners.push(offQuick, offNav);
        }
      } catch {
        // not running inside Tauri
      }
    })();
    return () => {
      disposed = true;
      unlisteners.forEach((off) => off());
    };
  }, []);

  // In-window quick command hotkeys (Alt+Space, Ctrl/Cmd+Shift+J).
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      const altSpace = e.altKey && !e.ctrlKey && !e.metaKey && e.code === "Space";
      const ctrlShiftJ =
        (e.ctrlKey || e.metaKey) && e.shiftKey && e.key.toLowerCase() === "j";
      if (!altSpace && !ctrlShiftJ) return;
      e.preventDefault();
      setQuickCmdMode("ask");
      setQuickCmdOpen((prev) => !prev);
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, []);

  useEffect(() => {
    threadsRef.current = threads;
  }, [threads]);

  useEffect(() => {
    swarmsRef.current = swarms;
  }, [swarms]);

  const syncThreadsWithSelectionFallback = useCallback(
    (nextThreads: ThreadRecord[], activeSwarms?: SwarmRecord[]) => {
      threadsRef.current = nextThreads;
      setThreads(nextThreads);
      const swarmList = activeSwarms ?? swarmsRef.current;
      const workerIds = new Set(
        swarmList.flatMap((s) => s.workers.map((w) => w.thread_id))
      );
      const remainingSidebarThreads = nextThreads.filter(
        (t) => !workerIds.has(t.id) && !isLegacyOrphanedSwarmWorkerThread(t)
      );
      const fallbackThreadId = remainingSidebarThreads[0]?.id ?? null;

      setSelectedThreadId((prev) => {
        if (!prev || nextThreads.some((t) => t.id === prev)) return prev;
        return fallbackThreadId;
      });
      setSecondaryThreadId((prev) => {
        if (!prev || nextThreads.some((t) => t.id === prev)) return prev;
        return (
          remainingSidebarThreads.find((t) => t.id !== selectedThreadIdRef.current)?.id ??
          fallbackThreadId
        );
      });
    },
    []
  );

  useEffect(() => {
    const syncTheme = () => {
      const nextResolved = resolveTheme(themePreference);
      setResolvedTheme(nextResolved);
      applyDomTheme(nextResolved);
    };
    syncTheme();
    void syncNativeWindowTheme(themePreference);

    if (themePreference !== "system" || typeof window === "undefined" || !window.matchMedia) {
      return;
    }
    const mq = window.matchMedia("(prefers-color-scheme: light)");
    mq.addEventListener("change", syncTheme);
    return () => mq.removeEventListener("change", syncTheme);
  }, [themePreference]);

  useEffect(() => {
    const fromMemories = extractPreferredNameFromMemories(memories);
    if (fromMemories) {
      setPreferredName(fromMemories);
      persistStoredPreferredName(fromMemories);
    }
  }, [memories]);

  const handleSavePreferredName = useCallback(
    async (rawName: string) => {
      const cleaned = sanitizePreferredName(rawName);
      setPreferredName(cleaned);
      persistStoredPreferredName(cleaned);
      try {
        if (cleaned) {
          await jarvisClient.saveMemory("global", PREFERRED_NAME_MEMORY_KEY, cleaned);
        } else {
          const existing = memories.find(
            (m) => m.key.trim().toLowerCase() === PREFERRED_NAME_MEMORY_KEY
          );
          if (existing) {
            await jarvisClient.deleteMemory(existing.id);
          }
        }
        const updated = await jarvisClient.listMemory();
        setMemories(updated);
      } catch {
        // localStorage already updated cleanly; daemon memory sync best-effort
      }
    },
    [memories]
  );

  const handleSetTheme = useCallback((next: ThemePreference) => {
    setThemePreference(next);
    persistThemePreference(next);
  }, []);

  const handleToggleTheme = useCallback(() => {
    const next: ThemePreference = resolvedTheme === "dark" ? "light" : "dark";
    handleSetTheme(next);
  }, [resolvedTheme, handleSetTheme]);

  // Sync responsive breakpoints on resize
  useEffect(() => {
    const mobileMq = window.matchMedia("(max-width: 767px)");
    const compactMq = window.matchMedia("(max-width: 1099px)");

    const sync = () => {
      const mobile = mobileMq.matches;
      const compact = compactMq.matches;
      setIsMobile(mobile);
      setIsCompact(compact);
      if (mobile) {
        setSidebarOpen(false);
        setInspectorOpen(false);
        setSplitMode(false);
      } else if (compact) {
        setInspectorOpen(false);
      }
    };

    mobileMq.addEventListener("change", sync);
    compactMq.addEventListener("change", sync);
    return () => {
      mobileMq.removeEventListener("change", sync);
      compactMq.removeEventListener("change", sync);
    };
  }, []);

  const refreshAll = useCallback(async () => {
    try {
      const health = await jarvisClient.health();
      setConnected(true);
      setProviderName(health.default_provider);
    } catch {
      setConnected(false);
      return;
    }

    const [
      agentList,
      threadList,
      approvalList,
      clarificationList,
      ruleList,
      eventList,
      runList,
      a2aTaskList,
      traceList,
      memoryList,
      mcpList,
      metricsData,
      providersData,
      harnessData,
      subagentList,
      automationList,
      todayUsageData,
      quotaData,
      swarmList,
    ] = await Promise.all([
      jarvisClient.listAgents().catch(() => null),
      jarvisClient.listThreads().catch(() => null),
      jarvisClient.listApprovals(false).catch(() => null),
      jarvisClient.listClarifications(false).catch(() => [] as ClarificationRecord[]),
      jarvisClient.listStandingRules().catch(() => [] as StandingRule[]),
      jarvisClient.listEvents().catch(() => null),
      jarvisClient.listRuns().catch(() => null),
      jarvisClient.listA2ATasks().catch(() => [] as A2ATaskRecord[]),
      jarvisClient.listTraces().catch(() => [] as CorrelationTrace[]),
      jarvisClient.listMemory().catch(() => [] as MemoryRecord[]),
      jarvisClient.listMcpIntegrations().catch(() => [] as McpIntegration[]),
      jarvisClient.getMetrics().catch(() => null),
      jarvisClient.listProviders().catch(() => null),
      jarvisClient.getHarnessStatus().catch(() => null),
      jarvisClient.listSubagents().catch(() => null),
      jarvisClient.listAutomations().catch(() => null),
      jarvisClient.getGlobalUsage("today").catch(() => null),
      jarvisClient.getAccountQuota(false).catch(() => null),
      jarvisClient.listSwarms().catch(() => null),
    ]);

    if (agentList) setAgents(agentList);
    if (automationList) setAutomations(automationList);
    if (approvalList) setApprovals(approvalList);
    setClarifications(clarificationList);
    setRules(ruleList);
    if (eventList) setEvents(eventList);
    if (runList) setRuns(runList);
    if (subagentList) setSubagents(subagentList);
    if (swarmList) setSwarms(swarmList);
    setA2aTasks(a2aTaskList);
    setTraces(traceList);
    setMemories(memoryList);
    setIntegrations(mcpList);
    if (metricsData) setMetrics(metricsData);
    if (harnessData) setHarnessStatus(harnessData);
    if (todayUsageData) setTodayUsage(todayUsageData);
    if (quotaData) setAccountQuota(quotaData);
    if (providersData) {
      setProvidersStatus(providersData);
      setProviderName(providersData.active_label || providersData.active_provider);
    }
    if (threadList) {
      setThreads(threadList);
      const workerIds = new Set(
        (swarmList ?? []).flatMap((s) => s.workers.map((w) => w.thread_id))
      );
      const primaryPool = threadList.filter(
        (t) => !workerIds.has(t.id) && !isLegacyOrphanedSwarmWorkerThread(t)
      );
      const candidates = primaryPool.length > 0 ? primaryPool : threadList;
      setSelectedThreadId((prev) => {
        if (prev && threadList.some((t) => t.id === prev)) return prev;
        return candidates.find((t) => t.agent_id === "jarvis")?.id ?? candidates[0]?.id ?? null;
      });
      setSecondaryThreadId((prev) => {
        if (prev && threadList.some((t) => t.id === prev)) return prev;
        return (
          candidates.find((t) => t.agent_id !== "jarvis")?.id ??
          candidates[1]?.id ??
          candidates[0]?.id ??
          null
        );
      });
    }
  }, []);

  const refreshMessages = useCallback(async (threadId: string | null, isSecondary = false) => {
    if (!threadId) {
      if (isSecondary) setSecondaryMessages([]);
      else setMessages([]);
      return;
    }
    try {
      const [list, usage] = await Promise.all([
        jarvisClient.listMessages(threadId),
        jarvisClient.getThreadUsage(threadId).catch(() => null),
      ]);
      if (isSecondary) setSecondaryMessages(list);
      else setMessages(list);
      if (usage) {
        setThreadUsageById((prev) => ({ ...prev, [threadId]: usage }));
      }
    } catch {
      // ignore transient network errors
    }
  }, []);

  // Request OS/browser notification permission cleanly (on mount in Tauri, or on first user gesture)
  useEffect(() => {
    if (typeof window === "undefined") return;
    const isTauri = "__TAURI_INTERNALS__" in window || "__TAURI__" in window;
    if (isTauri) {
      void requestNotificationPermissionIfNeeded();
    }
    const onFirstInteraction = () => {
      void requestNotificationPermissionIfNeeded();
    };
    window.addEventListener("pointerdown", onFirstInteraction, { once: true });
    window.addEventListener("keydown", onFirstInteraction, { once: true });
    return () => {
      window.removeEventListener("pointerdown", onFirstInteraction);
      window.removeEventListener("keydown", onFirstInteraction);
    };
  }, []);

  useEffect(() => {
    if (!inspectorOpen) {
      setRightPanelMaximized(false);
    }
  }, [inspectorOpen]);

  // Global keyboard shortcuts: Cmd/Ctrl+K (Palette), Cmd/Ctrl+\ (Inspector), Cmd/Ctrl+Shift+\ (Maximize Inspector), Cmd/Ctrl+B (Sidebar)
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      const isBackslashKey = e.code === "Backslash" || e.key === "\\" || e.key === "|";
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") {
        e.preventDefault();
        setPaletteOpen((prev) => !prev);
      } else if ((e.metaKey || e.ctrlKey) && e.key === ",") {
        e.preventDefault();
        setSettingsOpen((prev) => !prev);
      } else if ((e.metaKey || e.ctrlKey) && isBackslashKey) {
        e.preventDefault();
        if (e.shiftKey) {
          if (!inspectorOpen) {
            if (isMobile) setSidebarOpen(false);
            setInspectorOpen(true);
            setRightPanelMaximized(true);
          } else {
            setRightPanelMaximized((prev) => !prev);
          }
        } else {
          setInspectorOpen((prev) => {
            const next = !prev;
            if (!next) setRightPanelMaximized(false);
            return next;
          });
        }
      } else if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "b") {
        e.preventDefault();
        setSidebarOpen((prev) => !prev);
      } else if (e.key === "Escape" && (isMobile || isCompact)) {
        if (inspectorOpen) {
          setInspectorOpen(false);
          setRightPanelMaximized(false);
        }
        if (isMobile && sidebarOpen) setSidebarOpen(false);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [isMobile, isCompact, inspectorOpen, sidebarOpen]);

  useEffect(() => {
    void refreshAll();
    let refreshTimer: number | undefined;

    const scheduleRefreshAll = () => {
      if (refreshTimer !== undefined) return;
      refreshTimer = window.setTimeout(() => {
        refreshTimer = undefined;
        void refreshAll();
      }, 220);
    };

    const clearThreadStreams = (tid: string) => {
      setStreamingByThread((prev) => {
        if (!(tid in prev)) return prev;
        const next = { ...prev };
        delete next[tid];
        return next;
      });
      setReasoningByThread((prev) => {
        if (!(tid in prev)) return prev;
        const next = { ...prev };
        delete next[tid];
        return next;
      });
    };

    const refreshThreadIfVisible = (tid?: string | null) => {
      if (!tid) return;
      if (tid === selectedThreadIdRef.current) {
        void refreshMessages(tid, false);
      }
      if (splitModeRef.current && tid === secondaryThreadIdRef.current) {
        void refreshMessages(tid, true);
      }
    };

    const navigateFromNotification = (
      sourceKind?: string | null,
      targetThreadId?: string | null,
      targetTab?: string | null
    ) => {
      const normalizedKind = normalizeNotificationSourceKind(sourceKind);
      const normalizedTab = targetTab?.trim().toLowerCase() ?? null;

      if (normalizedTab === "browser" || normalizedKind === "agent_waiting_for_auth") {
        if (targetThreadId) setSelectedThreadId(targetThreadId);
        setActiveTab("chat");
        setRightPanelTab("browser");
        try {
          window.localStorage.setItem("jarvis.rightPanel.tab", "browser");
        } catch {
          // ignore
        }
        setInspectorOpen(true);
        return;
      }

      if (normalizedTab === "approvals" || normalizedKind === "approval_requested") {
        if (targetThreadId) setSelectedThreadId(targetThreadId);
        setActiveTab("approvals");
        return;
      }

      if (normalizedTab && VALID_WORKSPACE_TABS.has(normalizedTab as WorkspaceTab)) {
        if (targetThreadId) setSelectedThreadId(targetThreadId);
        setActiveTab(normalizedTab as WorkspaceTab);
        return;
      }

      if (targetThreadId) {
        setSelectedThreadId(targetThreadId);
        setActiveTab("chat");
        return;
      }

      if (normalizedKind === "agent_run_failed") {
        setActiveTab("traces");
      }
    };

    const disconnect = jarvisClient.connectEventStream(
      (evt) => {
        const tid = evt.thread_id;

        if (
          evt.kind === "approval_requested" ||
          evt.kind === "approval_decided" ||
          evt.kind === "clarification_requested" ||
          evt.kind === "clarification_answered" ||
          evt.kind === "agent_run_started" ||
          evt.kind === "agent_run_completed" ||
          evt.kind === "agent_run_failed" ||
          evt.kind === "agent_run_canceled" ||
          evt.kind === "swarm_created" ||
          evt.kind === "swarm_updated" ||
          evt.kind === "swarm_worker_updated" ||
          evt.kind === "swarm_message_posted" ||
          evt.kind === "task_updated" ||
          evt.kind === "task_reminder_due" ||
          (evt.kind === "custom_topic" &&
            (evt.topic === "control_plane.kb_updated" ||
              evt.topic === "control_plane.memory_updated"))
        ) {
          setTodayRevision((n) => n + 1);
        }

        if (evt.kind === "message_delta") {
          const payload = evt.payload as {
            delta?: string;
            full_text?: string;
            done?: boolean;
            clear?: boolean;
            subagent_record_id?: string;
          } | null;
          if (payload?.subagent_record_id) {
            const subRecId = payload.subagent_record_id;
            if (typeof payload.delta === "string" && payload.delta.length > 0) {
              setSubagentStreamingById((prev) => ({
                ...prev,
                [subRecId]: (prev[subRecId] ?? "") + payload.delta,
              }));
            }
            return;
          }
          if (tid && payload) {
            setStreamingByThread((prev) => {
              if (payload.clear || payload.done) {
                if (!(tid in prev)) return prev;
                const next = { ...prev };
                delete next[tid];
                return next;
              }
              if (typeof payload.delta === "string") {
                return { ...prev, [tid]: (prev[tid] ?? "") + payload.delta };
              }
              if (typeof payload.full_text === "string") {
                return { ...prev, [tid]: payload.full_text };
              }
              return prev;
            });
          }
          return;
        }

        if (evt.kind === "assistant_stream_delta") {
          const payload = evt.payload as {
            delta?: string;
            full_text?: string;
            done?: boolean;
            clear?: boolean;
          } | null;
          if (tid && payload) {
            setStreamingByThread((prev) => {
              if (payload.clear || payload.done) {
                if (!(tid in prev)) return prev;
                const next = { ...prev };
                delete next[tid];
                return next;
              }
              if (typeof payload.full_text === "string") {
                return { ...prev, [tid]: payload.full_text };
              }
              if (typeof payload.delta === "string") {
                return { ...prev, [tid]: (prev[tid] ?? "") + payload.delta };
              }
              return prev;
            });
          }
          return;
        }

        if (evt.kind === "reasoning_delta") {
          const payload = evt.payload as {
            delta?: string;
            text?: string;
            done?: boolean;
            clear?: boolean;
            subagent_record_id?: string;
          } | null;
          if (payload?.subagent_record_id) {
            const subRecId = payload.subagent_record_id;
            if (typeof payload.text === "string") {
              setSubagentReasoningById((prev) => ({
                ...prev,
                [subRecId]: payload.text as string,
              }));
            } else if (typeof payload.delta === "string" && payload.delta.length > 0) {
              setSubagentReasoningById((prev) => ({
                ...prev,
                [subRecId]: (prev[subRecId] ?? "") + payload.delta,
              }));
            }
            return;
          }
          if (tid && payload) {
            setReasoningByThread((prev) => {
              if (payload.clear || payload.done) {
                if (!(tid in prev)) return prev;
                const next = { ...prev };
                delete next[tid];
                return next;
              }
              if (typeof payload.text === "string") {
                return { ...prev, [tid]: payload.text };
              }
              if (typeof payload.delta === "string") {
                return { ...prev, [tid]: (prev[tid] ?? "") + payload.delta };
              }
              return prev;
            });
          }
          return;
        }

        if (evt.kind === "custom_topic") {
          const payload = evt.payload as { thread_title?: string } | null;
          if (tid && typeof payload?.thread_title === "string" && payload.thread_title.trim()) {
            const nextTitle = payload.thread_title.trim();
            setThreads((prev) =>
              prev.map((t) => (t.id === tid ? { ...t, title: nextTitle } : t))
            );
            return;
          }
          if (
            evt.topic === "control_plane.kb_updated" ||
            evt.topic === "control_plane.memory_updated"
          ) {
            setKbRevision((rev) => rev + 1);
          }
          if (evt.topic === "control_plane.voice_updated") {
            setVoiceRevision((rev) => rev + 1);
          }
        }

        setEvents((prev) => [evt, ...prev].slice(0, 120));

        if (evt.kind === "notification_dispatched") {
          const payload = evt.payload as {
            title?: string;
            body?: string;
            thread_id?: string | null;
            run_id?: string | null;
            source_kind?: string | null;
            tab?: string | null;
          } | null;
          const sourceKind = payload?.source_kind ?? "notification";
          const targetTid = payload?.thread_id ?? tid ?? null;
          const targetRunId = payload?.run_id ?? evt.run_id ?? null;
          const title = payload?.title?.trim() || "Jarvis Notification";
          const body = payload?.body?.trim() || "An event requires your attention.";
          notifyJarvisEvent({
            key: buildNotificationDedupeKey(sourceKind, targetTid, targetRunId, evt.id),
            title,
            body,
            onClick: () => navigateFromNotification(sourceKind, targetTid, payload?.tab),
          });
          return;
        }

        if (evt.kind === "task_reminder_due") {
          const payload = evt.payload as { task?: TaskRecord } | null;
          const task = payload?.task;
          const title = `Reminder: ${task?.title ?? "Pending Task"}`;
          const detail = task?.notes?.trim()
            ? task.notes.slice(0, 120)
            : task?.due_at
              ? `Due ${new Date(task.due_at).toLocaleString()}`
              : "Scheduled task reminder";
          emitToast({
            kind: "info",
            title,
            detail,
            durationMs: 8000,
          });
          notifyJarvisEvent({
            key: buildNotificationDedupeKey(
              "task_reminder_due",
              task?.source_thread_id ?? tid,
              task?.id ?? evt.id,
              evt.id
            ),
            title,
            body: detail,
            onClick: () =>
              navigateFromNotification(
                "task_reminder_due",
                task?.source_thread_id ?? tid ?? null,
                "today"
              ),
          });
          return;
        }

        if (evt.kind === "task_updated") {
          return;
        }

        if (evt.kind === "message_posted") {
          const payload = evt.payload as {
            role?: string;
            message?: MessageRecord;
          } | null;
          const msg = payload?.message;
          const role = msg?.role ?? payload?.role;

          if (tid && role === "assistant") {
            clearThreadStreams(tid);
          }

          if (msg && msg.id && msg.thread_id) {
            if (msg.thread_id === selectedThreadIdRef.current) {
              setMessages((prev) =>
                prev.some((m) => m.id === msg.id) ? prev : [...prev, msg]
              );
            }
            if (splitModeRef.current && msg.thread_id === secondaryThreadIdRef.current) {
              setSecondaryMessages((prev) =>
                prev.some((m) => m.id === msg.id) ? prev : [...prev, msg]
              );
            }
          }
          refreshThreadIfVisible(tid);
          scheduleRefreshAll();
          return;
        }

        if (
          evt.kind === "agent_run_started" ||
          evt.kind === "agent_run_completed" ||
          evt.kind === "agent_run_failed" ||
          evt.kind === "agent_run_canceled"
        ) {
          const payload = evt.payload as {
            run?: RunRecord;
            error?: string;
          } | null;
          const nextStatus: RunRecord["status"] =
            evt.kind === "agent_run_started"
              ? "running"
              : evt.kind === "agent_run_completed"
                ? "completed"
                : evt.kind === "agent_run_failed"
                  ? "failed"
                  : "canceled";

          if (tid && evt.kind !== "agent_run_started") {
            clearThreadStreams(tid);
          }

          if (payload?.run) {
            const incoming = payload.run;
            setRuns((prev) => [incoming, ...prev.filter((r) => r.id !== incoming.id)]);
          } else if (evt.run_id) {
            const runId = evt.run_id;
            setRuns((prev) => {
              const exists = prev.some((r) => r.id === runId);
              if (exists) {
                return prev.map((r) =>
                  r.id === runId
                    ? {
                        ...r,
                        status: nextStatus,
                        error: payload?.error ?? r.error,
                        finished_at:
                          evt.kind === "agent_run_started"
                            ? r.finished_at
                            : evt.created_at,
                      }
                    : r
                );
              }
              if (evt.kind === "agent_run_started" && tid) {
                const synthesized: RunRecord = {
                  id: runId,
                  agent_id: evt.agent_id ?? "jarvis",
                  thread_id: tid,
                  correlation_id: evt.correlation?.correlation_id ?? runId,
                  trigger_source: "chat",
                  status: "running",
                  steps_taken: 0,
                  started_at: evt.created_at,
                };
                return [synthesized, ...prev];
              }
              return prev;
            });
          }

          if (evt.kind === "agent_run_failed" && typeof document !== "undefined" && document.hidden) {
            const agentLabel = evt.agent_id ?? payload?.run?.agent_id ?? "jarvis";
            const errMsg = payload?.error ?? payload?.run?.error ?? "An agent run failed and needs review.";
            notifyJarvisEvent({
              key: buildNotificationDedupeKey(
                "agent_run_failed",
                tid ?? payload?.run?.thread_id,
                evt.run_id ?? payload?.run?.id,
                evt.id
              ),
              title: `Agent run failed (${agentLabel})`,
              body: errMsg,
              onClick: () =>
                navigateFromNotification(
                  "agent_run_failed",
                  tid ?? payload?.run?.thread_id ?? null
                ),
            });
          }

          void jarvisClient
            .listRuns()
            .then((list) => setRuns(list))
            .catch(() => {});
          refreshThreadIfVisible(tid);
          scheduleRefreshAll();
          return;
        }

        if (evt.kind === "agent_waiting_for_auth") {
          const payload = evt.payload as {
            message?: string;
            reason?: string;
            detail?: string;
          } | null;
          if (typeof document !== "undefined" && document.hidden) {
            notifyJarvisEvent({
              key: buildNotificationDedupeKey(
                "agent_waiting_for_auth",
                tid,
                evt.run_id,
                evt.id
              ),
              title: "Authentication required",
              body:
                payload?.message ??
                payload?.reason ??
                payload?.detail ??
                "Open the Live Browser to complete sign-in.",
              onClick: () => navigateFromNotification("agent_waiting_for_auth", tid),
            });
          }
          void jarvisClient
            .listRuns()
            .then((list) => setRuns(list))
            .catch(() => {});
          scheduleRefreshAll();
          return;
        }

        if (evt.kind === "approval_requested" || evt.kind === "approval_decided") {
          const payload = evt.payload as { approval?: ApprovalRecord } | null;
          if (payload?.approval) {
            const incoming = payload.approval;
            setApprovals((prev) => [
              incoming,
              ...prev.filter((a) => a.id !== incoming.id),
            ]);
          }
          if (
            evt.kind === "approval_requested" &&
            typeof document !== "undefined" &&
            document.hidden
          ) {
            const approval = payload?.approval;
            const targetTid = tid ?? approval?.thread_id ?? null;
            notifyJarvisEvent({
              key: buildNotificationDedupeKey(
                "approval_requested",
                targetTid,
                evt.run_id ?? approval?.run_id,
                evt.id
              ),
              title: approval?.tool_name
                ? `Approval required: ${approval.tool_name}`
                : "Approval required",
              body: approval?.reason || "Jarvis is waiting for your approval to continue.",
              onClick: () => navigateFromNotification("approval_requested", targetTid),
            });
          }
          void jarvisClient
            .listApprovals(false)
            .then((list) => setApprovals(list))
            .catch(() => {});
          void jarvisClient
            .listRuns()
            .then((list) => setRuns(list))
            .catch(() => {});
          scheduleRefreshAll();
          return;
        }

        if (evt.kind === "clarification_requested" || evt.kind === "clarification_answered") {
          const payload = evt.payload as { clarification?: ClarificationRecord } | null;
          if (payload?.clarification) {
            const incoming = payload.clarification;
            setClarifications((prev) => [
              incoming,
              ...prev.filter((c) => c.id !== incoming.id),
            ]);
          }
          if (
            evt.kind === "clarification_requested" &&
            typeof document !== "undefined" &&
            document.hidden
          ) {
            const clarification = payload?.clarification;
            const targetTid = tid ?? clarification?.thread_id ?? null;
            notifyJarvisEvent({
              key: buildNotificationDedupeKey(
                "clarification_requested",
                targetTid,
                evt.run_id ?? clarification?.run_id,
                evt.id
              ),
              title: clarification?.agent_name
                ? `Input needed (${clarification.agent_name})`
                : "Input needed",
              body: clarification?.question || "Jarvis needs your input before continuing.",
              onClick: () => navigateFromNotification("clarification_requested", targetTid),
            });
          }
          void jarvisClient
            .listClarifications(false)
            .then((list) => setClarifications(list))
            .catch(() => {});
          void jarvisClient
            .listRuns()
            .then((list) => setRuns(list))
            .catch(() => {});
          scheduleRefreshAll();
          return;
        }

        if (evt.kind === "usage_updated") {
          const payload = evt.payload as {
            thread_usage?: ThreadUsageResponse | null;
            run_usage?: UsageSummary | null;
            subagent_id?: string | null;
            subagent_record_id?: string | null;
            subagent_usage?: UsageSummary | null;
          } | null;
          if (payload?.thread_usage && payload.thread_usage.thread_id) {
            const incoming = payload.thread_usage;
            setThreadUsageById((prev) => ({
              ...prev,
              [incoming.thread_id]: {
                ...incoming,
                context: incoming.context ?? prev[incoming.thread_id]?.context ?? null,
              },
            }));
          }
          if (payload?.run_usage && evt.run_id) {
            const runId = evt.run_id;
            const runUsage = payload.run_usage;
            setRuns((prev) => {
              const idx = prev.findIndex((r) => r.id === runId);
              if (idx === -1) return prev;
              const next = prev.slice();
              next[idx] = { ...next[idx], usage: runUsage };
              return next;
            });
          }
          if (payload?.subagent_usage && (payload.subagent_record_id || payload.subagent_id)) {
            const subRecId = payload.subagent_record_id;
            const subId = payload.subagent_id;
            const subUsage = payload.subagent_usage;
            setSubagents((prev) => {
              const idx = prev.findIndex(
                (s) =>
                  (subRecId && s.id === subRecId) ||
                  (subId &&
                    s.run_id === evt.run_id &&
                    (s.subagent_id === subId || s.tool_call_id === subId))
              );
              if (idx === -1) return prev;
              const next = prev.slice();
              next[idx] = {
                ...next[idx],
                usage: subUsage,
                total_tokens: subUsage.total_tokens,
              };
              return next;
            });
          }
          void jarvisClient
            .getGlobalUsage("today")
            .then((u) => setTodayUsage(u))
            .catch(() => {});
          return;
        }

        if (evt.kind === "context_updated") {
          const payload = evt.payload as { context?: ContextUsageSnapshot | null } | null;
          if (tid && payload?.context) {
            const ctx = payload.context;
            setThreadUsageById((prev) => {
              const existing = prev[tid];
              return {
                ...prev,
                [tid]: existing
                  ? { ...existing, context: ctx }
                  : {
                      thread_id: tid,
                      summary: {
                        calls: 0,
                        input_tokens: 0,
                        output_tokens: 0,
                        cache_read_tokens: 0,
                        cache_write_tokens: 0,
                        reasoning_tokens: 0,
                        total_tokens: 0,
                      },
                      context: ctx,
                    },
              };
            });
          }
          return;
        }

        if (
          evt.kind === "tool_call_started" ||
          evt.kind === "tool_call_completed" ||
          evt.kind === "subagent_event"
        ) {
          if (evt.kind === "subagent_event") {
            const payload = evt.payload as { subagent?: SubagentRunRecord | null } | null;
            const incoming = payload?.subagent;
            if (incoming && incoming.id) {
              setSubagents((prev) => {
                const idx = prev.findIndex((s) => s.id === incoming.id);
                if (idx === -1) return [incoming, ...prev];
                const next = prev.slice();
                next[idx] = incoming;
                return next;
              });
              if (incoming.status !== "running") {
                setSubagentStreamingById((prev) => {
                  if (!(incoming.id in prev)) return prev;
                  const next = { ...prev };
                  delete next[incoming.id];
                  return next;
                });
                setSubagentReasoningById((prev) => {
                  if (!(incoming.id in prev)) return prev;
                  const next = { ...prev };
                  delete next[incoming.id];
                  return next;
                });
              }
            }
          }
          if (evt.kind === "tool_call_completed") {
            refreshThreadIfVisible(tid);
          }
          return;
        }

        if (
          evt.kind === "swarm_created" ||
          evt.kind === "swarm_updated" ||
          evt.kind === "swarm_worker_updated" ||
          evt.kind === "swarm_message_posted"
        ) {
          setSwarmRevision((n) => n + 1);
          if (
            evt.kind === "swarm_created" ||
            evt.kind === "swarm_updated" ||
            evt.kind === "swarm_worker_updated"
          ) {
            void jarvisClient
              .listThreads()
              .then((list) => syncThreadsWithSelectionFallback(list))
              .catch(() => {});
          }
          return;
        }

        if (evt.kind === "a2a_task_updated") {
          const payload = evt.payload as { task?: A2ATaskRecord } | null;
          if (payload?.task) {
            const incoming = payload.task;
            setA2aTasks((prev) => {
              const idx = prev.findIndex((t) => t.id === incoming.id);
              if (idx === -1) return [incoming, ...prev];
              const next = prev.slice();
              next[idx] = incoming;
              return next;
            });
          }
        }

        scheduleRefreshAll();
      },
      (isConnected) => {
        setConnected(isConnected);
        if (isConnected) {
          void refreshAll();
        }
      }
    );

    return () => {
      if (refreshTimer !== undefined) window.clearTimeout(refreshTimer);
      disconnect();
    };
  }, [refreshAll, refreshMessages, syncThreadsWithSelectionFallback]);

  useEffect(() => {
    void refreshMessages(selectedThreadId, false);
  }, [selectedThreadId, refreshMessages]);

  useEffect(() => {
    if (splitMode) {
      void refreshMessages(secondaryThreadId, true);
    }
  }, [splitMode, secondaryThreadId, refreshMessages]);

  useEffect(() => {
    if (swarmRevision === 0) return;
    let cancelled = false;
    void jarvisClient
      .listSwarms()
      .then((list) => {
        if (!cancelled) setSwarms(list);
      })
      .catch(() => {
        // Ignore transient swarm list errors
      });
    return () => {
      cancelled = true;
    };
  }, [swarmRevision]);

  const handleOpenSwarmBoard = useCallback(
    (swarmId?: string) => {
      setSelectedSwarmId(swarmId ?? null);
      setSubagentView("swarm");
      setSubagentViewNonce((n) => n + 1);
      setActiveTab("subagents");
      setRightPanelMaximized(false);
      if (isMobile) {
        setSidebarOpen(false);
        setInspectorOpen(false);
      }
    },
    [isMobile]
  );

  const handleOpenSubagentRuns = useCallback(() => {
    setSubagentView("subagents");
    setSubagentViewNonce((n) => n + 1);
    setActiveTab("subagents");
    setRightPanelMaximized(false);
    if (isMobile) {
      setSidebarOpen(false);
      setInspectorOpen(false);
    }
  }, [isMobile]);

  const handleStopSwarm = useCallback(async (swarmId: string) => {
    try {
      await jarvisClient.stopSwarm(swarmId);
      emitToast({
        kind: "info",
        title: "Stopped swarm",
        detail: "All active workers canceled.",
      });
      const updatedList = await jarvisClient.listSwarms().catch(() => null);
      if (updatedList) {
        swarmsRef.current = updatedList;
        setSwarms(updatedList);
      }
      setSwarmRevision((n) => n + 1);
    } catch (err) {
      emitToast({
        kind: "err",
        title: "Failed to stop swarm",
        detail: err instanceof Error ? err.message : undefined,
      });
    }
  }, []);

  const findSwarmForThread = useCallback(
    (threadId?: string | null): SwarmRecord | null => {
      if (!threadId || swarms.length === 0) return null;
      const matches = swarms.filter(
        (s) =>
          s.coordinator_thread_id === threadId ||
          s.workers.some((w) => w.thread_id === threadId)
      );
      if (matches.length === 0) return null;
      matches.sort((a, b) => {
        const aActive = a.status.toLowerCase() === "active" ? 1 : 0;
        const bActive = b.status.toLowerCase() === "active" ? 1 : 0;
        if (aActive !== bActive) return bActive - aActive;
        const aTs = Date.parse(a.updated_at || a.created_at) || 0;
        const bTs = Date.parse(b.updated_at || b.created_at) || 0;
        return bTs - aTs;
      });
      return matches[0] ?? null;
    },
    [swarms]
  );

  const handleSwarmsChange = useCallback(
    (nextSwarms: SwarmRecord[]) => {
      const prevSwarms = swarmsRef.current;
      const nextIds = new Set(nextSwarms.map((s) => s.id));
      const removedSwarms = prevSwarms.filter((s) => !nextIds.has(s.id));
      swarmsRef.current = nextSwarms;
      setSwarms(nextSwarms);

      if (removedSwarms.length > 0) {
        setSelectedSwarmId((prev) => (prev && !nextIds.has(prev) ? null : prev));
        const deletedWorkerIds = new Set<string>();
        for (const s of removedSwarms) {
          for (const w of s.workers) {
            if (w.thread_id !== s.coordinator_thread_id) {
              deletedWorkerIds.add(w.thread_id);
            }
          }
        }
        if (deletedWorkerIds.size > 0) {
          const remaining = threadsRef.current.filter((t) => !deletedWorkerIds.has(t.id));
          syncThreadsWithSelectionFallback(remaining, nextSwarms);
        }
        void jarvisClient
          .listThreads()
          .then((list) => syncThreadsWithSelectionFallback(list, nextSwarms))
          .catch(() => {});
      }
    },
    [syncThreadsWithSelectionFallback]
  );

  const swarmWorkerThreadIds = useMemo(
    () => new Set(swarms.flatMap((s) => s.workers.map((w) => w.thread_id))),
    [swarms]
  );

  const sidebarThreads = useMemo(
    () =>
      threads.filter(
        (t) => !swarmWorkerThreadIds.has(t.id) && !isLegacyOrphanedSwarmWorkerThread(t)
      ),
    [threads, swarmWorkerThreadIds]
  );

  const handleSelectTab = (tab: WorkspaceTab) => {
    if (tab === "subagents") {
      setSubagentView("swarm");
      setSubagentViewNonce((n) => n + 1);
    }
    setActiveTab(tab);
    setRightPanelMaximized(false);
    if (isMobile) {
      setSidebarOpen(false);
      setInspectorOpen(false);
    }
  };

  const handleSelectThread = (threadId: string) => {
    setSelectedThreadId(threadId);
    setActiveTab("chat");
    setRightPanelMaximized(false);
    if (isMobile) {
      setSidebarOpen(false);
      setInspectorOpen(false);
    }
  };

  const handleUpdateNewThreadDefaults = useCallback((next: NewThreadDefaults) => {
    setNewThreadDefaults(next);
    try {
      window.localStorage.setItem(NEW_THREAD_DEFAULTS_KEY, JSON.stringify(next));
    } catch {
      // ignore storage errors
    }
  }, []);

  const handleNewChat = async (agentId = "jarvis", workingDirectory?: string) => {
    const resolvedAgentId = agentId.trim() || "jarvis";
    const currentThread = threads.find((t) => t.id === selectedThreadId);
    const created = await jarvisClient.createThread(resolvedAgentId, {
      title: resolvedAgentId === "jarvis" ? "New thread" : undefined,
      working_directory:
        workingDirectory ??
        harnessStatus?.default_working_directory ??
        currentThread?.working_directory ??
        undefined,
      permission_mode: newThreadDefaults.permission_mode,
      agent_mode: newThreadDefaults.agent_mode,
    });
    setRightPanelMaximized(false);
    setThreads((prev) => [created, ...prev.filter((t) => t.id !== created.id)]);
    setSelectedThreadId(created.id);
    setMessages([]);
    setActiveTab("chat");
    if (isMobile) setSidebarOpen(false);
    void refreshAll();
  };

  const handleNewSession = (workingDirectory?: string, agentId?: string) => {
    const resolvedAgentId =
      agentId?.trim() ||
      agents.find((a) => a.id === "jarvis")?.id ||
      selectedThread?.agent_id ||
      agents[0]?.id ||
      "jarvis";
    void handleNewChat(resolvedAgentId, workingDirectory);
  };

  const handleUpdateThread = async (threadId: string, patch: ThreadWorkspacePatch) => {
    const updated = await jarvisClient.updateThread(threadId, patch);
    setThreads((prev) => prev.map((t) => (t.id === threadId ? updated : t)));
  };

  const handleDeleteThread = async (threadId: string) => {
    await jarvisClient.deleteThread(threadId);
    const remaining = threads.filter((t) => t.id !== threadId);
    setThreads(remaining);
    setStreamingByThread((prev) => {
      if (!(threadId in prev)) return prev;
      const next = { ...prev };
      delete next[threadId];
      return next;
    });
    setReasoningByThread((prev) => {
      if (!(threadId in prev)) return prev;
      const next = { ...prev };
      delete next[threadId];
      return next;
    });
    if (selectedThreadId === threadId) {
      const visibleRemaining = remaining.filter(
        (t) => !swarmWorkerThreadIds.has(t.id) && !isLegacyOrphanedSwarmWorkerThread(t)
      );
      const pool = visibleRemaining.length > 0 ? visibleRemaining : remaining;
      const fallback =
        pool.find((t) => t.agent_id === "jarvis")?.id ?? pool[0]?.id ?? null;
      setSelectedThreadId(fallback);
      if (!fallback) setMessages([]);
    }
    if (secondaryThreadId === threadId) {
      const visibleRemaining = remaining.filter(
        (t) => !swarmWorkerThreadIds.has(t.id) && !isLegacyOrphanedSwarmWorkerThread(t)
      );
      const pool = visibleRemaining.length > 0 ? visibleRemaining : remaining;
      const fallback =
        pool.find((t) => t.id !== selectedThreadId)?.id ?? pool[0]?.id ?? null;
      setSecondaryThreadId(fallback);
      if (!fallback) {
        setSecondaryMessages([]);
        setSplitMode(false);
      }
    }
    void refreshAll();
  };

  const handleTriggerAgent = async (agentId: string, dryRun = false) => {
    setSendingThreadId(selectedThreadId ?? "__trigger__");
    if (isMobile) setSidebarOpen(false);
    try {
      const run = await jarvisClient.triggerAgent(agentId, undefined, undefined, dryRun);
      setRuns((prev) => [run, ...prev.filter((r) => r.id !== run.id)]);
      setSelectedThreadId(run.thread_id);
      setActiveTab("chat");
      void refreshAll();
      void refreshMessages(run.thread_id, false);
    } finally {
      setSendingThreadId(null);
    }
  };

  const handleSendMessage = async (
    threadId: string,
    content: string,
    dryRun = false,
    attachments?: AttachmentRecord[],
    targetAgentId?: string | null
  ) => {
    setSendingThreadId(threadId);
    try {
      const run = await jarvisClient.postMessage(
        threadId,
        content,
        dryRun,
        attachments,
        targetAgentId
      );
      setRuns((prev) => [run, ...prev.filter((r) => r.id !== run.id)]);
      if (threadId === selectedThreadId) {
        void refreshMessages(threadId, false);
      }
      if (splitMode && threadId === secondaryThreadId) {
        void refreshMessages(threadId, true);
      }
      void refreshAll();
    } finally {
      setSendingThreadId((prev) => (prev === threadId ? null : prev));
    }
  };

  const handleQuickAskNewThread = async (
    prompt: string,
    targetAgentId?: string | null,
    asSwarm?: boolean
  ) => {
    const resolvedAgentId = targetAgentId?.trim() || "jarvis";
    const currentThread = threads.find((t) => t.id === selectedThreadId);
    const created = await jarvisClient.createThread(resolvedAgentId, {
      title: resolvedAgentId === "jarvis" ? "New thread" : undefined,
      working_directory:
        harnessStatus?.default_working_directory ??
        currentThread?.working_directory ??
        undefined,
      permission_mode: newThreadDefaults.permission_mode,
      agent_mode: newThreadDefaults.agent_mode,
    });
    setRightPanelMaximized(false);
    setThreads((prev) => [created, ...prev.filter((t) => t.id !== created.id)]);
    setSelectedThreadId(created.id);
    setMessages([]);
    setActiveTab("chat");
    if (isMobile) setSidebarOpen(false);
    const content =
      asSwarm && !prompt.trim().toLowerCase().startsWith("/swarm ")
        ? "/swarm " + prompt
        : prompt;
    await handleSendMessage(
      created.id,
      content,
      false,
      undefined,
      asSwarm ? null : targetAgentId
    );
  };

  const handleOpenMemoryPage = (targetPath?: string) => {
    if (targetPath) {
      setMemoryInitialPath(targetPath);
      setMemoryPathNonce((n) => n + 1);
    }
    handleSelectTab("memory");
  };

  const handleSaveToWiki = async (content: string, title: string, threadId?: string) => {
    await jarvisClient.captureToWiki({
      title,
      content,
      thread_id: threadId ?? null,
      compile: true,
    });
    setKbRevision((n) => n + 1);
    setTodayRevision((n) => n + 1);
  };

  const handleCancelRun = async (runId: string, threadId?: string) => {
    const cancelKey = runId || threadId || "active";
    setCancellingRunId(cancelKey);
    try {
      if (runId) {
        await jarvisClient.cancelRun(runId, "Stopped by user.");
      } else if (threadId) {
        await jarvisClient.cancelThreadRuns(threadId, "Stopped by user.");
      }
      setSendingThreadId(null);
      await refreshAll();
      await refreshMessages(selectedThreadId, false);
      if (splitMode && secondaryThreadId) {
        await refreshMessages(secondaryThreadId, true);
      }
    } catch {
      // Even if a thread-level fallback is needed, try canceling the thread runs
      if (runId && threadId) {
        await jarvisClient.cancelThreadRuns(threadId, "Stopped by user.").catch(() => {});
      }
      setSendingThreadId(null);
      await refreshAll();
    } finally {
      setCancellingRunId(null);
    }
  };

  const handleDecideApproval = async (
    approvalId: string,
    payload: ApprovalDecisionPayload
  ) => {
    await jarvisClient.decideApproval(approvalId, payload);
    await refreshAll();
    await refreshMessages(selectedThreadId, false);
    if (splitMode && secondaryThreadId) {
      await refreshMessages(secondaryThreadId, true);
    }
  };

  const handleAnswerClarification = async (
    clarificationId: string,
    payload: { answer?: string; remember?: boolean; dismissed?: boolean }
  ) => {
    const resp = await jarvisClient.answerClarification(clarificationId, payload);
    setClarifications((prev) =>
      prev.map((c) => (c.id === clarificationId ? resp.clarification : c))
    );
    if (resp.resumed_run) {
      const resumed = resp.resumed_run;
      setRuns((prev) => [resumed, ...prev.filter((r) => r.id !== resumed.id)]);
    }
    void refreshAll();
    void refreshMessages(selectedThreadId, false);
    if (splitMode && secondaryThreadId) {
      void refreshMessages(secondaryThreadId, true);
    }
  };

  const handleRevokeRule = async (ruleId: string) => {
    await jarvisClient.revokeStandingRule(ruleId);
    await refreshAll();
  };

  const handleSelectProvider = async (provider: string, model?: string) => {
    setSwitchingProvider(true);
    try {
      const updated = await jarvisClient.selectProvider(provider, model);
      setProvidersStatus(updated);
      setProviderName(updated.active_label || updated.active_provider);
      void refreshAll();
    } finally {
      setSwitchingProvider(false);
    }
  };

  const handleRefreshProviders = useCallback(async () => {
    setRefreshingProviders(true);
    try {
      const updated = await jarvisClient.listProviders(true);
      setProvidersStatus(updated);
      setProviderName(updated.active_label || updated.active_provider);
    } finally {
      setRefreshingProviders(false);
    }
  }, []);

  const handleReplayRun = async (runId: string) => {
    setReplayingRunId(runId);
    try {
      const replayed = await jarvisClient.replayRun(runId, true);
      setSelectedThreadId(replayed.thread_id);
      await refreshAll();
      await refreshMessages(replayed.thread_id, false);
    } finally {
      setReplayingRunId(null);
    }
  };

  const handleStudioSaved = async (savedAgentId: string) => {
    await refreshAll();
    if (savedAgentId) {
      const updatedThreads = await jarvisClient.listThreads();
      const matched = updatedThreads.find((t) => t.agent_id === savedAgentId);
      if (matched) setSelectedThreadId(matched.id);
    }
  };

  const handleToggleSplit = () => {
    if (isMobile) return;
    setSplitMode((prev) => {
      const next = !prev;
      if (next) {
        setActiveTab("chat");
        if (!secondaryThreadId || secondaryThreadId === selectedThreadId) {
          const alt = threads.find((t) => t.id !== selectedThreadId) ?? threads[0];
          if (alt) setSecondaryThreadId(alt.id);
        }
      }
      return next;
    });
  };

  const handleToggleSidebar = () => {
    if (isMobile) setInspectorOpen(false);
    setSidebarOpen((prev) => !prev);
  };

  const handleToggleInspector = () => {
    if (isMobile) setSidebarOpen(false);
    setInspectorOpen((prev) => {
      const next = !prev;
      if (!next) setRightPanelMaximized(false);
      return next;
    });
  };

  const handleSelectRightPanelTab = (tab: RightPanelTab) => {
    setRightPanelTab(tab);
    try {
      window.localStorage.setItem("jarvis.rightPanel.tab", tab);
    } catch {
      // ignore
    }
  };

  const handleStartRightResize = (e: React.MouseEvent) => {
    e.preventDefault();
    const startX = e.clientX;
    const startWidth = rightPanelWidth;
    const getMaxWidth = () => Math.max(720, Math.floor(window.innerWidth * 0.78));
    const onMove = (ev: MouseEvent) => {
      const delta = startX - ev.clientX;
      const clamped = Math.max(320, Math.min(getMaxWidth(), startWidth + delta));
      setRightPanelWidth(clamped);
    };
    const onUp = (ev: MouseEvent) => {
      const delta = startX - ev.clientX;
      const clamped = Math.max(320, Math.min(getMaxWidth(), startWidth + delta));
      try {
        window.localStorage.setItem("jarvis.rightPanel.width", String(clamped));
      } catch {
        // ignore
      }
      document.removeEventListener("mousemove", onMove);
      document.removeEventListener("mouseup", onUp);
      document.body.style.cursor = "";
      document.body.style.userSelect = "";
    };
    document.body.style.cursor = "col-resize";
    document.body.style.userSelect = "none";
    document.addEventListener("mousemove", onMove);
    document.addEventListener("mouseup", onUp);
  };

  const handleSendFromRightPanel = (promptText: string) => {
    if (!selectedThreadId) return;
    setActiveTab("chat");
    void handleSendMessage(selectedThreadId, promptText, false);
  };

  const availableModels = useMemo(() => {
    if (!providersStatus) return [];
    const active =
      providersStatus.providers.find(
        (p) => p.active || p.id === providersStatus.active_provider
      ) ?? providersStatus.providers[0];
    const models: string[] = [];
    const seen = new Set<string>();
    const add = (m?: string | null) => {
      const trimmed = m?.trim();
      if (trimmed && !seen.has(trimmed)) {
        seen.add(trimmed);
        models.push(trimmed);
      }
    };
    for (const m of active?.available_models ?? []) {
      add(m);
    }
    add(providersStatus.active_model);
    add(active?.default_model);
    return models;
  }, [providersStatus]);
  const defaultWorkingDirectory = harnessStatus?.default_working_directory ?? "";

  const selectedThread = threads.find((t) => t.id === selectedThreadId) ?? null;
  const secondaryThread = threads.find((t) => t.id === secondaryThreadId) ?? null;
  const pendingApprovals = approvals.filter((a) => a.status === "pending");
  const primaryPending = pendingApprovals.filter(
    (a) => a.thread_id === selectedThreadId || a.parent_thread_id === selectedThreadId
  );
  const secondaryPending = pendingApprovals.filter(
    (a) => a.thread_id === secondaryThreadId || a.parent_thread_id === secondaryThreadId
  );
  const pendingClarifications = clarifications.filter((c) => c.status === "pending");
  const primaryClarifications = pendingClarifications.filter(
    (c) => c.thread_id === selectedThreadId || c.parent_thread_id === selectedThreadId
  );
  const secondaryClarifications = pendingClarifications.filter(
    (c) => c.thread_id === secondaryThreadId || c.parent_thread_id === secondaryThreadId
  );
  const primaryActiveRun =
    runs.find((r) => r.thread_id === selectedThreadId && isActiveRunStatus(r.status)) ?? null;
  const secondaryActiveRun =
    runs.find((r) => r.thread_id === secondaryThreadId && isActiveRunStatus(r.status)) ?? null;
  const primaryStreamingText = selectedThreadId ? streamingByThread[selectedThreadId] ?? null : null;
  const secondaryStreamingText = secondaryThreadId
    ? streamingByThread[secondaryThreadId] ?? null
    : null;
  const primaryReasoningText = selectedThreadId ? reasoningByThread[selectedThreadId] ?? null : null;
  const secondaryReasoningText = secondaryThreadId
    ? reasoningByThread[secondaryThreadId] ?? null
    : null;

  const isRightPanelMaximized = inspectorOpen && rightPanelMaximized;
  const showDrawerScrim =
    (isMobile && (sidebarOpen || (inspectorOpen && !rightPanelMaximized))) ||
    (isCompact && !isMobile && inspectorOpen && !rightPanelMaximized);

  return (
    <div
      className={`shell ${sidebarOpen ? "" : "sidebar-collapsed"} ${
        inspectorOpen ? "" : "inspector-collapsed"
      } ${isRightPanelMaximized ? "right-panel-maximized" : ""} ${
        isCompact ? "is-compact" : ""
      } ${isMobile ? "is-mobile" : ""}`}
      style={{ "--right-panel-width": `${rightPanelWidth}px` } as React.CSSProperties}
    >
      {isMobile && (
        <header className="mobile-topbar">
          <button
            type="button"
            className="mobile-icon-btn"
            aria-label="Open navigation and sessions"
            onClick={handleToggleSidebar}
          >
            <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
              <line x1="3" y1="6" x2="21" y2="6" />
              <line x1="3" y1="12" x2="21" y2="12" />
              <line x1="3" y1="18" x2="21" y2="18" />
            </svg>
          </button>

          <div className="mobile-topbar-center">
            <span className={`dot ${connected ? "online" : "offline"}`} />
            <span className="mobile-topbar-title">
              {activeTab === "chat" && selectedThread
                ? selectedThread.title
                : TAB_LABELS[activeTab]}
            </span>
          </div>

          <div className="inline-actions">
            <ThemeToggleButton
              resolvedTheme={resolvedTheme}
              themePreference={themePreference}
              onToggle={handleToggleTheme}
              className="mobile-icon-btn"
              size={17}
            />
            <button
              type="button"
              className="mobile-icon-btn"
              aria-label="Command Palette"
              onClick={() => setPaletteOpen(true)}
            >
              <svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
                <circle cx="11" cy="11" r="8" />
                <line x1="21" y1="21" x2="16.65" y2="16.65" />
              </svg>
            </button>
            <button
              type="button"
              className={`mobile-icon-btn ${inspectorOpen ? "active" : ""}`}
              aria-label="Toggle telemetry inspector"
              onClick={handleToggleInspector}
            >
              <svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
                <rect x="3" y="3" width="18" height="18" rx="2" />
                <line x1="15" y1="3" x2="15" y2="21" />
              </svg>
            </button>
          </div>
        </header>
      )}

      {showDrawerScrim && (
        <div
          className="drawer-scrim"
          aria-hidden="true"
          onClick={() => {
            if (isMobile) setSidebarOpen(false);
            setInspectorOpen(false);
          }}
        />
      )}

      {sidebarOpen && (
        <Sidebar
          activeTab={activeTab}
          pendingApprovalCount={pendingApprovals.length}
          activeAutomationCount={automations.filter((a) => a.enabled).length}
          runningAutomationCount={automations.filter((a) => Boolean(a.active_run_id)).length}
          runningSubagentCount={
            subagents.filter((s) => s.status.toLowerCase() === "running").length
          }
          activeSwarmCount={
            swarms.filter((s) => s.status.toLowerCase() === "active").length
          }
          swarmCount={swarms.length}
          subagents={subagents}
          inspectorOpen={inspectorOpen}
          agents={agents}
          threads={sidebarThreads}
          runs={runs}
          approvals={approvals}
          clarifications={clarifications}
          selectedThreadId={selectedThreadId}
          connected={connected}
          providerName={providerName}
          providersStatus={providersStatus}
          todayUsage={todayUsage}
          accountQuota={accountQuota}
          onSelectTab={handleSelectTab}
          onOpenToday={() => handleSelectTab("today")}
          onSelectThread={handleSelectThread}
          onNewSession={handleNewSession}
          onNewChat={handleNewChat}
          onDeleteThread={handleDeleteThread}
          onTriggerAgent={handleTriggerAgent}
          onOpenStudio={() => handleSelectTab("studio")}
          onOpenPalette={() => setPaletteOpen(true)}
          onOpenSettings={() => setSettingsOpen(true)}
          onToggleSidebar={handleToggleSidebar}
          onToggleInspector={handleToggleInspector}
        />
      )}

      <main
        className="center-column"
        style={isRightPanelMaximized ? { display: "none" } : undefined}
      >
        {activeTab !== "chat" && !isMobile && (
          <header className="view-topbar">
            <div className="chat-header-left">
              {!sidebarOpen && (
                <button
                  type="button"
                  className="header-icon-btn"
                  title="Show sidebar (Cmd/Ctrl + B)"
                  aria-label="Show sidebar"
                  onClick={handleToggleSidebar}
                >
                  <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
                    <rect x="3" y="3" width="18" height="18" rx="2" />
                    <line x1="9" y1="3" x2="9" y2="21" />
                  </svg>
                </button>
              )}
              <span className="chat-header-title-text">{TAB_LABELS[activeTab]}</span>
            </div>
            <div className="chat-header-right">
              <button
                type="button"
                className="header-ghost-btn"
                onClick={() => handleSelectTab("chat")}
              >
                Back to Canvas
              </button>
              <ThemeToggleButton
                resolvedTheme={resolvedTheme}
                themePreference={themePreference}
                onToggle={handleToggleTheme}
                className="header-icon-btn"
                size={15}
              />
              <button
                type="button"
                className={`header-ghost-btn ${inspectorOpen ? "active" : ""}`}
                title="Toggle Telemetry Inspector (Cmd/Ctrl + \)"
                onClick={handleToggleInspector}
              >
                <svg
                  width="14"
                  height="14"
                  viewBox="0 0 24 24"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="1.8"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                >
                  <rect x="3" y="3" width="18" height="18" rx="2" />
                  <line x1="15" y1="3" x2="15" y2="21" />
                </svg>
                <span>Inspector</span>
              </button>
            </div>
          </header>
        )}

        <div className="workspace-body">
          {activeTab === "chat" && (
            <div className={`threads-stage ${splitMode && !isMobile ? "split-active" : ""}`}>
              <ThreadChat
                thread={selectedThread}
                messages={messages}
                threadUsage={
                  selectedThread ? threadUsageById[selectedThread.id] ?? null : null
                }
                pendingApprovals={primaryPending}
                pendingClarifications={primaryClarifications}
                streamingText={primaryStreamingText}
                reasoningText={primaryReasoningText}
                sending={Boolean(sendingThreadId && sendingThreadId === selectedThread?.id)}
                activeRun={primaryActiveRun}
                liveTasks={a2aTasks}
                liveEvents={events}
                subagents={
                  selectedThread
                    ? subagents.filter((s) => s.thread_id === selectedThread.id)
                    : []
                }
                onInspectSubagent={(subId) => {
                  setSelectedSubagentId(subId);
                  if (isMobile) {
                    handleOpenSubagentRuns();
                  } else {
                    handleSelectRightPanelTab("tasks");
                    setInspectorOpen(true);
                  }
                }}
                onOpenSubagentMonitor={handleOpenSubagentRuns}
                linkedSwarm={findSwarmForThread(selectedThread?.id)}
                onOpenSwarmBoard={handleOpenSwarmBoard}
                onStopSwarm={handleStopSwarm}
                harnessStatus={harnessStatus}
                integrations={integrations}
                agents={agents}
                cancelling={Boolean(
                  cancellingRunId &&
                    (cancellingRunId === primaryActiveRun?.id ||
                      cancellingRunId === selectedThread?.id)
                )}
                onCancelRun={handleCancelRun}
                onOpenThread={handleSelectThread}
                onSendMessage={handleSendMessage}
                onTriggerAgent={handleTriggerAgent}
                onDecideApproval={handleDecideApproval}
                onAnswerClarification={handleAnswerClarification}
                onNewChat={handleNewChat}
                onUpdateThread={handleUpdateThread}
                allThreads={threads}
                onChangeThread={setSelectedThreadId}
                splitMode={splitMode}
                onToggleSplit={isMobile ? undefined : handleToggleSplit}
                sidebarOpen={sidebarOpen}
                onToggleSidebar={isMobile ? undefined : handleToggleSidebar}
                inspectorOpen={inspectorOpen}
                onToggleInspector={isMobile ? undefined : handleToggleInspector}
                resolvedTheme={resolvedTheme}
                themePreference={themePreference}
                onToggleTheme={isMobile ? undefined : handleToggleTheme}
                connected={connected}
                providerName={providerName}
                providersStatus={providersStatus}
                switchingProvider={switchingProvider}
                refreshingProviders={refreshingProviders}
                onSelectProvider={handleSelectProvider}
                onRefreshProviders={handleRefreshProviders}
                preferredName={preferredName}
                onSavePreferredName={handleSavePreferredName}
                voiceRevision={voiceRevision}
                onSaveToWiki={handleSaveToWiki}
                onOpenWikiLink={handleOpenMemoryPage}
              />
              {splitMode && !isMobile && (
                <ThreadChat
                  thread={secondaryThread}
                  messages={secondaryMessages}
                  threadUsage={
                    secondaryThread ? threadUsageById[secondaryThread.id] ?? null : null
                  }
                  pendingApprovals={secondaryPending}
                  pendingClarifications={secondaryClarifications}
                  streamingText={secondaryStreamingText}
                  reasoningText={secondaryReasoningText}
                  sending={Boolean(sendingThreadId && sendingThreadId === secondaryThread?.id)}
                  activeRun={secondaryActiveRun}
                  liveTasks={a2aTasks}
                  liveEvents={events}
                  subagents={
                    secondaryThread
                      ? subagents.filter((s) => s.thread_id === secondaryThread.id)
                      : []
                  }
                  onInspectSubagent={(subId) => {
                    setSelectedSubagentId(subId);
                    handleSelectRightPanelTab("tasks");
                    setInspectorOpen(true);
                  }}
                  onOpenSubagentMonitor={handleOpenSubagentRuns}
                  linkedSwarm={findSwarmForThread(secondaryThread?.id)}
                  onOpenSwarmBoard={handleOpenSwarmBoard}
                  onStopSwarm={handleStopSwarm}
                  harnessStatus={harnessStatus}
                  integrations={integrations}
                  agents={agents}
                  cancelling={Boolean(secondaryActiveRun && cancellingRunId === secondaryActiveRun.id)}
                  onCancelRun={handleCancelRun}
                  onOpenThread={handleSelectThread}
                  onSendMessage={handleSendMessage}
                  onTriggerAgent={handleTriggerAgent}
                  onDecideApproval={handleDecideApproval}
                  onAnswerClarification={handleAnswerClarification}
                  onUpdateThread={handleUpdateThread}
                  isSecondaryPane
                  allThreads={threads}
                  onChangeThread={setSecondaryThreadId}
                  onCloseSplit={() => setSplitMode(false)}
                  connected={connected}
                  providerName={providerName}
                  providersStatus={providersStatus}
                  switchingProvider={switchingProvider}
                  refreshingProviders={refreshingProviders}
                  onSelectProvider={handleSelectProvider}
                  onRefreshProviders={handleRefreshProviders}
                  preferredName={preferredName}
                  onSavePreferredName={handleSavePreferredName}
                  voiceRevision={voiceRevision}
                  onSaveToWiki={handleSaveToWiki}
                  onOpenWikiLink={handleOpenMemoryPage}
                />
              )}
            </div>
          )}

          {activeTab === "today" && (
            <TodayView
              preferredName={preferredName}
              todayRevision={todayRevision}
              onOpenThread={handleSelectThread}
              onOpenSwarmBoard={handleOpenSwarmBoard}
              onOpenMemoryPage={handleOpenMemoryPage}
              onOpenAutomations={() => handleSelectTab("automations")}
              onOpenQuickCommand={(mode) => {
                setQuickCmdMode(mode ?? "ask");
                setQuickCmdOpen(true);
              }}
              onDecideApproval={handleDecideApproval}
              onTriggerAgent={handleTriggerAgent}
            />
          )}

          {activeTab === "automations" && (
            <AutomationsView
              automations={automations}
              integrations={integrations}
              harnessStatus={harnessStatus}
              providersStatus={providersStatus}
              onRefresh={refreshAll}
              onOpenThread={handleSelectThread}
              onOpenInStudio={(agentId) => {
                setStudioSelectedAgentId(agentId);
                setActiveTab("studio");
              }}
            />
          )}

          {activeTab === "subagents" && (
            <SubagentMonitor
              mode="page"
              subagents={subagents}
              threads={threads}
              activeThreadId={selectedThreadId}
              selectedSubagentId={selectedSubagentId}
              streamingById={subagentStreamingById}
              reasoningById={subagentReasoningById}
              agents={agents}
              availableModels={availableModels}
              defaultWorkingDirectory={defaultWorkingDirectory}
              swarmRevision={swarmRevision}
              initialView={subagentView}
              viewNonce={subagentViewNonce}
              selectedSwarmId={selectedSwarmId}
              onSwarmsChange={handleSwarmsChange}
              onSelectSubagent={setSelectedSubagentId}
              onOpenThread={handleSelectThread}
              approvals={approvals}
              onDecideApproval={handleDecideApproval}
            />
          )}

          {activeTab === "approvals" && (
            <ApprovalQueue
              approvals={approvals}
              rules={rules}
              fullPage
              onDecide={handleDecideApproval}
              onRevokeRule={handleRevokeRule}
              onOpenThread={handleSelectThread}
            />
          )}

          {activeTab === "traces" && (
            <TraceGraph
              traces={traces}
              replayingRunId={replayingRunId}
              onReplayRun={handleReplayRun}
              onOpenThread={handleSelectThread}
              onRefresh={refreshAll}
            />
          )}

          {activeTab === "studio" && (
            <AgentStudio
              agents={agents}
              initialAgentId={studioSelectedAgentId}
              providersStatus={providersStatus}
              integrations={integrations}
              availableModels={availableModels}
              onSaved={handleStudioSaved}
              onOpenThread={handleSelectThread}
              onChatWithAgent={async (agentId) => {
                await handleNewChat(agentId);
                setActiveTab("chat");
              }}
            />
          )}

          {activeTab === "memory" && (
            <MemoryPanel
              agents={agents}
              memories={memories}
              kbRevision={kbRevision}
              onRefresh={refreshAll}
              onOpenThread={handleSelectThread}
              initialPath={memoryInitialPath}
              pathNonce={memoryPathNonce}
            />
          )}

          {activeTab === "integrations" && (
            <IntegrationsPanel
              integrations={integrations}
              metrics={metrics}
              runs={runs}
              replayingRunId={replayingRunId}
              onRefresh={refreshAll}
              onReplayRun={handleReplayRun}
            />
          )}

          {activeTab === "usage" && (
            <UsageDashboard
              quota={accountQuota}
              onQuotaUpdated={(next) => setAccountQuota(next)}
              onOpenThread={handleSelectThread}
              onOpenSettings={() => setSettingsOpen(true)}
            />
          )}
        </div>
      </main>

      {inspectorOpen && (
        <RightPanel
          activeTab={rightPanelTab}
          onSelectTab={handleSelectRightPanelTab}
          onClose={() => {
            setInspectorOpen(false);
            setRightPanelMaximized(false);
          }}
          width={rightPanelWidth}
          onStartResize={handleStartRightResize}
          maximized={rightPanelMaximized}
          onToggleMaximize={() => {
            setInspectorOpen(true);
            setRightPanelMaximized((v) => !v);
          }}
          thread={selectedThread}
          threads={threads}
          messages={messages}
          defaultWorkingDirectory={defaultWorkingDirectory}
          approvals={approvals}
          rules={rules}
          runs={runs}
          events={events}
          subagents={subagents}
          selectedSubagentId={selectedSubagentId}
          subagentStreamingById={subagentStreamingById}
          subagentReasoningById={subagentReasoningById}
          onSelectSubagent={setSelectedSubagentId}
          onExpandSubagentMonitor={(id) => {
            setSelectedSubagentId(id);
            setSubagentView("subagents");
            setSubagentViewNonce((n) => n + 1);
            setActiveTab("subagents");
            setInspectorOpen(false);
            setRightPanelMaximized(false);
          }}
          onDecideApproval={handleDecideApproval}
          onRevokeRule={handleRevokeRule}
          onOpenThread={handleSelectThread}
          onCancelRun={handleCancelRun}
          onReplayRun={handleReplayRun}
          onSendToChat={handleSendFromRightPanel}
        />
      )}

      <CommandPalette
        open={paletteOpen}
        onClose={() => setPaletteOpen(false)}
        agents={agents}
        threads={threads}
        pendingApprovals={pendingApprovals}
        onNavigate={handleSelectTab}
        onSelectThread={handleSelectThread}
        onTriggerAgent={handleTriggerAgent}
        onApproveNext={(id) => void handleDecideApproval(id, { approved: true })}
        onOpenSettings={() => setSettingsOpen(true)}
        onToggleInspector={handleToggleInspector}
        onToggleSplitView={handleToggleSplit}
        themePreference={themePreference}
        resolvedTheme={resolvedTheme}
        onSetTheme={handleSetTheme}
        onToggleTheme={handleToggleTheme}
      />

      <QuickCommandBar
        open={quickCmdOpen}
        initialMode={quickCmdMode}
        agents={agents}
        activeThreadId={selectedThread?.id}
        voiceRevision={voiceRevision}
        onClose={() => setQuickCmdOpen(false)}
        onAskNewThread={handleQuickAskNewThread}
        onNavigate={(tab) => {
          if (tab === "settings") setSettingsOpen(true);
          else handleSelectTab(tab);
        }}
        onTriggerAgent={handleTriggerAgent}
        onCapturedToWiki={() => {
          setKbRevision((n) => n + 1);
          setTodayRevision((n) => n + 1);
        }}
      />

      <SettingsModal
        open={settingsOpen}
        onClose={() => setSettingsOpen(false)}
        connected={connected}
        preferredName={preferredName}
        onSavePreferredName={handleSavePreferredName}
        themePreference={themePreference}
        onSetTheme={handleSetTheme}
        newThreadDefaults={newThreadDefaults}
        onUpdateNewThreadDefaults={handleUpdateNewThreadDefaults}
        providersStatus={providersStatus}
        onSelectProvider={handleSelectProvider}
        onRefreshProviders={handleRefreshProviders}
        onSettingsMutated={() => {
          setVoiceRevision((rev) => rev + 1);
          void refreshAll();
        }}
      />
      <ToastHost />
    </div>
  );
};
