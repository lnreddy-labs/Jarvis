import { jarvisClient } from "../api";
import { notifyJarvisEvent } from "../lib/notifications";
import { emitToast } from "../lib/toast";
import {
  formatMissionEventSpeech,
  getVoiceAnnounceMissionsEnabled,
  sharedSpeechController,
} from "../lib/voice";
import type {
  A2ATaskRecord,
  ApprovalRecord,
  AutonomyDecisionAuditRecord,
  BudgetBreachInfo,
  BusEvent,
  ClarificationRecord,
  ContextUsageSnapshot,
  MessageRecord,
  MissionBudget,
  MissionDeliverable,
  MissionRecord,
  MissionStepRecord,
  MissionUsageSnapshot,
  RunRecord,
  SubagentRunRecord,
  TaskRecord,
  ThreadUsageResponse,
  UsageSummary,
} from "../types/jarvis";
import { activityActions, activityStore } from "./activityStore";
import { hydrateCriticalShell } from "./bootstrap";
import { chatActions, chatStore, dedupeMessages } from "./chatStore";
import { connectionActions } from "./connectionStore";
import { homeActions } from "./homeStore";
import { missionsActions, missionsStore } from "./missionsStore";
import { navigationActions, navigationStore, resolveTargetString } from "./navigationStore";
import { workforceActions } from "./workforceStore";

export function normalizeNotificationSourceKind(raw?: string | null): string {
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
    case "budget":
    case "mission_budget_exceeded":
      return "mission_budget_exceeded";
    default:
      return normalized || "notification";
  }
}

export function buildNotificationDedupeKey(
  sourceKind?: string | null,
  threadId?: string | null,
  runId?: string | null,
  fallbackId?: string
): string {
  const kind = normalizeNotificationSourceKind(sourceKind);
  const target = threadId || runId || fallbackId || "global";
  return `${kind}:${target}`;
}

export function navigateFromNotification(
  sourceKind?: string | null,
  targetThreadId?: string | null,
  targetTab?: string | null,
  targetMissionId?: string | null
) {
  const normalizedKind = normalizeNotificationSourceKind(sourceKind);
  const normalizedTab = targetTab?.trim().toLowerCase() ?? null;

  if (normalizedTab === "browser" || normalizedKind === "agent_waiting_for_auth") {
    if (targetThreadId) chatActions.setSelectedThreadId(targetThreadId);
    navigationActions.openBrowserInspector(targetThreadId);
    return;
  }

  if (targetMissionId && (normalizedKind === "mission_budget_exceeded" || normalizedTab === "missions")) {
    missionsActions.setSelectedMissionId(targetMissionId);
    navigationActions.openSurface("missions", { subTab: "active" });
    return;
  }

  if (normalizedTab === "approvals" || normalizedKind === "approval_requested") {
    if (targetThreadId) chatActions.setSelectedThreadId(targetThreadId);
    navigationActions.openSurface("activity", { subTab: "approvals" });
    return;
  }

  if (normalizedTab) {
    const resolved = resolveTargetString(normalizedTab, {
      threadId: targetThreadId,
      missionId: targetMissionId,
    });
    if (targetThreadId) chatActions.setSelectedThreadId(targetThreadId);
    if (targetMissionId) missionsActions.setSelectedMissionId(targetMissionId);
    if (resolved.openBrowser) {
      navigationActions.openBrowserInspector(targetThreadId);
    } else {
      navigationActions.openSurface(resolved.surface, {
        subTab: resolved.subTab,
        agentId: resolved.agentId,
        kbPath: resolved.kbPath,
      });
    }
    return;
  }

  if (targetThreadId) {
    chatActions.selectThread(targetThreadId, true);
    return;
  }

  if (normalizedKind === "agent_run_failed") {
    navigationActions.openSurface("activity", { subTab: "traces" });
  }
}

/**
 * Creates the BusEvent dispatcher function and its timer cleanup handle
 * without initiating shell hydration or opening a WebSocket stream.
 */
