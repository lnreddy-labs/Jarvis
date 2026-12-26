import React, { useEffect, useMemo, useRef, useState } from "react";
import type { ComposerAttachment } from "../../lib/attachments";
import type {
  AgentSummary,
  AttachmentRecord,
  RunRecord,
  ThreadRecord,
} from "../../types/jarvis";
import type { QueuedDraft } from "./types";

export interface UseMessageQueueOptions {
  thread: ThreadRecord | null;
  draft: string;
  setDraft: React.Dispatch<React.SetStateAction<string>>;
  pendingAttachments: ComposerAttachment[];
  hasUploadingAttachments: boolean;
  clearAttachments: () => void;
  swarmMode: boolean;
  setSwarmMode: React.Dispatch<React.SetStateAction<boolean>>;
  selectedTargetAgent: AgentSummary | null;
  setSelectedTargetAgent: React.Dispatch<React.SetStateAction<AgentSummary | null>>;
  clearMentionMatch: () => void;
  dryRunMode: boolean;
  agents: AgentSummary[];
  agentById: Map<string, AgentSummary>;
  isBusy: boolean;
  activeRun: RunRecord | null;
  sending: boolean;
  onSendMessage: (
    threadId: string,
    content: string,
    dryRun?: boolean,
    attachments?: AttachmentRecord[],
    targetAgentId?: string | null
  ) => Promise<void>;
  scrollToLatest: () => void;
  markNearBottomAndScroll: () => void;
  textareaRef: React.RefObject<HTMLTextAreaElement>;
}

export interface UseMessageQueueResult {
  currentQueue: QueuedDraft[];
  submitCurrentDraft: () => Promise<void>;
  handleEditQueuedDraft: (itemId: string) => void;
  handleRemoveQueuedDraft: (itemId: string) => void;
}

