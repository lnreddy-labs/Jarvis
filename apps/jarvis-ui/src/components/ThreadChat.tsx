import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { fetchVoiceStatus, type VoiceStatusResponse } from "../lib/voice";
import type {
  AgentSummary,
  AttachmentRecord,
  ThreadAgentMode,
  ThreadPermissionMode,
  ThreadWorkspacePatch,
} from "../types/jarvis";
import { DragDropOverlay } from "./AttachmentChips";
import "../surfaces/chat/LinkedWorkRail.css";
import "../surfaces/chat/CalmChat.css";
import {
  extractAtMentionQuery,
  type AtMentionMatch,
  type WorkspaceMentionSelection,
} from "./WorkspaceMentionPopover";
import { ImageLightbox, useBrowserHeaderState } from "./chat/BrowserEvidence";
import { ChatComposer } from "./chat/ChatComposer";
import { LinkedSwarmBanner } from "./chat/LinkedSwarmBanner";
import { MessageCanvas } from "./chat/MessageCanvas";
import { EmptyThreadHeader, ThreadHeader } from "./chat/ThreadHeader";
import type {
  ComposerPopover,
  PlusMenuView,
  ThreadChatProps,
} from "./chat/types";
import { useAttachments } from "./chat/useAttachments";
import { useMessageQueue } from "./chat/useMessageQueue";
import {
  CLEAN_COMMS_EVENT,
  DEFAULT_HARNESS_TOOLS,
  computeLinkedSwarmMeta,
  formatAgentFallbackLabel,
  formatHarnessLabel,
  getPathBasename,
  groupMessagesForCanvas,
  readCleanCommsPreference,
  writeCleanCommsPreference,
} from "./chat/utils";

export type { ThreadChatProps } from "./chat/types";

export function validateVoiceSendReady(
  thread: { id: string } | null | undefined,
  isBusy: boolean,
  spokenText: string
): string {
  if (!thread) {
    throw new Error("No active thread is selected.");
  }
  if (isBusy) {
    throw new Error("Jarvis is still responding to the previous turn.");
  }
  const text = spokenText.trim();
  if (!text) {
    throw new Error("Spoken message was empty.");
  }
  return text;
}

