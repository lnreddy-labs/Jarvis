/**
 * Jarvis Full-Duplex Realtime Voice Client (Track 4)
 *
 * Supports two low-latency bidirectional audio transports bridged to Jarvis's
 * scoped Mission & Gate tool endpoint (`POST /api/voice/realtime/tool-call`):
 *
 * 1. **OpenAI Realtime WebRTC**:
 *    - `RTCPeerConnection` + microphone `MediaStream` track + remote `<audio>` playback
 *    - `oai-events` `RTCDataChannel` for `session.update`, live transcripts,
 *      `input_audio_buffer.speech_started` barge-in, and function calls ->
 *      `invokeRealtimeVoiceTool` -> `conversation.item.create` + `response.create`
 *
 * 2. **Gemini Live WebSocket (`BidiGenerateContent`)**:
 *    - 16kHz PCM16 microphone capture via `AudioWorkletNode` with automatic
 *      `ScriptProcessorNode` fallback -> `realtimeInput`
 *    - Gapless 24kHz PCM16 audio output playback queue with instant barge-in cancel
 *    - `toolCall.functionCalls` -> `invokeRealtimeVoiceTool` -> `toolResponse`
 */

import { getDaemonBaseUrl, getDaemonConnection } from "./daemonConnection";
import {
  createRealtimeVoiceSession,
  invokeRealtimeVoiceTool,
  resolveVoiceApiBase,
  type RealtimeSessionRequest,
  type RealtimeSessionResponse,
} from "./voice";

/**
 * Resolves a Gemini Live proxy WebSocket URL against the daemon origin and attaches
 * the configured Jarvis API token as `?token=` (NEVER a raw Gemini `?key=` parameter).
 */
export function buildGeminiProxyWsUrl(
  wsUrl: string,
  options?: { baseUrl?: string; apiToken?: string | null }
): string {
  const trimmed = wsUrl.trim();
  if (!trimmed) {
    throw new Error("Missing Gemini Live WebSocket URL.");
  }

  let resolved: string;
  if (/^wss?:\/\//i.test(trimmed)) {
    resolved = trimmed;
  } else if (/^https?:\/\//i.test(trimmed)) {
    resolved = trimmed.replace(/^https:/i, "wss:").replace(/^http:/i, "ws:");
  } else {
    const httpBase = (
      options?.baseUrl?.trim() ||
      getDaemonBaseUrl() ||
      resolveVoiceApiBase()
    ).replace(/\/+$/, "");
    const wsBase = httpBase.replace(/^https:/i, "wss:").replace(/^http:/i, "ws:");
    const cleanPath = trimmed.startsWith("/") ? trimmed : `/${trimmed}`;
    resolved = `${wsBase}${cleanPath}`;
  }

  const explicitToken = options?.apiToken;
  let token: string;
  if (explicitToken !== undefined) {
    token = (explicitToken ?? "").trim();
  } else {
    token = getDaemonConnection().apiToken.trim();
    if (!token) {
      try {
        token =
          typeof window !== "undefined"
            ? (window.localStorage?.getItem("jarvis_api_token")?.trim() ?? "")
            : "";
      } catch {
        token = "";
      }
    }
  }

  if (!token) {
    return resolved;
  }

  const hashIdx = resolved.indexOf("#");
  const basePart = hashIdx >= 0 ? resolved.slice(0, hashIdx) : resolved;
  const hashPart = hashIdx >= 0 ? resolved.slice(hashIdx) : "";
  if (/[?&]token=/.test(basePart)) {
    return resolved;
  }
  const sep = basePart.includes("?") ? "&" : "?";
  return `${basePart}${sep}token=${encodeURIComponent(token)}${hashPart}`;
}

export type RealtimeVoiceState =
  | "connecting"
  | "connected"
  | "listening"
  | "speaking"
  | "tool_running"
  | "error"
  | "disconnected";

export type RealtimeTranscriptRole = "user" | "assistant";

export type RealtimeToolActivityStatus = "running" | "completed" | "error";

export interface RealtimeVoiceClientOptions {
  barCount?: number;
  baseUrl?: string;
  /** Grace period (ms) before tearing down a transiently "disconnected" WebRTC PeerConnection. */
  webrtcDisconnectGraceMs?: number;
  onStateChange?: (state: RealtimeVoiceState, detail?: string) => void;
  onTranscript?: (role: RealtimeTranscriptRole, text: string, final: boolean) => void;
  onToolActivity?: (
    toolName: string,
    status: RealtimeToolActivityStatus,
    summary?: string
  ) => void;
  onAudioLevel?: (bars: number[]) => void;
  onError?: (message: string) => void;
}

const DEFAULT_BAR_COUNT = 16;
const WEBRTC_DISCONNECTED_GRACE_MS = 4000;
const GEMINI_INPUT_SAMPLE_RATE = 16000;
const GEMINI_DEFAULT_OUTPUT_SAMPLE_RATE = 24000;
const GEMINI_LOCAL_BARGE_IN_RMS = 0.085;
const GEMINI_LOCAL_BARGE_IN_FRAMES = 3;

const PCM_CAPTURE_WORKLET_SOURCE = `
class JarvisPcmCaptureProcessor extends AudioWorkletProcessor {
  constructor() {
    super();
    this._chunks = [];
    this._sampleCount = 0;
  }
  process(inputs) {
    const input = inputs[0];
    if (!input || !input[0] || input[0].length === 0) {
      return true;
    }
    const channel = input[0];
    const copy = new Float32Array(channel.length);
    copy.set(channel);
    this._chunks.push(copy);
    this._sampleCount += copy.length;
    if (this._sampleCount >= 2048) {
      const merged = new Float32Array(this._sampleCount);
      let offset = 0;
      for (let i = 0; i < this._chunks.length; i += 1) {
        merged.set(this._chunks[i], offset);
        offset += this._chunks[i].length;
      }
      this._chunks = [];
      this._sampleCount = 0;
      this.port.postMessage(merged.buffer, [merged.buffer]);
    }
    return true;
  }
}
registerProcessor("jarvis-pcm-capture", JarvisPcmCaptureProcessor);
`;

function getAudioContextCtor(): typeof AudioContext | null {
  if (typeof window === "undefined") return null;
  const w = window as unknown as {
    AudioContext?: typeof AudioContext;
    webkitAudioContext?: typeof AudioContext;
  };
  return w.AudioContext ?? w.webkitAudioContext ?? null;
}

