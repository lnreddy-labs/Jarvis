import { jarvisClient } from "../api";
import type {
  AttachmentRecord,
  CreateMissionResponse,
  MessageRecord,
  MissionRecord,
  NewThreadDefaults,
  PromoteThreadToMissionRequest,
  SwarmRecord,
  ThreadRecord,
  ThreadUsageResponse,
  ThreadWorkspacePatch,
} from "../types/jarvis";
import { activityActions } from "./activityStore";
import { browserActions } from "./browserStore";
import { connectionStore } from "./connectionStore";
import { createStore, useStore } from "./createStore";
import { homeActions } from "./homeStore";
import { missionsActions, missionsStore } from "./missionsStore";
import {
  navigationActions,
  navigationStore,
  registerActiveThreadResolver,
} from "./navigationStore";
import { workforceActions, workforceStore } from "./workforceStore";

const NEW_THREAD_DEFAULTS_KEY = "jarvis.newThreadDefaults.v1";
export const MAIN_STREAM_THREAD_ID = "jarvis-main-stream";

export function isMainStreamThread(
  thread: ThreadRecord,
  mainStreamThreadId?: string | null
): boolean {
  if (mainStreamThreadId && thread.id === mainStreamThreadId) return true;
  return Boolean(thread.is_main_stream) || thread.id === MAIN_STREAM_THREAD_ID;
}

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

export function isLegacyOrphanedSwarmWorkerThread(thread: ThreadRecord): boolean {
  const title = thread.title.trim();
  return (
    title.startsWith("[Swarm]") ||
    title.startsWith("Swarm:") ||
    title.startsWith("[Mission]")
  );
}

/**
 * Returns user-facing conversation threads for the Chat sidebar, hiding internal
 * Swarm worker threads, dedicated Swarm coordinator threads, and autopilot Mission
 * execution threads (which live under the Missions surface instead of polluting Chat).
 * User-initiated chats promoted to a Mission (`agent_mode !== "autopilot"`) stay visible.
 */
export function getVisibleSidebarThreads(
  threads: ThreadRecord[],
  swarms: SwarmRecord[],
  missions?: MissionRecord[],
  mainStreamThreadId?: string | null
): ThreadRecord[] {
  const workerIds = new Set(swarms.flatMap((s) => s.workers.map((w) => w.thread_id)));
  const swarmCoordinatorIds = new Set(
    swarms.map((s) => s.coordinator_thread_id).filter((id): id is string => Boolean(id))
  );
  const swarmMissionIds = new Set(
    (missions ?? []).filter((m) => m.mode === "swarm").map((m) => m.id)
  );
  const internalMissionCoordinatorIds = new Set(
    (missions ?? [])
      .filter((m) => m.source !== "chat" && Boolean(m.coordinator_thread_id))
      .map((m) => m.coordinator_thread_id as string)
  );

  return threads.filter((t) => {
    if (isMainStreamThread(t, mainStreamThreadId)) return false;
    if (workerIds.has(t.id)) return false;
    if (isLegacyOrphanedSwarmWorkerThread(t)) return false;
    // Internal mission/swarm threads spawned in autopilot mode belong in Missions, not Chat.
    if (t.agent_mode === "autopilot" && (Boolean(t.mission_id) || swarmCoordinatorIds.has(t.id))) {
      return false;
    }
    if (t.mission_id && swarmMissionIds.has(t.mission_id) && t.agent_mode === "autopilot") {
      return false;
    }
    if (internalMissionCoordinatorIds.has(t.id) && t.agent_mode === "autopilot") {
      return false;
    }
    return true;
  });
}

export interface ChatState {
  threads: ThreadRecord[];
  mainStreamThreadId: string | null;
  selectedThreadId: string | null;
  secondaryThreadId: string | null;
  messages: MessageRecord[];
  secondaryMessages: MessageRecord[];
  threadUsageById: Record<string, ThreadUsageResponse>;
  streamingByThread: Record<string, string>;
  reasoningByThread: Record<string, string>;
  sendingThreadId: string | null;
  cancellingRunId: string | null;
  newThreadDefaults: NewThreadDefaults;
}