export function createEventDispatcher(): {
  handleEvent: (evt: BusEvent) => void;
  dispose: () => void;
} {
  let usageTimer: number | undefined;
  const scheduleTodayUsageRefresh = () => {
    if (usageTimer !== undefined) return;
    usageTimer = window.setTimeout(() => {
      usageTimer = undefined;
      void connectionActions.refreshTodayUsage();
    }, 600);
  };

  let swarmTimer: number | undefined;
  const scheduleSwarmSync = () => {
    if (swarmTimer !== undefined) return;
    swarmTimer = window.setTimeout(() => {
      swarmTimer = undefined;
      void missionsActions.refreshSwarms();
      void chatActions.refreshThreads();
    }, 260);
  };

  const SPEECH_ANNOUNCE_DEDUPE_MS = 6_000;
  const announcedSpeechAt = new Map<string, number>();
  const maybeAnnounceMissionSpeech = (
    evt: BusEvent,
    dedupeKey: string,
    fallbackTitle?: string | null
  ) => {
    if (!getVoiceAnnounceMissionsEnabled()) return;
    const text = formatMissionEventSpeech(evt, { missionTitle: fallbackTitle });
    if (!text) return;

    const now = Date.now();
    const prev = announcedSpeechAt.get(dedupeKey);
    if (prev !== undefined && now - prev < SPEECH_ANNOUNCE_DEDUPE_MS) {
      return;
    }
    announcedSpeechAt.set(dedupeKey, now);
    if (announcedSpeechAt.size > 64) {
      for (const [k, ts] of announcedSpeechAt.entries()) {
        if (now - ts >= SPEECH_ANNOUNCE_DEDUPE_MS) {
          announcedSpeechAt.delete(k);
        }
      }
    }
    sharedSpeechController.announce(text, "mission-announcer");
  };

  const MAX_TERMINAL_RUN_IDS = 256;
  const terminalRunIds = new Set<string>();
  const recordTerminalRunId = (runId?: string | null) => {
    if (!runId) return;
    if (terminalRunIds.has(runId)) {
      terminalRunIds.delete(runId);
    }
    terminalRunIds.add(runId);
    while (terminalRunIds.size > MAX_TERMINAL_RUN_IDS) {
      const oldest = terminalRunIds.values().next().value;
      if (typeof oldest === "string") {
        terminalRunIds.delete(oldest);
      } else {
        break;
      }
    }
  };

  let lagHydrationInFlight = false;
  const triggerLagHydration = () => {
    if (lagHydrationInFlight) return;
    lagHydrationInFlight = true;
    void hydrateCriticalShell().finally(() => {
      lagHydrationInFlight = false;
    });
  };

  const handleEvent = (evt: BusEvent) => {
    if (
      evt.kind === "stream_lagged" ||
      (evt as unknown as { type?: string }).type === "stream_lagged"
    ) {
      triggerLagHydration();
      return;
    }

    const tid = evt.thread_id;
    const mid = evt.mission_id ?? (evt.payload as { mission_id?: string } | null)?.mission_id ?? null;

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
      evt.kind === "mission_created" ||
      evt.kind === "mission_updated" ||
      evt.kind === "mission_deliverable_created" ||
      evt.kind === "mission_budget_exceeded" ||
      evt.kind === "mission_recovered" ||
      evt.kind === "task_updated" ||
      evt.kind === "task_reminder_due" ||
      (evt.kind === "custom_topic" &&
        (evt.topic === "control_plane.kb_updated" ||
          evt.topic === "control_plane.memory_updated"))
    ) {
      homeActions.bumpTodayRevision();
    }

    // 1. Streaming deltas (pure in-memory, zero REST calls)
    if (evt.kind === "message_delta") {
      if (evt.run_id && terminalRunIds.has(evt.run_id)) {
        return;
      }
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
          activityStore.setState((prev) => ({
            ...prev,
            subagentStreamingById: {
              ...prev.subagentStreamingById,
              [subRecId]: (prev.subagentStreamingById[subRecId] ?? "") + payload.delta,
            },
          }));
        }
        return;
      }
      if (tid && payload) {
        chatStore.setState((prev) => {
          if (payload.clear || payload.done) {
            if (!(tid in prev.streamingByThread)) return prev;
            const next = { ...prev.streamingByThread };
            delete next[tid];
            return { ...prev, streamingByThread: next };
          }
          if (typeof payload.delta === "string") {
            return {
              ...prev,
              streamingByThread: {
                ...prev.streamingByThread,
                [tid]: (prev.streamingByThread[tid] ?? "") + payload.delta,
              },
            };
          }
          if (typeof payload.full_text === "string") {
            return {
              ...prev,
              streamingByThread: { ...prev.streamingByThread, [tid]: payload.full_text },
            };
          }
          return prev;
        });
      }
      return;
    }

    if (evt.kind === "assistant_stream_delta") {
      if (evt.run_id && terminalRunIds.has(evt.run_id)) {
        return;
      }
      const payload = evt.payload as {
        delta?: string;
        full_text?: string;
        done?: boolean;
        clear?: boolean;
      } | null;
      if (tid && payload) {
        chatStore.setState((prev) => {
          if (payload.clear || payload.done) {
            if (!(tid in prev.streamingByThread)) return prev;
            const next = { ...prev.streamingByThread };
            delete next[tid];
            return { ...prev, streamingByThread: next };
          }
          if (typeof payload.full_text === "string") {
            return {
              ...prev,
              streamingByThread: { ...prev.streamingByThread, [tid]: payload.full_text },
            };
          }
          if (typeof payload.delta === "string") {
            return {
              ...prev,
              streamingByThread: {
                ...prev.streamingByThread,
                [tid]: (prev.streamingByThread[tid] ?? "") + payload.delta,
              },
            };
          }
          return prev;
        });
      }
      return;
    }

    if (evt.kind === "reasoning_delta") {
      if (evt.run_id && terminalRunIds.has(evt.run_id)) {
        return;
      }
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
          activityStore.setState((prev) => ({
            ...prev,
            subagentReasoningById: { ...prev.subagentReasoningById, [subRecId]: payload.text! },
          }));
        } else if (typeof payload.delta === "string" && payload.delta.length > 0) {
          activityStore.setState((prev) => ({
            ...prev,
            subagentReasoningById: {
              ...prev.subagentReasoningById,
              [subRecId]: (prev.subagentReasoningById[subRecId] ?? "") + payload.delta,
            },
          }));
        }
        return;
      }
      if (tid && payload) {
        chatStore.setState((prev) => {
          if (payload.clear || payload.done) {
            if (!(tid in prev.reasoningByThread)) return prev;
            const next = { ...prev.reasoningByThread };
            delete next[tid];
            return { ...prev, reasoningByThread: next };
          }
          if (typeof payload.text === "string") {
            return {
              ...prev,
              reasoningByThread: { ...prev.reasoningByThread, [tid]: payload.text },
            };
          }
          if (typeof payload.delta === "string") {
            return {
              ...prev,
              reasoningByThread: {
                ...prev.reasoningByThread,
                [tid]: (prev.reasoningByThread[tid] ?? "") + payload.delta,
              },
            };
          }
          return prev;
        });
      }
      return;
    }

    // 2. Custom control-plane topics
    if (evt.kind === "custom_topic") {
      const payload = evt.payload as { thread_title?: string } | null;
      if (tid && typeof payload?.thread_title === "string" && payload.thread_title.trim()) {
        const nextTitle = payload.thread_title.trim();
        chatStore.setState((prev) => ({
          ...prev,
          threads: prev.threads.map((t) => (t.id === tid ? { ...t, title: nextTitle } : t)),
        }));
        return;
      }
      if (
        evt.topic === "control_plane.kb_updated" ||
        evt.topic === "control_plane.memory_updated"
      ) {
        workforceActions.bumpKbRevision();
        if (evt.topic === "control_plane.memory_updated") {
          void workforceActions.refreshMemories();
        }
      }
      if (evt.topic === "control_plane.voice_updated") {
        connectionActions.bumpVoiceRevision();
      }
    }

    // Record in recent bus events ring buffer
    activityActions.pushEvent(evt);

    // 3. Notifications & Task Reminders
    if (evt.kind === "notification_dispatched") {
      const payload = evt.payload as {
        title?: string;
        body?: string;
        thread_id?: string | null;
        run_id?: string | null;
        mission_id?: string | null;
        source_kind?: string | null;
        tab?: string | null;
      } | null;
      const sourceKind = payload?.source_kind ?? "notification";
      const targetTid = payload?.thread_id ?? tid ?? null;
      const targetRunId = payload?.run_id ?? evt.run_id ?? null;
      const targetMid = payload?.mission_id ?? mid ?? null;
      notifyJarvisEvent({
        key: buildNotificationDedupeKey(sourceKind, targetTid, targetRunId, evt.id),
        title: payload?.title?.trim() || "Jarvis Notification",
        body: payload?.body?.trim() || "An event requires your attention.",
        onClick: () => navigateFromNotification(sourceKind, targetTid, payload?.tab, targetMid),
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
      emitToast({ kind: "info", title, detail, durationMs: 8000 });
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
            "home"
          ),
      });
      return;
    }

    if (evt.kind === "task_updated") {
      return;
    }

    // 4. Messages
    if (evt.kind === "message_posted") {
      const payload = evt.payload as { role?: string; message?: MessageRecord } | null;
      const msg = payload?.message;
      const role = msg?.role ?? payload?.role;
      if (tid && role === "assistant") {
        chatActions.clearThreadStreams(tid);
      }
      if (msg && msg.id && msg.thread_id) {
        const { selectedThreadId, secondaryThreadId } = chatStore.getState();
        const { splitMode } = navigationStore.getState();
        if (msg.thread_id === selectedThreadId) {
          chatStore.setState((prev) => ({
            ...prev,
            messages: dedupeMessages([...prev.messages, msg]),
          }));
        }
        if (splitMode && msg.thread_id === secondaryThreadId) {
          chatStore.setState((prev) => ({
            ...prev,
            secondaryMessages: dedupeMessages([...prev.secondaryMessages, msg]),
          }));
        }
      }
      chatActions.refreshVisibleThreads(tid);
      void chatActions.refreshThreads();
      return;
    }

    // 5. Agent Runs & Auth Wait
    if (
      evt.kind === "agent_run_started" ||
      evt.kind === "agent_run_completed" ||
      evt.kind === "agent_run_failed" ||
      evt.kind === "agent_run_canceled"
    ) {
      const payload = evt.payload as { run?: RunRecord; error?: string } | null;
      const nextStatus: RunRecord["status"] =
        evt.kind === "agent_run_started"
          ? "running"
          : evt.kind === "agent_run_completed"
            ? "completed"
            : evt.kind === "agent_run_failed"
              ? "failed"
              : "canceled";

      const targetRunId = evt.run_id ?? payload?.run?.id ?? null;
      if (evt.kind === "agent_run_started") {
        if (targetRunId) terminalRunIds.delete(targetRunId);
      } else {
        recordTerminalRunId(targetRunId);
        if (tid) {
          chatActions.clearThreadStreams(tid);
        }
      }

      if (payload?.run) {
        activityActions.upsertRun(payload.run);
      } else if (evt.run_id) {
        const runId = evt.run_id;
        activityStore.setState((prev) => {
          const exists = prev.runs.some((r) => r.id === runId);
          if (exists) {
            return {
              ...prev,
              runs: prev.runs.map((r) =>
                r.id === runId
                  ? {
                      ...r,
                      status: nextStatus,
                      error: payload?.error ?? r.error,
                      finished_at:
                        evt.kind === "agent_run_started" ? r.finished_at : evt.created_at,
                    }
                  : r
              ),
            };
          }
          if (evt.kind === "agent_run_started" && tid) {
            const synthesized: RunRecord = {
              id: runId,
              agent_id: evt.agent_id ?? "jarvis",
              thread_id: tid,
              mission_id: mid,
              correlation_id: evt.correlation?.correlation_id ?? runId,
              trigger_source: "chat",
              status: "running",
              steps_taken: 0,
              started_at: evt.created_at,
            };
            return { ...prev, runs: [synthesized, ...prev.runs] };
          }
          return prev;
        });
      }

      if (evt.kind === "agent_run_failed" && typeof document !== "undefined" && document.hidden) {
        const agentLabel = evt.agent_id ?? payload?.run?.agent_id ?? "jarvis";
        const errMsg =
          payload?.error ?? payload?.run?.error ?? "An agent run failed and needs review.";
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
            navigateFromNotification("agent_run_failed", tid ?? payload?.run?.thread_id ?? null),
        });
      }

      void activityActions.refreshRuns();
      chatActions.refreshVisibleThreads(tid);
      if (navigationStore.getState().activeSurface === "activity") {
        void activityActions.refreshTraces();
      }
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
          key: buildNotificationDedupeKey("agent_waiting_for_auth", tid, evt.run_id, evt.id),
          title: "Authentication required",
          body:
            payload?.message ??
            payload?.reason ??
            payload?.detail ??
            "Open the Live Browser to complete sign-in.",
          onClick: () => navigateFromNotification("agent_waiting_for_auth", tid),
        });
      }
      void activityActions.refreshRuns();
      return;
    }

    // 6. Approvals & Clarifications
    if (evt.kind === "approval_requested" || evt.kind === "approval_decided") {
      const payload = evt.payload as {
        approval?: ApprovalRecord;
        approval_id?: string;
        approved?: boolean;
      } | null;
      const approvalObj = payload?.approval;
      const approvalId = approvalObj?.id ?? payload?.approval_id ?? null;
      const resolvedMissionId = mid ?? approvalObj?.mission_id ?? null;

      if (approvalObj) {
        activityStore.setState((prev) => ({
          ...prev,
          approvals: [approvalObj, ...prev.approvals.filter((a) => a.id !== approvalObj.id)],
        }));
      } else if (evt.kind === "approval_decided" && approvalId) {
        const nextStatus: ApprovalRecord["status"] =
          payload?.approved === false ? "rejected" : "approved";
        activityStore.setState((prev) => ({
          ...prev,
          approvals: prev.approvals.map((a) =>
            a.id === approvalId ? { ...a, status: nextStatus } : a
          ),
        }));
      }

      if (evt.kind === "approval_decided" && approvalId) {
        const nextStatus =
          approvalObj?.status ?? (payload?.approved === false ? "rejected" : "approved");
        missionsActions.reconcileApproval(approvalId, nextStatus, resolvedMissionId);
      } else if (evt.kind === "approval_requested") {
        void missionsActions.refreshMissions();
        if (resolvedMissionId) void missionsActions.loadMissionDetail(resolvedMissionId);
      }

      if (evt.kind === "approval_requested") {
        maybeAnnounceMissionSpeech(
          evt,
          `approval_requested:${approvalId ?? evt.run_id ?? evt.id}`
        );
      }
      if (
        evt.kind === "approval_requested" &&
        typeof document !== "undefined" &&
        document.hidden
      ) {
        const approval = approvalObj;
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
      void activityActions.refreshApprovals();
      void activityActions.refreshRuns();
      return;
    }

    if (evt.kind === "clarification_requested" || evt.kind === "clarification_answered") {
      const payload = evt.payload as {
        clarification?: ClarificationRecord;
        clarification_id?: string;
      } | null;
      const clarificationObj = payload?.clarification;
      const clarificationId = clarificationObj?.id ?? payload?.clarification_id ?? null;
      const resolvedMissionId = mid ?? clarificationObj?.mission_id ?? null;

      if (clarificationObj) {
        activityStore.setState((prev) => ({
          ...prev,
          clarifications: [
            clarificationObj,
            ...prev.clarifications.filter((c) => c.id !== clarificationObj.id),
          ],
        }));
      }
      if (evt.kind === "clarification_answered" && clarificationId) {
        missionsActions.reconcileClarification(
          clarificationId,
          clarificationObj?.status ?? "answered",
          resolvedMissionId
        );
      } else if (evt.kind === "clarification_requested") {
        void missionsActions.refreshMissions();
        if (resolvedMissionId) void missionsActions.loadMissionDetail(resolvedMissionId);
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
      void activityActions.refreshClarifications();
      void activityActions.refreshRuns();
      if (mid) void missionsActions.loadMissionDetail(mid);
      return;
    }

    // 7. Usage & Context
    if (evt.kind === "usage_updated") {
      const payload = evt.payload as {
        thread_usage?: ThreadUsageResponse | null;
        run_usage?: UsageSummary | null;
        subagent_id?: string | null;
        subagent_record_id?: string | null;
        subagent_usage?: UsageSummary | null;
      } | null;
      if (payload?.thread_usage?.thread_id) {
        const incoming = payload.thread_usage;
        chatStore.setState((prev) => ({
          ...prev,
          threadUsageById: {
            ...prev.threadUsageById,
            [incoming.thread_id]: {
              ...incoming,
              context: incoming.context ?? prev.threadUsageById[incoming.thread_id]?.context ?? null,
            },
          },
        }));
      }
      if (payload?.run_usage && evt.run_id) {
        const runId = evt.run_id;
        const runUsage = payload.run_usage;
        activityStore.setState((prev) => {
          const idx = prev.runs.findIndex((r) => r.id === runId);
          if (idx === -1) return prev;
          const next = prev.runs.slice();
          next[idx] = { ...next[idx], usage: runUsage };
          return { ...prev, runs: next };
        });
      }
      if (payload?.subagent_usage && (payload.subagent_record_id || payload.subagent_id)) {
        const subRecId = payload.subagent_record_id;
        const subId = payload.subagent_id;
        const subUsage = payload.subagent_usage;
        activityStore.setState((prev) => {
          const idx = prev.subagents.findIndex(
            (s) =>
              (subRecId && s.id === subRecId) ||
              (subId &&
                s.run_id === evt.run_id &&
                (s.subagent_id === subId || s.tool_call_id === subId))
          );
          if (idx === -1) return prev;
          const next = prev.subagents.slice();
          next[idx] = { ...next[idx], usage: subUsage, total_tokens: subUsage.total_tokens };
          return { ...prev, subagents: next };
        });
      }
      scheduleTodayUsageRefresh();
      return;
    }

    if (evt.kind === "context_updated") {
      const payload = evt.payload as { context?: ContextUsageSnapshot | null } | null;
      if (tid && payload?.context) {
        const ctx = payload.context;
        chatStore.setState((prev) => {
          const existing = prev.threadUsageById[tid];
          return {
            ...prev,
            threadUsageById: {
              ...prev.threadUsageById,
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
            },
          };
        });
      }
      return;
    }

    // 8. Tool Calls, Subagents & A2A Tasks
    if (
      evt.kind === "tool_call_started" ||
      evt.kind === "tool_call_completed" ||
      evt.kind === "subagent_event"
    ) {
      if (evt.kind === "subagent_event") {
        const payload = evt.payload as { subagent?: SubagentRunRecord | null } | null;
        const incoming = payload?.subagent;
        if (incoming?.id) {
          activityStore.setState((prev) => {
            const idx = prev.subagents.findIndex((s) => s.id === incoming.id);
            const nextSubs =
              idx === -1
                ? [incoming, ...prev.subagents]
                : prev.subagents.map((s, i) => (i === idx ? incoming : s));
            let nextStream = prev.subagentStreamingById;
            let nextReason = prev.subagentReasoningById;
            if (incoming.status !== "running") {
              if (incoming.id in nextStream) {
                nextStream = { ...nextStream };
                delete nextStream[incoming.id];
              }
              if (incoming.id in nextReason) {
                nextReason = { ...nextReason };
                delete nextReason[incoming.id];
              }
            }
            return {
              ...prev,
              subagents: nextSubs,
              subagentStreamingById: nextStream,
              subagentReasoningById: nextReason,
            };
          });
        }
      }
      if (evt.kind === "tool_call_completed") {
        chatActions.refreshVisibleThreads(tid);
      }
      return;
    }

    if (evt.kind === "a2a_task_updated") {
      const payload = evt.payload as { task?: A2ATaskRecord } | null;
      if (payload?.task) {
        const incoming = payload.task;
        activityStore.setState((prev) => {
          const idx = prev.a2aTasks.findIndex((t) => t.id === incoming.id);
          return {
            ...prev,
            a2aTasks:
              idx === -1
                ? [incoming, ...prev.a2aTasks]
                : prev.a2aTasks.map((t, i) => (i === idx ? incoming : t)),
          };
        });
      }
      return;
    }

    // 9. Swarms
    if (
      evt.kind === "swarm_created" ||
      evt.kind === "swarm_updated" ||
      evt.kind === "swarm_worker_updated" ||
      evt.kind === "swarm_message_posted"
    ) {
      missionsActions.bumpSwarmRevision();
      if (
        evt.kind === "swarm_created" ||
        evt.kind === "swarm_updated" ||
        evt.kind === "swarm_worker_updated"
      ) {
        scheduleSwarmSync();
      }
      return;
    }

    // 10. Phase 2 Missions (all 9 canonical EventKinds)
    if (evt.kind === "mission_created") {
      const payload = evt.payload as { mission?: MissionRecord } | null;
      if (payload?.mission) {
        missionsActions.upsertMission(payload.mission);
      } else {
        void missionsActions.refreshMissions();
      }
      return;
    }

    if (evt.kind === "mission_updated") {
      const payload = evt.payload as {
        mission?: MissionRecord;
        to_status?: string;
        reason?: string;
      } | null;
      if (payload?.mission) {
        const m = payload.mission;
        missionsActions.upsertMission(m);
        maybeAnnounceMissionSpeech(evt, `mission_updated:${m.id}:${m.status}`, m.title);
        if (m.status === "paused_budget" || m.status === "interrupted") {
          const label =
            m.status === "paused_budget" ? "Mission paused (budget limit)" : "Mission interrupted";
          const detail = m.pause_reason || payload.reason || m.title;
          emitToast({ kind: "info", title: label, detail, durationMs: 7000 });
          if (typeof document !== "undefined" && document.hidden) {
            notifyJarvisEvent({
              key: buildNotificationDedupeKey(m.status, m.coordinator_thread_id, m.id, evt.id),
              title: `${label}: ${m.title}`,
              body: detail,
              onClick: () =>
                navigateFromNotification(m.status, m.coordinator_thread_id, "missions", m.id),
            });
          }
        }
      } else if (mid) {
        const existingTitle = missionsStore.getState().missions.find((m) => m.id === mid)?.title;
        maybeAnnounceMissionSpeech(
          evt,
          `mission_updated:${mid}:${payload?.to_status ?? evt.id}`,
          existingTitle
        );
        void missionsActions.loadMissionDetail(mid);
      }
      return;
    }

    if (evt.kind === "mission_step_updated") {
      const payload = evt.payload as { mission_id?: string; step?: MissionStepRecord } | null;
      const targetMid = payload?.mission_id ?? mid;
      if (targetMid && payload?.step) {
        missionsActions.upsertMissionStep(targetMid, payload.step);
      }
      return;
    }

    if (
      evt.kind === "mission_deliverable_created" ||
      evt.kind === "mission_deliverable_updated"
    ) {
      const payload = evt.payload as { deliverable?: MissionDeliverable } | null;
      if (payload?.deliverable) {
        missionsActions.upsertDeliverable(payload.deliverable);
        if (evt.kind === "mission_deliverable_created") {
          emitToast({
            kind: "ok",
            title: "Deliverable ready",
            detail: payload.deliverable.title,
          });
        }
      }
      return;
    }

    if (evt.kind === "mission_usage_updated") {
      const payload = evt.payload as {
        mission_id?: string;
        usage?: MissionUsageSnapshot;
        budget?: MissionBudget;
      } | null;
      const targetMid = payload?.mission_id ?? mid;
      if (targetMid && payload?.usage) {
        missionsActions.patchMissionUsage(targetMid, payload.usage, payload.budget);
      }
      return;
    }

    if (evt.kind === "mission_budget_warning") {
      const payload = evt.payload as {
        mission_id?: string;
        dimension?: string;
        pct?: number;
      } | null;
      const targetMid = payload?.mission_id ?? mid;
      const mission = targetMid
        ? missionsStore.getState().missions.find((m) => m.id === targetMid)
        : null;
      emitToast({
        kind: "info",
        title: `Budget warning (${payload?.pct ?? 80}%)`,
        detail: `${mission?.title ?? "Mission"} approaching ${payload?.dimension ?? "budget"} limit.`,
      });
      return;
    }

    if (evt.kind === "mission_budget_exceeded") {
      const payload = evt.payload as {
        mission_id?: string;
        breach?: BudgetBreachInfo;
        mission?: MissionRecord;
      } | null;
      if (payload?.mission) {
        missionsActions.upsertMission(payload.mission);
      } else if (mid && payload?.breach) {
        const existing = missionsStore.getState().missions.find((m) => m.id === mid);
        if (existing) {
          missionsActions.patchMissionUsage(mid, existing.usage, existing.budget, payload.breach);
        }
      }
      const mTitle =
        payload?.mission?.title ??
        missionsStore.getState().missions.find((m) => m.id === mid)?.title ??
        "Mission";
      maybeAnnounceMissionSpeech(evt, `mission_budget_exceeded:${mid ?? evt.id}`, mTitle);
      const dim = payload?.breach?.dimension ?? "budget";
      emitToast({
        kind: "err",
        title: `Mission paused: ${dim} budget reached`,
        detail: `${mTitle} paused cleanly. Extend budget to resume.`,
        durationMs: 8000,
      });
      if (typeof document !== "undefined" && document.hidden) {
        notifyJarvisEvent({
          key: buildNotificationDedupeKey("mission_budget_exceeded", tid, mid ?? evt.id, evt.id),
          title: `Mission paused (${dim} limit)`,
          body: `${mTitle} hit its ${dim} budget cap.`,
          onClick: () => navigateFromNotification("mission_budget_exceeded", tid, "missions", mid),
        });
      }
      return;
    }

    if (evt.kind === "mission_recovered") {
      const payload = evt.payload as { mission?: MissionRecord } | null;
      if (payload?.mission) {
        missionsActions.upsertMission(payload.mission);
      } else {
        void missionsActions.refreshMissions();
      }
      return;
    }

    // 11. Workforce & Policy events (Phase 2/3/4)
    if (evt.kind === "specialist_updated") {
      void workforceActions.refreshAgents();
      void missionsActions.refreshAutomations();
      return;
    }

    if (evt.kind === "policy_decision_recorded") {
      const payload = evt.payload as {
        id?: string;
        agent_id?: string;
        mission_id?: string | null;
        run_id?: string | null;
        tool_name?: string;
        category?: string;
        decision?:
          | string
          | {
              outcome?: string;
              reason?: string | null;
              audit_note?: string | null;
              code?: string;
            };
        reason?: string | null;
        created_at?: string;
      } | null;
      if (payload && payload.tool_name) {
        const rawDecision = payload.decision;
        const outcomeRaw =
          typeof rawDecision === "string" ? rawDecision : rawDecision?.outcome ?? "allow";
        const normalizedDecision: AutonomyDecisionAuditRecord["decision"] =
          outcomeRaw === "deny" || outcomeRaw === "require_approval" ? outcomeRaw : "allow";
        const normalizedReason =
          (typeof rawDecision === "object" && rawDecision !== null
            ? rawDecision.reason ?? rawDecision.audit_note ?? null
            : null) ??
          payload.reason ??
          null;
        const record: AutonomyDecisionAuditRecord = {
          id: payload.id ?? evt.id,
          agent_id: payload.agent_id ?? evt.agent_id ?? "jarvis",
          mission_id: payload.mission_id ?? mid,
          run_id: payload.run_id ?? evt.run_id,
          tool_name: payload.tool_name,
          category: payload.category,
          decision: normalizedDecision,
          reason: normalizedReason,
          created_at: payload.created_at ?? evt.created_at,
        };
        activityActions.pushPolicyAudit(record);
        if (record.decision === "deny") {
          emitToast({
            kind: "info",
            title: `Blocked by policy: ${record.tool_name}`,
            detail: record.reason ?? undefined,
          });
        }
      }
      return;
    }
  };

  const dispose = () => {
    if (usageTimer !== undefined) {
      window.clearTimeout(usageTimer);
      usageTimer = undefined;
    }
    if (swarmTimer !== undefined) {
      window.clearTimeout(swarmTimer);
      swarmTimer = undefined;
    }
  };

  return { handleEvent, dispose };
}

/**
 * Starts the single WebSocket event stream and dispatches every BusEvent
 * directly to its owning domain store (zero 19-endpoint refreshAll storms).
 */
export function startEventDispatcher(): () => void {
  void hydrateCriticalShell();

  let needsReconnectHydration = false;
  const { handleEvent, dispose } = createEventDispatcher();
  const disconnect = jarvisClient.connectEventStream(handleEvent, (isConnected) => {
    connectionActions.setConnected(isConnected);
    if (!isConnected) {
      needsReconnectHydration = true;
      return;
    }
    if (needsReconnectHydration) {
      needsReconnectHydration = false;
      void hydrateCriticalShell();
    }
  });

  return () => {
    dispose();
    disconnect();
  };
}
