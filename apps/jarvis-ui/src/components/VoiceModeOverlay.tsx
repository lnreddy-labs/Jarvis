import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { ApprovalRecord } from "../types/jarvis";
import {
  AudioRecorderWithVad,
  BrowserSpeechFallback,
  DEFAULT_VOICE_STATUS,
  fetchMissionVoiceBriefing,
  fetchVoiceStatus,
  formatSttProviderLabel,
  formatTtsProviderLabel,
  getVoiceAnnounceMissionsEnabled,
  getVoiceNeuralVoicePreference,
  getVoiceTtsEnginePreference,
  invokeRealtimeVoiceTool,
  isSpeechSynthesisSupported,
  parseApprovalVoiceCommand,
  parseMissionVoiceCommand,
  sanitizeMarkdownForSpeech,
  setVoiceAnnounceMissionsEnabled,
  setVoiceNeuralVoicePreference,
  setVoiceTtsEnginePreference,
  sharedSpeechController,
  transcribeAudioBlob,
  type VoiceModePhase,
  type VoiceStatusResponse,
  type VoiceTtsEngine,
} from "../lib/voice";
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

export interface VoiceModeOverlayProps {
  /** Whether Live Voice Mode is currently open and active. */
  active: boolean;
  /** Called when the user exits Live Voice Mode. */
  onClose: () => void;
  /** Called to submit a spoken prompt to Jarvis. */
  onSendMessage: (text: string) => Promise<void> | void;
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
  /** Optional BCP-47 language hint (e.g. "en-US"). */
  language?: string;
  className?: string;
}

export const VoiceModeOverlay: React.FC<VoiceModeOverlayProps> = ({
  active,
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

  // Refs for fresh state inside async audio callbacks
  const activeRef = useRef(active);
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

  const recorderRef = useRef<AudioRecorderWithVad | null>(null);
  const bargeInMonitorRef = useRef<AudioRecorderWithVad | null>(null);
  const browserFallbackRef = useRef<BrowserSpeechFallback | null>(null);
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
        if (!activeRef.current) return;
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

          const needle = missionCmd.query?.toLowerCase() ?? "";
          const candidates =
            missionCmd.kind === "resume_mission"
              ? missionsList.filter(
                  (m) =>
                    m.status === "interrupted" ||
                    m.status === "paused_budget" ||
                    m.status === "queued"
                )
              : missionsList;

          const matched =
            (needle
              ? candidates.find((m) => m.title.toLowerCase().includes(needle))
              : candidates[0]) ?? candidates[0];

          if (!matched) {
            const msg =
              missionCmd.kind === "resume_mission"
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
    if (!active || !isSpeaking) {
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
  }, [active, isSpeaking, pendingApproval, handleInterruptSpeaking, stopBargeInMonitor]);

  // When TTS finishes speaking naturally, resume listening if hands-free or awaiting approval
  const prevSpeakingRef = useRef(false);
  useEffect(() => {
    const wasSpeaking = prevSpeakingRef.current;
    prevSpeakingRef.current = isSpeaking;

    if (!active) return;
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
  }, [active, isSpeaking, isBusy, autoSend, pendingApproval, scheduleResumeListening]);

  // Activate / Deactivate Voice Mode lifecycle
  useEffect(() => {
    if (!active) {
      stopAllCapture();
      if (sharedSpeechController.getActiveOwnerId() === VOICE_MODE_OWNER_ID) {
        sharedSpeechController.stop();
      }
      setPhase("idle");
      setErrorMsg(null);
      setStatusNote(null);
      setLiveTranscript("");
      awaitingResponseRef.current = false;
      promptedApprovalIdRef.current = null;
      waitingApprovalReplyRef.current = false;
      return;
    }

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
    // Intentionally scoped to `active` transitions so toggling settings doesn't tear down Voice Mode
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [active]);

  // Spoken approval prompt when `pendingApproval` appears during active Voice Mode
  useEffect(() => {
    if (!active) return;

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
  }, [active, pendingApproval, autoSpeak, stopAllCapture, scheduleResumeListening]);

  // Jarvis thinking + streaming sentence-by-sentence TTS
  useEffect(() => {
    if (!active) {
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
    isBusy,
    autoSpeak,
    autoSend,
    streamingText,
    lastAssistantMessage,
    pendingApproval,
    stopAllCapture,
    scheduleResumeListening,
  ]);

  // Also catch a newly arrived assistant message shortly after `isBusy` cleared
  useEffect(() => {
    if (!active || isBusy || !autoSpeak || pendingApproval) return;
    if (!lastAssistantMessage?.id || !lastAssistantMessage.content) return;
    if (!awaitingResponseRef.current) return;
    if (spokenMessageIdsRef.current.has(lastAssistantMessage.id)) return;

    spokenMessageIdsRef.current.add(lastAssistantMessage.id);
    awaitingResponseRef.current = false;
    sharedSpeechController.speakFull(lastAssistantMessage.content, VOICE_MODE_OWNER_ID);
  }, [active, isBusy, autoSpeak, pendingApproval, lastAssistantMessage]);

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
    stopAllCapture();
    if (sharedSpeechController.getActiveOwnerId() === VOICE_MODE_OWNER_ID) {
      sharedSpeechController.stop();
    }
    onClose();
  };

  if (!active) return null;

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

  const providerLabel = status.stt_available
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

  return (
    <section
      className={`voice-overlay voice-phase-${effectivePhase} ${className}`.trim()}
      role="region"
      aria-label="Jarvis Live Voice Mode"
    >
      <div className="voice-overlay-top">
        <div className="voice-overlay-status-group">
          <div
            className={`voice-waveform ${isMicActive ? "is-live" : ""} ${
              isSpeaking ? "is-speaking" : ""
            } ${effectivePhase === "thinking" || effectivePhase === "transcribing" ? "is-processing" : ""}`}
            aria-hidden="true"
          >
            {bars.map((level, idx) => {
              const baseHeight =
                effectivePhase === "speaking"
                  ? Math.max(0.18, level)
                  : effectivePhase === "transcribing" || effectivePhase === "thinking"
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

          {effectivePhase === "speaking" ? (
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
        </div>

        <div className="voice-overlay-meta-group">
          <span
            className={`voice-provider-pill ${status.stt_available ? "is-backend" : "is-browser"}`}
            title={
              status.stt_available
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

      {(liveTranscript || statusNote) && (
        <div className="voice-transcript-strip">
          {liveTranscript && (
            <span className="voice-transcript-text">&ldquo;{liveTranscript}&rdquo;</span>
          )}
          {statusNote && <span className="voice-status-note">{statusNote}</span>}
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