function isSessionResponse(
  val?: RealtimeSessionResponse | RealtimeSessionRequest
): val is RealtimeSessionResponse {
  if (!val || typeof val !== "object") return false;
  return (
    "transport" in val &&
    typeof val.transport === "string" &&
    "provider" in val &&
    (val.provider === "openai" || val.provider === "gemini")
  );
}

function downsampleFloat32(
  input: Float32Array,
  inputRate: number,
  targetRate: number
): Float32Array {
  if (inputRate === targetRate || input.length === 0) {
    return input;
  }
  const ratio = inputRate / targetRate;
  const outLength = Math.max(1, Math.floor(input.length / ratio));
  const result = new Float32Array(outLength);
  let offsetResult = 0;
  let offsetBuffer = 0;

  while (offsetResult < outLength) {
    const nextOffsetBuffer = Math.min(input.length, Math.round((offsetResult + 1) * ratio));
    let accum = 0;
    let count = 0;
    for (let i = offsetBuffer; i < nextOffsetBuffer; i += 1) {
      accum += input[i];
      count += 1;
    }
    result[offsetResult] = count > 0 ? accum / count : 0;
    offsetResult += 1;
    offsetBuffer = nextOffsetBuffer;
  }
  return result;
}

function float32ToPcm16Base64(samples: Float32Array): string {
  const bytes = new Uint8Array(samples.length * 2);
  const view = new DataView(bytes.buffer);
  for (let i = 0; i < samples.length; i += 1) {
    const clamped = Math.max(-1, Math.min(1, samples[i]));
    const int16 = clamped < 0 ? Math.round(clamped * 0x8000) : Math.round(clamped * 0x7fff);
    view.setInt16(i * 2, int16, true);
  }
  return uint8ArrayToBase64(bytes);
}

function uint8ArrayToBase64(bytes: Uint8Array): string {
  const parts: string[] = [];
  const chunkSize = 0x4000;
  for (let i = 0; i < bytes.length; i += chunkSize) {
    const end = Math.min(i + chunkSize, bytes.length);
    let chunk = "";
    for (let j = i; j < end; j += 1) {
      chunk += String.fromCharCode(bytes[j]);
    }
    parts.push(chunk);
  }
  return window.btoa(parts.join(""));
}

function base64ToPcm16Float32(base64: string): Float32Array {
  const binary = window.atob(base64);
  const byteLen = binary.length;
  const sampleCount = Math.floor(byteLen / 2);
  const bytes = new Uint8Array(sampleCount * 2);
  for (let i = 0; i < sampleCount * 2; i += 1) {
    bytes[i] = binary.charCodeAt(i);
  }
  const view = new DataView(bytes.buffer);
  const out = new Float32Array(sampleCount);
  for (let i = 0; i < sampleCount; i += 1) {
    out[i] = view.getInt16(i * 2, true) / 32768;
  }
  return out;
}

function parsePcmSampleRate(mimeType?: string): number {
  if (!mimeType) return GEMINI_DEFAULT_OUTPUT_SAMPLE_RATE;
  const match = mimeType.match(/rate\s*=\s*(\d+)/i);
  if (!match) return GEMINI_DEFAULT_OUTPUT_SAMPLE_RATE;
  const parsed = Number.parseInt(match[1], 10);
  if (Number.isFinite(parsed) && parsed >= 8000 && parsed <= 96000) {
    return parsed;
  }
  return GEMINI_DEFAULT_OUTPUT_SAMPLE_RATE;
}

function computeRms(samples: Float32Array): number {
  if (samples.length === 0) return 0;
  let sum = 0;
  for (let i = 0; i < samples.length; i += 1) {
    sum += samples[i] * samples[i];
  }
  return Math.sqrt(sum / samples.length);
}

function safeParseJsonObject(raw: unknown): Record<string, unknown> {
  if (raw && typeof raw === "object" && !Array.isArray(raw)) {
    return raw as Record<string, unknown>;
  }
  if (typeof raw === "string") {
    const trimmed = raw.trim();
    if (!trimmed) return {};
    try {
      const parsed = JSON.parse(trimmed) as unknown;
      if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
        return parsed as Record<string, unknown>;
      }
    } catch {
      return {};
    }
  }
  return {};
}

export class RealtimeVoiceClient {
  private readonly barCount: number;
  private readonly baseUrl?: string;
  private readonly options: RealtimeVoiceClientOptions;

  private state: RealtimeVoiceState = "disconnected";
  private session: RealtimeSessionResponse | null = null;
  private connectGen = 0;
  private activeTools = 0;

  // Shared microphone + waveform visualizer resources
  private localStream: MediaStream | null = null;
  private meterAudioContext: AudioContext | null = null;
  private localAnalyser: AnalyserNode | null = null;
  private remoteAnalyser: AnalyserNode | null = null;
  private smoothedBars: number[];
  private rafId: number | null = null;

  // OpenAI Realtime WebRTC state
  private peerConnection: RTCPeerConnection | null = null;
  private dataChannel: RTCDataChannel | null = null;
  private remoteAudioEl: HTMLAudioElement | null = null;
  private assistantTranscriptBuf = "";
  private webrtcDisconnectTimer: ReturnType<typeof setTimeout> | null = null;

  // Gemini Live WebSocket state
  private ws: WebSocket | null = null;
  private geminiSetupComplete = false;
  private geminiSuppressPlaybackUntilTurnEnd = false;
  private captureAudioContext: AudioContext | null = null;
  private captureWorkletNode: AudioWorkletNode | null = null;
  private captureWorkletUrl: string | null = null;
  private captureScriptNode: ScriptProcessorNode | null = null;
  private captureSourceNode: MediaStreamAudioSourceNode | null = null;
  private captureSilentGain: GainNode | null = null;
  private playbackAudioContext: AudioContext | null = null;
  private playbackAnalyser: AnalyserNode | null = null;
  private activePlaybackNodes = new Set<AudioBufferSourceNode>();
  private nextPlaybackTime = 0;
  private consecutiveBargeInFrames = 0;
  private geminiUserTranscriptBuf = "";
  private geminiAssistantTranscriptBuf = "";

  constructor(options: RealtimeVoiceClientOptions = {}) {
    this.options = options;
    this.barCount = options.barCount ?? DEFAULT_BAR_COUNT;
    this.baseUrl = options.baseUrl;
    this.smoothedBars = new Array<number>(this.barCount).fill(0);
  }

  public getState(): RealtimeVoiceState {
    return this.state;
  }

  public getSession(): RealtimeSessionResponse | null {
    return this.session;
  }

