import { emitToast } from "../../lib/toast";
import type {
  BrowserActionSnapshot,
  BrowserHandoffState,
  BrowserStatus,
  BusEvent,
} from "../../types/jarvis";
import { activityStore } from "../activityStore";
import type { Store } from "../createStore";
import {
  getThreadRightPanelState,
  navigationActions,
  navigationStore,
  resolveActiveThreadId,
} from "../navigationStore";
import {
  buildTabControlOwners,
  cleanId,
  createEmptyThreadActivity,
  deriveSummaryFromHandoffs,
  extractDomain,
  extractEventThreadId,
  findHandoffForScope,
  getEffectiveHandoffs,
  hasAnyThreadBrowsing,
  humanizeBrowserTool,
  isBrowserToolName,
  isRecentEvent,
  makeHandoffScopeKey,
  normalizeControlOwner,
  normalizeIsolatedThreads,
  removeMatchingHandoffs,
  toggleIsolatedThreadList,
  upsertHandoff,
} from "./helpers";
import type { BrowserState } from "./types";

export interface BrowserEventHandlerDeps {
  store: Store<BrowserState>;
  applyBrowserStatus: (status: BrowserStatus) => void;
  openStage: (opts?: {
    navigateToChat?: boolean;
    threadId?: string | null;
    tabId?: string | null;
  }) => void;
  scheduleBrowsingExpiry: (delayMs?: number) => void;
  scheduleDebouncedStatusRefresh: (delayMs?: number) => void;
  updateStatusPolling: () => void;
}