const initialThreadFromLink = navigationStore.getState().initialDeepLink.threadId ?? null;

export const chatStore = createStore<ChatState>({
  threads: [],
  mainStreamThreadId: null,
  selectedThreadId: initialThreadFromLink,
  secondaryThreadId: null,
  messages: [],
  secondaryMessages: [],
  threadUsageById: {},
  streamingByThread: {},
  reasoningByThread: {},
  sendingThreadId: null,
  cancellingRunId: null,
  newThreadDefaults: readNewThreadDefaults(),
});

registerActiveThreadResolver(() => chatStore.getState().selectedThreadId);

let lastSyncedSelectedThreadId: string | null = chatStore.getState().selectedThreadId;
chatStore.subscribe(() => {
  const cur = chatStore.getState().selectedThreadId;
  if (cur !== lastSyncedSelectedThreadId) {
    lastSyncedSelectedThreadId = cur;
    navigationActions.syncActiveThreadContext(cur);
  }
});

export function dedupeMessages(list: MessageRecord[]): MessageRecord[] {
  const seenIds = new Set<string>();
  const out: MessageRecord[] = [];
  for (const msg of list) {
    if (msg.id && seenIds.has(msg.id)) continue;
    if (msg.id) seenIds.add(msg.id);

    const prev = out[out.length - 1];
    if (
      prev &&
      prev.role === "assistant" &&
      msg.role === "assistant" &&
      prev.content.trim().length > 0 &&
      prev.content.trim() === msg.content.trim()
    ) {
      const prevTs = Date.parse(prev.created_at ?? "");
      const curTs = Date.parse(msg.created_at ?? "");
      const withinWindow =
        !Number.isFinite(prevTs) ||
        !Number.isFinite(curTs) ||
        Math.abs(curTs - prevTs) <= 90_000;
      if (withinWindow) {
        continue;
      }
    }
    out.push(msg);
  }
  return out;
}