  public async connect(
    sessionOrRequest?: RealtimeSessionResponse | RealtimeSessionRequest
  ): Promise<RealtimeSessionResponse> {
    this.disconnect();
    const gen = ++this.connectGen;
    this.setState("connecting");

    let session: RealtimeSessionResponse;
    try {
      if (isSessionResponse(sessionOrRequest)) {
        session = sessionOrRequest;
      } else {
        session = await createRealtimeVoiceSession(sessionOrRequest ?? { provider: "auto" }, {
          baseUrl: this.baseUrl,
        });
      }
    } catch (err) {
      if (this.connectGen === gen) {
        const msg = err instanceof Error ? err.message : "Failed to initialize realtime voice session.";
        this.setState("error", msg);
        this.options.onError?.(msg);
      }
      throw err;
    }

    if (this.connectGen !== gen) {
      return session;
    }

    this.session = session;

    try {
      if (session.transport === "webrtc" || session.provider === "openai") {
        await this.connectOpenAiWebRtc(session, gen);
      } else if (session.transport === "websocket" || session.provider === "gemini") {
        await this.connectGeminiLiveWs(session, gen);
      } else {
        throw new Error(`Unsupported realtime transport: ${session.transport}`);
      }
      return session;
    } catch (err) {
      if (this.connectGen === gen) {
        const msg = err instanceof Error ? err.message : "Failed to connect live realtime voice.";
        this.cleanupResources();
        this.setState("error", msg);
        this.options.onError?.(msg);
      }
      throw err;
    }
  }

  /**
   * Immediately interrupts active assistant speech (barge-in) and returns to listening.
   */
  public interrupt(): void {
    if (this.state === "disconnected") return;

    if (this.dataChannel && this.dataChannel.readyState === "open") {
      try {
        this.dataChannel.send(JSON.stringify({ type: "response.cancel" }));
        this.dataChannel.send(JSON.stringify({ type: "output_audio_buffer.clear" }));
      } catch {
        // ignore channel write errors during teardown
      }
      if (this.assistantTranscriptBuf.trim()) {
        this.options.onTranscript?.("assistant", this.assistantTranscriptBuf.trim(), true);
        this.assistantTranscriptBuf = "";
      }
      if (this.activeTools === 0) {
        this.setState("listening");
      }
      return;
    }

    if (this.ws && this.ws.readyState === WebSocket.OPEN) {
      this.geminiSuppressPlaybackUntilTurnEnd = true;
      this.cancelGeminiPlayback();
      if (this.geminiAssistantTranscriptBuf.trim()) {
        this.options.onTranscript?.("assistant", this.geminiAssistantTranscriptBuf.trim(), true);
        this.geminiAssistantTranscriptBuf = "";
      }
      if (this.activeTools === 0) {
        this.setState("listening");
      }
    }
  }

  /**
   * Sends a short text prompt into the active realtime session (e.g. quick "Brief Me").
   */
  public sendTextMessage(text: string): boolean {
    const clean = text.trim();
    if (!clean) return false;

    if (this.dataChannel && this.dataChannel.readyState === "open") {
      try {
        this.dataChannel.send(
          JSON.stringify({
            type: "conversation.item.create",
            item: {
              type: "message",
              role: "user",
              content: [{ type: "input_text", text: clean }],
            },
          })
        );
        this.dataChannel.send(JSON.stringify({ type: "response.create" }));
        return true;
      } catch {
        return false;
      }
    }

    if (this.ws && this.ws.readyState === WebSocket.OPEN && this.geminiSetupComplete) {
      try {
        this.geminiSuppressPlaybackUntilTurnEnd = false;
        this.ws.send(
          JSON.stringify({
            clientContent: {
              turns: [{ role: "user", parts: [{ text: clean }] }],
              turnComplete: true,
            },
          })
        );
        return true;
      } catch {
        return false;
      }
    }

    return false;
  }

  public disconnect(): void {
    this.connectGen += 1;
    const wasDisconnected = this.state === "disconnected";
    this.cleanupResources();
    this.session = null;
    this.activeTools = 0;
    this.assistantTranscriptBuf = "";
    this.geminiUserTranscriptBuf = "";
    this.geminiAssistantTranscriptBuf = "";
    this.geminiSuppressPlaybackUntilTurnEnd = false;
    this.emitZeroLevels();
    if (!wasDisconnected) {
      this.setState("disconnected");
    }
  }

  private clearWebRtcDisconnectTimer(): void {
    if (this.webrtcDisconnectTimer !== null) {
      globalThis.clearTimeout(this.webrtcDisconnectTimer);
      this.webrtcDisconnectTimer = null;
    }
  }

  // -------------------------------------------------------------------------
  // OpenAI Realtime WebRTC
  // -------------------------------------------------------------------------

