import React, { useEffect, useMemo, useRef, useState } from "react";
import { VoiceModeOverlay } from "../../components/VoiceModeOverlay";
import {
  fetchMissionVoiceBriefing,
  getVoiceInteractionModePreference,
  setVoiceInteractionModePreference,
  sharedSpeechController,
  type VoiceInteractionMode,
} from "../../lib/voice";
import { activityActions, isActiveRunStatus, useActivityStore } from "../../state/activityStore";
import {
  chatActions,
  chatStore,
  isMainStreamThread,
  useChatStore,
} from "../../state/chatStore";
import {
  isActiveMissionStatus,
  isAttentionMissionStatus,
  missionsActions,
  useMissionsStore,
} from "../../state/missionsStore";
import { navigationActions } from "../../state/navigationStore";
import type { ThreadRecord } from "../../types/jarvis";

export function resolveHomeVoiceThreadId(state: {
  mainStreamThreadId: string | null;
  selectedThreadId: string | null;
  threads?: ReadonlyArray<ThreadRecord>;
}): string | null {
  if (state.mainStreamThreadId) {
    return state.mainStreamThreadId;
  }
  const mainFromList = state.threads?.find((t) =>
    isMainStreamThread(t, state.mainStreamThreadId)
  )?.id;
  return mainFromList ?? state.selectedThreadId ?? null;
}

interface HomeVoiceDockProps {
  active: boolean;
  onClose: () => void;
}

