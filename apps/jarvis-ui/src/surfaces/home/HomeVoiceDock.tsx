import React, { useMemo, useState } from "react";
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

interface HomeVoiceDockProps {
  active: boolean;
  onClose: () => void;
}

export const HomeVoiceDock: React.FC<HomeVoiceDockProps> = ({ active, onClose }) => {
  const { selectedThreadId, messages, streamingByThread, sendingThreadId } = useChatStore();
  const { approvals, runs } = useActivityStore();
  const { missions } = useMissionsStore();
  const [briefingBusy, setBriefingBusy] = useState(false);
  const [voiceMode, setVoiceMode] = useState<VoiceInteractionMode>(() =>
    getVoiceInteractionModePreference()
  );

  const handleModeChange = (next: VoiceInteractionMode) => {
    setVoiceInteractionModePreference(next);
    setVoiceMode(next);
  };

  const activeRun = useMemo(
    () =>
      runs.find((r) => r.thread_id === selectedThreadId && isActiveRunStatus(r.status)) ?? null,
    [runs, selectedThreadId]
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

  const lastAssistant = useMemo(() => {
    const found = [...messages].reverse().find((m) => m.role === "assistant" && m.content.trim());
    return found ? { id: found.id, content: found.content } : null;
  }, [messages]);

  const lastUserPrompt = useMemo(() => {
    const found = [...messages].reverse().find((m) => m.role === "user" && m.content.trim());
    return found ? found.content.trim() : null;
  }, [messages]);

  const streamingText = selectedThreadId ? streamingByThread[selectedThreadId] ?? null : null;
  const isBusy = Boolean(
    activeRun || (sendingThreadId && sendingThreadId === selectedThreadId)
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
          {selectedThreadId && (
            <button
              type="button"
              className="btn-ghost btn-xs"
              onClick={() => {
                onClose();
                chatActions.selectThread(selectedThreadId, true);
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
        onClose={onClose}
        mode={voiceMode}
        onModeChange={handleModeChange}
        hideModeToggle
        onSendMessage={async (text) => {
          const state = chatStore.getState();
          let tid =
            state.mainStreamThreadId ??
            state.threads.find((t) => isMainStreamThread(t, state.mainStreamThreadId))?.id ??
            selectedThreadId;
          if (!tid) {
            const ensured = await chatActions.ensureMainStreamThread(false);
            tid = ensured?.id ?? (await chatActions.newChat("jarvis")).id;
            navigationActions.openSurface("home");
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
            coordinator_thread_id: selectedThreadId ?? undefined,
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
            await chatActions.cancelRun(activeRun.id, selectedThreadId ?? undefined);
          }
        }}
      />
    </div>
  );
};