  private async connectOpenAiWebRtc(
    session: RealtimeSessionResponse,
    gen: number
  ): Promise<void> {
    if (typeof RTCPeerConnection === "undefined") {
      throw new Error("WebRTC is not supported in this browser environment.");
    }
    if (!session.client_secret) {
      throw new Error("Missing OpenAI Realtime ephemeral client secret.");
    }

    const stream = await this.acquireMicrophone();
    if (this.connectGen !== gen) {
      this.stopStreamTracks(stream);
      return;
    }
    this.localStream = stream;
    this.setupLocalWaveformMeter(stream);

    const pc = new RTCPeerConnection();
    this.peerConnection = pc;

    const remoteAudio = document.createElement("audio");
    remoteAudio.autoplay = true;
    remoteAudio.setAttribute("playsinline", "true");
    this.remoteAudioEl = remoteAudio;

    pc.ontrack = (event) => {
      if (this.connectGen !== gen) return;
      const [remoteStream] = event.streams;
      if (remoteStream) {
        remoteAudio.srcObject = remoteStream;
        void remoteAudio.play().catch(() => undefined);
        this.attachRemoteWaveformAnalyser(remoteStream);
      }
    };

    pc.onconnectionstatechange = () => {
      if (this.connectGen !== gen) return;
      if (pc.connectionState === "connected") {
        this.clearWebRtcDisconnectTimer();
        return;
      }
      if (pc.connectionState === "failed") {
        this.clearWebRtcDisconnectTimer();
        const msg = "OpenAI Realtime WebRTC connection failed.";
        this.cleanupResources();
        this.setState("error", msg);
        this.options.onError?.(msg);
      } else if (pc.connectionState === "closed") {
        this.clearWebRtcDisconnectTimer();
        if (this.state !== "disconnected" && this.state !== "error") {
          this.disconnect();
        }
      } else if (pc.connectionState === "disconnected") {
        if (
          this.webrtcDisconnectTimer === null &&
          this.state !== "disconnected" &&
          this.state !== "error"
        ) {
          const graceMs = this.options.webrtcDisconnectGraceMs ?? WEBRTC_DISCONNECTED_GRACE_MS;
          this.webrtcDisconnectTimer = globalThis.setTimeout(() => {
            this.webrtcDisconnectTimer = null;
            if (this.connectGen !== gen) return;
            if (
              this.peerConnection === pc &&
              pc.connectionState === "disconnected" &&
              this.state !== "disconnected" &&
              this.state !== "error"
            ) {
              this.disconnect();
            }
          }, graceMs);
        }
      }
    };

    for (const track of stream.getAudioTracks()) {
      pc.addTrack(track, stream);
    }

    const dc = pc.createDataChannel("oai-events");
    this.dataChannel = dc;

    dc.onopen = () => {
      if (this.connectGen !== gen) return;
      this.setState("connected");
      try {
        dc.send(
          JSON.stringify({
            type: "session.update",
            session: {
              instructions: session.instructions,
              voice: session.voice,
              tools: session.tools,
              tool_choice: "auto",
              modalities: ["audio", "text"],
              input_audio_transcription: { model: "whisper-1" },
              turn_detection: {
                type: "server_vad",
                create_response: true,
                interrupt_response: true,
              },
            },
          })
        );
      } catch {
        // Session already configured at mint time; continue cleanly.
      }
      this.setState("listening");
    };

    dc.onmessage = (event) => {
      if (this.connectGen !== gen) return;
      if (typeof event.data !== "string") return;
      this.handleOpenAiEvent(event.data, gen);
    };

    dc.onerror = () => {
      if (this.connectGen !== gen) return;
      this.options.onError?.("OpenAI Realtime data channel encountered an error.");
    };

    dc.onclose = () => {
      if (this.connectGen !== gen) return;
      if (this.state !== "disconnected" && this.state !== "error") {
        this.disconnect();
      }
    };

    const offer = await pc.createOffer();
    await pc.setLocalDescription(offer);
    if (this.connectGen !== gen) return;

    const sdpUrl =
      session.endpoint_url ||
      `https://api.openai.com/v1/realtime?model=${encodeURIComponent(session.model)}`;

    const sdpResp = await fetch(sdpUrl, {
      method: "POST",
      body: offer.sdp,
      headers: {
        Authorization: `Bearer ${session.client_secret}`,
        "Content-Type": "application/sdp",
      },
    });

    if (this.connectGen !== gen) return;

    if (!sdpResp.ok) {
      const errText = await sdpResp.text().catch(() => "");
      throw new Error(
        `OpenAI Realtime WebRTC handshake failed (HTTP ${sdpResp.status})${
          errText ? `: ${errText.slice(0, 180)}` : ""
        }`
      );
    }

    const answerSdp = await sdpResp.text();
    if (this.connectGen !== gen) return;

    await pc.setRemoteDescription({ type: "answer", sdp: answerSdp });
    this.startWaveformLoop();
  }

  private handleOpenAiEvent(raw: string, gen: number): void {
    let evt: Record<string, unknown>;
    try {
      evt = JSON.parse(raw) as Record<string, unknown>;
    } catch {
      return;
    }

    const type = typeof evt.type === "string" ? evt.type : "";
    switch (type) {
      case "input_audio_buffer.speech_started": {
        // Server VAD detected user speech -> barge-in
        if (this.assistantTranscriptBuf.trim()) {
          this.options.onTranscript?.("assistant", this.assistantTranscriptBuf.trim(), true);
          this.assistantTranscriptBuf = "";
        }
        if (this.activeTools === 0) {
          this.setState("listening");
        }
        break;
      }

      case "conversation.item.input_audio_transcription.completed": {
        const transcript = typeof evt.transcript === "string" ? evt.transcript.trim() : "";
        if (transcript) {
          this.options.onTranscript?.("user", transcript, true);
        }
        break;
      }

      case "response.audio_transcript.delta":
      case "response.output_audio_transcript.delta": {
        const delta = typeof evt.delta === "string" ? evt.delta : "";
        if (delta) {
          this.assistantTranscriptBuf += delta;
          this.options.onTranscript?.("assistant", this.assistantTranscriptBuf, false);
        }
        if (this.activeTools === 0 && this.state !== "speaking") {
          this.setState("speaking");
        }
        break;
      }

      case "response.audio_transcript.done":
      case "response.output_audio_transcript.done": {
        const finalText =
          (typeof evt.transcript === "string" && evt.transcript.trim()) ||
          this.assistantTranscriptBuf.trim();
        this.assistantTranscriptBuf = "";
        if (finalText) {
          this.options.onTranscript?.("assistant", finalText, true);
        }
        break;
      }

      case "response.audio.delta":
      case "response.output_audio.delta":
      case "output_audio_buffer.started": {
        if (this.activeTools === 0 && this.state !== "speaking") {
          this.setState("speaking");
        }
        break;
      }

      case "response.done":
      case "output_audio_buffer.stopped": {
        if (this.assistantTranscriptBuf.trim()) {
          this.options.onTranscript?.("assistant", this.assistantTranscriptBuf.trim(), true);
          this.assistantTranscriptBuf = "";
        }
        if (this.activeTools === 0 && this.state !== "disconnected" && this.state !== "error") {
          this.setState("listening");
        }
        break;
      }

      case "response.function_call_arguments.done": {
        const callId = typeof evt.call_id === "string" ? evt.call_id : "";
        const toolName = typeof evt.name === "string" ? evt.name : "";
        const args = safeParseJsonObject(evt.arguments);
        if (callId && toolName) {
          void this.executeOpenAiToolCall(callId, toolName, args, gen);
        }
        break;
      }

      case "error": {
        const errObj = evt.error as Record<string, unknown> | undefined;
        const msg =
          (typeof errObj?.message === "string" && errObj.message) ||
          "OpenAI Realtime session reported an error.";
        this.options.onError?.(msg);
        break;
      }

      default:
        break;
    }
  }

