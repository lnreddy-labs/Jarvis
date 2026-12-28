import type React from "react";
import { useState } from "react";
import { jarvisClient, type ApprovalDecisionPayload } from "../../lib/client";
import { emitToast } from "../../lib/toast";
import type {
  ApprovalRecord,
  MessageRecord,
  SwarmDetailResponse,
  SwarmMessageRecord,
  SwarmRecord,
  SwarmWorkerRecord,
} from "../../types/jarvis";
import type { ActiveStageThread, StageView } from "./types";

export interface UseSwarmActionsParams {
  activeSwarm: SwarmRecord | null;
  activeStageThread: ActiveStageThread | null;
  isEmbedded: boolean;
  confirmDelete: boolean;
  setConfirmDelete: React.Dispatch<React.SetStateAction<boolean>>;
  setDetail: React.Dispatch<React.SetStateAction<SwarmDetailResponse | null>>;
  setSelectedSwarmId: React.Dispatch<React.SetStateAction<string | null>>;
  setStageView: React.Dispatch<React.SetStateAction<StageView>>;
  setThreadMessages: React.Dispatch<React.SetStateAction<MessageRecord[]>>;
  setError: React.Dispatch<React.SetStateAction<string | null>>;
  composerText: string;
  setComposerText: React.Dispatch<React.SetStateAction<string>>;
  threadSteerText: string;
  setThreadSteerText: React.Dispatch<React.SetStateAction<string>>;
  rosterNameByThreadId: Map<string, string>;
  onDecideApproval?: (approvalId: string, payload: ApprovalDecisionPayload) => Promise<void>;
  commitSwarms: (
    updater: (prev: SwarmRecord[]) => SwarmRecord[],
    notifyParent?: boolean
  ) => SwarmRecord[];
  refreshActiveSwarm: (swarmId: string, silent?: boolean) => Promise<void>;
  refreshThreadMessages: (threadId: string, silent?: boolean) => Promise<void>;
  showToast: (message: string) => void;
}

function appendPostedMessage(
  prev: SwarmDetailResponse | null,
  swarmId: string,
  posted: SwarmMessageRecord
): SwarmDetailResponse | null {
  if (!prev || prev.swarm.id !== swarmId) return prev;
  const already = prev.messages.some((m) => m.id === posted.id);
  const nextMsgs = already ? prev.messages : [...prev.messages, posted];
  return {
    swarm: {
      ...prev.swarm,
      message_count: Math.max(prev.swarm.message_count + 1, nextMsgs.length),
    },
    messages: nextMsgs,
  };
}

function replaceWorkerInDetail(
  prev: SwarmDetailResponse | null,
  swarmId: string,
  updated: SwarmWorkerRecord
): SwarmDetailResponse | null {
  if (!prev || prev.swarm.id !== swarmId) return prev;
  return {
    ...prev,
    swarm: {
      ...prev.swarm,
      workers: prev.swarm.workers.map((w) => (w.id === updated.id ? updated : w)),
    },
  };
}