export const chatActions = {
  syncThreadsWithSelectionFallback(nextThreads: ThreadRecord[], activeSwarms?: SwarmRecord[]) {
    const { swarms, missions } = missionsStore.getState();
    const swarmList = activeSwarms ?? swarms;

    chatStore.setState((prev) => {
      const detectedMainStream =
        nextThreads.find((t) => isMainStreamThread(t, prev.mainStreamThreadId)) ?? null;
      const mainStreamThreadId = detectedMainStream?.id ?? prev.mainStreamThreadId;
      const primaryPool = getVisibleSidebarThreads(
        nextThreads,
        swarmList,
        missions,
        mainStreamThreadId
      );
      const candidates = primaryPool.length > 0 ? primaryPool : nextThreads;
      const secondaryCandidates = detectedMainStream
        ? [detectedMainStream, ...primaryPool]
        : candidates;

      const selectedThreadId =
        prev.selectedThreadId && nextThreads.some((t) => t.id === prev.selectedThreadId)
          ? prev.selectedThreadId
          : detectedMainStream?.id ??
            candidates.find((t) => t.agent_id === "jarvis")?.id ??
            candidates[0]?.id ??
            null;

      const secondaryThreadId =
        prev.secondaryThreadId && nextThreads.some((t) => t.id === prev.secondaryThreadId)
          ? prev.secondaryThreadId
          : secondaryCandidates.find((t) => t.id !== selectedThreadId && t.agent_id !== "jarvis")
              ?.id ??
            secondaryCandidates.find((t) => t.id !== selectedThreadId)?.id ??
            secondaryCandidates[0]?.id ??
            null;

      return {
        ...prev,
        threads: nextThreads,
        mainStreamThreadId,
        selectedThreadId,
        secondaryThreadId,
      };
    });
  },

  async ensureMainStreamThread(selectIfEmpty = false): Promise<ThreadRecord | null> {
    try {
      const mainThread = await jarvisClient.ensureMainStreamThread();
      chatStore.setState((prev) => {
        const exists = prev.threads.some((t) => t.id === mainThread.id);
        const nextThreads = exists
          ? prev.threads.map((t) => (t.id === mainThread.id ? mainThread : t))
          : [mainThread, ...prev.threads];
        const nextSelected =
          selectIfEmpty && !prev.selectedThreadId ? mainThread.id : prev.selectedThreadId;
        return {
          ...prev,
          threads: nextThreads,
          mainStreamThreadId: mainThread.id,
          selectedThreadId: nextSelected,
        };
      });
      return mainThread;
    } catch {
      return null;
    }
  },

  async openMainStream(): Promise<void> {
    const state = chatStore.getState();
    let targetId =
      state.mainStreamThreadId ??
      state.threads.find((t) => isMainStreamThread(t, state.mainStreamThreadId))?.id ??
      null;
    if (!targetId || !state.threads.some((t) => t.id === targetId)) {
      const ensured = await chatActions.ensureMainStreamThread(false);
      targetId = ensured?.id ?? targetId;
    }
    if (targetId) {
      chatActions.selectThread(targetId, true);
    }
  },

  async refreshThreads() {
    try {
      const list = await jarvisClient.listThreads();
      chatActions.syncThreadsWithSelectionFallback(list);
    } catch {
      // ignore transient error
    }
  },

  async refreshMessages(threadId: string | null, isSecondary = false) {
    if (!threadId) {
      chatStore.setState(isSecondary ? { secondaryMessages: [] } : { messages: [] });
      return;
    }
    try {
      const [list, usage] = await Promise.all([
        jarvisClient.listMessages(threadId),
        jarvisClient.getThreadUsage(threadId).catch(() => null),
      ]);
      chatStore.setState((prev) => {
        // Guard against stale async responses after thread switch
        const expected = isSecondary ? prev.secondaryThreadId : prev.selectedThreadId;
        const nextUsage = usage
          ? { ...prev.threadUsageById, [threadId]: usage }
          : prev.threadUsageById;
        if (expected !== threadId) {
          return { ...prev, threadUsageById: nextUsage };
        }
        const deduped = dedupeMessages(list);
        return {
          ...prev,
          ...(isSecondary ? { secondaryMessages: deduped } : { messages: deduped }),
          threadUsageById: nextUsage,
        };
      });
    } catch {
      // ignore transient network errors
    }
  },

  refreshVisibleThreads(threadId?: string | null) {
    if (!threadId) return;
    const { selectedThreadId, secondaryThreadId } = chatStore.getState();
    const { splitMode } = navigationStore.getState();
    if (threadId === selectedThreadId) {
      void chatActions.refreshMessages(threadId, false);
    }
    if (splitMode && threadId === secondaryThreadId) {
      void chatActions.refreshMessages(threadId, true);
    }
  },

  selectThread(threadId: string, switchToChat = true) {
    chatStore.setState({ selectedThreadId: threadId });
    if (switchToChat) {
      navigationActions.openSurface("chat");
    }
    void chatActions.refreshMessages(threadId, false);
  },

  setSelectedThreadId(threadId: string | null) {
    chatStore.setState({ selectedThreadId: threadId });
    void chatActions.refreshMessages(threadId, false);
  },

  setSecondaryThreadId(threadId: string | null) {
    chatStore.setState({ secondaryThreadId: threadId });
    if (navigationStore.getState().splitMode) {
      void chatActions.refreshMessages(threadId, true);
    }
  },

  toggleSplitView() {
    const nav = navigationStore.getState();
    if (nav.isMobile) return;
    const next = !nav.splitMode;
    if (next) {
      const { threads, selectedThreadId, secondaryThreadId } = chatStore.getState();
      if (!secondaryThreadId || secondaryThreadId === selectedThreadId) {
        const alt = threads.find((t) => t.id !== selectedThreadId) ?? threads[0];
        if (alt) {
          chatStore.setState({ secondaryThreadId: alt.id });
          void chatActions.refreshMessages(alt.id, true);
        }
      } else {
        void chatActions.refreshMessages(secondaryThreadId, true);
      }
    }
    navigationActions.setSplitMode(next);
  },

  updateNewThreadDefaults(next: NewThreadDefaults) {
    chatStore.setState({ newThreadDefaults: next });
    try {
      window.localStorage.setItem(NEW_THREAD_DEFAULTS_KEY, JSON.stringify(next));
    } catch {
      // ignore
    }
  },

  clearThreadStreams(threadId: string) {
    chatStore.setState((prev) => {
      const hasStream = threadId in prev.streamingByThread;
      const hasReason = threadId in prev.reasoningByThread;
      if (!hasStream && !hasReason) return prev;
      const nextStream = hasStream ? { ...prev.streamingByThread } : prev.streamingByThread;
      const nextReason = hasReason ? { ...prev.reasoningByThread } : prev.reasoningByThread;
      if (hasStream) delete nextStream[threadId];
      if (hasReason) delete nextReason[threadId];
      return {
        ...prev,
        streamingByThread: nextStream,
        reasoningByThread: nextReason,
      };
    });
  },

  async newChat(agentId = "jarvis", workingDirectory?: string): Promise<ThreadRecord> {
    const resolvedAgentId = agentId.trim() || "jarvis";
    const { threads, selectedThreadId, newThreadDefaults } = chatStore.getState();
    const currentThread = threads.find((t) => t.id === selectedThreadId);
    const defaultDir = connectionStore.getState().harnessStatus?.default_working_directory;
    const created = await jarvisClient.createThread(resolvedAgentId, {
      title: resolvedAgentId === "jarvis" ? "New thread" : undefined,
      working_directory:
        workingDirectory ?? defaultDir ?? currentThread?.working_directory ?? undefined,
      permission_mode: newThreadDefaults.permission_mode,
      agent_mode: newThreadDefaults.agent_mode,
    });
    chatStore.setState((prev) => ({
      ...prev,
      threads: [created, ...prev.threads.filter((t) => t.id !== created.id)],
      selectedThreadId: created.id,
      messages: [],
    }));
    navigationActions.openSurface("chat");
    return created;
  },

  newSession(workingDirectory?: string, agentId?: string) {
    const agents = workforceStore.getState().agents;
    const { threads, selectedThreadId } = chatStore.getState();
    const selectedThread = threads.find((t) => t.id === selectedThreadId);
    const resolvedAgentId =
      agentId?.trim() ||
      agents.find((a) => a.id === "jarvis")?.id ||
      selectedThread?.agent_id ||
      agents[0]?.id ||
      "jarvis";
    void chatActions.newChat(resolvedAgentId, workingDirectory);
  },

  async updateThread(threadId: string, patch: ThreadWorkspacePatch) {
    const updated = await jarvisClient.updateThread(threadId, patch);
    chatStore.setState((prev) => ({
      ...prev,
      threads: prev.threads.map((t) => (t.id === threadId ? updated : t)),
    }));
  },

  async deleteThread(threadId: string) {
    const { mainStreamThreadId } = chatStore.getState();
    if (threadId === mainStreamThreadId || threadId === MAIN_STREAM_THREAD_ID) {
      return;
    }
    await jarvisClient.deleteThread(threadId);
    chatActions.clearThreadStreams(threadId);
    navigationActions.pruneThreadRightPanel(threadId);
    browserActions.pruneThreadBrowser(threadId);
    const remaining = chatStore.getState().threads.filter((t) => t.id !== threadId);
    const prevSelected = chatStore.getState().selectedThreadId;
    const prevSecondary = chatStore.getState().secondaryThreadId;
    chatActions.syncThreadsWithSelectionFallback(remaining);
    const after = chatStore.getState();
    if (prevSelected === threadId) {
      void chatActions.refreshMessages(after.selectedThreadId, false);
    }
    if (prevSecondary === threadId) {
      if (!after.secondaryThreadId) {
        chatStore.setState({ secondaryMessages: [] });
        navigationActions.setSplitMode(false);
      } else if (navigationStore.getState().splitMode) {
        void chatActions.refreshMessages(after.secondaryThreadId, true);
      }
    }
  },

  async triggerAgent(agentId: string, dryRun = false) {
    const curSelected = chatStore.getState().selectedThreadId;
    chatStore.setState({ sendingThreadId: curSelected ?? "__trigger__" });
    if (navigationStore.getState().isMobile) {
      navigationActions.setSidebarOpen(false);
    }
    try {
      const run = await jarvisClient.triggerAgent(agentId, undefined, undefined, dryRun);
      activityActions.upsertRun(run);
      chatActions.selectThread(run.thread_id, true);
      void chatActions.refreshThreads();
    } finally {
      chatStore.setState({ sendingThreadId: null });
    }
  },

  async sendMessage(
    threadId: string,
    content: string,
    dryRun = false,
    attachments?: AttachmentRecord[],
    targetAgentId?: string | null
  ) {
    chatStore.setState({ sendingThreadId: threadId });
    try {
      const run = await jarvisClient.postMessage(
        threadId,
        content,
        dryRun,
        attachments,
        targetAgentId
      );
      activityActions.upsertRun(run);
      chatActions.refreshVisibleThreads(threadId);
      void chatActions.refreshThreads();
    } finally {
      chatStore.setState((prev) => ({
        ...prev,
        sendingThreadId: prev.sendingThreadId === threadId ? null : prev.sendingThreadId,
      }));
    }
  },

  async quickAskNewThread(
    prompt: string,
    targetAgentId?: string | null,
    asSwarm?: boolean
  ) {
    const resolvedAgentId = targetAgentId?.trim() || "jarvis";
    const created = await chatActions.newChat(resolvedAgentId);
    const content =
      asSwarm && !prompt.trim().toLowerCase().startsWith("/swarm ")
        ? "/swarm " + prompt
        : prompt;
    await chatActions.sendMessage(
      created.id,
      content,
      false,
      undefined,
      asSwarm ? null : targetAgentId
    );
  },

  async cancelRun(runId: string, threadId?: string) {
    const cancelKey = runId || threadId || "active";
    chatStore.setState({ cancellingRunId: cancelKey });
    try {
      if (runId) {
        await jarvisClient.cancelRun(runId, "Stopped by user.");
      } else if (threadId) {
        await jarvisClient.cancelThreadRuns(threadId, "Stopped by user.");
      }
      chatStore.setState({ sendingThreadId: null });
      await activityActions.refreshRuns();
      const { selectedThreadId, secondaryThreadId } = chatStore.getState();
      await chatActions.refreshMessages(selectedThreadId, false);
      if (navigationStore.getState().splitMode && secondaryThreadId) {
        await chatActions.refreshMessages(secondaryThreadId, true);
      }
    } catch {
      if (runId && threadId) {
        await jarvisClient.cancelThreadRuns(threadId, "Stopped by user.").catch(() => {});
      }
      chatStore.setState({ sendingThreadId: null });
      await activityActions.refreshRuns();
    } finally {
      chatStore.setState({ cancellingRunId: null });
    }
  },

  async promoteThreadToMission(
    threadId: string,
    payload: PromoteThreadToMissionRequest
  ): Promise<CreateMissionResponse> {
    const res = await jarvisClient.promoteThreadToMission(threadId, payload);
    missionsActions.upsertMission(res.mission);
    missionsStore.setState({ selectedMissionId: res.mission.id });
    homeActions.bumpTodayRevision();
    void chatActions.refreshThreads();
    void missionsActions.loadMissionDetail(res.mission.id);
    return res;
  },

  async saveToWiki(content: string, title: string, threadId?: string) {
    await jarvisClient.captureToWiki({
      title,
      content,
      thread_id: threadId ?? null,
      compile: true,
    });
    workforceActions.bumpKbRevision();
    homeActions.bumpTodayRevision();
  },
};

export function useChatStore<S = ChatState>(selector?: (state: ChatState) => S): S {
  return useStore(chatStore, selector);
}