  private async executeOpenAiToolCall(
    callId: string,
    toolName: string,
    args: Record<string, unknown>,
    gen: number
  ): Promise<void> {
    this.activeTools += 1;
    this.setState("tool_running", toolName);
    this.options.onToolActivity?.(toolName, "running");

    try {
      const res = await invokeRealtimeVoiceTool(toolName, args, { baseUrl: this.baseUrl });
      if (this.connectGen !== gen) return;

      this.options.onToolActivity?.(
        toolName,
        res.ok ? "completed" : "error",
        res.spoken_summary ?? res.error
      );

      if (this.dataChannel && this.dataChannel.readyState === "open") {
        this.dataChannel.send(
          JSON.stringify({
            type: "conversation.item.create",
            item: {
              type: "function_call_output",
              call_id: callId,
              output: JSON.stringify(res),
            },
          })
        );
        this.dataChannel.send(JSON.stringify({ type: "response.create" }));
      }
    } catch (err) {
      if (this.connectGen !== gen) return;
      const msg = err instanceof Error ? err.message : "Tool execution failed.";
      this.options.onToolActivity?.(toolName, "error", msg);
      if (this.dataChannel && this.dataChannel.readyState === "open") {
        this.dataChannel.send(
          JSON.stringify({
            type: "conversation.item.create",
            item: {
              type: "function_call_output",
              call_id: callId,
              output: JSON.stringify({ ok: false, tool: toolName, error: msg }),
            },
          })
        );
        this.dataChannel.send(JSON.stringify({ type: "response.create" }));
      }
    } finally {
      this.activeTools = Math.max(0, this.activeTools - 1);
      if (this.connectGen === gen && this.activeTools === 0 && this.state === "tool_running") {
        this.setState("listening");
      }
    }
  }

  // -------------------------------------------------------------------------
  // Gemini Live WebSocket (`BidiGenerateContent`)
  // -------------------------------------------------------------------------

  private async connectGeminiLiveWs(
    session: RealtimeSessionResponse,
    gen: number
  ): Promise<void> {
    if (typeof WebSocket === "undefined") {
      throw new Error("WebSocket is not supported in this browser environment.");
    }
    if (!session.ws_url) {
      throw new Error("Missing Gemini Live WebSocket URL.");
    }

    const fullWsUrl = buildGeminiProxyWsUrl(session.ws_url, {
      baseUrl: this.baseUrl,
    });

    const stream = await this.acquireMicrophone();
    if (this.connectGen !== gen) {
      this.stopStreamTracks(stream);
      return;
    }
    this.localStream = stream;
    this.setupLocalWaveformMeter(stream);
    this.initGeminiPlaybackContext();

    await new Promise<void>((resolve, reject) => {
      let settled = false;
      const ws = new WebSocket(fullWsUrl);
      this.ws = ws;
      this.geminiSetupComplete = false;

      ws.onopen = () => {
        if (this.connectGen !== gen) {
          ws.close();
          return;
        }
        this.geminiSuppressPlaybackUntilTurnEnd = false;
        const modelPath = session.model.startsWith("models/")
          ? session.model
          : `models/${session.model}`;

        const setupPayload: Record<string, unknown> = {
          model: modelPath,
          generationConfig: {
            responseModalities: ["AUDIO"],
            speechConfig: {
              voiceConfig: {
                prebuiltVoiceConfig: {
                  voiceName: session.voice || "Aoede",
                },
              },
            },
          },
          systemInstruction: {
            parts: [{ text: session.instructions }],
          },
          inputAudioTranscription: {},
          outputAudioTranscription: {},
        };

        if (session.tools.length > 0) {
          setupPayload.tools = [{ functionDeclarations: session.tools }];
        }

        try {
          ws.send(JSON.stringify({ setup: setupPayload }));
        } catch (sendErr) {
          if (!settled) {
            settled = true;
            reject(sendErr instanceof Error ? sendErr : new Error("Failed to send Gemini Live setup."));
          }
          return;
        }

        this.setState("connected");
        void this.startGeminiMicCapture(stream, gen)
          .then(() => {
            this.startWaveformLoop();
            if (!settled) {
              settled = true;
              resolve();
            }
          })
          .catch((capErr) => {
            if (!settled) {
              settled = true;
              reject(capErr instanceof Error ? capErr : new Error("Failed to start microphone PCM capture."));
            }
          });
      };

      ws.onmessage = (event) => {
        if (this.connectGen !== gen) return;
        void this.handleGeminiWsMessage(event.data, gen);
      };

      ws.onerror = () => {
        if (this.connectGen !== gen) return;
        const msg = "Gemini Live WebSocket connection error.";
        if (!settled) {
          settled = true;
          reject(new Error(msg));
        } else {
          this.cleanupResources();
          this.setState("error", msg);
          this.options.onError?.(msg);
        }
      };

      ws.onclose = (closeEvent) => {
        if (this.connectGen !== gen) return;
        if (!settled) {
          settled = true;
          const reason = closeEvent.reason
            ? `Gemini Live closed (${closeEvent.code}): ${closeEvent.reason}`
            : `Gemini Live WebSocket closed (code ${closeEvent.code}).`;
          reject(new Error(reason));
        } else if (this.state !== "disconnected" && this.state !== "error") {
          this.disconnect();
        }
      };
    });
  }

  private async startGeminiMicCapture(stream: MediaStream, gen: number): Promise<void> {
    const AudioCtx = getAudioContextCtor();
    if (!AudioCtx) {
      throw new Error("Web Audio API is unavailable for Gemini Live PCM capture.");
    }

    const ctx = new AudioCtx();
    this.captureAudioContext = ctx;
    if (ctx.state === "suspended") {
      await ctx.resume().catch(() => undefined);
    }

    const source = ctx.createMediaStreamSource(stream);
    this.captureSourceNode = source;

    const silentGain = ctx.createGain();
    silentGain.gain.value = 0;
    silentGain.connect(ctx.destination);
    this.captureSilentGain = silentGain;

    const handlePcmFrame = (floatSamples: Float32Array) => {
      if (this.connectGen !== gen) return;
      if (!this.ws || this.ws.readyState !== WebSocket.OPEN || !this.geminiSetupComplete) {
        return;
      }

      // Instant local barge-in when user speaks over Gemini audio output
      if (this.state === "speaking" && this.activePlaybackNodes.size > 0) {
        const rms = computeRms(floatSamples);
        if (rms >= GEMINI_LOCAL_BARGE_IN_RMS) {
          this.consecutiveBargeInFrames += 1;
          if (this.consecutiveBargeInFrames >= GEMINI_LOCAL_BARGE_IN_FRAMES) {
            this.consecutiveBargeInFrames = 0;
            this.geminiSuppressPlaybackUntilTurnEnd = true;
            this.cancelGeminiPlayback();
            if (this.activeTools === 0) {
              this.setState("listening");
            }
          }
        } else {
          this.consecutiveBargeInFrames = 0;
        }
      } else {
        this.consecutiveBargeInFrames = 0;
      }

      const pcm16k = downsampleFloat32(floatSamples, ctx.sampleRate, GEMINI_INPUT_SAMPLE_RATE);
      const base64Pcm = float32ToPcm16Base64(pcm16k);
      try {
        this.ws.send(
          JSON.stringify({
            realtimeInput: {
              mediaChunks: [
                {
                  mimeType: `audio/pcm;rate=${GEMINI_INPUT_SAMPLE_RATE}`,
                  data: base64Pcm,
                },
              ],
            },
          })
        );
      } catch {
        // WebSocket may be closing
      }
    };

    // Prefer AudioWorkletNode; gracefully fall back to ScriptProcessorNode if blocked or unsupported
    let workletAttached = false;
    if (
      ctx.audioWorklet &&
      typeof AudioWorkletNode !== "undefined" &&
      typeof Blob !== "undefined" &&
      typeof URL !== "undefined"
    ) {
      try {
        const blob = new Blob([PCM_CAPTURE_WORKLET_SOURCE], {
          type: "application/javascript",
        });
        const workletUrl = URL.createObjectURL(blob);
        this.captureWorkletUrl = workletUrl;
        await ctx.audioWorklet.addModule(workletUrl);
        if (this.connectGen !== gen) return;

        const workletNode = new AudioWorkletNode(ctx, "jarvis-pcm-capture");
        workletNode.port.onmessage = (msgEvent) => {
          if (msgEvent.data instanceof ArrayBuffer) {
            handlePcmFrame(new Float32Array(msgEvent.data));
          }
        };
        source.connect(workletNode);
        workletNode.connect(silentGain);
        this.captureWorkletNode = workletNode;
        workletAttached = true;
      } catch {
        // Fall through to ScriptProcessorNode fallback
      }
    }

    if (!workletAttached) {
      const processor = ctx.createScriptProcessor(4096, 1, 1);
      processor.onaudioprocess = (audioEvent) => {
        const inputData = audioEvent.inputBuffer.getChannelData(0);
        handlePcmFrame(new Float32Array(inputData));
      };
      source.connect(processor);
      processor.connect(silentGain);
      this.captureScriptNode = processor;
    }
  }