export const ThreadChat: React.FC<ThreadChatProps> = ({
  thread,
  messages,
  threadUsage = null,
  pendingApprovals,
  pendingClarifications = [],
  streamingText = null,
  reasoningText = null,
  sending,
  activeRun = null,
  liveTasks = [],
  liveEvents = [],
  subagents = [],
  onInspectSubagent,
  onOpenSubagentMonitor,
  linkedSwarm = null,
  onOpenSwarmBoard,
  onStopSwarm,
  harnessStatus = null,
  integrations = [],
  agents = [],
  cancelling = false,
  onCancelRun,
  onOpenThread,
  onSendMessage,
  onTriggerAgent,
  onDecideApproval,
  onAnswerClarification,
  onUpdateThread,
  splitMode = false,
  isSecondaryPane = false,
  isFocusedPane = false,
  onFocusPane,
  allThreads = [],
  onChangeThread,
  onToggleSplit,
  onCloseSplit,
  sidebarOpen = true,
  onToggleSidebar,
  inspectorOpen = false,
  onToggleInspector,
  connected = true,
  providerName = "...",
  providersStatus = null,
  switchingProvider = false,
  refreshingProviders = false,
  onSelectProvider,
  onRefreshProviders,
  preferredName = null,
  onSavePreferredName,
  voiceRevision = 0,
  onSaveToWiki,
  onOpenWikiLink,
  onOpenFile,
  linkedWorkCount = 0,
  linkedWorkActiveCount = 0,
  linkedWorkPendingInputCount = 0,
  linkedWorkOpen = false,
  onToggleLinkedWork,
  onPromoteToMission,
}) => {
  const [draft, setDraft] = useState("");
  const [cleanComms, setCleanComms] = useState<boolean>(() => readCleanCommsPreference());
  const [dryRunMode, setDryRunMode] = useState(false);
  const [lightboxImage, setLightboxImage] = useState<AttachmentRecord | null>(null);
  const [stopArmed, setStopArmed] = useState(false);
  const [mentionMatch, setMentionMatch] = useState<AtMentionMatch | null>(null);
  const [selectedTargetAgent, setSelectedTargetAgent] = useState<AgentSummary | null>(null);
  const [swarmMode, setSwarmMode] = useState(false);
  const [voiceStatus, setVoiceStatus] = useState<VoiceStatusResponse | null>(null);
  const [voiceModeActive, setVoiceModeActive] = useState(false);
  const [savingWorkspace, setSavingWorkspace] = useState(false);

  // Composer inline popovers & header overflow menu
  const [openPopover, setOpenPopover] = useState<ComposerPopover>(null);
  const [plusView, setPlusView] = useState<PlusMenuView>("root");
  const [headerMenuOpen, setHeaderMenuOpen] = useState(false);
  const [showJumpBottom, setShowJumpBottom] = useState(false);

  const browserHeader = useBrowserHeaderState(thread?.id ?? null);

  const scrollContainerRef = useRef<HTMLDivElement>(null);
  const isNearBottomRef = useRef(true);
  const bottomRef = useRef<HTMLDivElement>(null);
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const composerControlsRef = useRef<HTMLDivElement>(null);

  const {
    pendingAttachments,
    attachmentError,
    setAttachmentError,
    isDragging,
    hasUploadingAttachments,
    handleFileChange,
    handlePaste,
    handleDragEnter,
    handleDragOver,
    handleDragLeave,
    handleDrop,
    removePendingAttachment,
    addWorkspaceAttachment,
    clearAttachments,
  } = useAttachments({
    thread,
    isSecondaryPane,
    setDraft,
    textareaRef,
  });

  const isBusy = sending || Boolean(activeRun);

  const agentById = useMemo(() => {
    const map = new Map<string, AgentSummary>();
    for (const agent of agents) {
      map.set(agent.id, agent);
    }
    return map;
  }, [agents]);

  // Fetch backend voice STT/TTS capability status on mount and whenever voice settings/secrets change
  useEffect(() => {
    const controller = new AbortController();
    fetchVoiceStatus({ signal: controller.signal })
      .then((res) => setVoiceStatus(res))
      .catch(() => {
        // Voice components fall back cleanly to browser speech recognition
      });
    return () => controller.abort();
  }, [voiceRevision]);

  // Auto-size textarea smoothly up to max-height
  useEffect(() => {
    const el = textareaRef.current;
    if (!el) return;
    el.style.height = "auto";
    el.style.height = `${Math.min(el.scrollHeight, 200)}px`;
  }, [draft]);

  // Brief tap-guard prevents a fast double-tap on Send from immediately canceling the run
  useEffect(() => {
    if (!activeRun?.id && !sending) {
      setStopArmed(false);
      return;
    }
    setStopArmed(false);
    const timer = window.setTimeout(() => setStopArmed(true), 200);
    return () => window.clearTimeout(timer);
  }, [activeRun?.id, sending]);

  const toggleCleanComms = useCallback(() => {
    setCleanComms((prev) => {
      const next = !prev;
      writeCleanCommsPreference(next);
      return next;
    });
  }, []);

  useEffect(() => {
    const onSync = (e: Event) => {
      const custom = e as CustomEvent<boolean>;
      if (typeof custom.detail === "boolean") {
        setCleanComms(custom.detail);
      }
    };
    window.addEventListener(CLEAN_COMMS_EVENT, onSync);
    return () => window.removeEventListener(CLEAN_COMMS_EVENT, onSync);
  }, []);

  // Reset transient UI state on thread switch
  useEffect(() => {
    setOpenPopover(null);
    setPlusView("root");
    setHeaderMenuOpen(false);
    setMentionMatch(null);
    setSelectedTargetAgent(null);
    setSwarmMode(false);
    isNearBottomRef.current = true;
    setShowJumpBottom(false);
  }, [thread?.id]);

  // Close composer popovers on outside click or Escape
  useEffect(() => {
    if (!openPopover) return;
    const onPointerDown = (e: MouseEvent) => {
      if (
        composerControlsRef.current &&
        !composerControlsRef.current.contains(e.target as Node)
      ) {
        setOpenPopover(null);
        setPlusView("root");
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        if (openPopover === "plus" && plusView !== "root") {
          setPlusView("root");
        } else {
          setOpenPopover(null);
          setPlusView("root");
        }
      }
    };
    document.addEventListener("mousedown", onPointerDown);
    window.addEventListener("keydown", onKeyDown);
    return () => {
      document.removeEventListener("mousedown", onPointerDown);
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [openPopover, plusView]);

  // Smart auto-scroll: only pull down if user hasn't scrolled up to read earlier output
  const handleScroll = () => {
    const el = scrollContainerRef.current;
    if (!el) return;
    const distFromBottom = el.scrollHeight - el.scrollTop - el.clientHeight;
    const nearBottom = distFromBottom < 96;
    isNearBottomRef.current = nearBottom;
    setShowJumpBottom(!nearBottom && el.scrollHeight > el.clientHeight + 140);
  };

  useEffect(() => {
    if (!isNearBottomRef.current) return;
    bottomRef.current?.scrollIntoView({ behavior: streamingText ? "auto" : "smooth" });
  }, [
    messages.length,
    pendingApprovals.length,
    pendingClarifications.length,
    activeRun?.id,
    liveTasks.length,
    streamingText,
  ]);

  const scrollToLatest = () => {
    isNearBottomRef.current = true;
    setShowJumpBottom(false);
    bottomRef.current?.scrollIntoView({ behavior: "smooth" });
  };

  const syncMentionState = useCallback((value: string, cursorPos: number | null) => {
    const pos = cursorPos ?? value.length;
    setMentionMatch(extractAtMentionQuery(value, pos));
  }, []);

  const handleSelectWorkspaceMention = useCallback(
    (selection: WorkspaceMentionSelection) => {
      if (mentionMatch) {
        const before = draft.slice(0, mentionMatch.start);
        const after = draft.slice(mentionMatch.end);
        const nextDraft =
          before.endsWith(" ") && after.startsWith(" ")
            ? `${before}${after.slice(1)}`
            : `${before}${after}`;
        setDraft(nextDraft);
        window.requestAnimationFrame(() => {
          const el = textareaRef.current;
          if (el) {
            el.focus();
            const nextPos = Math.min(before.length, nextDraft.length);
            el.setSelectionRange(nextPos, nextPos);
          }
        });
      }
      setMentionMatch(null);

      if (selection.kind === "agent") {
        const resolved =
          agentById.get(selection.agentId) ?? {
            id: selection.agentId,
            name: selection.name,
            version: "",
            description: selection.description ?? "",
            enabled: true,
            provider: "",
            triggers: [],
            tools: [],
            mcp_servers: [],
          };
        setSelectedTargetAgent(resolved);
        setSwarmMode(false);
        return;
      }

      addWorkspaceAttachment(selection);
    },
    [draft, mentionMatch, agentById, addWorkspaceAttachment]
  );

  const handleDictationTranscript = useCallback((spokenText: string) => {
    const cleaned = spokenText.trim();
    if (!cleaned) return;
    setDraft((prev) => {
      const existing = prev.trimEnd();
      return existing ? `${existing} ${cleaned}` : cleaned;
    });
    textareaRef.current?.focus();
  }, []);

  const handleVoiceSendMessage = useCallback(
    async (spokenText: string) => {
      const text = validateVoiceSendReady(thread, isBusy, spokenText);
      if (!thread) {
        throw new Error("No active thread is selected.");
      }
      isNearBottomRef.current = true;
      const wasSwarmMode = swarmMode;
      const targetId = wasSwarmMode ? null : selectedTargetAgent?.id ?? undefined;
      setSelectedTargetAgent(null);
      setSwarmMode(false);
      const finalText =
        wasSwarmMode && !/^\/swarm(?:\s|$)/i.test(text) ? `/swarm ${text}` : text;
      await onSendMessage(thread.id, finalText, dryRunMode, undefined, targetId);
    },
    [thread, isBusy, dryRunMode, onSendMessage, selectedTargetAgent, swarmMode]
  );

  const handleVoiceApprovalDecision = useCallback(
    async (approvalId: string, approved: boolean) => {
      await onDecideApproval(approvalId, {
        approved,
        note: approved ? "Approved via Voice Mode" : "Rejected via Voice Mode",
      });
    },
    [onDecideApproval]
  );

  const clearMentionMatch = useCallback(() => setMentionMatch(null), []);
  const markNearBottomAndScroll = useCallback(() => {
    isNearBottomRef.current = true;
    bottomRef.current?.scrollIntoView({ behavior: "smooth" });
  }, []);

  const {
    currentQueue,
    submitCurrentDraft,
    handleEditQueuedDraft,
    handleRemoveQueuedDraft,
  } = useMessageQueue({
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
  });

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    await submitCurrentDraft();
  };

  const handleKeyDown = (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
    if (mentionMatch && ["ArrowUp", "ArrowDown", "Enter", "Tab", "Escape"].includes(e.key)) {
      return;
    }
    if (e.key === "Backspace" && !draft) {
      if (selectedTargetAgent) {
        e.preventDefault();
        setSelectedTargetAgent(null);
        return;
      }
      if (swarmMode) {
        e.preventDefault();
        setSwarmMode(false);
        return;
      }
    }
    if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) {
      e.preventDefault();
      void submitCurrentDraft();
    }
  };

  const effectiveWorkingDir =
    thread?.working_directory || harnessStatus?.default_working_directory || "";
  const workingDirBasename = getPathBasename(effectiveWorkingDir);
  const rawPerm = thread?.permission_mode;
  const permissionMode: ThreadPermissionMode =
    rawPerm === "allow-all" || rawPerm === "autopilot"
      ? "allow-all"
      : rawPerm === "assisted"
        ? "assisted"
        : "manual";
  const agentMode: ThreadAgentMode = thread?.agent_mode ?? "interactive";
  const enabledMcpSet = new Set(thread?.enabled_mcp_servers ?? []);
  const enabledMcpCount = integrations.filter((s) => enabledMcpSet.has(s.id)).length;
  const harnessLabel = formatHarnessLabel(thread?.harness ?? harnessStatus?.active_harness);
  const harnessToolsCount =
    harnessStatus?.builtin_tools && harnessStatus.builtin_tools.length > 0
      ? harnessStatus.builtin_tools.length
      : DEFAULT_HARNESS_TOOLS.length;

  const isAutomationThread = Boolean(thread && thread.agent_id !== "jarvis");
  const threadAgent = thread ? agentById.get(thread.agent_id) : undefined;
  const assistantDisplayName = isAutomationThread
    ? threadAgent?.name || thread?.agent_id || "Agent"
    : "Jarvis";
  const streamingAgentId = activeRun?.agent_id?.trim() || null;
  const streamingAgent = streamingAgentId ? agentById.get(streamingAgentId) : undefined;
  const streamingDisplayName = streamingAgentId
    ? streamingAgentId === "jarvis"
      ? "Jarvis"
      : streamingAgent?.name || formatAgentFallbackLabel(streamingAgentId)
    : assistantDisplayName;

  const updateWorkspace = useMemo(() => {
    if (!onUpdateThread || !thread) return undefined;
    const threadId = thread.id;
    return async (patch: ThreadWorkspacePatch) => {
      setSavingWorkspace(true);
      try {
        await onUpdateThread(threadId, patch);
      } finally {
        setSavingWorkspace(false);
      }
    };
  }, [onUpdateThread, thread]);

  const handlePermissionChange = async (mode: ThreadPermissionMode) => {
    setOpenPopover(null);
    setPlusView("root");
    if (!updateWorkspace || permissionMode === mode) return;
    await updateWorkspace({ permission_mode: mode });
  };

  const handleAgentModeChange = async (mode: ThreadAgentMode) => {
    setOpenPopover(null);
    setPlusView("root");
    if (!updateWorkspace || agentMode === mode) return;
    await updateWorkspace({ agent_mode: mode });
  };

  const handleToggleMcpServer = async (serverId: string) => {
    if (!updateWorkspace || !thread) return;
    const current = thread.enabled_mcp_servers ?? [];
    const next = current.includes(serverId)
      ? current.filter((id) => id !== serverId)
      : [...current, serverId];
    await updateWorkspace({ enabled_mcp_servers: next });
  };

  const streamSegments = useMemo(
    () => groupMessagesForCanvas(messages, cleanComms),
    [messages, cleanComms]
  );

  const latestAssistantMessage = useMemo(() => {
    for (let i = messages.length - 1; i >= 0; i -= 1) {
      const m = messages[i];
      if (m.role === "assistant" && m.content.trim().length > 0) {
        return { id: m.id, content: m.content };
      }
    }
    return null;
  }, [messages]);

  const isEmptyThread =
    messages.length === 0 &&
    pendingApprovals.length === 0 &&
    pendingClarifications.length === 0 &&
    !streamingText &&
    !activeRun;

  const linkedSwarmMeta = useMemo(
    () => computeLinkedSwarmMeta(linkedSwarm, thread),
    [linkedSwarm, thread]
  );

  const displayThreadTitle =
    thread &&
    (thread.is_main_stream || thread.title === "Jarvis · Main Stream") &&
    (!thread.title ||
      thread.title === "Jarvis · Main Stream" ||
      thread.title === "Main Stream")
      ? "Jarvis"
      : thread?.title ?? "New thread";

  const normalizedDefaultDir = (harnessStatus?.default_working_directory ?? "")
    .trim()
    .replace(/[\\/]+$/, "")
    .toLowerCase();
  const normalizedThreadDir = (thread?.working_directory ?? "")
    .trim()
    .replace(/[\\/]+$/, "")
    .toLowerCase();
  const isCustomFolder = Boolean(
    normalizedThreadDir &&
      (normalizedDefaultDir
        ? normalizedThreadDir !== normalizedDefaultDir
        : workingDirBasename.toLowerCase() !== "jarvis" &&
          workingDirBasename.toLowerCase() !== "default")
  );

  const hasComposerCustomizations =
    pendingAttachments.length > 0 ||
    agentMode !== "interactive" ||
    permissionMode !== "manual" ||
    enabledMcpCount > 0 ||
    dryRunMode ||
    swarmMode;
  const hasWarnComposerCustomizations =
    agentMode === "autopilot" || permissionMode === "allow-all" || dryRunMode;

  const handleCloseHeaderMenu = useCallback(() => setHeaderMenuOpen(false), []);
  const handleCloseLightbox = useCallback(() => setLightboxImage(null), []);

  const paneFocusClass = splitMode
    ? isFocusedPane
      ? "pane-focused"
      : "pane-unfocused"
    : "";

  if (!thread) {
    return (
      <div
        className={`chat-pane-inner ${isSecondaryPane ? "secondary-pane" : ""} ${paneFocusClass}`}
        onMouseDownCapture={onFocusPane}
        onFocusCapture={onFocusPane}
      >
        <EmptyThreadHeader
          isSecondaryPane={isSecondaryPane}
          sidebarOpen={sidebarOpen}
          onToggleSidebar={onToggleSidebar}
          browserHeader={browserHeader}
        />
        <div className="empty-center">
          <p>Select a thread or start a new one from the sidebar.</p>
        </div>
      </div>
    );
  }

  return (
    <div
      className={`chat-pane-inner ${isSecondaryPane ? "secondary-pane" : ""} ${paneFocusClass} ${
        isDragging ? "chat-drop-active" : ""
      }`}
      onMouseDownCapture={onFocusPane}
      onFocusCapture={onFocusPane}
      onDragEnter={handleDragEnter}
      onDragOver={handleDragOver}
      onDragLeave={handleDragLeave}
      onDrop={handleDrop}
    >
      <ThreadHeader
        thread={thread}
        displayThreadTitle={displayThreadTitle}
        effectiveWorkingDir={effectiveWorkingDir}
        workingDirBasename={workingDirBasename}
        isCustomFolder={isCustomFolder}
        isAutomationThread={isAutomationThread}
        threadAgent={threadAgent}
        pendingApprovals={pendingApprovals}
        activeRun={activeRun}
        sending={sending}
        isBusy={isBusy}
        dryRunMode={dryRunMode}
        cleanComms={cleanComms}
        onToggleCleanComms={toggleCleanComms}
        messagesCount={messages.length}
        savingWorkspace={savingWorkspace}
        onUpdateWorkspace={updateWorkspace}
        onTriggerAgent={onTriggerAgent}
        onPromoteToMission={onPromoteToMission}
        splitMode={splitMode}
        isSecondaryPane={isSecondaryPane}
        allThreads={allThreads}
        onChangeThread={onChangeThread}
        onToggleSplit={onToggleSplit}
        onCloseSplit={onCloseSplit}
        sidebarOpen={sidebarOpen}
        onToggleSidebar={onToggleSidebar}
        inspectorOpen={inspectorOpen}
        onToggleInspector={onToggleInspector}
        linkedWorkCount={linkedWorkCount}
        linkedWorkActiveCount={linkedWorkActiveCount}
        linkedWorkPendingInputCount={linkedWorkPendingInputCount}
        linkedWorkOpen={linkedWorkOpen}
        onToggleLinkedWork={onToggleLinkedWork}
        browserHeader={browserHeader}
        headerMenuOpen={headerMenuOpen}
        onToggleHeaderMenu={() => {
          setOpenPopover(null);
          setPlusView("root");
          setHeaderMenuOpen((prev) => !prev);
        }}
        onCloseHeaderMenu={handleCloseHeaderMenu}
      />

      <LinkedSwarmBanner
        linkedSwarmMeta={linkedSwarmMeta}
        onOpenSwarmBoard={onOpenSwarmBoard}
        onStopSwarm={onStopSwarm}
      />

      <DragDropOverlay visible={isDragging} />

      <MessageCanvas
        thread={thread}
        isEmptyThread={isEmptyThread}
        streamSegments={streamSegments}
        cleanComms={cleanComms}
        agentById={agentById}
        assistantDisplayName={assistantDisplayName}
        streamingAgentId={streamingAgentId}
        streamingAgent={streamingAgent}
        streamingDisplayName={streamingDisplayName}
        streamingText={streamingText}
        reasoningText={reasoningText}
        pendingApprovals={pendingApprovals}
        pendingClarifications={pendingClarifications}
        activeRun={activeRun}
        liveTasks={liveTasks}
        liveEvents={liveEvents}
        subagents={subagents}
        preferredName={preferredName}
        onSavePreferredName={onSavePreferredName}
        onSelectQuickPrompt={(prompt) => {
          setDraft(prompt);
          textareaRef.current?.focus();
        }}
        onPreviewImage={setLightboxImage}
        onApprovePlan={() => {
          void onSendMessage(
            thread.id,
            "Approved — please proceed with executing this plan."
          );
        }}
        onOpenWikiLink={onOpenWikiLink}
        onOpenFile={onOpenFile}
        onSaveToWiki={onSaveToWiki}
        onDecideApproval={onDecideApproval}
        onAnswerClarification={onAnswerClarification}
        onOpenThread={onOpenThread}
        onInspectSubagent={onInspectSubagent}
        onOpenSubagentMonitor={onOpenSubagentMonitor}
        onToggleLinkedWork={onToggleLinkedWork}
        scrollContainerRef={scrollContainerRef}
        bottomRef={bottomRef}
        onScroll={handleScroll}
        showJumpBottom={showJumpBottom}
        onScrollToLatest={scrollToLatest}
      />

      <ChatComposer
        thread={thread}
        isSecondaryPane={isSecondaryPane}
        browserHeader={browserHeader}
        voiceModeActive={voiceModeActive}
        onToggleVoiceMode={() => setVoiceModeActive((prev) => !prev)}
        onCloseVoiceMode={() => setVoiceModeActive(false)}
        voiceStatus={voiceStatus}
        onVoiceSendMessage={handleVoiceSendMessage}
        onDictationTranscript={handleDictationTranscript}
        streamingText={streamingText}
        latestAssistantMessage={latestAssistantMessage}
        pendingApproval={pendingApprovals[0] ?? null}
        onVoiceApprovalDecision={handleVoiceApprovalDecision}
        onCancelRun={onCancelRun}
        onPromoteToMission={onPromoteToMission}
        currentQueue={currentQueue}
        streamingDisplayName={streamingDisplayName}
        assistantDisplayName={assistantDisplayName}
        onEditQueuedDraft={handleEditQueuedDraft}
        onRemoveQueuedDraft={handleRemoveQueuedDraft}
        onSubmit={handleSubmit}
        mentionMatch={mentionMatch}
        onCloseMention={() => setMentionMatch(null)}
        effectiveWorkingDir={effectiveWorkingDir}
        agents={agents}
        onSelectWorkspaceMention={handleSelectWorkspaceMention}
        selectedTargetAgent={selectedTargetAgent}
        onClearSelectedTargetAgent={() => setSelectedTargetAgent(null)}
        swarmMode={swarmMode}
        onClearSwarmMode={() => setSwarmMode(false)}
        onToggleSwarmMode={() => {
          setSwarmMode((prev) => {
            const next = !prev;
            if (next) setSelectedTargetAgent(null);
            return next;
          });
          textareaRef.current?.focus();
        }}
        dryRunMode={dryRunMode}
        onClearDryRunMode={() => setDryRunMode(false)}
        onToggleDryRun={() => setDryRunMode((prev) => !prev)}
        pendingAttachments={pendingAttachments}
        onRemovePendingAttachment={removePendingAttachment}
        attachmentError={attachmentError}
        onClearAttachmentError={() => setAttachmentError(null)}
        hasUploadingAttachments={hasUploadingAttachments}
        onFileChange={handleFileChange}
        draft={draft}
        onDraftChange={(nextVal, selectionStart) => {
          setDraft(nextVal);
          syncMentionState(nextVal, selectionStart);
        }}
        onSyncMentionState={syncMentionState}
        onKeyDown={handleKeyDown}
        onPaste={handlePaste}
        textareaRef={textareaRef}
        composerControlsRef={composerControlsRef}
        openPopover={openPopover}
        plusView={plusView}
        onTogglePlusPopover={() => {
          setHeaderMenuOpen(false);
          setOpenPopover((cur) => {
            const next = cur === "plus" ? null : "plus";
            if (next === "plus") setPlusView("root");
            return next;
          });
        }}
        onToggleUsagePopover={() => {
          setHeaderMenuOpen(false);
          setOpenPopover((cur) => (cur === "usage" ? null : "usage"));
        }}
        onSetPlusView={setPlusView}
        onClosePopover={() => {
          setOpenPopover(null);
          setPlusView("root");
        }}
        hasComposerCustomizations={hasComposerCustomizations}
        hasWarnComposerCustomizations={hasWarnComposerCustomizations}
        isBusy={isBusy}
        sending={sending}
        activeRun={activeRun}
        cancelling={cancelling}
        stopArmed={stopArmed}
        enabledMcpCount={enabledMcpCount}
        enabledMcpSet={enabledMcpSet}
        integrations={integrations}
        harnessLabel={harnessLabel}
        harnessToolsCount={harnessToolsCount}
        agentMode={agentMode}
        onChangeAgentMode={handleAgentModeChange}
        permissionMode={permissionMode}
        onChangePermissionMode={handlePermissionChange}
        onToggleMcpServer={handleToggleMcpServer}
        canUpdateThread={Boolean(updateWorkspace)}
        savingWorkspace={savingWorkspace}
        messagesCount={messages.length}
        connected={connected}
        providerName={providerName}
        providersStatus={providersStatus}
        switchingProvider={switchingProvider}
        refreshingProviders={refreshingProviders}
        onSelectProvider={onSelectProvider}
        onRefreshProviders={onRefreshProviders}
        threadUsage={threadUsage}
      />

      <ImageLightbox
        image={lightboxImage}
        threadId={thread?.id ?? null}
        onClose={handleCloseLightbox}
      />
    </div>
  );
};