export const HomeVoiceDock: React.FC<HomeVoiceDockProps> = ({ active, onClose }) => {
  const {
    threads,
    mainStreamThreadId,
    selectedThreadId,
    messages,
    streamingByThread,
    sendingThreadId,
  } = useChatStore();
  const { approvals, runs } = useActivityStore();
  const { missions } = useMissionsStore();
  const [briefingBusy, setBriefingBusy] = useState(false);
  const [voiceMode, setVoiceMode] = useState<VoiceInteractionMode>(() =>
    getVoiceInteractionModePreference()
  );
  const syncedThreadIdRef = useRef<string | null>(null);

  const handleModeChange = (next: VoiceInteractionMode) => {
    setVoiceInteractionModePreference(next);
    setVoiceMode(next);
  };

  const activeThreadId = useMemo(
    () =>
      resolveHomeVoiceThreadId({
        mainStreamThreadId,
        selectedThreadId,
        threads,
      }),
    [mainStreamThreadId, selectedThreadId, threads]
  );

  // Align chatStore's selected thread & loaded messages with activeThreadId whenever
  // HomeVoiceDock is active (without navigating away from Home) so messages, TTS flush,
  // and live MessagePosted events never suffer thread split-brain.
  useEffect(() => {
    if (!active) {
      syncedThreadIdRef.current = null;
      return;
    }
    if (activeThreadId) {
      if (selectedThreadId !== activeThreadId) {
        syncedThreadIdRef.current = activeThreadId;
        chatActions.selectThread(activeThreadId, false);
      } else if (syncedThreadIdRef.current !== activeThreadId) {
        syncedThreadIdRef.current = activeThreadId;
        void chatActions.refreshMessages(activeThreadId, false);
      }
      return;
    }

    let cancelled = false;
    void chatActions.ensureMainStreamThread(false).then((ensured) => {
      if (!cancelled && ensured?.id) {
        syncedThreadIdRef.current = ensured.id;
        chatActions.selectThread(ensured.id, false);
      }
    });
    return () => {
      cancelled = true;
    };
  }, [active, activeThreadId, selectedThreadId]);

  const activeRun = useMemo(
    () =>
      activeThreadId
        ? runs.find((r) => r.thread_id === activeThreadId && isActiveRunStatus(r.status)) ?? null
        : null,
    [runs, activeThreadId]
  );

  const pendingApproval = useMemo(
    () => approvals.find((a) => a.status === "pending") ?? null,
    [approvals]
  );

  const activeMissionCount = useMemo(
    () =>
      missions.filter(
        (m) => isActiveMissionStatus(m.status) || isAttentionMissionStatus(m.status)
      ).length,
    [missions]
  );

  const threadMessages = useMemo(
    () => (activeThreadId && selectedThreadId === activeThreadId ? messages : []),
    [activeThreadId, selectedThreadId, messages]
  );

  const lastAssistant = useMemo(() => {
    const found = [...threadMessages]
      .reverse()
      .find((m) => m.role === "assistant" && m.content.trim());
    return found ? { id: found.id, content: found.content } : null;
  }, [threadMessages]);

  const lastUserPrompt = useMemo(() => {
    const found = [...threadMessages]
      .reverse()
      .find((m) => m.role === "user" && m.content.trim());
    return found ? found.content.trim() : null;
  }, [threadMessages]);

  const streamingText = activeThreadId ? streamingByThread[activeThreadId] ?? null : null;
  const isBusy = Boolean(
    activeRun || (sendingThreadId && activeThreadId && sendingThreadId === activeThreadId)
  );

  const handleQuickBriefing = async () => {
    if (briefingBusy) return;
    setBriefingBusy(true);
    try {
      const briefing = await fetchMissionVoiceBriefing();
      sharedSpeechController.speakFull(briefing.spoken_summary, "voice-mode-overlay");
    } catch {
      // Errors are surfaced inside VoiceModeOverlay when triggered there
    } finally {
      setBriefingBusy(false);
    }
  };

  if (!active) return null;

  return (
    <div className="sf-home-voice-dock">
      <div className="sf-home-voice-head">
        <div className="sf-home-voice-head-title">
          <span>Live Voice with Jarvis</span>
          {activeMissionCount > 0 && (
            <span className="voice-mission-badge">
              {activeMissionCount} active {activeMissionCount === 1 ? "mission" : "missions"}
            </span>
          )}
        </div>
        <div className="sf-home-voice-head-actions">
          <div className="voice-mode-segmented" role="group" aria-label="Voice mode">
            <button
              type="button"
              className={`voice-mode-seg-btn ${voiceMode === "turn_based" ? "is-active" : ""}`}
              aria-pressed={voiceMode === "turn_based"}
              onClick={() => handleModeChange("turn_based")}
              title="Turn-based speech-to-text and text-to-speech"
            >
              Turn-Based
            </button>
            <button
              type="button"
              className={`voice-mode-seg-btn is-realtime ${voiceMode === "realtime" ? "is-active" : ""}`}
              aria-pressed={voiceMode === "realtime"}
              onClick={() => handleModeChange("realtime")}
              title="Full-duplex live audio over Mission Bridge (OpenAI Realtime / Gemini Live)"
            >
              <span className="voice-mode-live-dot" aria-hidden="true" />
              <span>Live Realtime</span>
            </button>
          </div>
          {voiceMode === "turn_based" && (
            <button
              type="button"
              className="btn-ghost btn-xs"
              disabled={briefingBusy}
              onClick={() => void handleQuickBriefing()}
              title="Speak current Mission & Approval status"
            >
              {briefingBusy ? "Briefing..." : "Mission Status"}
            </button>
          )}
          {activeThreadId && (
            <button
              type="button"
              className="btn-ghost btn-xs"
              onClick={() => {
                onClose();
                chatActions.selectThread(activeThreadId, true);
              }}
            >
              Continue in Chat →
            </button>
          )}
        </div>
      </div>

      {voiceMode === "turn_based" && streamingText && (
        <div className="sf-home-voice-stream">{streamingText.slice(-320)}</div>
      )}

      <VoiceModeOverlay
        active={active}
        threadId={activeThreadId ?? undefined}
        onClose={onClose}
        mode={voiceMode}
        onModeChange={handleModeChange}
        hideModeToggle
        onSendMessage={async (text) => {
          let tid = resolveHomeVoiceThreadId(chatStore.getState());
          if (!tid) {
            const ensured = await chatActions.ensureMainStreamThread(false);
            tid = ensured?.id ?? (await chatActions.newChat("jarvis")).id;
            navigationActions.openSurface("home");
          }
          if (chatStore.getState().selectedThreadId !== tid) {
            chatActions.selectThread(tid, false);
          }
          await chatActions.sendMessage(tid, text, false);
        }}
        onPromoteToMission={async (spokenGoal) => {
          const goal = spokenGoal?.trim() || lastUserPrompt;
          if (!goal) {
            throw new Error("Specify a goal after saying 'promote to mission'.");
          }
          await missionsActions.createMission({
            goal,
            mode: "single",
            source: "chat",
            coordinator_thread_id: activeThreadId ?? undefined,
            auto_start: true,
          });
        }}
        isBusy={isBusy}
        streamingText={streamingText}
        lastAssistantMessage={lastAssistant}
        pendingApproval={pendingApproval}
        onDecideApproval={async (approvalId, approved) => {
          await activityActions.decideApproval(approvalId, {
            approved,
            scope: "once",
            note: approved ? "Approved via Home Voice" : "Rejected via Home Voice",
          });
        }}
        onCancelRun={async () => {
          if (activeRun) {
            await chatActions.cancelRun(activeRun.id, activeThreadId ?? undefined);
          }
        }}
      />
    </div>
  );
};