  private initGeminiPlaybackContext(): void {
    const AudioCtx = getAudioContextCtor();
    if (!AudioCtx) return;
    const ctx = new AudioCtx();
    this.playbackAudioContext = ctx;
    const analyser = ctx.createAnalyser();
    analyser.fftSize = 256;
    analyser.smoothingTimeConstant = 0.72;
    analyser.connect(ctx.destination);
    this.playbackAnalyser = analyser;
    this.nextPlaybackTime = 0;
  }

  private enqueueGeminiPcmAudio(base64Pcm: string, mimeType?: string): void {
    if (this.geminiSuppressPlaybackUntilTurnEnd) {
      return;
    }
    const ctx = this.playbackAudioContext;
    if (!ctx) return;
    if (ctx.state === "suspended") {
      void ctx.resume().catch(() => undefined);
    }

    const samples = base64ToPcm16Float32(base64Pcm);
    if (samples.length === 0) return;

    const sampleRate = parsePcmSampleRate(mimeType);
    const audioBuffer = ctx.createBuffer(1, samples.length, sampleRate);
    audioBuffer.getChannelData(0).set(samples);

    const source = ctx.createBufferSource();
    source.buffer = audioBuffer;
    if (this.playbackAnalyser) {
      source.connect(this.playbackAnalyser);
    } else {
      source.connect(ctx.destination);
    }

    const now = ctx.currentTime;
    const startAt = Math.max(now + 0.01, this.nextPlaybackTime);
    this.nextPlaybackTime = startAt + audioBuffer.duration;
    this.activePlaybackNodes.add(source);

    if (this.activeTools === 0 && this.state !== "speaking") {
      this.setState("speaking");
    }

    source.onended = () => {
      this.activePlaybackNodes.delete(source);
      if (
        this.activePlaybackNodes.size === 0 &&
        this.activeTools === 0 &&
        this.state === "speaking"
      ) {
        this.nextPlaybackTime = 0;
        this.setState("listening");
      }
    };

    try {
      source.start(startAt);
    } catch {
      this.activePlaybackNodes.delete(source);
    }
  }

  private cancelGeminiPlayback(): void {
    for (const node of this.activePlaybackNodes) {
      try {
        node.onended = null;
        node.stop();
        node.disconnect();
      } catch {
        // ignore already-stopped nodes
      }
    }
    this.activePlaybackNodes.clear();
    this.nextPlaybackTime = 0;
  }