export function useMessageQueue({
  thread,
  draft,
  setDraft,
  pendingAttachments,
  hasUploadingAttachments,
  clearAttachments,
  swarmMode,
  setSwarmMode,
  selectedTargetAgent,
  setSelectedTargetAgent,
  clearMentionMatch,
  dryRunMode,
  agents,
  agentById,
  isBusy,
  activeRun,
  sending,
  onSendMessage,
  scrollToLatest,
  markNearBottomAndScroll,
  textareaRef,
}: UseMessageQueueOptions): UseMessageQueueResult {
  const [queuedByThread, setQueuedByThread] = useState<Record<string, QueuedDraft[]>>({});
  const drainingQueueIdRef = useRef<string | null>(null);

  const currentQueue = useMemo(
    () => (thread ? queuedByThread[thread.id] ?? [] : []),
    [queuedByThread, thread]
  );

  const submitCurrentDraft = async () => {
    if (!thread || hasUploadingAttachments) return;
    const text = draft.trim();
    const readyAttachments = pendingAttachments.filter((att) => !att.error);
    if (!text && readyAttachments.length === 0) return;

    const wasSwarmMode = swarmMode;
    let resolvedTargetAgentId: string | null = wasSwarmMode
      ? null
      : selectedTargetAgent?.id ?? null;
    let outgoingText = text;
    if (!wasSwarmMode && !resolvedTargetAgentId && text.startsWith("@") && agents.length > 0) {
      const manualMatch = text.match(/^@([a-zA-Z0-9._-]+)(?:\s+([\s\S]*))?$/);
      if (manualMatch) {
        const typedId = manualMatch[1].toLowerCase();
        const matchedAgent = agents.find(
          (a) => a.enabled && a.id.toLowerCase() === typedId
        );
        if (matchedAgent) {
          resolvedTargetAgentId = matchedAgent.id;
          const remainder = (manualMatch[2] ?? "").trim();
          if (remainder) {
            outgoingText = remainder;
          }
        }
      }
    }

    const outgoing: AttachmentRecord[] = readyAttachments.map(
      ({ uploading: _u, error: _e, ...rest }) => rest
    );
    setDraft("");
    clearMentionMatch();
    setSelectedTargetAgent(null);
    setSwarmMode(false);
    clearAttachments();

    const fallbackPrompt =
      outgoing.length > 0 && outgoing.every((a) => a.kind === "image")
        ? outgoing.length === 1
          ? "Please inspect this image."
          : "Please inspect these images."
        : "Please inspect the attached files.";

    let finalContent = outgoingText || fallbackPrompt;
    if (wasSwarmMode && !/^\/swarm(?:\s|$)/i.test(finalContent.trim())) {
      finalContent = `/swarm ${finalContent.trim()}`;
    }

    if (isBusy) {
      const tid = thread.id;
      const queuedItem: QueuedDraft = {
        id: `q-${Date.now()}-${Math.random().toString(36).slice(2, 6)}`,
        content: finalContent,
        attachments: outgoing,
        targetAgentId: wasSwarmMode ? null : resolvedTargetAgentId,
        dryRun: dryRunMode,
        swarm: wasSwarmMode,
      };
      setQueuedByThread((prev) => ({
        ...prev,
        [tid]: [...(prev[tid] ?? []), queuedItem],
      }));
      window.requestAnimationFrame(() => textareaRef.current?.focus());
      return;
    }

    scrollToLatest();
    await onSendMessage(
      thread.id,
      finalContent,
      dryRunMode,
      outgoing.length > 0 ? outgoing : undefined,
      wasSwarmMode ? null : resolvedTargetAgentId
    );
  };

  const handleEditQueuedDraft = (itemId: string) => {
    if (!thread) return;
    const tid = thread.id;
    const list = queuedByThread[tid] ?? [];
    const target = list.find((item) => item.id === itemId);
    if (!target) return;
    setQueuedByThread((prev) => ({
      ...prev,
      [tid]: (prev[tid] ?? []).filter((item) => item.id !== itemId),
    }));
    setDraft((prev) => (prev.trim() ? `${target.content}\n${prev}` : target.content));
    if (target.targetAgentId) {
      const matched = agentById.get(target.targetAgentId) ?? null;
      setSelectedTargetAgent(matched);
    }
    if (target.swarm) {
      setSwarmMode(true);
    }
    window.requestAnimationFrame(() => textareaRef.current?.focus());
  };

  const handleRemoveQueuedDraft = (itemId: string) => {
    if (!thread) return;
    const tid = thread.id;
    setQueuedByThread((prev) => ({
      ...prev,
      [tid]: (prev[tid] ?? []).filter((item) => item.id !== itemId),
    }));
  };

  // Auto-dispatch the next queued follow-up as soon as the active run finishes
  useEffect(() => {
    if (!thread || isBusy || activeRun || sending) return;
    const nextItem = currentQueue[0];
    if (!nextItem) return;
    if (drainingQueueIdRef.current === nextItem.id) return;

    drainingQueueIdRef.current = nextItem.id;
    const tid = thread.id;
    setQueuedByThread((prev) => {
      const remaining = (prev[tid] ?? []).filter((item) => item.id !== nextItem.id);
      if (remaining.length === 0) {
        const nextMap = { ...prev };
        delete nextMap[tid];
        return nextMap;
      }
      return { ...prev, [tid]: remaining };
    });

    markNearBottomAndScroll();
    void Promise.resolve(
      onSendMessage(
        tid,
        nextItem.content,
        nextItem.dryRun,
        nextItem.attachments.length > 0 ? nextItem.attachments : undefined,
        nextItem.swarm ? null : nextItem.targetAgentId
      )
    ).finally(() => {
      if (drainingQueueIdRef.current === nextItem.id) {
        drainingQueueIdRef.current = null;
      }
    });
  }, [thread, isBusy, activeRun, sending, currentQueue, onSendMessage, markNearBottomAndScroll]);

  return {
    currentQueue,
    submitCurrentDraft,
    handleEditQueuedDraft,
    handleRemoveQueuedDraft,
  };
}