export function createBrowserBusEventHandler(deps: BrowserEventHandlerDeps) {
  const {
    store,
    applyBrowserStatus,
    openStage,
    scheduleBrowsingExpiry,
    scheduleDebouncedStatusRefresh,
    updateStatusPolling,
  } = deps;

  return function handleBrowserBusEvent(evt: BusEvent) {
    const topic = (evt.topic ?? "").trim().toLowerCase();
    const payload = (evt.payload ?? {}) as Record<string, unknown>;
    const evtThreadId = extractEventThreadId(evt, payload);
    const activeThreadId = resolveActiveThreadId();
    const isCurrentThread = !evtThreadId || !activeThreadId || evtThreadId === activeThreadId;

    // 0. Explicit open-browser request (e.g. `jarvis_browser_open`)
    if (topic === "browser.open_requested") {
      const url = typeof payload.url === "string" ? payload.url : null;
      const tabId = typeof payload.tab_id === "string" ? payload.tab_id : null;
      const showStage = payload.show_stage !== false;
      const embeddedStatus = payload.status as BrowserStatus | undefined;
      if (embeddedStatus && typeof embeddedStatus.running === "boolean") {
        applyBrowserStatus(embeddedStatus);
      }
      const domain = extractDomain(url);
      store.setState((prev) => {
        const nextByThread = { ...prev.byThread };
        if (evtThreadId) {
          const existing = nextByThread[evtThreadId] ?? createEmptyThreadActivity(evtThreadId);
          nextByThread[evtThreadId] = {
            ...existing,
            activeDomain: domain ?? existing.activeDomain,
            lastTabId: tabId ?? existing.lastTabId,
          };
        }
        return {
          ...prev,
          activeDomain: domain ?? prev.activeDomain,
          lastActiveThreadId: evtThreadId ?? prev.lastActiveThreadId,
          byThread: nextByThread,
          pipDismissed: false,
          pipDismissedKey: null,
        };
      });

      const targetTid = evtThreadId ?? activeThreadId;
      if (showStage && targetTid) {
        const nav = navigationStore.getState();
        if (isCurrentThread && nav.activeSurface === "chat") {
          // Active thread on Chat: open Browser tab beside the conversation
          openStage({ threadId: targetTid, tabId });
        } else {
          // Background thread or user is on another surface:
          // remember Browser state on the owning thread WITHOUT hijacking the current screen!
          navigationActions.patchThreadRightPanelState(targetTid, {
            open: true,
            activeTab: "browser",
            browserTabId: tabId ?? undefined,
          });
          emitToast({
            kind: "info",
            title: domain ? `Browser opened ${domain}` : "Browser opened in background thread",
            detail: "Switch to that thread to view its Live Browser.",
            durationMs: 4500,
          });
          updateStatusPolling();
          scheduleDebouncedStatusRefresh(350);
        }
      } else {
        updateStatusPolling();
        scheduleDebouncedStatusRefresh(350);
      }
      return;
    }

    // 1. Live agent browser action telemetry
    if (topic === "browser.action") {
      const tool = typeof payload.tool === "string" ? payload.tool : "";
      const url = typeof payload.url === "string" ? payload.url : null;
      const evtTabId = cleanId(typeof payload.tab_id === "string" ? payload.tab_id : null);
      const label =
        typeof payload.label === "string" && payload.label.trim()
          ? payload.label.trim()
          : humanizeBrowserTool(tool, url);
      const agentId =
        (typeof payload.agent_id === "string" && payload.agent_id) ||
        evt.agent_id ||
        "jarvis";
      const ts =
        typeof payload.timestamp_ms === "number" && Number.isFinite(payload.timestamp_ms)
          ? payload.timestamp_ms
          : Date.now();
      const domain = extractDomain(url);

      store.setState((prev) => {
        const tabs = prev.status?.tabs ?? [];
        const handoffs = getEffectiveHandoffs(prev);
        const blockedForScope = Boolean(
          findHandoffForScope(handoffs, tabs, evtThreadId, evtTabId)
        );
        const nextByThread = { ...prev.byThread };
        if (evtThreadId) {
          const existing = nextByThread[evtThreadId] ?? createEmptyThreadActivity(evtThreadId);
          nextByThread[evtThreadId] = {
            ...existing,
            isAgentBrowsing: blockedForScope ? false : true,
            activeDomain: domain ?? existing.activeDomain,
            liveActionLabel: label,
            liveActionAgent: agentId,
            liveActionUpdatedAt: ts,
            lastTabId: evtTabId ?? existing.lastTabId,
          };
        }
        return {
          ...prev,
          isAgentBrowsing: blockedForScope
            ? hasAnyThreadBrowsing(nextByThread)
            : true,
          activeDomain: domain ?? prev.activeDomain,
          liveActionLabel: label,
          liveActionAgent: agentId,
          liveActionUpdatedAt: ts,
          lastActiveThreadId: evtThreadId ?? prev.lastActiveThreadId,
          byThread: nextByThread,
        };
      });

      scheduleBrowsingExpiry();
      updateStatusPolling();
      scheduleDebouncedStatusRefresh(900);

      const state = store.getState();
      const nav = navigationStore.getState();
      if (state.autoOpenOnAgentBrowse) {
        const targetTid = evtThreadId ?? activeThreadId;
        if (targetTid) {
          const targetPanel = getThreadRightPanelState(nav, targetTid);
          if (!targetPanel.open) {
            if (isCurrentThread && nav.activeSurface === "chat") {
              openStage({ threadId: targetTid });
            } else {
              navigationActions.patchThreadRightPanelState(targetTid, {
                open: true,
                activeTab: "browser",
              });
            }
          }
        }
      }
      return;
    }

    // 2a. Per-thread isolation preference changed
    if (topic === "browser.isolation_changed") {
      const embeddedStatus = payload.status as BrowserStatus | undefined;
      if (embeddedStatus && typeof embeddedStatus.running === "boolean") {
        applyBrowserStatus(embeddedStatus);
        return;
      }
      const isolatedList = Array.isArray(payload.isolated_threads)
        ? normalizeIsolatedThreads(payload.isolated_threads as string[])
        : null;
      const isolatedFlag =
        typeof payload.isolated === "boolean" ? payload.isolated : undefined;
      store.setState((prev) => {
        const nextIsolated = isolatedList
          ? isolatedList
          : evtThreadId && isolatedFlag !== undefined
            ? toggleIsolatedThreadList(prev.isolatedThreads, evtThreadId, isolatedFlag)
            : prev.isolatedThreads;
        return {
          ...prev,
          isolatedThreads: nextIsolated,
          status: prev.status ? { ...prev.status, isolated_threads: nextIsolated } : prev.status,
        };
      });
      scheduleDebouncedStatusRefresh(350);
      return;
    }

    // 2b. Control ownership / headed mode changed
    if (topic === "browser.control_changed") {
      const embeddedStatus = payload.status as BrowserStatus | undefined;
      if (embeddedStatus && typeof embeddedStatus.running === "boolean") {
        applyBrowserStatus(embeddedStatus);
        return;
      }

      const targetOwnerRaw =
        typeof payload.target_control_owner === "string"
          ? payload.target_control_owner
          : typeof payload.control_owner === "string"
            ? payload.control_owner
            : undefined;
      const nextOwner = targetOwnerRaw ? normalizeControlOwner(targetOwnerRaw) : undefined;
      const reason =
        typeof payload.handoff_reason === "string" ? payload.handoff_reason : null;
      const url = typeof payload.handoff_url === "string" ? payload.handoff_url : null;
      const agentId =
        typeof payload.handoff_agent_id === "string" ? payload.handoff_agent_id : null;
      const evtTabId = cleanId(
        typeof payload.tab_id === "string"
          ? payload.tab_id
          : typeof payload.handoff_tab_id === "string"
            ? payload.handoff_tab_id
            : null
      );
      const payloadHandoffs = Array.isArray(payload.handoffs)
        ? (payload.handoffs as BrowserHandoffState[])
        : null;
      const headed = typeof payload.headed === "boolean" ? payload.headed : undefined;

      store.setState((prev) => {
        const tabs = prev.status?.tabs ?? [];
        let nextHandoffs = payloadHandoffs ?? getEffectiveHandoffs(prev);
        if (!payloadHandoffs) {
          if (nextOwner === "human") {
            nextHandoffs = upsertHandoff(nextHandoffs, {
              scope_key: makeHandoffScopeKey(evtThreadId, evtTabId),
              tab_id: evtTabId,
              thread_id: evtThreadId,
              agent_id: agentId,
              reason,
              url,
              started_at_ms: Date.now(),
            });
          } else if (nextOwner === "agent") {
            nextHandoffs = removeMatchingHandoffs(nextHandoffs, tabs, evtThreadId, evtTabId);
          }
        }

        const nextByThread = { ...prev.byThread };
        for (const [tid, entry] of Object.entries(nextByThread)) {
          if (entry.isAgentBrowsing && findHandoffForScope(nextHandoffs, tabs, tid, null)) {
            nextByThread[tid] = { ...entry, isAgentBrowsing: false };
          }
        }

        const summary = deriveSummaryFromHandoffs(
          nextHandoffs,
          tabs,
          prev.status?.active_target_id,
          nextHandoffs.length > 0 && prev.needsHumanControl
        );
        const nextTabControlOwners = buildTabControlOwners(nextHandoffs, tabs);

        return {
          ...prev,
          ...summary,
          handoffs: nextHandoffs,
          tabControlOwners: nextTabControlOwners,
          isAgentBrowsing: hasAnyThreadBrowsing(nextByThread),
          activeDomain: extractDomain(url) ?? prev.activeDomain,
          byThread: nextByThread,
          status:
            prev.status && headed !== undefined
              ? {
                  ...prev.status,
                  headed,
                  control_owner: summary.controlOwner,
                  handoffs: nextHandoffs,
                  tab_control_owners: nextTabControlOwners,
                }
              : prev.status,
        };
      });
      updateStatusPolling();
      scheduleDebouncedStatusRefresh(350);
      return;
    }

    // 3. Agent explicitly requested human handoff (SSO / MFA / CAPTCHA / passkey)
    if (topic === "browser.handoff_requested") {
      const reason =
        (typeof payload.reason === "string" && payload.reason.trim()) ||
        "Complete authentication or interactive step in the browser.";
      const url = typeof payload.url === "string" ? payload.url : null;
      const tabId = cleanId(typeof payload.tab_id === "string" ? payload.tab_id : null);
      const agentId =
        (typeof payload.agent_id === "string" && payload.agent_id) ||
        evt.agent_id ||
        null;
      const embeddedStatus = payload.status as BrowserStatus | undefined;

      if (embeddedStatus && typeof embeddedStatus.running === "boolean") {
        applyBrowserStatus(embeddedStatus);
      }

      const domain = extractDomain(url);
      store.setState((prev) => {
        const tabs = prev.status?.tabs ?? [];
        const handoffEntry: BrowserHandoffState = {
          scope_key: makeHandoffScopeKey(evtThreadId, tabId),
          tab_id: tabId,
          thread_id: evtThreadId,
          agent_id: agentId,
          reason,
          url,
          started_at_ms: Date.now(),
        };
        const nextHandoffs = upsertHandoff(getEffectiveHandoffs(prev), handoffEntry);
        const nextByThread = { ...prev.byThread };

        // Clear agent browsing ONLY for the thread requesting handoff (or all threads if global)
        if (!evtThreadId && !tabId) {
          for (const [tid, entry] of Object.entries(nextByThread)) {
            if (entry.isAgentBrowsing) {
              nextByThread[tid] = { ...entry, isAgentBrowsing: false };
            }
          }
        } else if (evtThreadId) {
          const existing = nextByThread[evtThreadId] ?? createEmptyThreadActivity(evtThreadId);
          nextByThread[evtThreadId] = {
            ...existing,
            isAgentBrowsing: false,
            activeDomain: domain ?? existing.activeDomain,
            lastTabId: tabId ?? existing.lastTabId,
          };
        }

        const summary = deriveSummaryFromHandoffs(
          nextHandoffs,
          tabs,
          prev.status?.active_target_id,
          true
        );
        const nextTabControlOwners = buildTabControlOwners(nextHandoffs, tabs);

        return {
          ...prev,
          ...summary,
          handoffs: nextHandoffs,
          tabControlOwners: nextTabControlOwners,
          lastActiveThreadId: evtThreadId ?? prev.lastActiveThreadId,
          activeDomain: domain ?? prev.activeDomain,
          isAgentBrowsing: hasAnyThreadBrowsing(nextByThread),
          byThread: nextByThread,
          pipDismissed: false,
          pipDismissedKey: null,
        };
      });

      emitToast({
        kind: "info",
        title: `Browser input needed: ${reason}`,
        detail: domain ?? undefined,
        durationMs: 8000,
      });

      const nav = navigationStore.getState();
      const targetTid = evtThreadId ?? activeThreadId;
      if (!nav.isMobile && nav.activeSurface === "chat" && isCurrentThread) {
        openStage({ threadId: targetTid, tabId });
      } else {
        if (targetTid) {
          navigationActions.patchThreadRightPanelState(targetTid, {
            open: true,
            activeTab: "browser",
            browserTabId: tabId ?? undefined,
          });
        }
        updateStatusPolling();
        scheduleDebouncedStatusRefresh(350);
      }
      return;
    }

    // 4. Fallback telemetry from Playwright / browser_* tool events
    if (
      evt.kind === "tool_call_started" ||
      evt.kind === "tool_call_completed" ||
      topic.startsWith("tool.")
    ) {
      const toolName = String(
        payload.tool_name ?? payload.tool ?? payload.name ?? ""
      );
      if (!isBrowserToolName(toolName)) return;

      const toolArgs = (payload.tool_args ?? payload.arguments ?? payload.args ?? null) as
        | Record<string, unknown>
        | null;
      const argUrl = typeof toolArgs?.url === "string" ? toolArgs.url : null;
      const argTabId = cleanId(
        typeof toolArgs?.tab_id === "string"
          ? toolArgs.tab_id
          : typeof toolArgs?.target_id === "string"
            ? toolArgs.target_id
            : null
      );
      const domain = extractDomain(argUrl);

      if (evt.kind === "tool_call_started" || topic === "tool.started") {
        const now = Date.now();
        const cur = store.getState();
        const prevThreadAct = evtThreadId ? cur.byThread[evtThreadId] : undefined;
        const hasVeryRecentRichAction =
          (prevThreadAct?.liveActionLabel && now - prevThreadAct.liveActionUpdatedAt < 600) ||
          (!evtThreadId && cur.liveActionLabel && now - cur.liveActionUpdatedAt < 600);
        const fallbackAction: BrowserActionSnapshot = {
          tool: toolName,
          label: hasVeryRecentRichAction
            ? (prevThreadAct?.liveActionLabel ?? cur.liveActionLabel!)
            : humanizeBrowserTool(toolName, argUrl),
          url: argUrl,
          agent_id: evt.agent_id ?? "jarvis",
          thread_id: evtThreadId,
          timestamp_ms: now,
        };

        store.setState((prev) => {
          const tabs = prev.status?.tabs ?? [];
          const handoffs = getEffectiveHandoffs(prev);
          const blockedForScope = Boolean(
            findHandoffForScope(handoffs, tabs, evtThreadId, argTabId)
          );
          const nextByThread = { ...prev.byThread };
          if (evtThreadId) {
            const existing = nextByThread[evtThreadId] ?? createEmptyThreadActivity(evtThreadId);
            nextByThread[evtThreadId] = {
              ...existing,
              isAgentBrowsing: blockedForScope ? false : true,
              activeDomain: domain ?? existing.activeDomain,
              liveActionLabel: fallbackAction.label,
              liveActionAgent: fallbackAction.agent_id ?? existing.liveActionAgent,
              liveActionUpdatedAt: now,
              lastTabId: argTabId ?? existing.lastTabId,
            };
          }
          return {
            ...prev,
            isAgentBrowsing: blockedForScope
              ? hasAnyThreadBrowsing(nextByThread)
              : true,
            activeDomain: domain ?? prev.activeDomain,
            liveActionLabel: fallbackAction.label,
            liveActionAgent: fallbackAction.agent_id ?? prev.liveActionAgent,
            liveActionUpdatedAt: now,
            lastActiveThreadId: evtThreadId ?? prev.lastActiveThreadId,
            byThread: nextByThread,
          };
        });

        scheduleBrowsingExpiry();
        updateStatusPolling();
        scheduleDebouncedStatusRefresh(1000);

        const state = store.getState();
        const nav = navigationStore.getState();
        if (state.autoOpenOnAgentBrowse) {
          const targetTid = evtThreadId ?? activeThreadId;
          if (targetTid) {
            const targetPanel = getThreadRightPanelState(nav, targetTid);
            if (!targetPanel.open) {
              if (isCurrentThread && nav.activeSurface === "chat") {
                openStage({ threadId: targetTid });
              } else {
                navigationActions.patchThreadRightPanelState(targetTid, {
                  open: true,
                  activeTab: "browser",
                });
              }
            }
          }
        }
      } else {
        scheduleDebouncedStatusRefresh(800);
      }
    }
  };
}