  private async handleGeminiWsMessage(rawData: unknown, gen: number): Promise<void> {
    let textPayload: string;
    if (typeof rawData === "string") {
      textPayload = rawData;
    } else if (rawData instanceof Blob) {
      textPayload = await rawData.text();
    } else if (rawData instanceof ArrayBuffer) {
      textPayload = new TextDecoder().decode(rawData);
    } else {
      return;
    }

    if (this.connectGen !== gen) return;

    let msg: Record<string, unknown>;
    try {
      msg = JSON.parse(textPayload) as Record<string, unknown>;
    } catch {
      return;
    }

    if (msg.setupComplete) {
      this.geminiSetupComplete = true;
      this.setState("listening");
      return;
    }

    const serverContent = msg.serverContent as Record<string, unknown> | undefined;
    if (serverContent) {
      if (serverContent.interrupted) {
        this.cancelGeminiPlayback();
        this.geminiSuppressPlaybackUntilTurnEnd = false;
        if (this.geminiAssistantTranscriptBuf.trim()) {
          this.options.onTranscript?.("assistant", this.geminiAssistantTranscriptBuf.trim(), true);
          this.geminiAssistantTranscriptBuf = "";
        }
        if (this.activeTools === 0) {
          this.setState("listening");
        }
      }

      const inputTx = serverContent.inputTranscription as Record<string, unknown> | undefined;
      if (inputTx) {
        if (typeof inputTx.text === "string" && inputTx.text) {
          this.geminiUserTranscriptBuf += inputTx.text;
          const cleanUser = this.geminiUserTranscriptBuf.trim();
          if (cleanUser) {
            this.options.onTranscript?.("user", cleanUser, Boolean(inputTx.finished));
          }
          if (inputTx.finished) {
            this.geminiUserTranscriptBuf = "";
          }
        } else if (inputTx.finished && this.geminiUserTranscriptBuf.trim()) {
          this.options.onTranscript?.("user", this.geminiUserTranscriptBuf.trim(), true);
          this.geminiUserTranscriptBuf = "";
        }
      }

      const outputTx = serverContent.outputTranscription as Record<string, unknown> | undefined;
      const modelTurn = serverContent.modelTurn as Record<string, unknown> | undefined;
      if ((outputTx || modelTurn) && this.geminiUserTranscriptBuf.trim()) {
        this.options.onTranscript?.("user", this.geminiUserTranscriptBuf.trim(), true);
        this.geminiUserTranscriptBuf = "";
      }

      if (typeof outputTx?.text === "string" && outputTx.text) {
        this.geminiAssistantTranscriptBuf += outputTx.text;
        this.options.onTranscript?.(
          "assistant",
          this.geminiAssistantTranscriptBuf.trim(),
          Boolean(outputTx.finished)
        );
        if (outputTx.finished) {
          this.geminiAssistantTranscriptBuf = "";
        }
      }

      const parts = Array.isArray(modelTurn?.parts) ? modelTurn.parts : [];
      for (const rawPart of parts) {
        if (!rawPart || typeof rawPart !== "object") continue;
        const part = rawPart as Record<string, unknown>;
        const inlineData = part.inlineData as Record<string, unknown> | undefined;
        if (typeof inlineData?.data === "string" && inlineData.data) {
          const mimeType = typeof inlineData.mimeType === "string" ? inlineData.mimeType : undefined;
          if (!mimeType || mimeType.toLowerCase().startsWith("audio/pcm")) {
            this.enqueueGeminiPcmAudio(inlineData.data, mimeType);
          }
        } else if (typeof part.text === "string" && part.text.trim() && !outputTx) {
          this.geminiAssistantTranscriptBuf += part.text;
          this.options.onTranscript?.("assistant", this.geminiAssistantTranscriptBuf.trim(), false);
        }
      }

      if (serverContent.turnComplete) {
        this.geminiSuppressPlaybackUntilTurnEnd = false;
        if (this.geminiUserTranscriptBuf.trim()) {
          this.options.onTranscript?.("user", this.geminiUserTranscriptBuf.trim(), true);
          this.geminiUserTranscriptBuf = "";
        }
        if (this.geminiAssistantTranscriptBuf.trim()) {
          this.options.onTranscript?.("assistant", this.geminiAssistantTranscriptBuf.trim(), true);
          this.geminiAssistantTranscriptBuf = "";
        }
        if (this.activePlaybackNodes.size === 0 && this.activeTools === 0) {
          this.setState("listening");
        }
      }
    }

    const toolCall = msg.toolCall as Record<string, unknown> | undefined;
    const functionCalls = Array.isArray(toolCall?.functionCalls) ? toolCall.functionCalls : [];
    if (functionCalls.length > 0) {
      void this.executeGeminiToolCalls(
        functionCalls.filter(
          (fc): fc is Record<string, unknown> => Boolean(fc && typeof fc === "object")
        ),
        gen
      );
    }
  }

  private async executeGeminiToolCalls(
    calls: Array<Record<string, unknown>>,
    gen: number
  ): Promise<void> {
    this.activeTools += calls.length;
    const firstName = typeof calls[0]?.name === "string" ? calls[0].name : "tool";
    this.setState("tool_running", firstName);

    const functionResponses: Array<Record<string, unknown>> = [];

    for (const call of calls) {
      const toolName = typeof call.name === "string" ? call.name : "";
      const callId = typeof call.id === "string" ? call.id : undefined;
      const args = safeParseJsonObject(call.args);

      if (!toolName) {
        this.activeTools = Math.max(0, this.activeTools - 1);
        continue;
      }

      this.options.onToolActivity?.(toolName, "running");
      try {
        const res = await invokeRealtimeVoiceTool(toolName, args, { baseUrl: this.baseUrl });
        if (this.connectGen !== gen) return;
        this.options.onToolActivity?.(
          toolName,
          res.ok ? "completed" : "error",
          res.spoken_summary ?? res.error
        );
        functionResponses.push({
          ...(callId ? { id: callId } : {}),
          name: toolName,
          response: {
            ok: res.ok,
            spoken_summary: res.spoken_summary ?? null,
            result: res.result ?? null,
            error: res.error ?? null,
          },
        });
      } catch (err) {
        if (this.connectGen !== gen) return;
        const msg = err instanceof Error ? err.message : "Tool execution failed.";
        this.options.onToolActivity?.(toolName, "error", msg);
        functionResponses.push({
          ...(callId ? { id: callId } : {}),
          name: toolName,
          response: {
            ok: false,
            error: msg,
          },
        });
      } finally {
        this.activeTools = Math.max(0, this.activeTools - 1);
      }
    }

    if (this.connectGen !== gen) return;

    if (functionResponses.length > 0 && this.ws && this.ws.readyState === WebSocket.OPEN) {
      try {
        this.ws.send(
          JSON.stringify({
            toolResponse: {
              functionResponses,
            },
          })
        );
      } catch {
        // ignore if socket closed mid-tool
      }
    }

    if (this.activeTools === 0 && this.state === "tool_running") {
      this.setState(this.activePlaybackNodes.size > 0 ? "speaking" : "listening");
    }
  }

  // -------------------------------------------------------------------------
  // Shared Audio Metering & Cleanup Helpers
  // -------------------------------------------------------------------------

  private async acquireMicrophone(): Promise<MediaStream> {
    if (
      typeof navigator === "undefined" ||
      !navigator.mediaDevices ||
      typeof navigator.mediaDevices.getUserMedia !== "function"
    ) {
      throw new Error("Microphone capture is not supported in this browser environment.");
    }
    try {
      return await navigator.mediaDevices.getUserMedia({
        audio: {
          echoCancellation: true,
          noiseSuppression: true,
          autoGainControl: true,
          channelCount: 1,
        },
      });
    } catch (err) {
      const name = err instanceof DOMException ? err.name : "";
      if (name === "NotAllowedError" || name === "PermissionDeniedError") {
        throw new Error(
          "Microphone permission was denied. Allow microphone access to use Live Realtime Voice."
        );
      }
      if (name === "NotFoundError" || name === "DevicesNotFoundError") {
        throw new Error("No microphone was found on this device.");
      }
      throw new Error(
        err instanceof Error ? err.message : "Failed to access microphone for Live Realtime Voice."
      );
    }
  }

  private setupLocalWaveformMeter(stream: MediaStream): void {
    const AudioCtx = getAudioContextCtor();
    if (!AudioCtx) return;
    try {
      const ctx = new AudioCtx();
      this.meterAudioContext = ctx;
      const source = ctx.createMediaStreamSource(stream);
      const analyser = ctx.createAnalyser();
      analyser.fftSize = 256;
      analyser.smoothingTimeConstant = 0.72;
      source.connect(analyser);
      this.localAnalyser = analyser;
    } catch {
      this.localAnalyser = null;
    }
  }

