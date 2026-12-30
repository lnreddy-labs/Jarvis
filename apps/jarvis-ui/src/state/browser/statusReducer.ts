import type { BrowserHandoffState, BrowserStatus } from "../../types/jarvis";
import {
  AGENT_BROWSING_EXPIRE_MS,
  buildTabControlOwners,
  cleanId,
  createEmptyThreadActivity,
  deriveSummaryFromHandoffs,
  extractDomain,
  findHandoffForScope,
  hasAnyThreadBrowsing,
  makeHandoffScopeKey,
  normalizeControlOwner,
  normalizeIsolatedThreads,
} from "./helpers";
import type { BrowserState, ThreadBrowserActivity } from "./types";

export interface ReducedBrowserStatus {
  nextState: BrowserState;
  hasFreshAction: boolean;
  actionAgeMs: number;
}

/**
 * Pure reducer applying a freshly fetched or bus-embedded `BrowserStatus`
 * snapshot onto the current `BrowserState`.
 */
export function reduceBrowserStatus(
  prev: BrowserState,
  status: BrowserStatus,
  now = Date.now()
): ReducedBrowserStatus {
  const activeTab =
    status.tabs.find((t) => t.id === status.active_target_id) ?? status.tabs[0] ?? null;
  const legacyControlOwner = normalizeControlOwner(status.control_owner);
  const lastAction = status.last_action ?? null;
  const actionAgeMs =
    lastAction && typeof lastAction.timestamp_ms === "number"
      ? now - lastAction.timestamp_ms
      : Number.POSITIVE_INFINITY;
  const actionThreadId = cleanId(lastAction?.thread_id);
  const serverIsolatedThreads = Array.isArray(status.isolated_threads)
    ? normalizeIsolatedThreads(status.isolated_threads)
    : null;
  const nextIsolatedThreads = serverIsolatedThreads ?? prev.isolatedThreads;

  let nextHandoffs: BrowserHandoffState[];
  if (Array.isArray(status.handoffs)) {
    nextHandoffs = status.handoffs;
  } else if (legacyControlOwner === "human") {
    const tid = cleanId(status.handoff_thread_id);
    const tabId = cleanId(status.handoff_tab_id);
    nextHandoffs = [
      {
        scope_key: makeHandoffScopeKey(tid, tabId),
        tab_id: tabId,
        thread_id: tid,
        agent_id: cleanId(status.handoff_agent_id),
        reason: status.handoff_reason ?? null,
        url: status.handoff_url ?? null,
        started_at_ms: now,
      },
    ];
  } else {
    nextHandoffs = [];
  }

  const nextTabControlOwners = buildTabControlOwners(
    nextHandoffs,
    status.tabs,
    status.tab_control_owners
  );
  const actionBlockedByHuman = Boolean(
    findHandoffForScope(nextHandoffs, status.tabs, actionThreadId, null)
  );
  const hasFreshAction =
    status.running &&
    !actionBlockedByHuman &&
    actionAgeMs >= -5_000 &&
    actionAgeMs < AGENT_BROWSING_EXPIRE_MS;

  const resolvedDomain =
    extractDomain(status.handoff_url) ??
    extractDomain(activeTab?.url) ??
    extractDomain(lastAction?.url) ??
    (status.running ? prev.activeDomain : null);

  if (!status.running) {
    const clearedByThread: Record<string, ThreadBrowserActivity> = {};
    for (const [tid, entry] of Object.entries(prev.byThread)) {
      clearedByThread[tid] = {
        ...entry,
        isAgentBrowsing: false,
        liveActionLabel: null,
        liveActionAgent: null,
      };
    }
    return {
      hasFreshAction: false,
      actionAgeMs,
      nextState: {
        ...prev,
        status,
        isolatedThreads: nextIsolatedThreads,
        isAgentBrowsing: false,
        activeDomain: null,
        liveActionLabel: null,
        liveActionAgent: null,
        controlOwner: "agent",
        needsHumanControl: false,
        handoffReason: null,
        handoffUrl: null,
        handoffAgentId: null,
        handoffThreadId: null,
        handoffTabId: null,
        handoffs: [],
        tabControlOwners: {},
        byThread: clearedByThread,
      },
    };
  }

  const nextByThread: Record<string, ThreadBrowserActivity> = { ...prev.byThread };

  // Sync tab domains per owning thread
  for (const tab of status.tabs) {
    if (!tab.owner_thread_id) continue;
    const tid = tab.owner_thread_id;
    const existing = nextByThread[tid] ?? createEmptyThreadActivity(tid);
    const tabDomain = extractDomain(tab.url);
    if (tab.id === status.active_target_id || !existing.lastTabId) {
      nextByThread[tid] = {
        ...existing,
        lastTabId: tab.id,
        activeDomain: tabDomain ?? existing.activeDomain,
      };
    }
  }

  // Clear active agent browsing ONLY on threads actually under human control
  for (const [tid, entry] of Object.entries(nextByThread)) {
    if (entry.isAgentBrowsing && findHandoffForScope(nextHandoffs, status.tabs, tid, null)) {
      nextByThread[tid] = { ...entry, isAgentBrowsing: false };
    }
  }

  if (hasFreshAction && actionThreadId) {
    const existing = nextByThread[actionThreadId] ?? createEmptyThreadActivity(actionThreadId);
    nextByThread[actionThreadId] = {
      ...existing,
      isAgentBrowsing: true,
      activeDomain: extractDomain(lastAction?.url) ?? existing.activeDomain,
      liveActionLabel: lastAction?.label || existing.liveActionLabel,
      liveActionAgent: lastAction?.agent_id || existing.liveActionAgent,
      liveActionUpdatedAt: Math.max(
        existing.liveActionUpdatedAt,
        lastAction?.timestamp_ms ?? now
      ),
    };
  }

  const summary = deriveSummaryFromHandoffs(
    nextHandoffs,
    status.tabs,
    status.active_target_id,
    Boolean(status.handoff_reason || (nextHandoffs.length > 0 && prev.needsHumanControl))
  );
  const hasGlobalLock = nextHandoffs.some((h) => !cleanId(h.tab_id) && !cleanId(h.thread_id));
  const nextIsBrowsing = hasGlobalLock
    ? false
    : hasFreshAction
      ? true
      : hasAnyThreadBrowsing(nextByThread) ||
        (Object.keys(nextByThread).length === 0 &&
          prev.isAgentBrowsing &&
          now - prev.liveActionUpdatedAt < AGENT_BROWSING_EXPIRE_MS);

  return {
    hasFreshAction,
    actionAgeMs,
    nextState: {
      ...prev,
      status,
      isolatedThreads: nextIsolatedThreads,
      activeDomain: resolvedDomain,
      controlOwner: summary.controlOwner,
      needsHumanControl: summary.needsHumanControl,
      handoffReason:
        summary.handoffReason ?? (summary.controlOwner === "human" ? prev.handoffReason : null),
      handoffUrl: summary.handoffUrl ?? (summary.controlOwner === "human" ? prev.handoffUrl : null),
      handoffAgentId:
        summary.handoffAgentId ?? (summary.controlOwner === "human" ? prev.handoffAgentId : null),
      handoffThreadId:
        summary.handoffThreadId ?? (summary.controlOwner === "human" ? prev.handoffThreadId : null),
      handoffTabId:
        summary.handoffTabId ?? (summary.controlOwner === "human" ? prev.handoffTabId : null),
      handoffs: nextHandoffs,
      tabControlOwners: nextTabControlOwners,
      lastActiveThreadId:
        (summary.controlOwner === "human" ? summary.handoffThreadId : actionThreadId) ??
        actionThreadId ??
        prev.lastActiveThreadId,
      isAgentBrowsing: nextIsBrowsing,
      liveActionLabel:
        hasFreshAction && lastAction?.label ? lastAction.label : prev.liveActionLabel,
      liveActionAgent:
        hasFreshAction && lastAction?.agent_id ? lastAction.agent_id : prev.liveActionAgent,
      liveActionUpdatedAt:
        hasFreshAction && lastAction?.timestamp_ms
          ? Math.max(prev.liveActionUpdatedAt, lastAction.timestamp_ms)
          : prev.liveActionUpdatedAt,
      byThread: nextByThread,
    },
  };
}
