import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { ApprovalRecord } from "../types/jarvis";
import {
  AudioRecorderWithVad,
  BrowserSpeechFallback,
  DEFAULT_VOICE_STATUS,
  fetchMissionVoiceBriefing,
  fetchVoiceStatus,
  formatRealtimeProviderLabel,
  formatSttProviderLabel,
  formatTtsProviderLabel,
  getVoiceAnnounceMissionsEnabled,
  getVoiceInteractionModePreference,
  getVoiceNeuralVoicePreference,
  getVoiceTtsEnginePreference,
  invokeRealtimeVoiceTool,
  isSpeechSynthesisSupported,
  matchVoiceMission,
  parseApprovalVoiceCommand,
  parseMissionVoiceCommand,
  persistRealtimeTranscript,
  RealtimeSessionError,
  sanitizeMarkdownForSpeech,
  setVoiceAnnounceMissionsEnabled,
  setVoiceInteractionModePreference,
  setVoiceNeuralVoicePreference,
  setVoiceTtsEnginePreference,
  sharedSpeechController,
  transcribeAudioBlob,
  type VoiceInteractionMode,
  type VoiceModePhase,
  type VoiceStatusResponse,
  type VoiceTtsEngine,
} from "../lib/voice";
import {
  RealtimeVoiceClient,
  type RealtimeToolActivityStatus,
  type RealtimeTranscriptRole,
  type RealtimeVoiceState,
} from "../lib/realtimeVoice";
import "./Voice.css";

const VOICE_URI_STORAGE_KEY = "jarvis_voice_tts_uri";
const VOICE_AUTO_SEND_STORAGE_KEY = "jarvis_voice_mode_auto_send";
const VOICE_AUTO_SPEAK_STORAGE_KEY = "jarvis_voice_mode_auto_speak";
const VOICE_MODE_OWNER_ID = "voice-mode-overlay";
const WAVEFORM_BAR_COUNT = 16;
const EMPTY_BARS = new Array<number>(WAVEFORM_BAR_COUNT).fill(0);

function readStoredBool(key: string): boolean | null {
  try {
    const raw = window.localStorage?.getItem(key);
    if (raw === "true") return true;
    if (raw === "false") return false;
    return null;
  } catch {
    return null;
  }
}

function writeStoredValue(key: string, value: string): void {
  try {
    window.localStorage?.setItem(key, value);
  } catch {
    // ignore storage quota / privacy errors
  }
}

function readStoredString(key: string): string | null {
  try {
    const raw = window.localStorage?.getItem(key);
    return raw && raw.trim() ? raw.trim() : null;
  } catch {
    return null;
  }
}

function formatVoiceDisplayName(voice: SpeechSynthesisVoice): string {
  const cleanName = voice.name
    .replace(/^Microsoft\s+/i, "")
    .replace(/\s+Online\s+\(Natural\)/i, " (Natural)")
    .replace(/\s+-\s+English.*$/i, "")
    .trim();
  return `${cleanName} (${voice.lang})`;
}

// ---------------------------------------------------------------------------
// VoiceModeOverlay (Hands-free Live Voice Mode dock above the composer)
// ---------------------------------------------------------------------------

export interface VoiceThreadSwitchRefs {
  awaitingResponse: boolean;
  promptedApprovalId: string | null;
  waitingApprovalReply: boolean;
  wasBusy: boolean;
  spokenMessageIds: Set<string>;
}

/**
 * Resets transient turn-based voice state when the active conversation thread changes
 * so stale `awaitingResponse` flags never stick and existing messages in the newly opened
 * thread are never replayed aloud.
 */
export function applyVoiceThreadSwitchReset(
  refs: VoiceThreadSwitchRefs,
  options: {
    isBusy: boolean;
    lastAssistantMessageId?: string | null;
    stopSpeech?: () => void;
    resetSpeechStream?: () => void;
  }
): void {
  refs.awaitingResponse = false;
  refs.promptedApprovalId = null;
  refs.waitingApprovalReply = false;
  refs.wasBusy = options.isBusy;
  options.stopSpeech?.();
  options.resetSpeechStream?.();
  if (options.lastAssistantMessageId) {
    refs.spokenMessageIds.add(options.lastAssistantMessageId);
  }
}

/**
 * Dispatches a recognized voice transcript to the chat host while guarding against
 * `isBusy` blocks (whether signalled via a thrown Error or a `false` return value)
 * so `VoiceModeOverlay` never gets stuck in `"thinking"`.
 */
export async function dispatchVoiceTranscriptSend(
  text: string,
  send: (text: string) => Promise<void | boolean> | void | boolean,
  isBusy: boolean
): Promise<{ sent: boolean; error?: string }> {
  if (isBusy) {
    return {
      sent: false,
      error: "Jarvis is still responding to the previous turn.",
    };
  }
  try {
    const result = await send(text);
    if (result === false) {
      return {
        sent: false,
        error: "Jarvis is still responding to the previous turn.",
      };
    }
    return { sent: true };
  } catch (err) {
    return {
      sent: false,
      error: err instanceof Error ? err.message : "Failed to send message.",
    };
  }
}

export interface VoiceModeOverlayProps {
  /** Whether Live Voice Mode is currently open and active. */
  active: boolean;
  /** Target conversation thread ID for realtime voice context injection & transcript persistence. */
  threadId?: string | null;
  /** Called when the user exits Live Voice Mode. */
  onClose: () => void;
  /** Called to submit a spoken prompt to Jarvis. Return `false` or throw when blocked. */
  onSendMessage: (text: string) => Promise<void | boolean> | void | boolean;
  /** Called when Auto-send is OFF so transcript is placed into the composer draft. */
  onInsertDraft?: (text: string) => void;
  /** True while Jarvis is actively processing/streaming a run. */
  isBusy: boolean;
  /** Live streaming markdown text of the active assistant turn. */
  streamingText?: string | null;
  /** Most recent completed assistant message for non-streaming/final flush TTS. */
  lastAssistantMessage?: { id: string; content: string } | null;
  /** Pending tool approval requiring spoken confirmation while in Voice Mode. */
  pendingApproval?: ApprovalRecord | null;
  /** Called when the user says "approve"/"yes"/"go ahead" or "reject"/"no"/"cancel". */
  onDecideApproval?: (approvalId: string, approved: boolean) => Promise<void> | void;
  /** Optional callback to cancel the active run if user interrupts. */
  onCancelRun?: () => Promise<void> | void;
  /** Optional callback invoked when user says "promote to mission [goal]" hands-free. */
  onPromoteToMission?: (goal?: string) => Promise<void> | void;
  /** Optional pre-fetched voice backend status. Fetched automatically if omitted. */
  voiceStatus?: VoiceStatusResponse | null;
  /** Optional controlled voice interaction mode ("turn_based" | "realtime"). */
  mode?: VoiceInteractionMode;
  /** Called when the user (or automatic 503 fallback) changes voice interaction mode. */
  onModeChange?: (mode: VoiceInteractionMode) => void;
  /** Hide the inner mode toggle when a host dock (e.g. HomeVoiceDock) renders it in its header. */
  hideModeToggle?: boolean;
  /** Optional BCP-47 language hint (e.g. "en-US"). */
  language?: string;
  className?: string;
}

