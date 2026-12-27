import crypto from "node:crypto";
import type {
  AssistantMessageDeltaEvent,
  AssistantMessageEvent,
  AssistantReasoningDeltaEvent,
  AssistantReasoningEvent,
  AssistantUsageEvent,
  CopilotSession,
  SkillInvokedEvent,
  SkillsLoadedEvent,
  SubagentCompletedEvent,
  SubagentConfiguredEvent,
  SubagentFailedEvent,
  SubagentSelectedEvent,
  SubagentStartedEvent,
  ToolExecutionCompleteEvent,
  ToolExecutionStartEvent,
  UsageInfoEvent,
} from "@microsoft/copilot-sdk";
import {
  sendNotification,
  truncatePreview,
  type ActiveRequestHandle,
  type SessionSendResult,
  type ToolExecutionRecord,
} from "./protocol.js";
import {
  applyReasoningDelta,
  applyReasoningFinal,
  normalizeReasoningKey,
  renderPendingReasoning,
  renderReasoningBlocks,
  type ReasoningBlockState,
} from "./reasoning.js";

export interface AttachTurnEventListenersOptions {
  session: CopilotSession;
  requestId: string;
  threadId: string | undefined;
  runId: string | undefined;
  model: string;
  isByokDefault: boolean;
  handle: ActiveRequestHandle;
}

export interface TurnEventController {
  buildFinalResult(reply: AssistantMessageEvent | undefined): SessionSendResult;
  unsubscribe(): void;
}

export function normalizeMessageForDedupe(text: string): string {
  return text.replace(/\r\n/g, "\n").trim();
}

function clampNonNegativeInt(value: unknown, fallback = 0): number {
  return typeof value === "number" && Number.isFinite(value)
    ? Math.max(0, Math.round(value))
    : fallback;
}

function clampOptionalNonNegativeInt(value: unknown): number | null {
  return typeof value === "number" && Number.isFinite(value)
    ? Math.max(0, Math.round(value))
    : null;
}

