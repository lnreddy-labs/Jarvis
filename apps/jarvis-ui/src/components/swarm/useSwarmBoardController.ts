import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { jarvisClient, type ApprovalDecisionPayload } from "../../lib/client";
import type {
  AgentSummary,
  ApprovalRecord,
  MessageRecord,
  SwarmDetailResponse,
  SwarmRecord,
  SwarmWorkerRecord,
} from "../../types/jarvis";
import {
  getPathBasename,
  normalizeSwarmStatus,
  normalizeWorkerStatus,
  type ActiveStageThread,
  type AgentOption,
  type StageView,
  type SwarmKpis,
  type SwarmPreset,
} from "./types";
import { useSwarmActions } from "./useSwarmActions";

export interface UseSwarmBoardControllerParams {
  agents: AgentSummary[];
  swarmRevision: number;
  initialSwarmId: string | null;
  selectionNonce: number;
  embedded: boolean;
  lockedSwarmId: string | null;
  onSwarmsLoaded?: (swarms: SwarmRecord[]) => void;
  approvals: ApprovalRecord[];
  onDecideApproval?: (approvalId: string, payload: ApprovalDecisionPayload) => Promise<void>;
}

export function useSwarmBoardController({
  agents,
  swarmRevision,
  initialSwarmId,
  selectionNonce,
  embedded,
  lockedSwarmId,
  onSwarmsLoaded,
  approvals,
  onDecideApproval,
}: UseSwarmBoardControllerParams) {
  const isEmbedded = Boolean(embedded || lockedSwarmId);
  const resolvedInitialId = lockedSwarmId ?? initialSwarmId ?? null;

  const [swarms, setSwarms] = useState<SwarmRecord[]>([]);
  const swarmsRef = useRef<SwarmRecord[]>([]);
  const [selectedSwarmId, setSelectedSwarmId] = useState<string | null>(resolvedInitialId);
  const initialSwarmIdRef = useRef<string | null>(resolvedInitialId);
  initialSwarmIdRef.current = resolvedInitialId;
  const onSwarmsLoadedRef = useRef(onSwarmsLoaded);
  onSwarmsLoadedRef.current = onSwarmsLoaded;

  const [detail, setDetail] = useState<SwarmDetailResponse | null>(null);
  const detailSwarmIdRef = useRef<string | null>(null);
  detailSwarmIdRef.current = detail?.swarm.id ?? null;

  const [loadingList, setLoadingList] = useState(!isEmbedded);
  const [loadingDetail, setLoadingDetail] = useState(false);
  const [loadingOlderMessages, setLoadingOlderMessages] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // 2-pane Main Stage view state
  const [stageView, setStageView] = useState<StageView>({ kind: "board" });
  const [goalExpanded, setGoalExpanded] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState(false);

  // Active thread view state (shared by Coordinator & Worker stage views)
  const [threadMessages, setThreadMessages] = useState<MessageRecord[]>([]);
  const [threadLoading, setThreadLoading] = useState(false);
  const [threadSteerText, setThreadSteerText] = useState("");

  // Inline toast confirmation
  const [toastMessage, setToastMessage] = useState<string | null>(null);
  const toastTimerRef = useRef<number | null>(null);

  // Shared board composer
  const [composerText, setComposerText] = useState("");
  const composerRef = useRef<HTMLTextAreaElement | null>(null);

  // Modals
  const [diffModalWorker, setDiffModalWorker] = useState<SwarmWorkerRecord | null>(null);
  const [addWorkerOpen, setAddWorkerOpen] = useState(false);
  const [launchModal, setLaunchModal] = useState<{
    open: boolean;
    preset?: SwarmPreset;
    nonce: number;
  }>({ open: false, nonce: 0 });

  // Agent options (always include jarvis first + Studio agents deduplicated)
  const agentOptions = useMemo<AgentOption[]>(() => {
    const out: AgentOption[] = [{ id: "jarvis", label: "Jarvis (Default)" }];
    const seen = new Set(["jarvis"]);
    for (const a of agents) {
      if (!seen.has(a.id)) {
        seen.add(a.id);
        out.push({ id: a.id, label: a.name ? `${a.name} (${a.id})` : a.id });
      }
    }
    return out;
  }, [agents]);

  const activeSwarm = detail?.swarm ?? null;
  const messages = useMemo(
    () => (detail?.messages ?? []).slice().sort((a, b) => a.seq - b.seq),
    [detail?.messages]
  );

  const selectedWorker = useMemo<SwarmWorkerRecord | null>(() => {
    if (stageView.kind !== "worker" || !activeSwarm) return null;
    return activeSwarm.workers.find((w) => w.id === stageView.workerId) ?? null;
  }, [stageView, activeSwarm]);

  // Active thread metadata when Main Stage is in Coordinator or Worker view
  const activeStageThread = useMemo<ActiveStageThread | null>(() => {
    if (!activeSwarm) return null;
    if (stageView.kind === "coordinator") {
      return {
        kind: "coordinator",
        key: `coord:${activeSwarm.id}`,
        threadId: activeSwarm.coordinator_thread_id ?? null,
        rosterName: "coordinator",
        role: "Mission Coordinator",
        agentId: null,
        model: null,
        worktreePath: null,
        isWorktree: false,
        status: normalizeSwarmStatus(activeSwarm.status),
        isWorking: false,
        worker: null,
      };
    }
    if (stageView.kind === "worker" && selectedWorker) {
      const wStatus = normalizeWorkerStatus(selectedWorker.status);
      return {
        kind: "worker",
        key: `worker:${selectedWorker.id}`,
        threadId: selectedWorker.thread_id,
        rosterName: selectedWorker.roster_name,
        role: selectedWorker.role,
        agentId: selectedWorker.agent_id,
        model: selectedWorker.model ?? null,
        worktreePath: selectedWorker.worktree_path ?? null,
        isWorktree:
          selectedWorker.workspace_mode === "worktree" || Boolean(selectedWorker.worktree_path),
        status: wStatus,
        isWorking: wStatus === "working",
        worker: selectedWorker,
      };
    }
    return null;
  }, [activeSwarm, stageView, selectedWorker]);

  // Fall back to board if selected worker no longer exists in the active swarm
  useEffect(() => {
    if (
      stageView.kind === "worker" &&
      activeSwarm &&
      !activeSwarm.workers.some((w) => w.id === stageView.workerId)
    ) {
      setStageView({ kind: "board" });
      setThreadMessages([]);
    }
  }, [stageView, activeSwarm]);

  const commitSwarms = useCallback(
    (updater: (prev: SwarmRecord[]) => SwarmRecord[], notifyParent = true) => {
      const next = updater(swarmsRef.current);
      swarmsRef.current = next;
      setSwarms(next);
      if (notifyParent) {
        onSwarmsLoadedRef.current?.(next);
      }
      return next;
    },
    []
  );

  const refreshSwarmsList = useCallback(
    async (silent = false) => {
      if (isEmbedded && initialSwarmIdRef.current) {
        setLoadingList(false);
        return;
      }
      if (!silent) setLoadingList(true);
      try {
        const list = await jarvisClient.listSwarms();
        commitSwarms(() => list, true);
        setSelectedSwarmId((prev) => {
          if (prev && list.some((s) => s.id === prev)) return prev;
          const requestedId = initialSwarmIdRef.current;
          if (requestedId && list.some((s) => s.id === requestedId)) return requestedId;
          const firstActive = list.find((s) => normalizeSwarmStatus(s.status) === "active");
          return firstActive?.id ?? list[0]?.id ?? null;
        });
      } catch (err) {
        if (!silent) {
          setError(err instanceof Error ? err.message : "Failed to load swarms");
        }
      } finally {
        if (!silent) setLoadingList(false);
      }
    },
    [commitSwarms, isEmbedded]
  );

  const refreshActiveSwarm = useCallback(
    async (swarmId: string, silent = false) => {
      if (!silent) setLoadingDetail(true);
      try {
        const resp = await jarvisClient.getSwarm(swarmId);
        setDetail((prev) => {
          if (!prev || prev.swarm.id !== resp.swarm.id || prev.messages.length === 0) {
            return resp;
          }
          // Preserve any previously paginated older messages below the newest page window.
          const minIncomingSeq = resp.messages.reduce(
            (min, m) => (m.seq < min ? m.seq : min),
            Number.POSITIVE_INFINITY
          );
          const incomingIds = new Set(resp.messages.map((m) => m.id));
          const preservedOlder = prev.messages.filter(
            (m) => m.seq < minIncomingSeq && !incomingIds.has(m.id)
          );
          if (preservedOlder.length === 0) {
            return resp;
          }
          return {
            swarm: resp.swarm,
            messages: [...preservedOlder, ...resp.messages],
          };
        });
        // Never invoke parent store updates inside a React setState updater, and
        // avoid clobbering the full swarms list when embedded with a single locked swarm.
        commitSwarms(
          (prev) => {
            const exists = prev.some((s) => s.id === resp.swarm.id);
            return exists
              ? prev.map((s) => (s.id === resp.swarm.id ? resp.swarm : s))
              : [resp.swarm, ...prev];
          },
          !isEmbedded
        );
        setError(null);
      } catch (err) {
        if (!silent) {
          setError(err instanceof Error ? err.message : "Failed to load swarm details");
        }
      } finally {
        if (!silent) setLoadingDetail(false);
      }
    },
    [commitSwarms, isEmbedded]
  );

  const hasOlderMessages = useMemo(
    () =>
      Boolean(
        activeSwarm &&
          messages.length > 0 &&
          messages.length < activeSwarm.message_count &&
          messages[0].seq > 1
      ),
    [activeSwarm, messages]
  );

  const handleLoadOlderMessages = useCallback(async (): Promise<number> => {
    if (!activeSwarm || loadingOlderMessages || messages.length === 0) return 0;
    const oldestSeq = messages[0].seq;
    if (oldestSeq <= 1) return 0;
    setLoadingOlderMessages(true);
    try {
      const resp = await jarvisClient.getSwarm(activeSwarm.id, {
        beforeSeq: oldestSeq,
        limit: 200,
      });
      let addedCount = 0;
      setDetail((prev) => {
        if (!prev || prev.swarm.id !== activeSwarm.id) return prev;
        const existingIds = new Set(prev.messages.map((m) => m.id));
        const older = resp.messages.filter((m) => !existingIds.has(m.id));
        addedCount = older.length;
        if (older.length === 0) return prev;
        return {
          swarm: resp.swarm,
          messages: [...older, ...prev.messages],
        };
      });
      return addedCount;
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to load older messages");
      return 0;
    } finally {
      setLoadingOlderMessages(false);
    }
  }, [activeSwarm, loadingOlderMessages, messages]);

  const refreshThreadMessages = useCallback(async (threadId: string, silent = false) => {
    if (!silent) setThreadLoading(true);
    try {
      const msgs = await jarvisClient.listMessages(threadId);
      setThreadMessages(msgs);
    } catch {
      // Keep previous messages on transient error
    } finally {
      if (!silent) setThreadLoading(false);
    }
  }, []);

  // Sync selection whenever caller requests a specific swarm ID (or lockedSwarmId changes)
  useEffect(() => {
    const targetId = lockedSwarmId ?? initialSwarmId;
    if (!targetId) return;
    setSelectedSwarmId(targetId);
    setStageView({ kind: "board" });
    setGoalExpanded(false);
    setConfirmDelete(false);
  }, [lockedSwarmId, initialSwarmId, selectionNonce]);

  // Initial list load (standalone only) + debounced list refresh on swarmRevision ticks
  const initialListLoadedRef = useRef(false);
  useEffect(() => {
    if (isEmbedded) {
      setLoadingList(false);
      return;
    }
    if (!initialListLoadedRef.current) {
      initialListLoadedRef.current = true;
      void refreshSwarmsList(false);
      return;
    }
    if (swarmRevision <= 0) return;
    const timer = window.setTimeout(() => {
      void refreshSwarmsList(true);
    }, 2000);
    return () => window.clearTimeout(timer);
  }, [isEmbedded, refreshSwarmsList, swarmRevision]);

  const effectiveSwarmId = lockedSwarmId ?? selectedSwarmId;

  // Reset delete confirmation only when switching swarms
  useEffect(() => {
    setConfirmDelete(false);
  }, [effectiveSwarmId, selectionNonce]);

  // Load detail immediately on swarm switch/nonce change; coalesce rapid swarmRevision ticks
  const lastFetchedTargetRef = useRef<{ swarmId: string | null; nonce: number }>({
    swarmId: null,
    nonce: -1,
  });
  useEffect(() => {
    if (!effectiveSwarmId) {
      lastFetchedTargetRef.current = { swarmId: null, nonce: selectionNonce };
      setDetail(null);
      setStageView({ kind: "board" });
      setThreadMessages([]);
      return;
    }
    const targetChanged =
      lastFetchedTargetRef.current.swarmId !== effectiveSwarmId ||
      lastFetchedTargetRef.current.nonce !== selectionNonce;
    lastFetchedTargetRef.current = { swarmId: effectiveSwarmId, nonce: selectionNonce };

    if (targetChanged || detailSwarmIdRef.current !== effectiveSwarmId) {
      void refreshActiveSwarm(effectiveSwarmId, detailSwarmIdRef.current === effectiveSwarmId);
      return;
    }

    const timer = window.setTimeout(() => {
      void refreshActiveSwarm(effectiveSwarmId, true);
    }, 200);
    return () => window.clearTimeout(timer);
  }, [effectiveSwarmId, selectionNonce, swarmRevision, refreshActiveSwarm]);

  // Reset thread view state when switching between coordinator/workers
  const activeStageKey = activeStageThread?.key ?? null;
  const activeStageThreadId = activeStageThread?.threadId ?? null;

  useEffect(() => {
    setThreadSteerText("");
    setThreadMessages([]);
  }, [activeStageKey]);

  // Load thread messages when viewing Coordinator or Worker thread, or when swarmRevision ticks
  useEffect(() => {
    if (!activeStageThreadId) {
      setThreadMessages([]);
      return;
    }
    void refreshThreadMessages(activeStageThreadId, threadMessages.length > 0);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [activeStageThreadId, swarmRevision, refreshThreadMessages]);

  // Gentle 2.5s polling while active swarm has a working/blocked worker or coordinator auto-planning
  const hasWorkingWorker = useMemo(
    () => Boolean(activeSwarm?.workers.some((w) => normalizeWorkerStatus(w.status) === "working")),
    [activeSwarm]
  );
  const hasBlockedWorker = useMemo(
    () => Boolean(activeSwarm?.workers.some((w) => normalizeWorkerStatus(w.status) === "blocked")),
    [activeSwarm]
  );
  const hasActiveOrBlockedWorker = hasWorkingWorker || hasBlockedWorker;

  const { swarmPendingApprovals, rosterNameByThreadId, pendingApprovalThreadIds } = useMemo(() => {
    const nameMap = new Map<string, string>();
    const threadIds = new Set<string>();
    if (activeSwarm) {
      if (activeSwarm.coordinator_thread_id) {
        nameMap.set(activeSwarm.coordinator_thread_id, "coordinator");
        threadIds.add(activeSwarm.coordinator_thread_id);
      }
      for (const w of activeSwarm.workers) {
        nameMap.set(w.thread_id, w.roster_name);
        threadIds.add(w.thread_id);
      }
    }
    const pending = approvals.filter((a) => a.status === "pending" && threadIds.has(a.thread_id));
    const pendingThreads = new Set(pending.map((a) => a.thread_id));
    return {
      swarmPendingApprovals: pending,
      rosterNameByThreadId: nameMap,
      pendingApprovalThreadIds: pendingThreads,
    };
  }, [activeSwarm, approvals]);

  const activeSwarmNormStatus = activeSwarm ? normalizeSwarmStatus(activeSwarm.status) : "active";
  const shouldPoll =
    Boolean(effectiveSwarmId) &&
    (hasActiveOrBlockedWorker ||
      swarmPendingApprovals.length > 0 ||
      (stageView.kind === "coordinator" && activeSwarmNormStatus === "active"));

  useEffect(() => {
    if (!effectiveSwarmId || !shouldPoll) return;
    const id = window.setInterval(() => {
      void refreshActiveSwarm(effectiveSwarmId, true);
      if (activeStageThreadId) {
        void refreshThreadMessages(activeStageThreadId, true);
      }
    }, 2500);
    return () => window.clearInterval(id);
  }, [effectiveSwarmId, shouldPoll, activeStageThreadId, refreshActiveSwarm, refreshThreadMessages]);

  const showToast = useCallback((message: string) => {
    setToastMessage(message);
    if (toastTimerRef.current !== null) {
      window.clearTimeout(toastTimerRef.current);
    }
    toastTimerRef.current = window.setTimeout(() => {
      setToastMessage(null);
      toastTimerRef.current = null;
    }, 3400);
  }, []);

  useEffect(() => {
    return () => {
      if (toastTimerRef.current !== null) {
        window.clearTimeout(toastTimerRef.current);
      }
    };
  }, []);

  // Inline mission stats
  const kpis = useMemo<SwarmKpis>(() => {
    const workers = activeSwarm?.workers ?? [];
    let working = 0;
    let blocked = 0;
    let waiting = 0;
    let done = 0;
    let worktrees = 0;
    for (const w of workers) {
      const st = normalizeWorkerStatus(w.status);
      if (st === "working") working += 1;
      else if (st === "blocked") blocked += 1;
      else if (st === "waiting") waiting += 1;
      else if (st === "done") done += 1;
      if (w.workspace_mode === "worktree") worktrees += 1;
    }
    return {
      working,
      blocked,
      waiting,
      done,
      messages: Math.max(messages.length, activeSwarm?.message_count ?? 0),
      worktrees,
    };
  }, [activeSwarm, messages.length]);

  const insertMentionIntoComposer = useCallback((target: string) => {
    const tag = `@${target.replace(/^@/, "")} `;
    setStageView({ kind: "board" });
    setComposerText((prev) => {
      if (!prev.trim()) return tag;
      if (prev.endsWith(" ") || prev.endsWith("\n")) return `${prev}${tag}`;
      return `${prev} ${tag}`;
    });
    window.requestAnimationFrame(() => {
      composerRef.current?.focus();
    });
  }, []);

  const handleOpenLaunchModal = (preset?: SwarmPreset) => {
    setError(null);
    setLaunchModal((prev) => ({ open: true, preset, nonce: prev.nonce + 1 }));
  };

  const handleCloseLaunchModal = () => {
    setLaunchModal((prev) => ({ ...prev, open: false }));
  };

  const handleSwarmCreated = (created: SwarmDetailResponse) => {
    setDetail(created);
    setSelectedSwarmId(created.swarm.id);
    setStageView({ kind: "board" });
    setGoalExpanded(false);
    setThreadMessages([]);
    commitSwarms(
      (prev) => [created.swarm, ...prev.filter((s) => s.id !== created.swarm.id)],
      !isEmbedded
    );
  };

  const handleSelectSwarm = (nextId: string | null) => {
    setSelectedSwarmId(nextId);
    setStageView({ kind: "board" });
    setGoalExpanded(false);
    setConfirmDelete(false);
  };

  const handleMentionClick = (mention: string) => {
    const clean = mention.replace(/^@/, "").toLowerCase();
    if (clean === "coordinator") {
      setStageView({ kind: "coordinator" });
      return;
    }
    const matched = activeSwarm?.workers.find((w) => w.roster_name.toLowerCase() === clean);
    if (matched) {
      setStageView({ kind: "worker", workerId: matched.id });
    } else {
      insertMentionIntoComposer(mention);
    }
  };

  const handleWorkerAdded = async (created: SwarmWorkerRecord) => {
    if (!activeSwarm) return;
    await refreshActiveSwarm(activeSwarm.id, true);
    setStageView({ kind: "worker", workerId: created.id });
  };

  const actions = useSwarmActions({
    activeSwarm,
    activeStageThread,
    isEmbedded,
    confirmDelete,
    setConfirmDelete,
    setDetail,
    setSelectedSwarmId,
    setStageView,
    setThreadMessages,
    setError,
    composerText,
    setComposerText,
    threadSteerText,
    setThreadSteerText,
    rosterNameByThreadId,
    onDecideApproval,
    commitSwarms,
    refreshActiveSwarm,
    refreshThreadMessages,
    showToast,
  });

  const folderBasename = activeSwarm?.working_directory
    ? getPathBasename(activeSwarm.working_directory)
    : "";

  const isLoading =
    (loadingList && swarms.length === 0) || (isEmbedded && loadingDetail && !activeSwarm);

  return {
    isEmbedded,
    swarms,
    selectedSwarmId,
    activeSwarm,
    activeSwarmNormStatus,
    messages,
    agentOptions,
    activeStageThread,
    kpis,
    folderBasename,
    isLoading,
    loadingDetail,
    loadingOlderMessages,
    hasOlderMessages,
    error,
    setError,
    stageView,
    setStageView,
    goalExpanded,
    setGoalExpanded,
    threadMessages,
    threadLoading,
    threadSteerText,
    setThreadSteerText,
    confirmDelete,
    setConfirmDelete,
    toastMessage,
    setToastMessage,
    showToast,
    composerText,
    setComposerText,
    composerRef,
    diffModalWorker,
    setDiffModalWorker,
    addWorkerOpen,
    setAddWorkerOpen,
    launchModal,
    hasActiveOrBlockedWorker,
    swarmPendingApprovals,
    rosterNameByThreadId,
    pendingApprovalThreadIds,
    refreshActiveSwarm,
    handleLoadOlderMessages,
    refreshThreadMessages,
    insertMentionIntoComposer,
    handleOpenLaunchModal,
    handleCloseLaunchModal,
    handleSwarmCreated,
    handleSelectSwarm,
    handleMentionClick,
    handleWorkerAdded,
    ...actions,
  };
}