let subscriptionInitialized = false;

export function initBrowserEventSubscription(
  handleEvent: (evt: BusEvent) => void,
  refreshStatus: () => Promise<BrowserStatus | null>
): void {
  if (subscriptionInitialized || typeof window === "undefined") return;
  subscriptionInitialized = true;

  const seenIds = new Set<string>();
  let prevEvents = activityStore.getState().events;
  for (const e of prevEvents) {
    if (e.id) seenIds.add(e.id);
  }

  activityStore.subscribe(() => {
    const nextEvents = activityStore.getState().events;
    if (nextEvents === prevEvents) return;

    const newlyAdded: BusEvent[] = [];
    for (const evt of nextEvents) {
      if (!evt.id) continue;
      if (seenIds.has(evt.id)) break;
      newlyAdded.push(evt);
    }

    const isBulkHydrate = prevEvents.length === 0 && newlyAdded.length > 3;
    prevEvents = nextEvents;

    for (const evt of newlyAdded) {
      if (evt.id) seenIds.add(evt.id);
    }

    // Cap seenIds memory
    if (seenIds.size > 400) {
      const keep = new Set<string>();
      for (const e of nextEvents) {
        if (e.id) keep.add(e.id);
      }
      seenIds.clear();
      for (const id of keep) seenIds.add(id);
    }

    if (isBulkHydrate) return;

    // Process oldest-first among newly added live events
    for (let i = newlyAdded.length - 1; i >= 0; i -= 1) {
      const evt = newlyAdded[i];
      if (isRecentEvent(evt)) {
        handleEvent(evt);
      }
    }
  });

  // Light initial status sync once shell boots
  window.setTimeout(() => {
    void refreshStatus();
  }, 700);
}