export function attachTurnEventListeners(
  options: AttachTurnEventListenersOptions
): TurnEventController {
  const { session, requestId, threadId, runId, model, isByokDefault, handle } = options;

  let currentStreamedText = "";
  const activeReasoningBlocks = new Map<string, ReasoningBlockState>();
  const completedStepReasonings: string[] = [];
  const committedReasoningIds = new Set<string>();
  const subagentReasoningBlocks = new Map<string, Map<string, ReasoningBlockState>>();
  const lastEmittedSubagentReasoning = new Map<string, string>();
  let lastEmittedRootReasoning = "";
  let lastCommittedTextNorm = "";
  let preToolFlushedThisStep = false;
  let hadToolActivitySinceLastCommit = false;
  const committedMessageIds = new Set<string>();
  const toolExecutions = new Map<string, ToolExecutionRecord>();
  const toolSubagentMap = new Map<string, string | null>();
  const subagentByTaskToolCallId = new Map<string, string>();
  const taskArgsByToolCallId = new Map<
    string,
    { prompt?: string; description?: string; agentType?: string; mode?: string }
  >();
  const unsubscribers: Array<() => void> = [];

  const renderCurrentStepReasoning = (): string =>
    renderReasoningBlocks(activeReasoningBlocks);

  const renderFullPendingReasoning = (fallbackStepReasoning?: string): string =>
    renderPendingReasoning(
      completedStepReasonings,
      renderCurrentStepReasoning(),
      fallbackStepReasoning
    );

  const emitRootReasoningSnapshot = () => {
    const snapshot = renderFullPendingReasoning();
    if (!snapshot || snapshot === lastEmittedRootReasoning) return;
    lastEmittedRootReasoning = snapshot;
    sendNotification("session.reasoning_delta", {
      request_id: requestId,
      session_id: session.sessionId,
      thread_id: threadId ?? null,
      run_id: runId ?? null,
      subagent_id: null,
      text: snapshot,
    });
  };

  const flushRootAssistantMessage = (
    content: string,
    explicitReasoning: string | null | undefined,
    messageId: string | null | undefined,
    isIntermediate: boolean,
    source: "assistant_event" | "pre_tool"
  ) => {
    // Guard 1: messageId idempotency
    if (messageId && committedMessageIds.has(messageId)) {
      currentStreamedText = "";
      activeReasoningBlocks.clear();
      return;
    }

    const trimmedContent = content.trim();
    const incomingNorm = normalizeMessageForDedupe(trimmedContent);

    // Strict fallback rule (matches VS Code Copilot / Codex / Copilot SDK spec):
    // Prefer the reasoningId-keyed blocks from `assistant.reasoning*`; only fall back to
    // `assistant.message.data.reasoningText` when no reasoning events arrived for this step.
    const streamedOrFinalized = renderCurrentStepReasoning();
    const stepReasoning = streamedOrFinalized
      ? streamedOrFinalized
      : explicitReasoning?.trim() ?? "";
    const combinedReasoning = renderFullPendingReasoning(stepReasoning);

    // Guard 2: pre_tool -> assistant_event reconciliation
    if (source === "assistant_event" && preToolFlushedThisStep) {
      preToolFlushedThisStep = false;
      if (messageId) {
        committedMessageIds.add(messageId);
      }
      if (
        !incomingNorm ||
        incomingNorm === lastCommittedTextNorm ||
        (lastCommittedTextNorm.length > 0 &&
          (lastCommittedTextNorm.startsWith(incomingNorm) ||
            incomingNorm.startsWith(lastCommittedTextNorm)))
      ) {
        // Already committed this step's text & reasoning on pre_tool; never re-queue its reasoning.
        currentStreamedText = "";
        activeReasoningBlocks.clear();
        return;
      }
    }

    // Guard 3: Consecutive duplicate without intervening tool activity
    if (
      incomingNorm.length > 0 &&
      !hadToolActivitySinceLastCommit &&
      lastCommittedTextNorm === incomingNorm
    ) {
      if (messageId) {
        committedMessageIds.add(messageId);
      }
      currentStreamedText = "";
      activeReasoningBlocks.clear();
      return;
    }

    // Commit
    if (messageId) {
      committedMessageIds.add(messageId);
    }
    currentStreamedText = "";
    const activeIdsToCommit = Array.from(activeReasoningBlocks.keys());
    activeReasoningBlocks.clear();

    if (!trimmedContent) {
      // Thinking-only step (e.g. model reasoned and invoked a tool with no text):
      // store this step's reasoning cleanly separated so the next step never glues onto it.
      if (stepReasoning) {
        const stepKey = normalizeReasoningKey(stepReasoning);
        const alreadySaved = completedStepReasonings.some(
          (r) => normalizeReasoningKey(r) === stepKey
        );
        if (!alreadySaved) {
          completedStepReasonings.push(stepReasoning);
        }
        emitRootReasoningSnapshot();
      }
      return;
    }

    for (const rid of activeIdsToCommit) {
      if (rid && rid !== "__default__") {
        committedReasoningIds.add(rid);
      }
    }

    completedStepReasonings.length = 0;
    lastEmittedRootReasoning = "";
    lastCommittedTextNorm = incomingNorm;
    preToolFlushedThisStep = source === "pre_tool";
    hadToolActivitySinceLastCommit = false;

    sendNotification("session.assistant_message", {
      request_id: requestId,
      session_id: session.sessionId,
      thread_id: threadId ?? null,
      run_id: runId ?? null,
      message_id: messageId ?? null,
      content,
      reasoning_text: combinedReasoning || null,
      is_intermediate: isIntermediate,
    });
  };

  const extractLegacyParentToolCallId = (data: unknown): string | null => {
    if (!data || typeof data !== "object") return null;
    const raw = (data as { parentToolCallId?: unknown }).parentToolCallId;
    return typeof raw === "string" && raw.trim() ? raw.trim() : null;
  };

  const resolveSubagentId = (
    agentId?: string | null,
    parentToolCallId?: string | null
  ): string | null => {
    const cleanAgent = agentId?.trim();
    if (cleanAgent) return cleanAgent;
    const cleanParent = parentToolCallId?.trim();
    if (cleanParent) {
      return subagentByTaskToolCallId.get(cleanParent) ?? cleanParent;
    }
    return null;
  };

  unsubscribers.push(
    session.on("assistant.message_delta", (evt: AssistantMessageDeltaEvent) => {
      if (handle.aborted) return;
      const delta = evt.data?.deltaContent ?? "";
      if (typeof delta === "string" && delta.length > 0) {
        const subagentId = evt.agentId?.trim() || null;
        let emitDelta = delta;
        if (!subagentId) {
          if (hadToolActivitySinceLastCommit) {
            preToolFlushedThisStep = false;
          }
          if (
            currentStreamedText.trim().length >= 16 &&
            delta.startsWith(currentStreamedText)
          ) {
            const suffix = delta.slice(currentStreamedText.length);
            if (!suffix) return;
            emitDelta = suffix;
          }
          currentStreamedText += emitDelta;
        }
        sendNotification("session.delta", {
          request_id: requestId,
          session_id: session.sessionId,
          thread_id: threadId ?? null,
          run_id: runId ?? null,
          subagent_id: subagentId,
          delta: emitDelta,
        });
      }
    })
  );

  unsubscribers.push(
    session.on("assistant.reasoning_delta", (evt: AssistantReasoningDeltaEvent) => {
      if (handle.aborted) return;
      const delta = evt.data?.deltaContent ?? "";
      if (typeof delta !== "string" || delta.length === 0) return;

      const subagentId = evt.agentId?.trim() || null;
      const reasoningId =
        typeof evt.data?.reasoningId === "string" && evt.data.reasoningId.trim()
          ? evt.data.reasoningId.trim()
          : "__default__";

      if (subagentId) {
        let subBlocks = subagentReasoningBlocks.get(subagentId);
        if (!subBlocks) {
          subBlocks = new Map<string, ReasoningBlockState>();
          subagentReasoningBlocks.set(subagentId, subBlocks);
        }
        if (!applyReasoningDelta(subBlocks, reasoningId, delta)) return;
        const snapshot = renderReasoningBlocks(subBlocks);
        if (!snapshot || snapshot === lastEmittedSubagentReasoning.get(subagentId)) return;
        lastEmittedSubagentReasoning.set(subagentId, snapshot);
        sendNotification("session.reasoning_delta", {
          request_id: requestId,
          session_id: session.sessionId,
          thread_id: threadId ?? null,
          run_id: runId ?? null,
          subagent_id: subagentId,
          text: snapshot,
        });
        return;
      }

      if (reasoningId !== "__default__" && committedReasoningIds.has(reasoningId)) {
        return;
      }
      if (applyReasoningDelta(activeReasoningBlocks, reasoningId, delta)) {
        emitRootReasoningSnapshot();
      }
    })
  );

  unsubscribers.push(
    session.on("assistant.reasoning", (evt: AssistantReasoningEvent) => {
      if (handle.aborted) return;
      const content = typeof evt.data?.content === "string" ? evt.data.content : "";
      if (!content.trim()) return;

      const subagentId = evt.agentId?.trim() || null;
      const reasoningId =
        typeof evt.data?.reasoningId === "string" && evt.data.reasoningId.trim()
          ? evt.data.reasoningId.trim()
          : "__default__";

      if (subagentId) {
        let subBlocks = subagentReasoningBlocks.get(subagentId);
        if (!subBlocks) {
          subBlocks = new Map<string, ReasoningBlockState>();
          subagentReasoningBlocks.set(subagentId, subBlocks);
        }
        if (!applyReasoningFinal(subBlocks, reasoningId, content)) return;
        const snapshot = renderReasoningBlocks(subBlocks);
        if (!snapshot || snapshot === lastEmittedSubagentReasoning.get(subagentId)) return;
        lastEmittedSubagentReasoning.set(subagentId, snapshot);
        sendNotification("session.reasoning_delta", {
          request_id: requestId,
          session_id: session.sessionId,
          thread_id: threadId ?? null,
          run_id: runId ?? null,
          subagent_id: subagentId,
          text: snapshot,
        });
        return;
      }

      if (reasoningId !== "__default__" && committedReasoningIds.has(reasoningId)) {
        return;
      }
      if (applyReasoningFinal(activeReasoningBlocks, reasoningId, content)) {
        emitRootReasoningSnapshot();
      }
    })
  );

  unsubscribers.push(
    session.on("assistant.message", (evt: AssistantMessageEvent) => {
      if (handle.aborted) return;
      const subagentId = evt.agentId?.trim();
      const evtContent = typeof evt.data?.content === "string" ? evt.data.content : "";
      if (subagentId) {
        if (evtContent.trim().length > 0) {
          sendNotification("session.subagent", {
            request_id: requestId,
            session_id: session.sessionId,
            thread_id: threadId ?? null,
            run_id: runId ?? null,
            event_type: "subagent.message",
            agent_id: subagentId,
            output_text: evtContent,
          });
        }
        return;
      }

      const messageId = typeof evt.data?.messageId === "string" ? evt.data.messageId : null;
      const resolvedContent =
        currentStreamedText.trim().length > evtContent.trim().length
          ? currentStreamedText
          : evtContent;
      const evtReasoning =
        typeof evt.data?.reasoningText === "string" ? evt.data.reasoningText : "";
      const hasToolCalls =
        Array.isArray(evt.data?.toolRequests) && evt.data.toolRequests.length > 0;
      const isNonFinalChunk =
        typeof evt.data?.chunkIndex === "number" &&
        typeof evt.data?.chunkCount === "number" &&
        evt.data.chunkIndex < evt.data.chunkCount - 1;

      flushRootAssistantMessage(
        resolvedContent,
        evtReasoning,
        messageId,
        hasToolCalls || isNonFinalChunk,
        "assistant_event"
      );
    })
  );

  unsubscribers.push(
    session.on("tool.execution_start", (evt: ToolExecutionStartEvent) => {
      if (handle.aborted) return;
      const toolCallId = evt.data.toolCallId;
      const toolName =
        evt.data.mcpServerName && evt.data.mcpToolName
          ? `${evt.data.mcpServerName}/${evt.data.mcpToolName}`
          : evt.data.toolName;
      const args = evt.data.arguments ?? {};
      const parentToolCallId = extractLegacyParentToolCallId(evt.data);
      const subagentId = resolveSubagentId(evt.agentId, parentToolCallId);
      toolSubagentMap.set(toolCallId, subagentId);

      if (!subagentId && currentStreamedText.trim().length > 0) {
        flushRootAssistantMessage(currentStreamedText, null, null, true, "pre_tool");
      }

      if (toolName === "task" && args && typeof args === "object" && !Array.isArray(args)) {
        const obj = args as Record<string, unknown>;
        taskArgsByToolCallId.set(toolCallId, {
          prompt: typeof obj.prompt === "string" ? obj.prompt : undefined,
          description: typeof obj.description === "string" ? obj.description : undefined,
          agentType:
            typeof obj.agent_type === "string"
              ? obj.agent_type
              : typeof obj.agentType === "string"
                ? obj.agentType
                : undefined,
          mode: typeof obj.mode === "string" ? obj.mode : undefined,
        });
      }

      toolExecutions.set(toolCallId, {
        tool_call_id: toolCallId,
        tool_name: toolName,
        arguments: args,
        success: null,
        result_preview: null,
        error: null,
      });

      sendNotification("session.tool_start", {
        request_id: requestId,
        session_id: session.sessionId,
        thread_id: threadId ?? null,
        run_id: runId ?? null,
        tool_call_id: toolCallId,
        tool_name: toolName,
        arguments: args,
        subagent_id: subagentId,
        parent_tool_call_id: parentToolCallId,
      });
    })
  );

  unsubscribers.push(
    session.on("tool.execution_complete", (evt: ToolExecutionCompleteEvent) => {
      if (handle.aborted) return;
      const toolCallId = evt.data.toolCallId;
      const existing = toolExecutions.get(toolCallId);
      const toolName = existing?.tool_name ?? evt.data.toolDescription?.name ?? "tool";
      const success = Boolean(evt.data.success);
      const rawContent = evt.data.result?.content ?? evt.data.result?.detailedContent ?? "";
      const resultPreview = truncatePreview(rawContent, 1600);
      const errorMsg = evt.data.error?.message ?? null;
      const parentToolCallId = extractLegacyParentToolCallId(evt.data);
      const subagentId =
        resolveSubagentId(evt.agentId, parentToolCallId) ??
        toolSubagentMap.get(toolCallId) ??
        null;
      if (!subagentId) {
        hadToolActivitySinceLastCommit = true;
        preToolFlushedThisStep = false;
      }
      const spawnedSubagentId = subagentByTaskToolCallId.get(toolCallId) ?? null;

      const record: ToolExecutionRecord = {
        tool_call_id: toolCallId,
        tool_name: toolName,
        arguments: existing?.arguments ?? {},
        success,
        result_preview: resultPreview,
        error: errorMsg,
      };
      toolExecutions.set(toolCallId, record);

      sendNotification("session.tool_complete", {
        request_id: requestId,
        session_id: session.sessionId,
        thread_id: threadId ?? null,
        run_id: runId ?? null,
        tool_call_id: toolCallId,
        tool_name: toolName,
        success,
        result_preview: resultPreview,
        error: errorMsg,
        subagent_id: subagentId,
        parent_tool_call_id: parentToolCallId,
        spawned_subagent_id: spawnedSubagentId,
      });
    })
  );

  unsubscribers.push(
    session.on("subagent.started", (evt: SubagentStartedEvent) => {
      if (handle.aborted) return;
      const displayName = evt.data.agentDisplayName || evt.data.agentName || "subagent";
      const internalName = evt.data.agentName || displayName;
      const toolCallId = evt.data.toolCallId || null;
      const subId = evt.agentId?.trim() || toolCallId || crypto.randomUUID();
      if (toolCallId) {
        subagentByTaskToolCallId.set(toolCallId, subId);
      }
      const taskMeta = toolCallId ? taskArgsByToolCallId.get(toolCallId) : undefined;
      const description =
        taskMeta?.description?.trim() ||
        evt.data.agentDescription?.trim() ||
        `Started ${displayName}`;
      sendNotification("session.subagent", {
        request_id: requestId,
        session_id: session.sessionId,
        thread_id: threadId ?? null,
        run_id: runId ?? null,
        event_type: evt.type,
        agent_id: subId,
        tool_call_id: toolCallId,
        parent_subagent_id: evt.data.parentId ?? null,
        agent_name: internalName,
        agent_display_name: displayName,
        agent_type: evt.data.agentType ?? taskMeta?.agentType ?? null,
        execution_mode: evt.data.executionMode ?? taskMeta?.mode ?? "sync",
        model: evt.data.model ?? null,
        description,
        prompt: taskMeta?.prompt ?? null,
        summary: description,
      });
    })
  );

  unsubscribers.push(
    session.on("subagent.configured", (evt: SubagentConfiguredEvent) => {
      if (handle.aborted) return;
      const subId = evt.agentId?.trim();
      if (!subId) return;
      sendNotification("session.subagent", {
        request_id: requestId,
        session_id: session.sessionId,
        thread_id: threadId ?? null,
        run_id: runId ?? null,
        event_type: evt.type,
        agent_id: subId,
        model: evt.data.model ?? null,
        multi_turn: Boolean(evt.data.multiTurn),
        reasoning_effort: evt.data.reasoningEffort ?? null,
      });
    })
  );

  unsubscribers.push(
    session.on("subagent.completed", (evt: SubagentCompletedEvent) => {
      if (handle.aborted) return;
      const displayName = evt.data.agentDisplayName || evt.data.agentName || "subagent";
      const internalName = evt.data.agentName || displayName;
      const toolCallId = evt.data.toolCallId || null;
      const subId =
        evt.agentId?.trim() ||
        (toolCallId ? subagentByTaskToolCallId.get(toolCallId) : undefined) ||
        toolCallId ||
        "";
      const callsNote =
        typeof evt.data.totalToolCalls === "number" && evt.data.totalToolCalls > 0
          ? ` (${evt.data.totalToolCalls} tool calls)`
          : "";
      sendNotification("session.subagent", {
        request_id: requestId,
        session_id: session.sessionId,
        thread_id: threadId ?? null,
        run_id: runId ?? null,
        event_type: evt.type,
        agent_id: subId,
        tool_call_id: toolCallId,
        agent_name: internalName,
        agent_display_name: displayName,
        model: evt.data.model ?? null,
        duration_ms: typeof evt.data.durationMs === "number" ? evt.data.durationMs : null,
        total_tokens: typeof evt.data.totalTokens === "number" ? evt.data.totalTokens : null,
        total_tool_calls:
          typeof evt.data.totalToolCalls === "number" ? evt.data.totalToolCalls : null,
        cancelled: Boolean(evt.data.cancelled),
        summary: evt.data.cancelled
          ? `Canceled ${displayName}`
          : `Completed ${displayName}${callsNote}`,
      });
    })
  );

  unsubscribers.push(
    session.on("subagent.failed", (evt: SubagentFailedEvent) => {
      if (handle.aborted) return;
      const displayName = evt.data.agentDisplayName || evt.data.agentName || "subagent";
      const internalName = evt.data.agentName || displayName;
      const toolCallId = evt.data.toolCallId || null;
      const subId =
        evt.agentId?.trim() ||
        (toolCallId ? subagentByTaskToolCallId.get(toolCallId) : undefined) ||
        toolCallId ||
        "";
      sendNotification("session.subagent", {
        request_id: requestId,
        session_id: session.sessionId,
        thread_id: threadId ?? null,
        run_id: runId ?? null,
        event_type: evt.type,
        agent_id: subId,
        tool_call_id: toolCallId,
        agent_name: internalName,
        agent_display_name: displayName,
        model: evt.data.model ?? null,
        duration_ms: typeof evt.data.durationMs === "number" ? evt.data.durationMs : null,
        total_tokens: typeof evt.data.totalTokens === "number" ? evt.data.totalTokens : null,
        total_tool_calls:
          typeof evt.data.totalToolCalls === "number" ? evt.data.totalToolCalls : null,
        error: evt.data.error || `Subagent ${displayName} failed`,
        summary: evt.data.error || `Subagent ${displayName} failed`,
      });
    })
  );

  unsubscribers.push(
    session.on("subagent.selected", (evt: SubagentSelectedEvent) => {
      if (handle.aborted) return;
      const displayName = evt.data.agentDisplayName || evt.data.agentName || "agent";
      sendNotification("session.subagent", {
        request_id: requestId,
        session_id: session.sessionId,
        thread_id: threadId ?? null,
        run_id: runId ?? null,
        event_type: evt.type,
        agent_id: evt.agentId ?? "",
        agent_name: evt.data.agentName || displayName,
        agent_display_name: displayName,
        summary: `Selected ${displayName}`,
      });
    })
  );

  unsubscribers.push(
    session.on("session.skills_loaded", (evt: SkillsLoadedEvent) => {
      if (handle.aborted) return;
      const data = evt.data;
      if (!data) return;
      const skills = Array.isArray(data.skills)
        ? data.skills.map((s) => ({
            name: s.name,
            description: s.description ?? "",
            source: s.source ?? null,
            path: s.path ?? null,
            user_invocable: Boolean(s.userInvocable),
            enabled: Boolean(s.enabled),
          }))
        : [];
      sendNotification("session.skills_loaded", {
        request_id: requestId,
        session_id: session.sessionId,
        thread_id: threadId ?? null,
        run_id: runId ?? null,
        subagent_id: evt.agentId?.trim() || null,
        skills,
        warnings: Array.isArray(data.warnings) ? data.warnings : [],
        errors: Array.isArray(data.errors) ? data.errors : [],
      });
    })
  );

  unsubscribers.push(
    session.on("skill.invoked", (evt: SkillInvokedEvent) => {
      if (handle.aborted) return;
      const data = evt.data;
      if (!data) return;
      sendNotification("session.skill_invoked", {
        request_id: requestId,
        session_id: session.sessionId,
        thread_id: threadId ?? null,
        run_id: runId ?? null,
        subagent_id: evt.agentId?.trim() || null,
        name: data.name,
        path: data.path ?? "",
        description: data.description ?? null,
        source: data.source ?? null,
        trigger: data.trigger ?? null,
        allowed_tools: Array.isArray(data.allowedTools) ? data.allowedTools : [],
        arguments: data.arguments ?? null,
      });
    })
  );

  unsubscribers.push(
    session.on("assistant.usage", (evt: AssistantUsageEvent) => {
      if (handle.aborted) return;
      const data = evt.data;
      if (!data) return;
      const subagentId = resolveSubagentId(
        evt.agentId,
        extractLegacyParentToolCallId(data)
      );
      const cost =
        typeof data.cost === "number" && Number.isFinite(data.cost) && data.cost >= 0
          ? data.cost
          : null;
      const nanoAiu =
        typeof data.copilotUsage?.totalNanoAiu === "number" &&
        Number.isFinite(data.copilotUsage.totalNanoAiu) &&
        data.copilotUsage.totalNanoAiu >= 0
          ? data.copilotUsage.totalNanoAiu
          : null;
      const isByok = typeof data.isByok === "boolean" ? data.isByok : isByokDefault;
      const durationMs =
        typeof data.duration === "number" &&
        Number.isFinite(data.duration) &&
        data.duration >= 0
          ? Math.round(data.duration)
          : null;

      sendNotification("session.usage", {
        request_id: requestId,
        session_id: session.sessionId,
        thread_id: threadId ?? null,
        run_id: runId ?? null,
        subagent_id: subagentId,
        model: data.model || model,
        model_display_name: data.modelDisplayName ?? null,
        is_byok: isByok,
        interaction_type: data.interactionType ?? null,
        initiator: data.initiator ?? null,
        input_tokens: clampNonNegativeInt(data.inputTokens),
        output_tokens: clampNonNegativeInt(data.outputTokens),
        cache_read_tokens: clampNonNegativeInt(data.cacheReadTokens),
        cache_write_tokens: clampNonNegativeInt(data.cacheWriteTokens),
        reasoning_tokens: clampNonNegativeInt(data.reasoningTokens),
        cost,
        nano_aiu: nanoAiu,
        ai_credits_status: data.aiCreditsStatus ?? null,
        duration_ms: durationMs,
        api_call_id: data.apiCallId ?? null,
      });
    })
  );

  unsubscribers.push(
    session.on("session.usage_info", (evt: UsageInfoEvent) => {
      if (handle.aborted) return;
      const data = evt.data;
      if (!data) return;
      const currentTokens = clampNonNegativeInt(data.currentTokens);
      const tokenLimit = clampNonNegativeInt(data.tokenLimit);
      if (tokenLimit <= 0 && currentTokens <= 0) return;

      sendNotification("session.usage_info", {
        request_id: requestId,
        session_id: session.sessionId,
        thread_id: threadId ?? null,
        run_id: runId ?? null,
        subagent_id: evt.agentId?.trim() || null,
        current_tokens: currentTokens,
        token_limit: tokenLimit,
        messages_length: clampNonNegativeInt(data.messagesLength),
        system_tokens: clampOptionalNonNegativeInt(data.systemTokens),
        conversation_tokens: clampOptionalNonNegativeInt(data.conversationTokens),
        tool_definitions_tokens: clampOptionalNonNegativeInt(data.toolDefinitionsTokens),
      });
    })
  );

  return {
    buildFinalResult(reply: AssistantMessageEvent | undefined): SessionSendResult {
      const replyMsgId =
        typeof reply?.data?.messageId === "string" ? reply.data.messageId : null;
      const replyContent =
        typeof reply?.data?.content === "string" ? reply.data.content : "";
      const replyReasoning =
        typeof reply?.data?.reasoningText === "string" ? reply.data.reasoningText : "";

      const replyNorm = normalizeMessageForDedupe(replyContent);
      const alreadyCommitted =
        currentStreamedText.trim().length === 0 &&
        (Boolean(replyMsgId && committedMessageIds.has(replyMsgId)) ||
          (replyNorm.length > 0 &&
            replyNorm === lastCommittedTextNorm &&
            !hadToolActivitySinceLastCommit));

      if (alreadyCommitted) {
        return {
          session_id: session.sessionId,
          content: "",
          reasoning_text: renderFullPendingReasoning() || null,
          already_committed: true,
          tool_executions: Array.from(toolExecutions.values()),
        };
      }

      const finalText =
        currentStreamedText.trim().length > replyContent.trim().length
          ? currentStreamedText
          : replyContent || currentStreamedText || "";
      const finalReasoning = renderFullPendingReasoning(replyReasoning);

      if (!currentStreamedText && finalText) {
        sendNotification("session.delta", {
          request_id: requestId,
          session_id: session.sessionId,
          thread_id: threadId ?? null,
          run_id: runId ?? null,
          delta: finalText,
        });
      }

      return {
        session_id: session.sessionId,
        content: finalText,
        reasoning_text: finalReasoning || null,
        already_committed: false,
        tool_executions: Array.from(toolExecutions.values()),
      };
    },
    unsubscribe(): void {
      for (const unsub of unsubscribers) {
        try {
          unsub();
        } catch {
          // ignore unsubscribe errors
        }
      }
    },
  };
}
