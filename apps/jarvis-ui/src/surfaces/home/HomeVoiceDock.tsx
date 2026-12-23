import React, { useMemo } from "react";
import { VoiceModeOverlay } from "../../components/VoiceModeOverlay";
import { activityActions, isActiveRunStatus, useActivityStore } from "../../state/activityStore";
import { chatActions, useChatStore } from "../../state/chatStore";
import { navigationActions } from "../../state/navigationStore";

interface HomeVoiceDockProps {
  active: boolean;
  onClose: () => void;
}

export const HomeVoiceDock: React.FC<HomeVoiceDockProps> = ({ active, onClose }) => {
  const { selectedThreadId, messages, streamingByThread, sendingThreadId } = useChatStore();
  const { approvals, runs } = useActivityStore();

  const activeRun = useMemo(
    () =>
      runs.find((r) => r.thread_id === selectedThreadId && isActiveRunStatus(r.status)) ?? null,
    [runs, selectedThreadId]
  );

  const pendingApproval = useMemo(
    () => approvals.find((a) => a.status === "pending") ?? null,
    [approvals]
  );

  const lastAssistant = useMemo(() => {
    const found = [...messages].reverse().find((m) => m.role === "assistant" && m.content.trim());
    return found ? { id: found.id, content: found.content } : null;
  }, [messages]);

  const streamingText = selectedThreadId ? streamingByThread[selectedThreadId] ?? null : null;
  const isBusy = Boolean(
    activeRun || (sendingThreadId && sendingThreadId === selectedThreadId)
  );

  if (!active) return null;

  return (
    <div className="sf-home-voice-dock">
      <div className="sf-home-voice-head">
        <span>Live Voice with Jarvis</span>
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

      {streamingText && (
        <div className="sf-home-voice-stream">{streamingText.slice(-320)}</div>
      )}

      <VoiceModeOverlay
        active={active}
        onClose={onClose}
        onSendMessage={async (text) => {
          let tid = selectedThreadId;
          if (!tid) {
            const created = await chatActions.newChat("jarvis");
            tid = created.id;
            navigationActions.openSurface("home");
          }
          await chatActions.sendMessage(tid, text, false);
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