export const VoiceModeOverlay: React.FC<VoiceModeOverlayProps> = ({
  active,
  threadId,
  onClose,
  onSendMessage,
  onInsertDraft,
  isBusy,
  streamingText,
  lastAssistantMessage,
  pendingApproval,
  onDecideApproval,
  onCancelRun,
  onPromoteToMission,
  voiceStatus: externalStatus,
  mode: controlledMode,
  onModeChange,
  hideModeToggle = false,
  language,
  className = "",
}) => {
  const [status, setStatus] = useState<VoiceStatusResponse>(
    externalStatus ?? DEFAULT_VOICE_STATUS
  );
  const [phase, setPhase] = useState<VoiceModePhase>("idle");
  const [bars, setBars] = useState<number[]>(EMPTY_BARS);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [liveTranscript, setLiveTranscript] = useState<string>("");
  const [statusNote, setStatusNote] = useState<string | null>(null);
  const [isMicActive, setIsMicActive] = useState(false);
  const [isSpeaking, setIsSpeaking] = useState(false);
  const [briefingLoading, setBriefingLoading] = useState(false);

  const [autoSend, setAutoSend] = useState<boolean>(
    () => readStoredBool(VOICE_AUTO_SEND_STORAGE_KEY) ?? true
  );
  const [autoSpeak, setAutoSpeak] = useState<boolean>(
    () => readStoredBool(VOICE_AUTO_SPEAK_STORAGE_KEY) ?? true
  );
  const [ttsEngine, setTtsEngine] = useState<VoiceTtsEngine>(() =>
    getVoiceTtsEnginePreference()
  );
  const [neuralVoice, setNeuralVoice] = useState<string>(() =>
    getVoiceNeuralVoicePreference()
  );
  const [announceMissions, setAnnounceMissions] = useState<boolean>(() =>
    getVoiceAnnounceMissionsEnabled()
  );
  const [voices, setVoices] = useState<SpeechSynthesisVoice[]>([]);
  const [selectedVoiceURI, setSelectedVoiceURI] = useState<string>(
    () => readStoredString(VOICE_URI_STORAGE_KEY) ?? ""
  );

  // Live Full-Duplex Realtime mode state
  const [internalMode, setInternalMode] = useState<VoiceInteractionMode>(() =>
    getVoiceInteractionModePreference()
  );
  const effectiveMode: VoiceInteractionMode = controlledMode ?? internalMode;
  const [rtState, setRtState] = useState<RealtimeVoiceState>("disconnected");
  const [rtProvider, setRtProvider] = useState<string | null>(null);
  const [rtTranscript, setRtTranscript] = useState<{
    role: RealtimeTranscriptRole;
    text: string;
    final: boolean;
  } | null>(null);
  const [rtToolActivity, setRtToolActivity] = useState<{
    toolName: string;
    status: RealtimeToolActivityStatus;
    summary?: string;
  } | null>(null);
  const [fallbackBanner, setFallbackBanner] = useState<string | null>(null);

  // Refs for fresh state inside async audio callbacks
  const activeRef = useRef(active);
  const threadIdRef = useRef<string | null>(threadId ?? null);
  const effectiveModeRef = useRef<VoiceInteractionMode>(effectiveMode);
  const neuralVoiceRef = useRef(neuralVoice);
  const autoSendRef = useRef(autoSend);
  const autoSpeakRef = useRef(autoSpeak);
  const statusRef = useRef(status);
  const isBusyRef = useRef(isBusy);
  const pendingApprovalRef = useRef(pendingApproval ?? null);
  const languageRef = useRef(language);
  const onSendMessageRef = useRef(onSendMessage);
  const onInsertDraftRef = useRef(onInsertDraft);
  const onDecideApprovalRef = useRef(onDecideApproval);
  const onPromoteToMissionRef = useRef(onPromoteToMission);
  const onModeChangeRef = useRef(onModeChange);

  const recorderRef = useRef<AudioRecorderWithVad | null>(null);
  const bargeInMonitorRef = useRef<AudioRecorderWithVad | null>(null);
  const browserFallbackRef = useRef<BrowserSpeechFallback | null>(null);
  const rtClientRef = useRef<RealtimeVoiceClient | null>(null);
  const rtToolClearTimerRef = useRef<number | null>(null);
  const resumeTimerRef = useRef<number | null>(null);
  const holdStartedAtRef = useRef<number | null>(null);
  const suppressNextClickRef = useRef(false);
  const statusLoadedRef = useRef<boolean>(Boolean(externalStatus));
  const statusPromiseRef = useRef<Promise<VoiceStatusResponse> | null>(null);
  const transcribingRef = useRef(false);
  const wasBusyRef = useRef(false);
  const awaitingResponseRef = useRef(false);
  const spokenMessageIdsRef = useRef<Set<string>>(new Set());
  const promptedApprovalIdRef = useRef<string | null>(null);
  const waitingApprovalReplyRef = useRef(false);

  activeRef.current = active;
  threadIdRef.current = threadId ?? null;
  effectiveModeRef.current = effectiveMode;
  neuralVoiceRef.current = neuralVoice;
  autoSendRef.current = autoSend;
  autoSpeakRef.current = autoSpeak;
  statusRef.current = status;
  isBusyRef.current = isBusy;
  pendingApprovalRef.current = pendingApproval ?? null;
  languageRef.current = language;
  onSendMessageRef.current = onSendMessage;
  onInsertDraftRef.current = onInsertDraft;
  onDecideApprovalRef.current = onDecideApproval;
  onPromoteToMissionRef.current = onPromoteToMission;
  onModeChangeRef.current = onModeChange;

  const setVoiceMode = useCallback(
    (next: VoiceInteractionMode) => {
      setVoiceInteractionModePreference(next);
      if (controlledMode === undefined) {
        setInternalMode(next);
      }
      onModeChangeRef.current?.(next);
    },
    [controlledMode]
  );

  const clearRtToolTimer = useCallback(() => {
    if (rtToolClearTimerRef.current !== null) {
      window.clearTimeout(rtToolClearTimerRef.current);
      rtToolClearTimerRef.current = null;
    }
  }, []);

  const disconnectRealtime = useCallback(() => {
    clearRtToolTimer();
    if (rtClientRef.current) {
      rtClientRef.current.disconnect();
      rtClientRef.current = null;
    }
    setRtState("disconnected");
    setRtProvider(null);
    setRtToolActivity(null);
    setBars(EMPTY_BARS);
  }, [clearRtToolTimer]);

  const ttsSupported = useMemo(
    () => sharedSpeechController.isSupported() || isSpeechSynthesisSupported(),
    []
  );

  // Sync external status or fetch `/api/voice/status` when Voice Mode activates
  const ensureVoiceStatus = useCallback(async (): Promise<VoiceStatusResponse> => {
    if (statusLoadedRef.current) {
      return statusRef.current;
    }
    if (!statusPromiseRef.current) {
      statusPromiseRef.current = fetchVoiceStatus()
        .then((res) => {
          statusLoadedRef.current = true;
          statusRef.current = res;
          setStatus(res);
          return res;
        })
        .catch(() => {
          statusLoadedRef.current = true;
          statusRef.current = DEFAULT_VOICE_STATUS;
          setStatus(DEFAULT_VOICE_STATUS);
          return DEFAULT_VOICE_STATUS;
        })
        .finally(() => {
          statusPromiseRef.current = null;
        });
    }
    return statusPromiseRef.current;
  }, []);

  useEffect(() => {
    if (externalStatus) {
      statusLoadedRef.current = true;
      statusRef.current = externalStatus;
      setStatus(externalStatus);
      sharedSpeechController.setNeuralAvailable(Boolean(externalStatus.tts_available));
      return;
    }
    if (!active) return;
    void ensureVoiceStatus().then((res) => {
      sharedSpeechController.setNeuralAvailable(Boolean(res.tts_available));
    });
  }, [active, externalStatus, ensureVoiceStatus]);

  useEffect(() => {
    sharedSpeechController.setEngine(ttsEngine);
  }, [ttsEngine]);

  useEffect(() => {
    sharedSpeechController.setNeuralVoice(neuralVoice);
  }, [neuralVoice]);

  // Subscribe to TTS voices and speech speaking state
  useEffect(() => {
    if (!ttsSupported) return;
    if (selectedVoiceURI) {
      sharedSpeechController.setVoiceURI(selectedVoiceURI);
    }

    const unsubVoices = sharedSpeechController.subscribeVoices((list) => {
      setVoices(list);
      if (!selectedVoiceURI && list.length > 0) {
        const best = sharedSpeechController.resolveVoice();
        if (best) {
          setSelectedVoiceURI(best.voiceURI);
          sharedSpeechController.setVoiceURI(best.voiceURI);
        }
      }
    });

    const unsubState = sharedSpeechController.onStateChange((speaking, ownerId) => {
      const ownedHere = speaking && ownerId === VOICE_MODE_OWNER_ID;
      setIsSpeaking(ownedHere);
    });

    return () => {
      unsubVoices();
      unsubState();
    };
  }, [ttsSupported, selectedVoiceURI]);

  const clearResumeTimer = useCallback(() => {
    if (resumeTimerRef.current !== null) {
      window.clearTimeout(resumeTimerRef.current);
      resumeTimerRef.current = null;
    }
  }, []);

  const stopBargeInMonitor = useCallback(() => {
    if (bargeInMonitorRef.current) {
      bargeInMonitorRef.current.cancel();
      bargeInMonitorRef.current = null;
    }
  }, []);

  const stopAllCapture = useCallback(() => {
    clearResumeTimer();
    stopBargeInMonitor();
    if (recorderRef.current) {
      recorderRef.current.cancel();
      recorderRef.current = null;
    }
    if (browserFallbackRef.current) {
      browserFallbackRef.current.abort();
      browserFallbackRef.current = null;
    }
    setIsMicActive(false);
    setBars(EMPTY_BARS);
  }, [clearResumeTimer, stopBargeInMonitor]);

  // Forward reference so startListening and handleTranscript can coordinate cleanly
  const startListeningRef = useRef<() => Promise<void>>(async () => undefined);

  const scheduleResumeListening = useCallback(
    (delayMs = 360) => {
      clearResumeTimer();
      resumeTimerRef.current = window.setTimeout(() => {
        resumeTimerRef.current = null;
        if (!activeRef.current || effectiveModeRef.current === "realtime") return;
        if (isBusyRef.current && !pendingApprovalRef.current) return;
        if (sharedSpeechController.isSpeaking()) return;
        if (transcribingRef.current) return;
        if (pendingApprovalRef.current || autoSendRef.current) {
          void startListeningRef.current();
        } else {
          setPhase("idle");
        }
      }, delayMs);
    },
    [clearResumeTimer]
  );

  const connectRealtimeSession = useCallback(async () => {
    if (!activeRef.current || effectiveModeRef.current !== "realtime") return;

    stopAllCapture();
    if (sharedSpeechController.getActiveOwnerId() === VOICE_MODE_OWNER_ID) {
      sharedSpeechController.stop();
    }
    disconnectRealtime();
    setErrorMsg(null);
    setFallbackBanner(null);
    setRtTranscript(null);

    const client = new RealtimeVoiceClient({
      barCount: WAVEFORM_BAR_COUNT,
      onStateChange: (nextState) => {
        if (rtClientRef.current !== client) return;
        setRtState(nextState);
      },
      onTranscript: (role, text, isFinal) => {
        if (rtClientRef.current !== client) return;
        const clean = text.trim();
        if (clean) {
          setRtTranscript({ role, text: clean, final: isFinal });
          const tid = threadIdRef.current;
          if (isFinal && tid) {
            void persistRealtimeTranscript(tid, role, clean, {
              provider: client.getSession()?.provider,
            }).catch(() => {
              // Best-effort persistence: never crash or disrupt live audio.
            });
          }
        }
      },
      onToolActivity: (toolName, toolStatus, summary) => {
        if (rtClientRef.current !== client) return;
        clearRtToolTimer();
        setRtToolActivity({ toolName, status: toolStatus, summary });
        if (toolStatus !== "running") {
          rtToolClearTimerRef.current = window.setTimeout(() => {
            rtToolClearTimerRef.current = null;
            setRtToolActivity((prev) =>
              prev && prev.toolName === toolName && prev.status === toolStatus ? null : prev
            );
          }, 4500);
        }
      },
      onAudioLevel: (nextBars) => {
        if (rtClientRef.current !== client) return;
        setBars(nextBars);
      },
      onError: (msg) => {
        if (rtClientRef.current !== client) return;
        setErrorMsg(msg);
      },
    });

    rtClientRef.current = client;

    try {
      const session = await client.connect({
        provider: "auto",
        voice: neuralVoiceRef.current,
        thread_id: threadIdRef.current ?? undefined,
      });
      if (rtClientRef.current !== client) {
        client.disconnect();
        return;
      }
      setRtProvider(session.provider);
    } catch (err) {
      if (rtClientRef.current !== client) return;

      if (err instanceof RealtimeSessionError && (err.status === 503 || err.fallback === "turn_based")) {
        client.disconnect();
        rtClientRef.current = null;
        setRtState("disconnected");
        setRtProvider(null);
        setErrorMsg(null);
        setFallbackBanner(
          "Live Realtime requires an OpenAI or Gemini API key (Settings → Voice or Settings → Secrets). Switched back to Turn-Based Voice."
        );
        setVoiceMode("turn_based");
        return;
      }

      const msg =
        err instanceof Error ? err.message : "Failed to connect Live Realtime voice session.";
      setErrorMsg(msg);
    }
  }, [clearRtToolTimer, disconnectRealtime, setVoiceMode, stopAllCapture]);

  const handleRealtimeInterrupt = useCallback(() => {
    rtClientRef.current?.interrupt();
  }, []);

  const handleRealtimeBriefing = useCallback(() => {
    const sent = rtClientRef.current?.sendTextMessage(
      "Give me a concise spoken briefing of my active missions and pending approvals."
    );
    if (!sent) {
      void speakMissionBriefingRef.current(false);
    }
  }, []);

  const handleSelectVoiceMode = useCallback(
    (next: VoiceInteractionMode) => {
      if (next === effectiveModeRef.current) return;
      if (next === "realtime") {
        setFallbackBanner(null);
      }
      setErrorMsg(null);
      setVoiceMode(next);
    },
    [setVoiceMode]
  );

  const speakMissionBriefingRef = useRef<(resumeAfter?: boolean) => Promise<void>>(
    async () => undefined
  );

  const speakMissionBriefing = useCallback(
    async (resumeAfter = false) => {
      if (briefingLoading) return;
      setBriefingLoading(true);
      setErrorMsg(null);
      try {
        const briefing = await fetchMissionVoiceBriefing();
        setStatusNote(briefing.spoken_summary);
        if (ttsSupported) {
          const started = sharedSpeechController.speakFull(
            briefing.spoken_summary,
            VOICE_MODE_OWNER_ID
          );
          if (!started && resumeAfter && activeRef.current && autoSendRef.current) {
            scheduleResumeListening(380);
          }
        } else if (resumeAfter && activeRef.current && autoSendRef.current) {
          scheduleResumeListening(380);
        }
      } catch (err) {
        setErrorMsg(
          err instanceof Error ? err.message : "Failed to fetch spoken mission briefing."
        );
        if (resumeAfter && activeRef.current && autoSendRef.current) {
          scheduleResumeListening(420);
        }
      } finally {
        setBriefingLoading(false);
      }
    },
    [briefingLoading, scheduleResumeListening, ttsSupported]
  );

  speakMissionBriefingRef.current = speakMissionBriefing;

  const handleRecognizedTranscript = useCallback(
    async (rawText: string) => {
      const text = rawText.trim();
      if (!text) {
        if (activeRef.current && (pendingApprovalRef.current || autoSendRef.current)) {
          scheduleResumeListening(300);
        } else {
          setPhase("idle");
        }
        return;
      }

      setLiveTranscript(text);
      setErrorMsg(null);

      // 1. Spoken approval decision takes priority when an approval is pending
      const approval = pendingApprovalRef.current;
      if (approval && onDecideApprovalRef.current) {
        const decision = parseApprovalVoiceCommand(text);
        if (decision === "approve" || decision === "reject") {
          const approved = decision === "approve";
          waitingApprovalReplyRef.current = false;
          setStatusNote(approved ? "Approved by voice." : "Rejected by voice.");
          setPhase("thinking");
          try {
            await onDecideApprovalRef.current(approval.id, approved);
            if (autoSpeakRef.current && sharedSpeechController.isSupported()) {
              sharedSpeechController.speakFull(
                approved ? "Approved." : "Rejected.",
                VOICE_MODE_OWNER_ID
              );
            }
          } catch (err) {
            const msg = err instanceof Error ? err.message : "Failed to submit approval decision.";
            setErrorMsg(msg);
          }
          return;
        }

        setStatusNote(`Heard "${text}". Say "approve" or "reject".`);
        scheduleResumeListening(350);
        return;
      }

      // 2. Hands-free Mission voice commands (status briefing, cancel/resume/promote mission)
      const missionCmd = parseMissionVoiceCommand(text);
      if (missionCmd && missionCmd.kind === "briefing") {
        await speakMissionBriefing(true);
        return;
      }

      if (missionCmd && (missionCmd.kind === "cancel_mission" || missionCmd.kind === "resume_mission")) {
        setPhase("thinking");
        try {
          const listed = await invokeRealtimeVoiceTool("list_missions", {
            include_terminal: false,
            limit: 15,
          });
          const missionsList = Array.isArray(
            (listed.result as { missions?: unknown[] } | undefined)?.missions
          )
            ? ((listed.result as { missions: Array<{ id: string; title: string; status: string }> })
                .missions)
            : [];

          const trimmedQuery = missionCmd.query?.trim() ?? "";
          const candidates =
            missionCmd.kind === "resume_mission"
              ? missionsList.filter(
                  (m) =>
                    m.status === "interrupted" ||
                    m.status === "paused_budget" ||
                    m.status === "queued"
                )
              : missionsList;

          const matched = matchVoiceMission(candidates, trimmedQuery);

          if (!matched) {
            const msg = trimmedQuery
              ? missionCmd.kind === "resume_mission"
                ? `No paused or interrupted mission matched "${trimmedQuery}".`
                : `No active mission matched "${trimmedQuery}".`
              : missionCmd.kind === "resume_mission"
                ? "There are no paused or interrupted missions to resume."
                : "There are no active missions to stop.";
            setStatusNote(msg);
            if (autoSpeakRef.current && sharedSpeechController.isSupported()) {
              sharedSpeechController.speakFull(msg, VOICE_MODE_OWNER_ID);
            } else {
              scheduleResumeListening(380);
            }
            return;
          }

          const res = await invokeRealtimeVoiceTool(missionCmd.kind, {
            mission_id: matched.id,
          });
          const reply =
            res.spoken_summary ||
            res.error ||
            (res.ok ? `Updated mission ${matched.title}.` : "Mission command failed.");
          setStatusNote(reply);
          if (!res.ok && res.error) {
            setErrorMsg(res.error);
          }
          if (autoSpeakRef.current && sharedSpeechController.isSupported()) {
            sharedSpeechController.speakFull(reply, VOICE_MODE_OWNER_ID);
          } else {
            scheduleResumeListening(380);
          }
        } catch (err) {
          const msg = err instanceof Error ? err.message : "Failed to execute mission voice command.";
          setErrorMsg(msg);
          setPhase("idle");
        }
        return;
      }

      if (missionCmd && missionCmd.kind === "promote_mission") {
        if (onPromoteToMissionRef.current) {
          setPhase("thinking");
          try {
            await onPromoteToMissionRef.current(missionCmd.goal);
            const msg = missionCmd.goal
              ? `Promoted to mission: ${missionCmd.goal}.`
              : "Promoted to a tracked mission.";
            setStatusNote(msg);
            if (autoSpeakRef.current && sharedSpeechController.isSupported()) {
              sharedSpeechController.speakFull(msg, VOICE_MODE_OWNER_ID);
            } else {
              scheduleResumeListening(380);
            }
          } catch (err) {
            setErrorMsg(err instanceof Error ? err.message : "Failed to promote to mission.");
            setPhase("idle");
          }
          return;
        }
        if (missionCmd.goal) {
          setPhase("thinking");
          try {
            const res = await invokeRealtimeVoiceTool("create_mission", {
              goal: missionCmd.goal,
            });
            const reply =
              res.spoken_summary ||
              res.error ||
              (res.ok ? "Mission created." : "Failed to create mission.");
            setStatusNote(reply);
            if (!res.ok && res.error) {
              setErrorMsg(res.error);
            }
            if (autoSpeakRef.current && sharedSpeechController.isSupported()) {
              sharedSpeechController.speakFull(reply, VOICE_MODE_OWNER_ID);
            } else {
              scheduleResumeListening(380);
            }
          } catch (err) {
            setErrorMsg(err instanceof Error ? err.message : "Failed to create mission.");
            setPhase("idle");
          }
          return;
        }
      }

      // 3. Normal conversation turn
      if (autoSendRef.current || !onInsertDraftRef.current) {
        setStatusNote(null);
        awaitingResponseRef.current = true;
        setPhase("thinking");
        try {
          await onSendMessageRef.current(text);
        } catch (err) {
          awaitingResponseRef.current = false;
          setPhase("idle");
          setErrorMsg(err instanceof Error ? err.message : "Failed to send message.");
        }
      } else {
        onInsertDraftRef.current(text);
        setStatusNote("Inserted transcript into draft.");
        setPhase("idle");
      }
    },
    [scheduleResumeListening, speakMissionBriefing]
  );

  const finalizeBackendRecording = useCallback(async () => {
    const recorder = recorderRef.current;
    if (!recorder || transcribingRef.current) return;
    recorderRef.current = null;
    setIsMicActive(false);

    transcribingRef.current = true;
    setPhase("transcribing");
    setBars(EMPTY_BARS);

    try {
      const blob = await recorder.stop();
      if (!activeRef.current) return;
      if (!blob || blob.size < 200) {
        setPhase(pendingApprovalRef.current ? "waiting_approval" : "idle");
        if (pendingApprovalRef.current || autoSendRef.current) {
          scheduleResumeListening(350);
        }
        return;
      }

      const result = await transcribeAudioBlob(blob, languageRef.current);
      if (!activeRef.current) return;
      transcribingRef.current = false;
      await handleRecognizedTranscript(result.text);
    } catch (err) {
      transcribingRef.current = false;
      const msg = err instanceof Error ? err.message : "Voice transcription failed.";
      setErrorMsg(msg);
      setPhase(pendingApprovalRef.current ? "waiting_approval" : "idle");
    } finally {
      transcribingRef.current = false;
    }
  }, [handleRecognizedTranscript, scheduleResumeListening]);

  const startListening = useCallback(async () => {
    if (!activeRef.current) return;
    if (transcribingRef.current) return;

    // Stop TTS cleanly on start (barge-in)
    if (sharedSpeechController.isSpeaking()) {
      sharedSpeechController.stop();
    }
    stopAllCapture();
    setErrorMsg(null);
    setLiveTranscript("");

    const currentStatus = await ensureVoiceStatus();
    if (!activeRef.current) return;
    const targetPhase: VoiceModePhase = pendingApprovalRef.current
      ? "waiting_approval"
      : "listening";

    if (currentStatus.stt_available) {
      const useVadAutoStop = Boolean(pendingApprovalRef.current) || autoSendRef.current;
      const recorder = new AudioRecorderWithVad({
        silenceTimeoutMs: currentStatus.silence_timeout_ms || 1400,
        barCount: WAVEFORM_BAR_COUNT,
        onLevels: (nextBars) => {
          setBars(nextBars);
        },
        onSilenceDetected: () => {
          if (useVadAutoStop && activeRef.current) {
            void finalizeBackendRecording();
          }
        },
        onError: (msg) => {
          setErrorMsg(msg);
          setIsMicActive(false);
          setPhase("idle");
        },
      });

      recorderRef.current = recorder;
      try {
        await recorder.start();
        if (!activeRef.current) {
          recorder.cancel();
          return;
        }
        setIsMicActive(true);
        setPhase(targetPhase);
      } catch {
        recorderRef.current = null;
        setIsMicActive(false);
        setPhase("idle");
      }
      return;
    }

    // Fallback: Browser SpeechRecognition (+ optional monitor-only AudioContext for waveform)
    if (!BrowserSpeechFallback.isSupported()) {
      setErrorMsg(
        "No backend STT provider is available and browser SpeechRecognition is unsupported here. Configure Azure OpenAI, Gemini, OpenAI, Custom API, or Local Whisper in Settings -> Voice."
      );
      setPhase("idle");
      return;
    }

    // Start monitor-only waveform visualizer if mic is accessible (best effort)
    const visualMonitor = new AudioRecorderWithVad({
      recordAudio: false,
      barCount: WAVEFORM_BAR_COUNT,
      onLevels: (nextBars) => setBars(nextBars),
    });
    recorderRef.current = visualMonitor;
    void visualMonitor.start().catch(() => {
      if (recorderRef.current === visualMonitor) {
        recorderRef.current = null;
      }
    });

    const fallback = new BrowserSpeechFallback();
    browserFallbackRef.current = fallback;
    const started = fallback.start({
      lang: languageRef.current,
      continuous: false,
      interimResults: true,
      onInterim: (preview) => {
        setLiveTranscript(preview);
      },
      onFinal: (finalText) => {
        if (recorderRef.current === visualMonitor) {
          visualMonitor.cancel();
          recorderRef.current = null;
        }
        setIsMicActive(false);
        setBars(EMPTY_BARS);
        void handleRecognizedTranscript(finalText);
      },
      onError: (msg, code) => {
        if (recorderRef.current === visualMonitor) {
          visualMonitor.cancel();
          recorderRef.current = null;
        }
        setIsMicActive(false);
        setBars(EMPTY_BARS);
        if (code === "no-speech" && activeRef.current && autoSendRef.current) {
          scheduleResumeListening(400);
          return;
        }
        setErrorMsg(msg);
        setPhase("idle");
      },
      onEnd: () => {
        if (browserFallbackRef.current === fallback) {
          browserFallbackRef.current = null;
        }
        if (recorderRef.current === visualMonitor) {
          visualMonitor.cancel();
          recorderRef.current = null;
        }
        setIsMicActive(false);
        setBars(EMPTY_BARS);
      },
    });

    if (started) {
      setIsMicActive(true);
      setPhase(targetPhase);
    } else {
      visualMonitor.cancel();
      recorderRef.current = null;
      browserFallbackRef.current = null;
      setIsMicActive(false);
      setPhase("idle");
    }
  }, [
    ensureVoiceStatus,
    finalizeBackendRecording,
    handleRecognizedTranscript,
    scheduleResumeListening,
    stopAllCapture,
  ]);

  startListeningRef.current = startListening;

  // Interrupt / barge-in handler
  const handleInterruptSpeaking = useCallback(() => {
    stopBargeInMonitor();
    sharedSpeechController.stop();
    setIsSpeaking(false);
    if (activeRef.current && !isBusyRef.current) {
      void startListeningRef.current();
    } else {
      setPhase(isBusyRef.current ? "thinking" : "idle");
    }
  }, [stopBargeInMonitor]);

  // Monitor-only barge-in while TTS is speaking ("tap or speak to interrupt")
  useEffect(() => {
    if (!active || effectiveMode === "realtime" || !isSpeaking) {
      stopBargeInMonitor();
      return;
    }

    setPhase(pendingApproval ? "waiting_approval" : "speaking");

    // High threshold + sustained speech duration prevents speaker echo from self-interrupting
    const monitor = new AudioRecorderWithVad({
      recordAudio: false,
      speechThreshold: 0.13,
      minSpeechDurationMs: 320,
      barCount: WAVEFORM_BAR_COUNT,
      onLevels: (nextBars) => {
        setBars(nextBars);
      },
      onSpeechStart: () => {
        if (activeRef.current && sharedSpeechController.getActiveOwnerId() === VOICE_MODE_OWNER_ID) {
          handleInterruptSpeaking();
        }
      },
    });
    bargeInMonitorRef.current = monitor;
    void monitor.start().catch(() => {
      if (bargeInMonitorRef.current === monitor) {
        bargeInMonitorRef.current = null;
      }
    });

    return () => {
      if (bargeInMonitorRef.current === monitor) {
        monitor.cancel();
        bargeInMonitorRef.current = null;
      }
    };
  }, [active, effectiveMode, isSpeaking, pendingApproval, handleInterruptSpeaking, stopBargeInMonitor]);

  // When TTS finishes speaking naturally, resume listening if hands-free or awaiting approval
  const prevSpeakingRef = useRef(false);
  useEffect(() => {
    const wasSpeaking = prevSpeakingRef.current;
    prevSpeakingRef.current = isSpeaking;

    if (!active || effectiveMode === "realtime") return;
    if (wasSpeaking && !isSpeaking) {
      setBars(EMPTY_BARS);
      if (waitingApprovalReplyRef.current && pendingApproval) {
        scheduleResumeListening(260);
      } else if (!isBusy && autoSend) {
        scheduleResumeListening(380);
      } else if (!isBusy) {
        setPhase("idle");
      }
    }
  }, [active, effectiveMode, isSpeaking, isBusy, autoSend, pendingApproval, scheduleResumeListening]);

  // Activate / Deactivate Voice Mode & Turn-Based <-> Live Realtime lifecycle
  useEffect(() => {
    if (!active) {
      disconnectRealtime();
      stopAllCapture();
      if (sharedSpeechController.getActiveOwnerId() === VOICE_MODE_OWNER_ID) {
        sharedSpeechController.stop();
      }
      setPhase("idle");
      setErrorMsg(null);
      setFallbackBanner(null);
      setStatusNote(null);
      setLiveTranscript("");
      setRtTranscript(null);
      awaitingResponseRef.current = false;
      promptedApprovalIdRef.current = null;
      waitingApprovalReplyRef.current = false;
      return;
    }

    if (effectiveMode === "realtime") {
      stopAllCapture();
      if (sharedSpeechController.getActiveOwnerId() === VOICE_MODE_OWNER_ID) {
        sharedSpeechController.stop();
      }
      void connectRealtimeSession();
      return () => {
        disconnectRealtime();
      };
    }

    // Turn-Based mode
    disconnectRealtime();

    // Mark the current lastAssistantMessage as already seen so we don't replay old history
    if (lastAssistantMessage?.id) {
      spokenMessageIdsRef.current.add(lastAssistantMessage.id);
    }

    if (pendingApproval) {
      setPhase("waiting_approval");
    } else if (isBusy) {
      setPhase("thinking");
    } else {
      void startListening();
    }

    return () => {
      stopAllCapture();
      if (sharedSpeechController.getActiveOwnerId() === VOICE_MODE_OWNER_ID) {
        sharedSpeechController.stop();
      }
    };
    // Intentionally scoped to `active` & `effectiveMode` transitions so toggling settings doesn't tear down Voice Mode
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [active, effectiveMode]);

  // Spoken approval prompt when `pendingApproval` appears during active Turn-Based Voice Mode
  useEffect(() => {
    if (!active || effectiveMode === "realtime") return;

    if (!pendingApproval) {
      promptedApprovalIdRef.current = null;
      waitingApprovalReplyRef.current = false;
      return;
    }

    if (promptedApprovalIdRef.current === pendingApproval.id) {
      return;
    }

    promptedApprovalIdRef.current = pendingApproval.id;
    waitingApprovalReplyRef.current = true;
    stopAllCapture();
    setPhase("waiting_approval");
    setStatusNote(null);

    const rawReason = pendingApproval.reason?.trim() || `run ${pendingApproval.tool_name}`;
    const cleanReason = sanitizeMarkdownForSpeech(rawReason).slice(0, 150);
    const promptText = `Jarvis needs approval to ${cleanReason}. Say approve or reject.`;

    if (autoSpeak && sharedSpeechController.isSupported()) {
      const startedSpeech = sharedSpeechController.speakFull(promptText, VOICE_MODE_OWNER_ID);
      if (!startedSpeech) {
        scheduleResumeListening(250);
      }
    } else {
      scheduleResumeListening(200);
    }
  }, [active, effectiveMode, pendingApproval, autoSpeak, stopAllCapture, scheduleResumeListening]);

  // Jarvis thinking + streaming sentence-by-sentence TTS (Turn-Based mode only)
  useEffect(() => {
    if (!active || effectiveMode === "realtime") {
      wasBusyRef.current = isBusy;
      return;
    }

    if (isBusy && !wasBusyRef.current) {
      // Run just started
      awaitingResponseRef.current = true;
      if (!pendingApproval) {
        stopAllCapture();
        setPhase("thinking");
      }
      sharedSpeechController.resetStream();
    }

    if (isBusy && autoSpeak && streamingText && !pendingApproval) {
      sharedSpeechController.pushStreamingText(streamingText, VOICE_MODE_OWNER_ID);
    }

    if (!isBusy && wasBusyRef.current) {
      // Run just finished
      if (autoSpeak && !pendingApproval) {
        const finalText = lastAssistantMessage?.content || streamingText || "";
        if (finalText) {
          if (streamingText && streamingText.length > 0) {
            sharedSpeechController.flush(finalText, VOICE_MODE_OWNER_ID);
          } else if (
            lastAssistantMessage?.id &&
            !spokenMessageIdsRef.current.has(lastAssistantMessage.id)
          ) {
            sharedSpeechController.speakFull(finalText, VOICE_MODE_OWNER_ID);
          }
          if (lastAssistantMessage?.id) {
            spokenMessageIdsRef.current.add(lastAssistantMessage.id);
          }
        }
      }
      awaitingResponseRef.current = false;

      if (!sharedSpeechController.isSpeaking() && !pendingApproval) {
        if (autoSend) {
          scheduleResumeListening(380);
        } else {
          setPhase("idle");
        }
      }
    }

    wasBusyRef.current = isBusy;
  }, [
    active,
    effectiveMode,
    isBusy,
    autoSpeak,
    autoSend,
    streamingText,
    lastAssistantMessage,
    pendingApproval,
    stopAllCapture,
    scheduleResumeListening,
  ]);

  // Reset transient turn-based voice state when the active thread changes (VOC-02)
  const prevThreadIdRef = useRef<string | null>(threadId ?? null);
  useEffect(() => {
    const nextThreadId = threadId ?? null;
    if (prevThreadIdRef.current === nextThreadId) {
      return;
    }
    prevThreadIdRef.current = nextThreadId;

    const refsState: VoiceThreadSwitchRefs = {
      awaitingResponse: awaitingResponseRef.current,
      promptedApprovalId: promptedApprovalIdRef.current,
      waitingApprovalReply: waitingApprovalReplyRef.current,
      wasBusy: wasBusyRef.current,
      spokenMessageIds: spokenMessageIdsRef.current,
    };
    applyVoiceThreadSwitchReset(refsState, {
      isBusy: isBusyRef.current,
      lastAssistantMessageId: lastAssistantMessage?.id ?? null,
      stopSpeech: () => {
        if (sharedSpeechController.getActiveOwnerId() === VOICE_MODE_OWNER_ID) {
          sharedSpeechController.stop();
        }
      },
      resetSpeechStream: () => {
        sharedSpeechController.resetStream();
      },
    });
    awaitingResponseRef.current = refsState.awaitingResponse;
    promptedApprovalIdRef.current = refsState.promptedApprovalId;
    waitingApprovalReplyRef.current = refsState.waitingApprovalReply;
    wasBusyRef.current = refsState.wasBusy;

    setLiveTranscript("");
    setStatusNote(null);
    setErrorMsg(null);
    if (activeRef.current && effectiveModeRef.current !== "realtime") {
      setPhase(
        pendingApprovalRef.current
          ? "waiting_approval"
          : isBusyRef.current
            ? "thinking"
            : "idle"
      );
    }
  }, [threadId, lastAssistantMessage?.id]);

  // Also catch a newly arrived assistant message shortly after `isBusy` cleared
  useEffect(() => {
    if (!active || effectiveMode === "realtime" || isBusy || !autoSpeak || pendingApproval) return;
    if (!lastAssistantMessage?.id || !lastAssistantMessage.content) return;
    if (!awaitingResponseRef.current) {
      // Seed historical messages that finish loading after a thread switch so they are never replayed.
      spokenMessageIdsRef.current.add(lastAssistantMessage.id);
      return;
    }
    if (spokenMessageIdsRef.current.has(lastAssistantMessage.id)) return;

    spokenMessageIdsRef.current.add(lastAssistantMessage.id);
    awaitingResponseRef.current = false;
    sharedSpeechController.speakFull(lastAssistantMessage.content, VOICE_MODE_OWNER_ID);
  }, [active, effectiveMode, isBusy, autoSpeak, pendingApproval, lastAssistantMessage]);

  const handleToggleMic = useCallback(() => {
    if (suppressNextClickRef.current) {
      suppressNextClickRef.current = false;
      return;
    }
    if (isSpeaking) {
      handleInterruptSpeaking();
      return;
    }
    if (isMicActive) {
      if (recorderRef.current && statusRef.current.stt_available) {
        void finalizeBackendRecording();
      } else if (browserFallbackRef.current) {
        browserFallbackRef.current.stop();
      } else {
        stopAllCapture();
        setPhase("idle");
      }
      return;
    }
    void startListening();
  }, [
    isSpeaking,
    isMicActive,
    handleInterruptSpeaking,
    finalizeBackendRecording,
    stopAllCapture,
    startListening,
  ]);

  const handleHoldPointerDown = useCallback(() => {
    if (autoSendRef.current || isMicActive || isSpeaking || transcribingRef.current) return;
    holdStartedAtRef.current = performance.now();
    suppressNextClickRef.current = true;
    void startListening();
  }, [isMicActive, isSpeaking, startListening]);

  const handleHoldPointerUp = useCallback(() => {
    if (holdStartedAtRef.current === null) return;
    const elapsed = performance.now() - holdStartedAtRef.current;
    holdStartedAtRef.current = null;
    // Quick tap (< 320ms) keeps mic open in toggle mode; hold (>= 320ms) stops on release (PTT)
    if (elapsed < 320) return;
    if (recorderRef.current && statusRef.current.stt_available) {
      void finalizeBackendRecording();
    } else if (browserFallbackRef.current) {
      browserFallbackRef.current.stop();
    }
  }, [finalizeBackendRecording]);

  const handleToggleAutoSend = () => {
    setAutoSend((prev) => {
      const next = !prev;
      writeStoredValue(VOICE_AUTO_SEND_STORAGE_KEY, String(next));
      return next;
    });
  };

  const handleToggleAutoSpeak = () => {
    setAutoSpeak((prev) => {
      const next = !prev;
      writeStoredValue(VOICE_AUTO_SPEAK_STORAGE_KEY, String(next));
      if (!next && sharedSpeechController.getActiveOwnerId() === VOICE_MODE_OWNER_ID) {
        sharedSpeechController.stop();
      }
      return next;
    });
  };

  const handleVoiceChange = (e: React.ChangeEvent<HTMLSelectElement>) => {
    const uri = e.target.value;
    setSelectedVoiceURI(uri);
    sharedSpeechController.setVoiceURI(uri || null);
    writeStoredValue(VOICE_URI_STORAGE_KEY, uri);
  };

  const handleNeuralVoiceChange = (e: React.ChangeEvent<HTMLSelectElement>) => {
    const v = e.target.value;
    setNeuralVoice(v);
    setVoiceNeuralVoicePreference(v);
    sharedSpeechController.setNeuralVoice(v);
  };

  const handleToggleTtsEngine = () => {
    setTtsEngine((prev) => {
      const next: VoiceTtsEngine = prev === "neural" ? "browser" : "neural";
      setVoiceTtsEnginePreference(next);
      sharedSpeechController.setEngine(next);
      return next;
    });
  };

  const handleToggleAnnounceMissions = () => {
    setAnnounceMissions((prev) => {
      const next = !prev;
      setVoiceAnnounceMissionsEnabled(next);
      return next;
    });
  };

  const handleExit = () => {
    disconnectRealtime();
    stopAllCapture();
    if (sharedSpeechController.getActiveOwnerId() === VOICE_MODE_OWNER_ID) {
      sharedSpeechController.stop();
    }
    onClose();
  };

  if (!active) return null;

  const isRealtimeMode = effectiveMode === "realtime";
  const realtimeProviders = status.realtime_providers ?? [];

  const effectivePhase: VoiceModePhase = pendingApproval
    ? "waiting_approval"
    : isSpeaking
      ? "speaking"
      : phase;

  const phaseLabel = (() => {
    switch (effectivePhase) {
      case "listening":
        return "Listening";
      case "transcribing":
        return "Transcribing...";
      case "thinking":
        return "Jarvis is thinking...";
      case "speaking":
        return "Speaking — tap or speak to interrupt";
      case "waiting_approval":
        return 'Approval needed — say "approve" or "reject"';
      default:
        return autoSend ? "Ready to listen" : "Hold or tap Mic to speak";
    }
  })();

  const realtimePhaseLabel = (() => {
    switch (rtState) {
      case "connecting":
        return "Connecting live audio...";
      case "connected":
        return "Live — Connected";
      case "listening":
        return "Live — Listening";
      case "speaking":
        return "Live — Speaking (tap or speak to interrupt)";
      case "tool_running":
        return "Live — Running mission tool...";
      case "error":
        return "Live connection error";
      default:
        return "Live disconnected";
    }
  })();

  const providerLabel = isRealtimeMode
    ? formatRealtimeProviderLabel(rtProvider ?? realtimeProviders[0] ?? null)
    : status.stt_available
      ? formatSttProviderLabel(status.active_provider)
      : "Browser Dictation";

  const neuralVoices = status.supported_tts_voices ?? [];
  const usingNeuralTts = ttsEngine === "neural" && Boolean(status.tts_available);
  const ttsEngineLabel =
    ttsEngine === "neural"
      ? status.tts_available
        ? `TTS: ${formatTtsProviderLabel(status.tts_provider)}`
        : "TTS: Auto Neural"
      : "TTS: Browser";

  const overlayPhaseClass = isRealtimeMode
    ? `voice-phase-rt-${rtState}`
    : `voice-phase-${effectivePhase}`;

  const waveformIsLive = isRealtimeMode
    ? rtState === "listening" || rtState === "connected"
    : isMicActive;
  const waveformIsSpeaking = isRealtimeMode ? rtState === "speaking" : isSpeaking;
  const waveformIsProcessing = isRealtimeMode
    ? rtState === "connecting" || rtState === "tool_running"
    : effectivePhase === "thinking" || effectivePhase === "transcribing";

  const modeTogglePill = !hideModeToggle ? (
    <div className="voice-mode-segmented" role="group" aria-label="Voice mode">
      <button
        type="button"
        className={`voice-mode-seg-btn ${!isRealtimeMode ? "is-active" : ""}`}
        aria-pressed={!isRealtimeMode}
        onClick={() => handleSelectVoiceMode("turn_based")}
        title="Turn-based speech-to-text and text-to-speech"
      >
        Turn-Based
      </button>
      <button
        type="button"
        className={`voice-mode-seg-btn is-realtime ${isRealtimeMode ? "is-active" : ""}`}
        aria-pressed={isRealtimeMode}
        onClick={() => handleSelectVoiceMode("realtime")}
        title={
          realtimeProviders.length > 0
            ? `Full-duplex live audio (${realtimeProviders.map(formatRealtimeProviderLabel).join(" / ")})`
            : "Full-duplex live audio (requires OpenAI or Gemini key; falls back to Turn-Based if unconfigured)"
        }
      >
        <span className="voice-mode-live-dot" aria-hidden="true" />
        <span>Live Realtime</span>
      </button>
    </div>
  ) : null;

  return (
    <section
      className={`voice-overlay ${overlayPhaseClass} ${className}`.trim()}
      role="region"
      aria-label={isRealtimeMode ? "Jarvis Live Realtime Voice Mode" : "Jarvis Live Voice Mode"}
    >
      <div className="voice-overlay-top">
        <div className="voice-overlay-status-group">
          <div
            className={`voice-waveform ${waveformIsLive ? "is-live" : ""} ${
              waveformIsSpeaking ? "is-speaking" : ""
            } ${waveformIsProcessing ? "is-processing" : ""}`}
            aria-hidden="true"
          >
            {bars.map((level, idx) => {
              const baseHeight = waveformIsSpeaking
                ? Math.max(0.18, level)
                : waveformIsProcessing
                  ? 0.22
                  : Math.max(0.12, level);
              return (
                <span
                  key={idx}
                  className="voice-waveform-bar"
                  style={{
                    transform: `scaleY(${Math.min(1, baseHeight).toFixed(3)})`,
                    animationDelay: `${(idx % 6) * 85}ms`,
                  }}
                />
              );
            })}
          </div>

          {isRealtimeMode ? (
            rtState === "speaking" ? (
              <button
                type="button"
                className={`voice-phase-pill phase-rt-${rtState} is-interactive`}
                onClick={handleRealtimeInterrupt}
                title="Click to interrupt Jarvis immediately"
              >
                <span className="voice-phase-dot" aria-hidden="true" />
                <span>{realtimePhaseLabel}</span>
              </button>
            ) : (
              <div
                className={`voice-phase-pill phase-rt-${rtState}`}
                role="status"
                aria-live="polite"
              >
                <span className="voice-phase-dot" aria-hidden="true" />
                <span>{realtimePhaseLabel}</span>
              </div>
            )
          ) : effectivePhase === "speaking" ? (
            <button
              type="button"
              className={`voice-phase-pill phase-${effectivePhase} is-interactive`}
              onClick={handleInterruptSpeaking}
              title="Click to interrupt Jarvis and start speaking"
            >
              <span className="voice-phase-dot" aria-hidden="true" />
              <span>{phaseLabel}</span>
            </button>
          ) : (
            <div className={`voice-phase-pill phase-${effectivePhase}`} role="status" aria-live="polite">
              <span className="voice-phase-dot" aria-hidden="true" />
              <span>{phaseLabel}</span>
            </div>
          )}

          {isRealtimeMode && rtToolActivity && (
            <span
              className={`voice-tool-badge ${
                rtToolActivity.status === "running"
                  ? "is-running"
                  : rtToolActivity.status === "completed"
                    ? "is-done"
                    : "is-error"
              }`}
              role="status"
              aria-live="polite"
              title={rtToolActivity.summary || rtToolActivity.toolName}
            >
              {rtToolActivity.status === "running" && (
                <span className="voice-spinner voice-tool-spinner" aria-hidden="true" />
              )}
              <span>
                {rtToolActivity.status === "running"
                  ? `Running ${rtToolActivity.toolName}…`
                  : rtToolActivity.status === "completed"
                    ? `${rtToolActivity.toolName} done`
                    : `${rtToolActivity.toolName} error`}
              </span>
            </span>
          )}
        </div>

        <div className="voice-overlay-meta-group">
          {modeTogglePill}

          <span
            className={`voice-provider-pill ${
              isRealtimeMode
                ? rtProvider
                  ? "is-backend"
                  : "is-browser"
                : status.stt_available
                  ? "is-backend"
                  : "is-browser"
            }`}
            title={
              isRealtimeMode
                ? rtProvider
                  ? `Full-duplex live audio transport: ${providerLabel}`
                  : "Connecting live realtime voice provider"
                : status.stt_available
                  ? `Active speech-to-text backend: ${providerLabel}`
                  : "Using browser Web Speech API fallback (no backend STT configured)"
            }
          >
            {providerLabel}
          </span>

          <button
            type="button"
            className="voice-exit-btn"
            onClick={handleExit}
            title="Exit Live Voice Mode"
            aria-label="Exit Voice Mode"
          >
            <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
              <line x1="18" y1="6" x2="6" y2="18" />
              <line x1="6" y1="6" x2="18" y2="18" />
            </svg>
            <span>Exit</span>
          </button>
        </div>
      </div>

      {pendingApproval && (
        <div className="voice-approval-strip" role="alert">
          <div className="voice-approval-copy">
            <span className="voice-approval-tool">{pendingApproval.tool_name}</span>
            <span className="voice-approval-reason">
              {pendingApproval.reason || "Tool action requires your confirmation"}
            </span>
          </div>
          {onDecideApproval && (
            <div className="voice-approval-actions">
              <button
                type="button"
                className="voice-chip-btn voice-chip-approve"
                onClick={() => void onDecideApproval(pendingApproval.id, true)}
              >
                Approve
              </button>
              <button
                type="button"
                className="voice-chip-btn voice-chip-reject"
                onClick={() => void onDecideApproval(pendingApproval.id, false)}
              >
                Reject
              </button>
            </div>
          )}
        </div>
      )}

      {isRealtimeMode
        ? (rtTranscript?.text || rtToolActivity?.summary) && (
            <div className="voice-transcript-strip">
              {rtTranscript?.text && (
                <>
                  <span className={`voice-transcript-role is-${rtTranscript.role}`}>
                    {rtTranscript.role === "user" ? "You" : "Jarvis"}
                  </span>
                  <span className="voice-transcript-text">
                    {rtTranscript.role === "user"
                      ? `“${rtTranscript.text}”`
                      : rtTranscript.text}
                  </span>
                </>
              )}
              {!rtTranscript?.text && rtToolActivity?.summary && (
                <span className="voice-status-note">{rtToolActivity.summary}</span>
              )}
            </div>
          )
        : (liveTranscript || statusNote) && (
            <div className="voice-transcript-strip">
              {liveTranscript && (
                <span className="voice-transcript-text">&ldquo;{liveTranscript}&rdquo;</span>
              )}
              {statusNote && <span className="voice-status-note">{statusNote}</span>}
            </div>
          )}

      {fallbackBanner && (
        <div className="voice-fallback-banner" role="status" aria-live="polite">
          <span className="voice-fallback-text">{fallbackBanner}</span>
          <button
            type="button"
            className="voice-fallback-dismiss"
            onClick={() => setFallbackBanner(null)}
            aria-label="Dismiss realtime voice fallback notice"
          >
            Dismiss
          </button>
        </div>
      )}

      {errorMsg && (
        <div className="voice-error-banner" role="alert">
          <span className="voice-error-text">{errorMsg}</span>
          <button
            type="button"
            className="voice-error-dismiss"
            onClick={() => setErrorMsg(null)}
            aria-label="Dismiss voice error"
          >
            Dismiss
          </button>
        </div>
      )}

      {isRealtimeMode ? (
        <div className="voice-overlay-controls">
          <div className="voice-controls-left">
            <button
              type="button"
              className="voice-interrupt-btn"
              disabled={rtState === "connecting" || rtState === "disconnected"}
              onClick={handleRealtimeInterrupt}
              title="Interrupt Jarvis speech immediately (barge-in)"
            >
              <svg width="11" height="11" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true">
                <rect x="4" y="4" width="16" height="16" rx="2" />
              </svg>
              <span>Interrupt</span>
            </button>

            <button
              type="button"
              className="voice-brief-btn"
              disabled={rtState === "connecting" || rtState === "disconnected" || rtState === "error"}
              onClick={handleRealtimeBriefing}
              title="Ask Jarvis for a live spoken Mission & Approval briefing"
            >
              <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
                <circle cx="12" cy="12" r="9" />
                <polyline points="12 7 12 12 15 15" />
              </svg>
              <span>Brief Me</span>
            </button>

            {(rtState === "error" || rtState === "disconnected") && (
              <button
                type="button"
                className="voice-mic-control-btn"
                onClick={() => void connectRealtimeSession()}
                title="Reconnect Live Realtime voice session"
              >
                <span>Reconnect</span>
              </button>
            )}
          </div>

          <div className="voice-controls-right">
            <span
              className="voice-mission-badge"
              title="Scoped Mission & Gate tools are bridged live to this voice session"
            >
              Mission Bridge Live
            </span>
            {rtState === "error" && (
              <button
                type="button"
                className="voice-toggle-pill"
                onClick={() => handleSelectVoiceMode("turn_based")}
                title="Switch back to Turn-Based Voice mode"
              >
                <span>Switch to Turn-Based</span>
              </button>
            )}
          </div>
        </div>
      ) : (
        <div className="voice-overlay-controls">
          <div className="voice-controls-left">
            <button
              type="button"
              className={`voice-mic-control-btn ${isMicActive ? "is-recording" : ""}`}
              disabled={effectivePhase === "transcribing"}
              onClick={handleToggleMic}
              onPointerDown={!autoSend ? handleHoldPointerDown : undefined}
              onPointerUp={!autoSend ? handleHoldPointerUp : undefined}
              onPointerLeave={!autoSend ? handleHoldPointerUp : undefined}
              title={
                isMicActive
                  ? "Stop listening and transcribe"
                  : autoSend
                    ? "Click to toggle microphone"
                    : "Hold to talk or click to toggle microphone"
              }
            >
              <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
                <path d="M12 1a3 3 0 0 0-3 3v8a3 3 0 0 0 6 0V4a3 3 0 0 0-3-3z" />
                <path d="M19 10v2a7 7 0 0 1-14 0v-2" />
                <line x1="12" y1="19" x2="12" y2="23" />
                <line x1="8" y1="23" x2="16" y2="23" />
              </svg>
              <span>
                {isMicActive
                  ? "Stop Mic"
                  : autoSend
                    ? "Start Mic"
                    : "Hold / Tap Mic"}
              </span>
            </button>

            <button
              type="button"
              className="voice-brief-btn"
              disabled={briefingLoading}
              onClick={() => void speakMissionBriefing(false)}
              title="Fetch and speak a concise Mission & Approval status briefing (or say 'mission status')"
            >
              <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
                <circle cx="12" cy="12" r="9" />
                <polyline points="12 7 12 12 15 15" />
              </svg>
              <span>{briefingLoading ? "Briefing..." : "Brief Me"}</span>
            </button>

            {(isSpeaking || (isBusy && onCancelRun)) && (
              <button
                type="button"
                className="voice-interrupt-btn"
                onClick={() => {
                  if (isSpeaking) {
                    handleInterruptSpeaking();
                  } else if (onCancelRun) {
                    void onCancelRun();
                  }
                }}
                title={isSpeaking ? "Interrupt speech immediately" : "Stop active Jarvis run"}
              >
                <svg width="11" height="11" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true">
                  <rect x="4" y="4" width="16" height="16" rx="2" />
                </svg>
                <span>{isSpeaking ? "Interrupt" : "Stop Run"}</span>
              </button>
            )}
          </div>

          <div className="voice-controls-right">
            <button
              type="button"
              className={`voice-toggle-pill ${autoSend ? "is-on" : ""}`}
              onClick={handleToggleAutoSend}
              aria-pressed={autoSend}
              title="Automatically send when silence is detected (Voice Activity Detection)"
            >
              <span className="voice-toggle-indicator" aria-hidden="true" />
              <span>Auto-send</span>
            </button>

            <button
              type="button"
              className={`voice-toggle-pill ${autoSpeak ? "is-on" : ""}`}
              disabled={!ttsSupported}
              onClick={handleToggleAutoSpeak}
              aria-pressed={autoSpeak}
              title={
                ttsSupported
                  ? "Automatically read Jarvis responses aloud as sentences stream"
                  : "Speech synthesis is unavailable in this browser"
              }
            >
              <span className="voice-toggle-indicator" aria-hidden="true" />
              <span>Auto-speak</span>
            </button>

            <button
              type="button"
              className={`voice-toggle-pill voice-tts-pill ${usingNeuralTts ? "is-on" : ""}`}
              disabled={!ttsSupported}
              onClick={handleToggleTtsEngine}
              aria-pressed={ttsEngine === "neural"}
              title={
                ttsEngine === "neural"
                  ? status.tts_available
                    ? `Using cloud neural TTS (${formatTtsProviderLabel(status.tts_provider)}) with automatic browser fallback. Click to force Browser TTS.`
                    : "Auto Neural mode (no cloud TTS key configured yet — automatically falling back to Browser Web Speech). Click to switch to Browser only."
                  : "Using instant local Browser Web Speech API. Click to switch to Auto Neural."
              }
            >
              <span className="voice-toggle-indicator" aria-hidden="true" />
              <span>{ttsEngineLabel}</span>
            </button>

            <button
              type="button"
              className={`voice-toggle-pill ${announceMissions ? "is-on" : ""}`}
              disabled={!ttsSupported}
              onClick={handleToggleAnnounceMissions}
              aria-pressed={announceMissions}
              title="Speak concise 1-sentence announcements when missions finish, fail, hit budget limits, or request approval"
            >
              <span className="voice-toggle-indicator" aria-hidden="true" />
              <span>Announce Missions: {announceMissions ? "On" : "Off"}</span>
            </button>

            {ttsSupported && usingNeuralTts && neuralVoices.length > 0 ? (
              <select
                className="voice-select"
                aria-label="Select neural text-to-speech voice"
                value={neuralVoice}
                onChange={handleNeuralVoiceChange}
                title="Neural text-to-speech voice"
              >
                {neuralVoices.map((v) => (
                  <option key={v} value={v}>
                    {v.charAt(0).toUpperCase() + v.slice(1)} (Neural)
                  </option>
                ))}
              </select>
            ) : (
              ttsSupported &&
              voices.length > 0 && (
                <select
                  className="voice-select"
                  aria-label="Select text-to-speech voice"
                  value={selectedVoiceURI}
                  onChange={handleVoiceChange}
                  title="Text-to-speech voice"
                >
                  {voices.map((v) => (
                    <option key={v.voiceURI} value={v.voiceURI}>
                      {formatVoiceDisplayName(v)}
                    </option>
                  ))}
                </select>
              )
            )}
          </div>
        </div>
      )}
    </section>
  );
};

// ---------------------------------------------------------------------------
// DictationMicButton (Compact composer button with click + Ctrl+Space PTT)
// ---------------------------------------------------------------------------

export interface DictationMicButtonProps {
  /** Called with transcribed text to insert into the composer draft. */
  onTranscript: (text: string) => void;
  /** Optional callback to send immediately when auto-send is active. */
  onAutoSend?: (text: string) => Promise<void> | void;
  /** Override whether dictation auto-sends; defaults to backend `default_auto_send`. */
  autoSend?: boolean;
  disabled?: boolean;
  language?: string;
  /** Optional pre-fetched voice backend status. */
  voiceStatus?: VoiceStatusResponse | null;
  /** Enable Ctrl+Space hold-to-talk shortcut (default true). */
  enableShortcut?: boolean;
  /** Optional callback when an error occurs or clears. */
  onError?: (message: string | null) => void;
  className?: string;
}

export const DictationMicButton: React.FC<DictationMicButtonProps> = ({
  onTranscript,
  onAutoSend,
  autoSend: autoSendProp,
  disabled = false,
  language,
  voiceStatus: externalStatus,
  enableShortcut = true,
  onError,
  className = "",
}) => {
  const [status, setStatus] = useState<VoiceStatusResponse | null>(externalStatus ?? null);
  const [recording, setRecording] = useState(false);
  const [transcribing, setTranscribing] = useState(false);
  const [miniBars, setMiniBars] = useState<number[]>([0.2, 0.2, 0.2, 0.2]);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);

  const recorderRef = useRef<AudioRecorderWithVad | null>(null);
  const fallbackRef = useRef<BrowserSpeechFallback | null>(null);
  const statusRef = useRef<VoiceStatusResponse | null>(status);
  const shortcutHeldRef = useRef(false);
  const recordingRef = useRef(false);
  const transcribingRef = useRef(false);
  const disabledRef = useRef(disabled);

  statusRef.current = status;
  recordingRef.current = recording;
  transcribingRef.current = transcribing;
  disabledRef.current = disabled;

  const effectiveAutoSend = autoSendProp ?? status?.default_auto_send ?? false;
  const effectiveAutoSendRef = useRef(effectiveAutoSend);
  effectiveAutoSendRef.current = effectiveAutoSend;

  const onTranscriptRef = useRef(onTranscript);
  const onAutoSendRef = useRef(onAutoSend);
  const onErrorRef = useRef(onError);
  const languageRef = useRef(language);
  onTranscriptRef.current = onTranscript;
  onAutoSendRef.current = onAutoSend;
  onErrorRef.current = onError;
  languageRef.current = language;

  useEffect(() => {
    if (externalStatus) {
      setStatus(externalStatus);
      return;
    }
    const controller = new AbortController();
    fetchVoiceStatus({ signal: controller.signal })
      .then((res) => setStatus(res))
      .catch(() => setStatus(DEFAULT_VOICE_STATUS));
    return () => controller.abort();
  }, [externalStatus]);

  const reportError = useCallback((msg: string | null) => {
    setErrorMsg(msg);
    onErrorRef.current?.(msg);
  }, []);

  const deliverTranscript = useCallback((raw: string) => {
    const text = raw.trim();
    if (!text) return;
    if (effectiveAutoSendRef.current && onAutoSendRef.current) {
      void onAutoSendRef.current(text);
    } else {
      onTranscriptRef.current(text);
    }
  }, []);

  const stopDictation = useCallback(async () => {
    if (recorderRef.current) {
      const rec = recorderRef.current;
      recorderRef.current = null;
      setRecording(false);
      setMiniBars([0.2, 0.2, 0.2, 0.2]);
      setTranscribing(true);
      try {
        const blob = await rec.stop();
        if (blob && blob.size >= 200) {
          const result = await transcribeAudioBlob(blob, languageRef.current);
          deliverTranscript(result.text);
        }
      } catch (err) {
        reportError(err instanceof Error ? err.message : "Audio transcription failed.");
      } finally {
        setTranscribing(false);
      }
      return;
    }

    if (fallbackRef.current) {
      fallbackRef.current.stop();
      setRecording(false);
    }
  }, [deliverTranscript, reportError]);

  const stopDictationRef = useRef<() => Promise<void>>(async () => undefined);
  stopDictationRef.current = stopDictation;

  const startDictation = useCallback(async () => {
    if (disabledRef.current || recordingRef.current || transcribingRef.current) return;
    reportError(null);

    // Ensure we know whether backend STT is available
    let currentStatus = statusRef.current;
    if (!currentStatus) {
      try {
        currentStatus = await fetchVoiceStatus();
        setStatus(currentStatus);
      } catch {
        currentStatus = DEFAULT_VOICE_STATUS;
        setStatus(currentStatus);
      }
    }

    if (currentStatus.stt_available) {
      const recorder = new AudioRecorderWithVad({
        silenceTimeoutMs: currentStatus.silence_timeout_ms || 1400,
        barCount: 8,
        onLevels: (allBars) => {
          setMiniBars([
            Math.max(0.18, allBars[0] ?? 0.18),
            Math.max(0.18, allBars[2] ?? 0.18),
            Math.max(0.18, allBars[4] ?? 0.18),
            Math.max(0.18, allBars[6] ?? 0.18),
          ]);
        },
        onSilenceDetected: () => {
          if (!shortcutHeldRef.current && effectiveAutoSendRef.current) {
            void stopDictationRef.current();
          }
        },
        onError: (msg) => {
          reportError(msg);
          setRecording(false);
        },
      });
      recorderRef.current = recorder;
      try {
        await recorder.start();
        setRecording(true);
      } catch {
        recorderRef.current = null;
        setRecording(false);
      }
      return;
    }

    // Fallback to browser SpeechRecognition
    if (!BrowserSpeechFallback.isSupported()) {
      reportError(
        "Speech recognition unavailable. Configure Azure OpenAI, Gemini, OpenAI, Custom API, or Local Whisper in Settings -> Voice."
      );
      return;
    }

    const fallback = new BrowserSpeechFallback();
    fallbackRef.current = fallback;
    const started = fallback.start({
      lang: languageRef.current,
      continuous: false,
      interimResults: true,
      onFinal: (text) => {
        setRecording(false);
        deliverTranscript(text);
      },
      onError: (msg) => {
        setRecording(false);
        reportError(msg);
      },
      onEnd: () => {
        if (fallbackRef.current === fallback) {
          fallbackRef.current = null;
        }
        setRecording(false);
      },
    });

    if (started) {
      setRecording(true);
      setMiniBars([0.45, 0.8, 0.55, 0.7]);
    } else {
      fallbackRef.current = null;
      setRecording(false);
    }
  }, [deliverTranscript, reportError]);

  // Global Ctrl+Space push-to-talk shortcut
  useEffect(() => {
    if (!enableShortcut) return;

    const handleKeyDown = (e: KeyboardEvent) => {
      if (e.ctrlKey && e.code === "Space" && !e.altKey && !e.metaKey && !e.shiftKey) {
        if (e.repeat || disabledRef.current) return;
        e.preventDefault();
        shortcutHeldRef.current = true;
        void startDictation();
      }
    };

    const handleKeyUp = (e: KeyboardEvent) => {
      if (!shortcutHeldRef.current) return;
      if (e.code === "Space" || e.key === "Control") {
        shortcutHeldRef.current = false;
        void stopDictation();
      }
    };

    const handleBlur = () => {
      if (shortcutHeldRef.current) {
        shortcutHeldRef.current = false;
        void stopDictation();
      }
    };

    window.addEventListener("keydown", handleKeyDown);
    window.addEventListener("keyup", handleKeyUp);
    window.addEventListener("blur", handleBlur);
    return () => {
      window.removeEventListener("keydown", handleKeyDown);
      window.removeEventListener("keyup", handleKeyUp);
      window.removeEventListener("blur", handleBlur);
    };
  }, [enableShortcut, startDictation, stopDictation]);

  // Cleanup on unmount
  useEffect(() => {
    return () => {
      recorderRef.current?.cancel();
      fallbackRef.current?.abort();
    };
  }, []);

  const handleClick = () => {
    if (recording) {
      void stopDictation();
    } else {
      void startDictation();
    }
  };

  const providerHint = status?.stt_available
    ? formatSttProviderLabel(status.active_provider)
    : "Browser Dictation";

  const tooltip = transcribing
    ? `Transcribing via ${providerHint}...`
    : recording
      ? "Stop dictation and transcribe"
      : `Voice dictation (${providerHint}) — click or hold Ctrl+Space`;

  return (
    <div className={`voice-dictation-wrap ${className}`.trim()}>
      {errorMsg && (
        <div className="voice-dictation-error" role="alert">
          <span>{errorMsg}</span>
          <button
            type="button"
            className="voice-dictation-error-close"
            onClick={() => reportError(null)}
            aria-label="Dismiss dictation error"
          >
            ×
          </button>
        </div>
      )}

      <button
        type="button"
        className={`composer-icon-btn voice-dictation-btn ${recording ? "is-recording" : ""} ${
          transcribing ? "is-transcribing" : ""
        }`}
        disabled={disabled || transcribing}
        onClick={handleClick}
        title={tooltip}
        aria-label={recording ? "Stop dictation" : "Start voice dictation"}
        aria-pressed={recording}
      >
        {transcribing ? (
          <span className="voice-spinner" aria-hidden="true" />
        ) : recording ? (
          <span className="voice-mini-bars" aria-hidden="true">
            {miniBars.map((level, idx) => (
              <span
                key={idx}
                className="voice-mini-bar"
                style={{ transform: `scaleY(${Math.min(1, level).toFixed(2)})` }}
              />
            ))}
          </span>
        ) : (
          <svg
            width="15"
            height="15"
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.9"
            strokeLinecap="round"
            strokeLinejoin="round"
            aria-hidden="true"
          >
            <path d="M12 1a3 3 0 0 0-3 3v8a3 3 0 0 0 6 0V4a3 3 0 0 0-3-3z" />
            <path d="M19 10v2a7 7 0 0 1-14 0v-2" />
            <line x1="12" y1="19" x2="12" y2="23" />
            <line x1="8" y1="23" x2="16" y2="23" />
          </svg>
        )}
      </button>
    </div>
  );
};