export function useSwarmActions({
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
}: UseSwarmActionsParams) {
  const [updatingStatus, setUpdatingStatus] = useState(false);
  const [stoppingSwarm, setStoppingSwarm] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const [stoppingWorkerId, setStoppingWorkerId] = useState<string | null>(null);
  const [removingWorkerId, setRemovingWorkerId] = useState<string | null>(null);
  const [retryingWorkerId, setRetryingWorkerId] = useState<string | null>(null);
  const [decidingApprovalId, setDecidingApprovalId] = useState<string | null>(null);
  const [switchingModelWorkerId, setSwitchingModelWorkerId] = useState<string | null>(null);
  const [sendingMsg, setSendingMsg] = useState(false);
  const [sendingThreadSteer, setSendingThreadSteer] = useState(false);

  const handleUpdateSwarmStatus = async (nextStatus: "active" | "paused" | "completed") => {
    if (!activeSwarm || updatingStatus) return;
    setUpdatingStatus(true);
    setError(null);
    try {
      const updated = await jarvisClient.updateSwarmStatus(activeSwarm.id, nextStatus);
      setDetail((prev) => (prev ? { ...prev, swarm: updated } : prev));
      commitSwarms((prev) => prev.map((s) => (s.id === updated.id ? updated : s)), !isEmbedded);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to update swarm status");
    } finally {
      setUpdatingStatus(false);
    }
  };

  const handleDeleteSwarm = async () => {
    if (!activeSwarm || deleting) return;
    if (!confirmDelete) {
      setConfirmDelete(true);
      return;
    }
    setDeleting(true);
    setError(null);
    try {
      const removedId = activeSwarm.id;
      await jarvisClient.deleteSwarm(removedId);
      setConfirmDelete(false);
      setStageView({ kind: "board" });
      setThreadMessages([]);
      const next = commitSwarms((prev) => prev.filter((s) => s.id !== removedId), !isEmbedded);
      const nextSelected = next[0]?.id ?? null;
      setSelectedSwarmId(nextSelected);
      if (!nextSelected) setDetail(null);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to delete swarm");
    } finally {
      setDeleting(false);
    }
  };

  const handleStopSwarm = async () => {
    if (!activeSwarm || stoppingSwarm) return;
    setStoppingSwarm(true);
    setError(null);
    try {
      const updated = await jarvisClient.stopSwarm(activeSwarm.id);
      setDetail((prev) => (prev ? { ...prev, swarm: updated } : prev));
      commitSwarms((prev) => prev.map((s) => (s.id === updated.id ? updated : s)), !isEmbedded);
      emitToast({
        kind: "info",
        title: "Stopped swarm",
        detail: "All active workers canceled.",
      });
      await refreshActiveSwarm(activeSwarm.id, true);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to stop swarm");
    } finally {
      setStoppingSwarm(false);
    }
  };

  const handleStopWorker = async (worker: SwarmWorkerRecord) => {
    if (!activeSwarm || stoppingWorkerId) return;
    setStoppingWorkerId(worker.id);
    setError(null);
    try {
      await jarvisClient.stopSwarmWorker(activeSwarm.id, worker.id);
      await refreshActiveSwarm(activeSwarm.id, true);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to stop worker");
    } finally {
      setStoppingWorkerId(null);
    }
  };

  const handleRemoveWorker = async (worker: SwarmWorkerRecord) => {
    if (!activeSwarm || removingWorkerId) return;
    setRemovingWorkerId(worker.id);
    setError(null);
    try {
      await jarvisClient.removeSwarmWorker(activeSwarm.id, worker.id);
      setDetail((prev) => {
        if (!prev || prev.swarm.id !== activeSwarm.id) return prev;
        return {
          ...prev,
          swarm: {
            ...prev.swarm,
            workers: prev.swarm.workers.filter((w) => w.id !== worker.id),
          },
        };
      });
      commitSwarms(
        (prev) =>
          prev.map((sw) =>
            sw.id === activeSwarm.id
              ? { ...sw, workers: sw.workers.filter((w) => w.id !== worker.id) }
              : sw
          ),
        !isEmbedded
      );
      setStageView((prev) =>
        prev.kind === "worker" && prev.workerId === worker.id ? { kind: "board" } : prev
      );
      emitToast({
        kind: "info",
        title: `Removed @${worker.roster_name}`,
      });
      await refreshActiveSwarm(activeSwarm.id, true);
    } catch (err) {
      setError(err instanceof Error ? err.message : `Failed to remove @${worker.roster_name}`);
    } finally {
      setRemovingWorkerId(null);
    }
  };

  const handleRetryWorker = async (worker: SwarmWorkerRecord) => {
    if (!activeSwarm || retryingWorkerId) return;
    setRetryingWorkerId(worker.id);
    setError(null);
    try {
      const updated = await jarvisClient.retrySwarmWorker(activeSwarm.id, worker.id);
      setDetail((prev) => replaceWorkerInDetail(prev, activeSwarm.id, updated));
      emitToast({
        kind: "ok",
        title: `Restarted @${worker.roster_name}`,
      });
      await refreshActiveSwarm(activeSwarm.id, true);
      if (worker.thread_id) {
        void refreshThreadMessages(worker.thread_id, true);
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : `Failed to restart @${worker.roster_name}`);
    } finally {
      setRetryingWorkerId(null);
    }
  };

  const handleSwarmApprovalDecision = async (
    approval: ApprovalRecord,
    payload: ApprovalDecisionPayload
  ) => {
    if (decidingApprovalId) return;
    const targetName = rosterNameByThreadId.get(approval.thread_id) ?? approval.agent_id;
    setDecidingApprovalId(approval.id);
    setError(null);
    try {
      if (onDecideApproval) {
        await onDecideApproval(approval.id, payload);
      } else {
        await jarvisClient.decideApproval(approval.id, payload);
      }
      if (payload.approved) {
        emitToast({
          kind: "ok",
          title:
            payload.scope === "session"
              ? `Allowed ${approval.tool_name} for session`
              : `Approved ${approval.tool_name}`,
          detail: `@${targetName} resumed.`,
        });
      } else {
        emitToast({
          kind: "info",
          title: `Denied ${approval.tool_name}`,
          detail: `@${targetName} notified.`,
        });
      }
      if (activeSwarm) {
        void refreshActiveSwarm(activeSwarm.id, true);
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to submit approval decision");
      emitToast({
        kind: "err",
        title: "Approval action failed",
        detail: err instanceof Error ? err.message : undefined,
      });
    } finally {
      setDecidingApprovalId(null);
    }
  };

  const handleSwitchWorkerModel = async (worker: SwarmWorkerRecord, nextModel: string) => {
    if (!activeSwarm || switchingModelWorkerId) return;
    const trimmed = nextModel.trim();
    if (!trimmed || trimmed === (worker.model ?? "").trim()) return;
    setSwitchingModelWorkerId(worker.id);
    setError(null);
    try {
      const updated = await jarvisClient.updateSwarmWorkerModel(activeSwarm.id, worker.id, {
        model: trimmed,
      });
      setDetail((prev) => replaceWorkerInDetail(prev, activeSwarm.id, updated));
      commitSwarms(
        (prev) =>
          prev.map((sw) =>
            sw.id === activeSwarm.id
              ? { ...sw, workers: sw.workers.map((w) => (w.id === updated.id ? updated : w)) }
              : sw
          ),
        !isEmbedded
      );
      showToast(`Switched @${worker.roster_name} to ${updated.model || trimmed}`);
    } catch (err) {
      setError(
        err instanceof Error ? err.message : `Failed to switch @${worker.roster_name} model`
      );
    } finally {
      setSwitchingModelWorkerId(null);
    }
  };

  const handlePostSteerMessage = async (e?: React.FormEvent): Promise<boolean> => {
    e?.preventDefault();
    if (!activeSwarm || sendingMsg) return false;
    const content = composerText.trim();
    if (!content) return false;
    setSendingMsg(true);
    setError(null);
    try {
      const posted = await jarvisClient.postSwarmMessage(activeSwarm.id, {
        sender: "user",
        content,
        kind: "user_steer",
      });
      setComposerText("");
      setDetail((prev) => appendPostedMessage(prev, activeSwarm.id, posted));
      void refreshActiveSwarm(activeSwarm.id, true);
      return true;
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to post message");
      return false;
    } finally {
      setSendingMsg(false);
    }
  };

  const handleQuickSteerActiveTarget = async (e?: React.FormEvent) => {
    e?.preventDefault();
    if (!activeSwarm || !activeStageThread || sendingThreadSteer) return;
    const raw = threadSteerText.trim();
    if (!raw) return;
    const mentionTag = `@${activeStageThread.rosterName}`;
    const alreadyMentions =
      raw.toLowerCase().startsWith(mentionTag.toLowerCase()) ||
      raw.toLowerCase().startsWith("@all");
    const content = alreadyMentions ? raw : `${mentionTag} ${raw}`;

    setSendingThreadSteer(true);
    setError(null);
    try {
      const posted = await jarvisClient.postSwarmMessage(activeSwarm.id, {
        sender: "user",
        content,
        kind: "user_steer",
      });
      setThreadSteerText("");
      setDetail((prev) => appendPostedMessage(prev, activeSwarm.id, posted));
      void refreshActiveSwarm(activeSwarm.id, true);
      if (activeStageThread.threadId) {
        const targetTid = activeStageThread.threadId;
        window.setTimeout(() => {
          void refreshThreadMessages(targetTid, true);
        }, 350);
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : `Failed to message ${mentionTag}`);
    } finally {
      setSendingThreadSteer(false);
    }
  };

  const handleAskResolveConflicts = async (
    worker: SwarmWorkerRecord,
    conflicts: string[]
  ): Promise<boolean> => {
    if (!activeSwarm) return false;
    const filesList = conflicts.map((f) => `- \`${f}\``).join("\n");
    const content = `@${worker.roster_name} Please resolve the merge conflicts in your worktree for the following files and report back when ready to re-merge:\n${filesList}`;
    setError(null);
    try {
      const posted = await jarvisClient.postSwarmMessage(activeSwarm.id, {
        sender: "user",
        content,
        kind: "user_steer",
      });
      setDetail((prev) => appendPostedMessage(prev, activeSwarm.id, posted));
      showToast(`Asked @${worker.roster_name} to resolve ${conflicts.length} conflict${conflicts.length === 1 ? "" : "s"}`);
      void refreshActiveSwarm(activeSwarm.id, true);
      return true;
    } catch (err) {
      setError(
        err instanceof Error ? err.message : `Failed to message @${worker.roster_name}`
      );
      return false;
    }
  };

  return {
    updatingStatus,
    stoppingSwarm,
    deleting,
    stoppingWorkerId,
    removingWorkerId,
    retryingWorkerId,
    decidingApprovalId,
    switchingModelWorkerId,
    sendingMsg,
    sendingThreadSteer,
    handleUpdateSwarmStatus,
    handleDeleteSwarm,
    handleStopSwarm,
    handleStopWorker,
    handleRemoveWorker,
    handleRetryWorker,
    handleSwarmApprovalDecision,
    handleSwitchWorkerModel,
    handlePostSteerMessage,
    handleQuickSteerActiveTarget,
    handleAskResolveConflicts,
  };
}