  private attachRemoteWaveformAnalyser(stream: MediaStream): void {
    const ctx = this.meterAudioContext;
    if (!ctx) return;
    try {
      const source = ctx.createMediaStreamSource(stream);
      const analyser = ctx.createAnalyser();
      analyser.fftSize = 256;
      analyser.smoothingTimeConstant = 0.72;
      source.connect(analyser);
      this.remoteAnalyser = analyser;
    } catch {
      this.remoteAnalyser = null;
    }
  }

  private startWaveformLoop(): void {
    if (this.rafId !== null) {
      window.cancelAnimationFrame(this.rafId);
      this.rafId = null;
    }

    const tick = () => {
      if (this.state === "disconnected" || this.state === "error") {
        this.rafId = null;
        return;
      }

      const activeAnalyser =
        this.state === "speaking"
          ? this.remoteAnalyser ?? this.playbackAnalyser ?? this.localAnalyser
          : this.localAnalyser;

      if (activeAnalyser) {
        const freqData = new Uint8Array(activeAnalyser.frequencyBinCount);
        const timeData = new Uint8Array(activeAnalyser.fftSize);
        activeAnalyser.getByteFrequencyData(freqData);
        activeAnalyser.getByteTimeDomainData(timeData);

        let sumSquares = 0;
        for (let i = 0; i < timeData.length; i += 1) {
          const centered = (timeData[i] - 128) / 128;
          sumSquares += centered * centered;
        }
        const rms = Math.sqrt(sumSquares / timeData.length);

        const usableBins = Math.max(this.barCount, Math.floor(freqData.length * 0.65));
        const binsPerBar = Math.max(1, Math.floor(usableBins / this.barCount));
        const bars = new Array<number>(this.barCount);

        for (let b = 0; b < this.barCount; b += 1) {
          const start = b * binsPerBar;
          const end = Math.min(usableBins, start + binsPerBar);
          let peak = 0;
          for (let k = start; k < end; k += 1) {
            if (freqData[k] > peak) peak = freqData[k];
          }
          const rawLevel = Math.min(1, Math.max(peak / 225, rms * 2.3));
          const prev = this.smoothedBars[b] ?? 0;
          const smoothed =
            rawLevel > prev ? prev * 0.35 + rawLevel * 0.65 : prev * 0.72 + rawLevel * 0.28;
          this.smoothedBars[b] = smoothed;
          bars[b] = Number(smoothed.toFixed(3));
        }
        this.options.onAudioLevel?.(bars);
      }

      this.rafId = window.requestAnimationFrame(tick);
    };

    this.rafId = window.requestAnimationFrame(tick);
  }

  private setState(next: RealtimeVoiceState, detail?: string): void {
    this.state = next;
    this.options.onStateChange?.(next, detail);
  }

  private emitZeroLevels(): void {
    this.smoothedBars.fill(0);
    this.options.onAudioLevel?.(new Array<number>(this.barCount).fill(0));
  }

  private stopStreamTracks(stream: MediaStream | null): void {
    if (!stream) return;
    for (const track of stream.getTracks()) {
      try {
        track.stop();
      } catch {
        // ignore
      }
    }
  }

  private cleanupResources(): void {
    this.clearWebRtcDisconnectTimer();

    if (this.rafId !== null) {
      window.cancelAnimationFrame(this.rafId);
      this.rafId = null;
    }

    // OpenAI WebRTC cleanup
    if (this.dataChannel) {
      try {
        this.dataChannel.onopen = null;
        this.dataChannel.onmessage = null;
        this.dataChannel.onerror = null;
        this.dataChannel.onclose = null;
        this.dataChannel.close();
      } catch {
        // ignore
      }
      this.dataChannel = null;
    }
    if (this.peerConnection) {
      try {
        this.peerConnection.ontrack = null;
        this.peerConnection.onconnectionstatechange = null;
        this.peerConnection.close();
      } catch {
        // ignore
      }
      this.peerConnection = null;
    }
    if (this.remoteAudioEl) {
      try {
        this.remoteAudioEl.pause();
        this.remoteAudioEl.srcObject = null;
      } catch {
        // ignore
      }
      this.remoteAudioEl = null;
    }

    // Gemini Live WebSocket & PCM audio cleanup
    this.geminiSetupComplete = false;
    this.geminiSuppressPlaybackUntilTurnEnd = false;
    if (this.ws) {
      try {
        this.ws.onopen = null;
        this.ws.onmessage = null;
        this.ws.onerror = null;
        this.ws.onclose = null;
        if (this.ws.readyState === WebSocket.OPEN || this.ws.readyState === WebSocket.CONNECTING) {
          this.ws.close();
        }
      } catch {
        // ignore
      }
      this.ws = null;
    }

    this.cancelGeminiPlayback();

    if (this.captureWorkletNode) {
      try {
        this.captureWorkletNode.port.onmessage = null;
        this.captureWorkletNode.disconnect();
      } catch {
        // ignore
      }
      this.captureWorkletNode = null;
    }
    if (this.captureWorkletUrl) {
      try {
        URL.revokeObjectURL(this.captureWorkletUrl);
      } catch {
        // ignore
      }
      this.captureWorkletUrl = null;
    }
    if (this.captureScriptNode) {
      try {
        this.captureScriptNode.onaudioprocess = null;
        this.captureScriptNode.disconnect();
      } catch {
        // ignore
      }
      this.captureScriptNode = null;
    }
    if (this.captureSourceNode) {
      try {
        this.captureSourceNode.disconnect();
      } catch {
        // ignore
      }
      this.captureSourceNode = null;
    }
    if (this.captureSilentGain) {
      try {
        this.captureSilentGain.disconnect();
      } catch {
        // ignore
      }
      this.captureSilentGain = null;
    }
    if (this.captureAudioContext) {
      const ctx = this.captureAudioContext;
      this.captureAudioContext = null;
      if (ctx.state !== "closed") {
        ctx.close().catch(() => undefined);
      }
    }
    if (this.playbackAudioContext) {
      const ctx = this.playbackAudioContext;
      this.playbackAudioContext = null;
      this.playbackAnalyser = null;
      if (ctx.state !== "closed") {
        ctx.close().catch(() => undefined);
      }
    }

    // Local mic & meter context cleanup
    this.stopStreamTracks(this.localStream);
    this.localStream = null;
    this.localAnalyser = null;
    this.remoteAnalyser = null;
    if (this.meterAudioContext) {
      const ctx = this.meterAudioContext;
      this.meterAudioContext = null;
      if (ctx.state !== "closed") {
        ctx.close().catch(() => undefined);
      }
    }
  }
}
