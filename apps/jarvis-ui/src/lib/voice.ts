/**
 * Jarvis Voice Engine (Frontend Phases 2 & 3)
 *
 * Provides:
 * - Backend STT API integration (`GET /api/voice/status`, `POST /api/voice/transcribe`)
 * - Markdown-to-speech sanitizer for natural TTS output
 * - `SpeechQueueController` with Edge Natural/Neural voice prioritization and streaming sentence-by-sentence TTS
 * - `AudioRecorderWithVad` with MediaRecorder + Web Audio AnalyserNode (16-bar live waveform + VAD silence trigger)
 * - `BrowserSpeechFallback` wrapper around Web Speech API with explicit error reporting
 * - Spoken approval command recognizer (`approve` / `reject`)
 */

import type { VoiceStatusResponse, VoiceSttProvider } from "../types/jarvis";

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

export type { VoiceStatusResponse, VoiceSttProvider };

export interface TranscribeResponse {
  text: string;
  provider: string;
  duration_ms?: number;
}

export type VoiceModePhase =
  | "idle"
  | "listening"
  | "transcribing"
  | "thinking"
  | "speaking"
  | "waiting_approval";

export type ApprovalVoiceCommand = "approve" | "reject" | null;

// ---------------------------------------------------------------------------
// API Base & Auth Helpers (mirrors apps/jarvis-ui/src/lib/client.ts)
// ---------------------------------------------------------------------------

function getLocalApiToken(): string | null {
  try {
    if (typeof window === "undefined") return null;
    const raw = window.localStorage?.getItem("jarvis_api_token");
    const trimmed = raw?.trim();
    return trimmed ? trimmed : null;
  } catch {
    return null;
  }
}

export function resolveVoiceApiBase(): string {
  if (typeof window !== "undefined") {
    const isTauri = "__TAURI_INTERNALS__" in window || "__TAURI__" in window;
    if (!isTauri) {
      return window.location.origin;
    }
  }
  return "http://127.0.0.1:4789";
}

function buildAuthHeaders(extra?: HeadersInit): Headers {
  const headers = new Headers(extra);
  if (!headers.has("Content-Type")) {
    headers.set("Content-Type", "application/json");
  }
  const token = getLocalApiToken();
  if (token && !headers.has("Authorization")) {
    headers.set("Authorization", `Bearer ${token}`);
  }
  return headers;
}

function extractErrorMessage(rawText: string, status: number): string {
  const trimmed = rawText.trim();
  if (!trimmed) {
    return `Voice request failed (HTTP ${status}).`;
  }
  try {
    const parsed = JSON.parse(trimmed) as { error?: unknown; message?: unknown; detail?: unknown };
    const candidate = parsed.error ?? parsed.message ?? parsed.detail;
    if (typeof candidate === "string" && candidate.trim()) {
      return candidate.trim();
    }
  } catch {
    // Plain text error body
  }
  // Avoid flooding UI with huge HTML error pages
  if (trimmed.length > 260) {
    return `Voice request failed (HTTP ${status}): ${trimmed.slice(0, 240)}...`;
  }
  return trimmed;
}

export function formatSttProviderLabel(provider?: string | null): string {
  switch ((provider || "").toLowerCase()) {
    case "azure_openai":
    case "azure":
      return "Azure OpenAI";
    case "local_whisper":
    case "whisper":
      return "Local Whisper";
    case "openai":
    case "openai_whisper":
      return "OpenAI Whisper";
    case "gemini":
    case "gemini_stt":
      return "Gemini Voice";
    case "custom_openai":
    case "custom":
      return "Custom Voice API";
    case "browser":
    case "web_speech":
    case "none":
    case "":
      return "Browser Dictation";
    default:
      return provider || "Browser Dictation";
  }
}

// ---------------------------------------------------------------------------
// Backend Voice Endpoints
// ---------------------------------------------------------------------------

export const DEFAULT_VOICE_STATUS: VoiceStatusResponse = {
  stt_available: false,
  active_provider: "browser",
  available_providers: [],
  azure_openai_available: false,
  openai_stt_available: false,
  gemini_stt_available: false,
  custom_openai_available: false,
  local_whisper_available: false,
  default_auto_send: false,
  default_auto_speak: false,
  silence_timeout_ms: 1400,
};

export async function fetchVoiceStatus(
  options?: { baseUrl?: string; signal?: AbortSignal }
): Promise<VoiceStatusResponse> {
  const baseUrl = options?.baseUrl ?? resolveVoiceApiBase();
  const resp = await fetch(`${baseUrl}/api/voice/status`, {
    method: "GET",
    headers: buildAuthHeaders(),
    signal: options?.signal,
  });
  if (!resp.ok) {
    const text = await resp.text();
    throw new Error(extractErrorMessage(text, resp.status));
  }
  const data = (await resp.json()) as Partial<VoiceStatusResponse>;
  return {
    stt_available: Boolean(data.stt_available),
    active_provider: data.active_provider ?? (data.stt_available ? "local_whisper" : "browser"),
    available_providers: Array.isArray(data.available_providers) ? data.available_providers : [],
    azure_openai_available: Boolean(data.azure_openai_available),
    openai_stt_available: Boolean(data.openai_stt_available),
    gemini_stt_available: Boolean(data.gemini_stt_available),
    custom_openai_available: Boolean(data.custom_openai_available),
    local_whisper_available: Boolean(data.local_whisper_available),
    default_auto_send: Boolean(data.default_auto_send),
    default_auto_speak: Boolean(data.default_auto_speak),
    silence_timeout_ms:
      typeof data.silence_timeout_ms === "number" && data.silence_timeout_ms >= 300
        ? data.silence_timeout_ms
        : 1400,
  };
}

export function blobToBase64(blob: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onloadend = () => {
      if (typeof reader.result !== "string") {
        reject(new Error("Failed to encode recorded audio."));
        return;
      }
      const commaIndex = reader.result.indexOf(",");
      const base64 = commaIndex >= 0 ? reader.result.slice(commaIndex + 1) : reader.result;
      if (!base64) {
        reject(new Error("Recorded audio buffer was empty."));
        return;
      }
      resolve(base64);
    };
    reader.onerror = () => {
      reject(new Error("Failed to read recorded audio blob."));
    };
    reader.readAsDataURL(blob);
  });
}

export interface TranscribeAudioOptions {
  provider?: string;
  baseUrl?: string;
  signal?: AbortSignal;
}

export async function transcribeAudioBlob(
  blob: Blob,
  language?: string,
  options?: TranscribeAudioOptions
): Promise<TranscribeResponse> {
  if (!blob || blob.size === 0) {
    throw new Error("No audio captured. Please speak closer to the microphone.");
  }

  const audioBase64 = await blobToBase64(blob);
  const baseUrl = options?.baseUrl ?? resolveVoiceApiBase();
  const mimeType = (blob.type || "audio/webm").split(";")[0].trim() || "audio/webm";

  const body: Record<string, string> = {
    audio_base64: audioBase64,
    mime_type: mimeType,
  };
  if (language && language.trim()) {
    body.language = language.trim();
  }
  if (options?.provider && options.provider.trim()) {
    body.provider = options.provider.trim();
  }

  const resp = await fetch(`${baseUrl}/api/voice/transcribe`, {
    method: "POST",
    headers: buildAuthHeaders(),
    body: JSON.stringify(body),
    signal: options?.signal,
  });

  if (!resp.ok) {
    const text = await resp.text();
    throw new Error(extractErrorMessage(text, resp.status));
  }

  const data = (await resp.json()) as TranscribeResponse;
  return {
    text: typeof data.text === "string" ? data.text.trim() : "",
    provider: data.provider || "unknown",
    duration_ms: typeof data.duration_ms === "number" ? data.duration_ms : undefined,
  };
}

// ---------------------------------------------------------------------------
// Markdown-to-Speech Sanitizer
// ---------------------------------------------------------------------------

/**
 * Converts Markdown content into natural, clean spoken text for TTS.
 * - Replaces substantial fenced code blocks with "Code snippet omitted." (skips tiny ones)
 * - Removes markdown tables, HTML tags, URLs, backticks, headings, lists, and emphasis syntax
 * - Preserves link anchor text `[label](url)` -> `label`
 */
export function sanitizeMarkdownForSpeech(markdown: string): string {
  if (!markdown) return "";

  let text = markdown.replace(/\r\n/g, "\n");

  // 1. Strip HTML comments
  text = text.replace(/<!--[\s\S]*?-->/g, " ");

  // 2. Replace fenced code blocks (``` or ~~~)
  text = text.replace(/(```|~~~)[^\n]*\n([\s\S]*?)\1/g, (_match, _fence, body: string) => {
    const trimmed = body.trim();
    const lineCount = trimmed ? trimmed.split("\n").length : 0;
    if (lineCount >= 3 || trimmed.length >= 120) {
      return " Code snippet omitted. ";
    }
    return " ";
  });

  // Also strip any unclosed trailing code fence gracefully
  text = text.replace(/(```|~~~)[\s\S]*$/g, " ");

  // 3. Strip markdown tables (consecutive pipe-delimited rows)
  const lines = text.split("\n");
  const filteredLines: string[] = [];
  let tableRowRun = 0;

  const isTableLine = (line: string): boolean => {
    const trimmed = line.trim();
    if (!trimmed) return false;
    // Separator row like | --- | :---: | or --- | ---
    if (/^\|?(\s*:?-{2,}:?\s*\|)+\s*:?-{2,}:?\s*\|?$/.test(trimmed)) {
      return true;
    }
    // Pipe-delimited data row with at least two pipes
    const pipeCount = (trimmed.match(/\|/g) || []).length;
    return pipeCount >= 2 && (trimmed.startsWith("|") || trimmed.endsWith("|"));
  };

  for (const line of lines) {
    if (isTableLine(line)) {
      tableRowRun += 1;
      continue;
    }
    if (tableRowRun > 0) {
      tableRowRun = 0;
    }
    filteredLines.push(line);
  }
  text = filteredLines.join("\n");

  // 4. Strip reference-style link definitions: [ref]: https://...
  text = text.replace(/^\s*\[[^\]]+\]:\s*\S+.*$/gm, "");

  // 5. Convert images ![alt](url) -> alt (if meaningful) or empty
  text = text.replace(/!\[([^\]]*)\]\([^)]*\)/g, (_m, alt: string) => {
    const cleanAlt = alt.trim();
    return cleanAlt ? ` ${cleanAlt} ` : " ";
  });

  // 6. Convert links [text](url) -> text (and reference links [text][ref] -> text)
  text = text.replace(/\[([^\]]+)\]\((?:[^()]*|\([^()]*\))*\)/g, "$1");
  text = text.replace(/\[([^\]]+)\]\[[^\]]*\]/g, "$1");

  // 7. Strip autolinks <https://...> and bare URLs
  text = text.replace(/<https?:\/\/[^>]+>/gi, " ");
  text = text.replace(/\bhttps?:\/\/[^\s<>()]+/gi, " ");
  text = text.replace(/\bwww\.[^\s<>()]+/gi, " ");

  // 8. Strip inline HTML tags
  text = text.replace(/<\/?[a-zA-Z][^>]*>/g, " ");

  // 9. Strip inline code backticks (`foo` -> foo)
  text = text.replace(/`+([^`]+)`+/g, "$1");

  // 10. Clean headings: remove leading # and ensure natural pause at line end
  text = text.replace(/^\s{0,3}#{1,6}\s+(.+?)\s*#*$/gm, (_m, heading: string) => {
    const clean = heading.trim();
    if (!clean) return "";
    return /[.!?:;]$/.test(clean) ? `${clean}\n` : `${clean}.\n`;
  });

  // 11. Strip horizontal rules
  text = text.replace(/^\s*(?:[-*_]\s*){3,}$/gm, " ");

  // 12. Strip blockquotes and list markers / task checkboxes
  text = text.replace(/^\s*>\s?/gm, "");
  text = text.replace(/^\s*[-*+]\s+\[[ xX]\]\s+/gm, "");
  text = text.replace(/^\s*[-*+]\s+/gm, "");
  text = text.replace(/^\s*\d+[.)]\s+/gm, "");

  // 13. Strip bold / italic / strikethrough markers while keeping word-internal underscores
  text = text.replace(/\*\*\*([^*]+)\*\*\*/g, "$1");
  text = text.replace(/___([^_]+)___/g, "$1");
  text = text.replace(/\*\*([^*]+)\*\*/g, "$1");
  text = text.replace(/__([^_]+)__/g, "$1");
  text = text.replace(/~~([^~]+)~~/g, "$1");
  text = text.replace(/(^|[\s([{"'])\*([^*\n]+)\*(?=[\s)\]}.,!?;:"']|$)/g, "$1$2");
  text = text.replace(/(^|[\s([{"'])_([^_\n]+)_(?=[\s)\]}.,!?;:"']|$)/g, "$1$2");
  // Remove stray standalone asterisks
  text = text.replace(/(?<!\w)\*+(?!\w)/g, " ");

  // 14. Convert paragraph breaks into natural pauses, then collapse whitespace
  text = text.replace(/\n{2,}/g, ". ");
  text = text.replace(/\n+/g, " ");
  text = text.replace(/\s+([.,!?;:])/g, "$1");
  text = text.replace(/\.{2,}/g, ".");
  text = text.replace(/\s{2,}/g, " ");

  return text.trim();
}

// ---------------------------------------------------------------------------
// Spoken Approval Command Parser
// ---------------------------------------------------------------------------

const REJECT_PATTERNS: RegExp[] = [
  /\b(do\s*not|don'?t|never|not)\s+(approve|allow|proceed|confirm|go\s+ahead)\b/i,
  /\b(reject|rejected|deny|denied|decline|declined|cancel|canceled|cancelled|abort|stop|nope|no)\b/i,
];

const APPROVE_PATTERNS: RegExp[] = [
  /\b(approve|approved|allow|allowed|confirm|confirmed|accept|accepted|proceed|go\s+ahead|do\s+it|yes|yeah|yep|yup|okay|ok|sure|affirmative)\b/i,
];

export function parseApprovalVoiceCommand(transcript: string): ApprovalVoiceCommand {
  const clean = transcript.trim().toLowerCase();
  if (!clean) return null;

  for (const pattern of REJECT_PATTERNS) {
    if (pattern.test(clean)) return "reject";
  }
  for (const pattern of APPROVE_PATTERNS) {
    if (pattern.test(clean)) return "approve";
  }
  return null;
}

// ---------------------------------------------------------------------------
// SpeechQueueController (Web SpeechSynthesis with Streaming Sentence Queue)
// ---------------------------------------------------------------------------

export function isSpeechSynthesisSupported(): boolean {
  return (
    typeof window !== "undefined" &&
    "speechSynthesis" in window &&
    typeof window.SpeechSynthesisUtterance !== "undefined"
  );
}

/**
 * Ranks available TTS voices, prioritizing Microsoft Edge "Natural" / "Online" / "Neural"
 * voices on Windows, then Google/Apple enhanced voices, matching the preferred locale.
 */
export function scoreVoice(voice: SpeechSynthesisVoice, preferredLang = "en-US"): number {
  const name = voice.name.toLowerCase();
  const lang = (voice.lang || "").toLowerCase();
  const targetLang = preferredLang.toLowerCase();
  const targetPrimary = targetLang.split("-")[0];

  let score = 0;

  if (lang === targetLang) {
    score += 120;
  } else if (lang.startsWith(`${targetPrimary}-`) || lang === targetPrimary) {
    score += 90;
  } else if (lang.startsWith("en")) {
    score += 45;
  }

  // Strongly prefer Edge Natural / Online / Neural voices on Windows
  if (name.includes("natural")) score += 160;
  if (name.includes("neural")) score += 135;
  if (name.includes("online") && name.includes("microsoft")) score += 110;
  else if (name.includes("online")) score += 60;

  // Prefer flagship natural English voices when tied
  if (/(aria|jenny|guy|davis|sonia|ryan|libby|emma|andrew|ava|brian)/i.test(name)) {
    score += 24;
  }

  // Other high-quality voices across platforms
  if (name.includes("google")) score += 70;
  if (name.includes("enhanced") || name.includes("premium") || name.includes("siri")) {
    score += 65;
  }
  if (voice.default) score += 10;

  // Mildly penalize legacy robotic voices if better ones exist
  if (name.includes("david") || name.includes("zira") || name.includes("mark")) {
    score -= 10;
  }

  return score;
}

export function sortVoicesByQuality(
  voices: SpeechSynthesisVoice[],
  preferredLang = "en-US"
): SpeechSynthesisVoice[] {
  return [...voices].sort((a, b) => {
    const diff = scoreVoice(b, preferredLang) - scoreVoice(a, preferredLang);
    if (diff !== 0) return diff;
    return a.name.localeCompare(b.name);
  });
}

export function pickBestVoice(
  voices: SpeechSynthesisVoice[],
  preferredLang = "en-US"
): SpeechSynthesisVoice | null {
  if (!voices.length) return null;
  const sorted = sortVoicesByQuality(voices, preferredLang);
  return sorted[0] ?? null;
}

/**
 * Splits clean plain text into speakable sentence chunks (<= ~240 chars) so
 * Chromium/WebView2 speechSynthesis stays responsive and never stalls on long paragraphs.
 */
function splitIntoSpeakableChunks(text: string, maxLen = 240): string[] {
  const normalized = text.trim();
  if (!normalized) return [];

  const sentences = normalized
    .split(/(?<=[.!?]["')\]\u201d]?)\s+/)
    .map((s) => s.trim())
    .filter(Boolean);

  const chunks: string[] = [];
  for (const sentence of sentences) {
    if (sentence.length <= maxLen) {
      chunks.push(sentence);
      continue;
    }
    // Split long sentences on clause delimiters
    let remaining = sentence;
    while (remaining.length > maxLen) {
      let splitAt = -1;
      const windowSlice = remaining.slice(0, maxLen);
      const clauseMatch = windowSlice.match(/^([\s\S]*[,;:\u2014])\s+/);
      if (clauseMatch && clauseMatch[1].length >= 40) {
        splitAt = clauseMatch[0].length;
      } else {
        const spaceIdx = windowSlice.lastIndexOf(" ");
        splitAt = spaceIdx >= 40 ? spaceIdx + 1 : maxLen;
      }
      chunks.push(remaining.slice(0, splitAt).trim());
      remaining = remaining.slice(splitAt).trim();
    }
    if (remaining) {
      chunks.push(remaining);
    }
  }
  return chunks;
}

/**
 * Finds the end index in `raw` of the last complete sentence boundary safe to commit
 * during markdown streaming. Stops before any unclosed fenced code block.
 */
function findSafeStreamingCommitIndex(raw: string): number {
  // Check for an unclosed fenced code block (``` or ~~~)
  const fenceRegex = /(^|\n)[ \t]*(```|~~~)/g;
  let fenceCount = 0;
  let lastFenceStart = -1;
  let match: RegExpExecArray | null;
  while ((match = fenceRegex.exec(raw)) !== null) {
    fenceCount += 1;
    lastFenceStart = match.index + match[1].length;
  }

  const safeWindow = fenceCount % 2 === 1 && lastFenceStart >= 0 ? raw.slice(0, lastFenceStart) : raw;
  if (!safeWindow) return 0;

  // Prefer the furthest completed sentence ending `[.!?]` followed by whitespace/newline,
  // or a double-newline paragraph break. Avoid splitting mid-decimal (e.g. `3.14`) or mid-URL.
  let bestIndex = 0;

  const sentenceBoundaryRegex = /([.!?]["')\]\u201d]?)(?=\s|$)|\n{2,}/g;
  let bMatch: RegExpExecArray | null;
  while ((bMatch = sentenceBoundaryRegex.exec(safeWindow)) !== null) {
    const endIdx = bMatch.index + bMatch[0].length;
    // Only commit when followed by whitespace (not EOF) so partial abbreviations/URLs settle
    if (endIdx >= safeWindow.length && !bMatch[0].startsWith("\n")) {
      continue;
    }
    // Check if the punctuation is inside an unfinished markdown link `[text](http...`
    const prefix = safeWindow.slice(0, endIdx);
    const lastOpenBracket = prefix.lastIndexOf("[");
    const lastCloseBracket = prefix.lastIndexOf("]");
    if (lastOpenBracket > lastCloseBracket) {
      continue;
    }
    const lastLinkOpen = prefix.lastIndexOf("](");
    const lastLinkClose = prefix.lastIndexOf(")");
    if (lastLinkOpen > lastLinkClose) {
      continue;
    }
    // Skip single-character initials or digits right before a dot when followed by digit
    if (
      bMatch[1]?.startsWith(".") &&
      bMatch.index > 0 &&
      /\d/.test(safeWindow[bMatch.index - 1]) &&
      endIdx < safeWindow.length &&
      /\d/.test(safeWindow[endIdx])
    ) {
      continue;
    }
    bestIndex = endIdx;
  }

  return bestIndex;
}

export type SpeechStateListener = (speaking: boolean, ownerId: string | null) => void;
export type VoicesListener = (voices: SpeechSynthesisVoice[]) => void;

export class SpeechQueueController {
  private queue: string[] = [];
  private speaking = false;
  private activeOwnerId: string | null = null;
  private voiceURI: string | null = null;
  private rate = 1.0;
  private pitch = 1.0;
  private preferredLang: string;
  private generation = 0;
  private activeUtterance: SpeechSynthesisUtterance | null = null;

  // Streaming state
  private rawStreamCursor = 0;
  private lastStreamText = "";

  // Subscribers
  private stateListeners = new Set<SpeechStateListener>();
  private voiceListeners = new Set<VoicesListener>();
  private voicesBound = false;
  private handleVoicesChangedBound: () => void;

  constructor(options?: {
    preferredLang?: string;
    voiceURI?: string | null;
    rate?: number;
    onStateChange?: (speaking: boolean) => void;
  }) {
    this.preferredLang =
      options?.preferredLang ??
      (typeof navigator !== "undefined" && navigator.language ? navigator.language : "en-US");
    this.voiceURI = options?.voiceURI ?? null;
    if (typeof options?.rate === "number") {
      this.setRate(options.rate);
    }
    if (options?.onStateChange) {
      const cb = options.onStateChange;
      this.stateListeners.add((speaking) => cb(speaking));
    }

    this.handleVoicesChangedBound = () => {
      const voices = this.getAvailableVoices();
      for (const listener of this.voiceListeners) {
        try {
          listener(voices);
        } catch {
          // ignore listener errors
        }
      }
    };

    this.bindVoicesEvent();
  }

  private bindVoicesEvent(): void {
    if (this.voicesBound || !isSpeechSynthesisSupported()) return;
    try {
      window.speechSynthesis.addEventListener("voiceschanged", this.handleVoicesChangedBound);
      this.voicesBound = true;
    } catch {
      // Fallback for older implementations where speechSynthesis is not EventTarget
      if ("onvoiceschanged" in window.speechSynthesis) {
        window.speechSynthesis.onvoiceschanged = this.handleVoicesChangedBound;
        this.voicesBound = true;
      }
    }
  }

  public isSupported(): boolean {
    return isSpeechSynthesisSupported();
  }

  public isSpeaking(): boolean {
    return this.speaking;
  }

  public getActiveOwnerId(): string | null {
    return this.activeOwnerId;
  }

  public getAvailableVoices(): SpeechSynthesisVoice[] {
    if (!isSpeechSynthesisSupported()) return [];
    const voices = window.speechSynthesis.getVoices();
    return sortVoicesByQuality(voices, this.preferredLang);
  }

  public subscribeVoices(listener: VoicesListener): () => void {
    this.voiceListeners.add(listener);
    // Immediately emit current voices
    listener(this.getAvailableVoices());
    return () => {
      this.voiceListeners.delete(listener);
    };
  }

  public onStateChange(listener: SpeechStateListener): () => void {
    this.stateListeners.add(listener);
    return () => {
      this.stateListeners.delete(listener);
    };
  }

  public setVoiceURI(voiceURI: string | null): void {
    this.voiceURI = voiceURI && voiceURI.trim() ? voiceURI.trim() : null;
  }

  public getVoiceURI(): string | null {
    return this.voiceURI;
  }

  public setRate(rate: number): void {
    if (!Number.isFinite(rate)) return;
    this.rate = Math.min(2.0, Math.max(0.5, rate));
  }

  public getRate(): number {
    return this.rate;
  }

  public setPreferredLang(lang: string): void {
    if (lang && lang.trim()) {
      this.preferredLang = lang.trim();
    }
  }

  public resolveVoice(): SpeechSynthesisVoice | null {
    const voices = this.getAvailableVoices();
    if (!voices.length) return null;
    if (this.voiceURI) {
      const exact = voices.find((v) => v.voiceURI === this.voiceURI || v.name === this.voiceURI);
      if (exact) return exact;
    }
    return pickBestVoice(voices, this.preferredLang);
  }

  private notifyState(speaking: boolean, ownerId: string | null): void {
    const changed = this.speaking !== speaking || this.activeOwnerId !== ownerId;
    this.speaking = speaking;
    this.activeOwnerId = ownerId;
    if (!changed) return;
    for (const listener of this.stateListeners) {
      try {
        listener(this.speaking, this.activeOwnerId);
      } catch {
        // ignore listener errors
      }
    }
  }

  /**
   * Resets the incremental streaming cursor without cancelling audio.
   */
  public resetStream(): void {
    this.rawStreamCursor = 0;
    this.lastStreamText = "";
  }

  /**
   * Feeds the full accumulated markdown text of a streaming assistant response.
   * Extracts newly completed sentences `[.!?]\s+` (skipping open code blocks)
   * and immediately queues them for playback.
   */
  public pushStreamingText(fullTextSoFar: string, ownerId = "voice-mode"): void {
    if (!isSpeechSynthesisSupported() || !fullTextSoFar) return;

    // If a new owner takes over, cancel previous speech cleanly
    if (this.activeOwnerId && this.activeOwnerId !== ownerId) {
      this.stop();
    }

    // If stream restarted with shorter text, reset cursor
    if (fullTextSoFar.length < this.rawStreamCursor) {
      this.rawStreamCursor = 0;
    }

    this.lastStreamText = fullTextSoFar;
    const unconsumed = fullTextSoFar.slice(this.rawStreamCursor);
    const safeOffset = findSafeStreamingCommitIndex(unconsumed);
    if (safeOffset <= 0) return;

    const rawChunk = unconsumed.slice(0, safeOffset);
    this.rawStreamCursor += safeOffset;

    const sanitized = sanitizeMarkdownForSpeech(rawChunk);
    if (!sanitized) return;

    this.enqueuePlainText(sanitized, ownerId);
  }

  /**
   * Flushes any trailing unspoken sentence at the end of a streamed response.
   */
  public flush(finalFullText?: string, ownerId = "voice-mode"): void {
    if (!isSpeechSynthesisSupported()) return;

    const source = typeof finalFullText === "string" ? finalFullText : this.lastStreamText;
    if (!source) return;

    const remaining = source.slice(this.rawStreamCursor);
    this.rawStreamCursor = source.length;
    this.lastStreamText = source;

    const sanitized = sanitizeMarkdownForSpeech(remaining);
    if (!sanitized) return;

    this.enqueuePlainText(sanitized, ownerId);
  }

  /**
   * Immediately stops any current speech and speaks a complete markdown/plain string.
   */
  public speakFull(markdownOrText: string, ownerId = "default"): boolean {
    if (!isSpeechSynthesisSupported()) return false;
    this.stop();

    const sanitized = sanitizeMarkdownForSpeech(markdownOrText);
    if (!sanitized) return false;

    this.enqueuePlainText(sanitized, ownerId);
    return true;
  }

  /**
   * Immediately halts all queued and active speech (barge-in).
   */
  public stop(): void {
    this.generation += 1;
    this.queue = [];
    this.activeUtterance = null;
    this.resetStream();

    if (isSpeechSynthesisSupported()) {
      try {
        window.speechSynthesis.cancel();
      } catch {
        // ignore cancel errors in restricted environments
      }
    }

    this.notifyState(false, null);
  }

  public dispose(): void {
    this.stop();
    if (this.voicesBound && isSpeechSynthesisSupported()) {
      try {
        window.speechSynthesis.removeEventListener("voiceschanged", this.handleVoicesChangedBound);
      } catch {
        // ignore
      }
      this.voicesBound = false;
    }
    this.stateListeners.clear();
    this.voiceListeners.clear();
  }

  private enqueuePlainText(plainText: string, ownerId: string): void {
    const chunks = splitIntoSpeakableChunks(plainText);
    if (chunks.length === 0) return;

    if (this.activeOwnerId && this.activeOwnerId !== ownerId) {
      this.stop();
    }

    this.queue.push(...chunks);
    if (!this.activeUtterance) {
      this.pumpQueue(ownerId);
    }
  }

  private pumpQueue(ownerId: string): void {
    if (!isSpeechSynthesisSupported()) {
      this.queue = [];
      this.notifyState(false, null);
      return;
    }

    const nextText = this.queue.shift();
    if (!nextText) {
      this.activeUtterance = null;
      this.notifyState(false, null);
      return;
    }

    const gen = this.generation;
    const utterance = new SpeechSynthesisUtterance(nextText);
    const voice = this.resolveVoice();
    if (voice) {
      utterance.voice = voice;
      utterance.lang = voice.lang || this.preferredLang;
    } else {
      utterance.lang = this.preferredLang;
    }
    utterance.rate = this.rate;
    utterance.pitch = this.pitch;

    this.activeUtterance = utterance;
    this.notifyState(true, ownerId);

    utterance.onend = () => {
      if (this.generation !== gen) return;
      this.activeUtterance = null;
      this.pumpQueue(ownerId);
    };

    utterance.onerror = () => {
      if (this.generation !== gen) return;
      this.activeUtterance = null;
      this.pumpQueue(ownerId);
    };

    try {
      // Edge/Chromium sometimes pauses speechSynthesis after idle tabs
      if (window.speechSynthesis.paused) {
        window.speechSynthesis.resume();
      }
      window.speechSynthesis.speak(utterance);
    } catch {
      this.activeUtterance = null;
      this.notifyState(false, null);
    }
  }
}

/**
 * Shared singleton controller so per-message SpeakButtons and VoiceModeOverlay
 * coordinate cleanly and never speak over one another.
 */
export const sharedSpeechController = new SpeechQueueController();

// ---------------------------------------------------------------------------
// AudioRecorderWithVad (MediaRecorder + Web Audio AnalyserNode + VAD)
// ---------------------------------------------------------------------------

export interface AudioRecorderWithVadOptions {
  /** Milliseconds of silence after speech before firing `onSilenceDetected` (default 1400). */
  silenceTimeoutMs?: number;
  /** RMS amplitude threshold (0..1) above which speech is detected (default 0.022). */
  speechThreshold?: number;
  /** Minimum continuous speech duration (ms) before silence detection arms (default 220). */
  minSpeechDurationMs?: number;
  /** Number of normalized waveform bars to emit (default 16). */
  barCount?: number;
  /** Set false to run waveform/VAD monitoring only (e.g. barge-in detection) without MediaRecorder. */
  recordAudio?: boolean;
  /** Live waveform & energy callback (~60fps). */
  onLevels?: (bars: number[], rms: number, isSpeech: boolean) => void;
  /** Fired once when sustained speech onset is detected. */
  onSpeechStart?: () => void;
  /** Fired once after speech was detected followed by `silenceTimeoutMs` of silence. */
  onSilenceDetected?: () => void;
  /** Fired on mic permission, device, or recorder errors (never silent). */
  onError?: (message: string, rawError?: unknown) => void;
}

export function pickSupportedAudioMimeType(): string {
  if (typeof MediaRecorder === "undefined" || typeof MediaRecorder.isTypeSupported !== "function") {
    return "";
  }
  const candidates = [
    "audio/webm;codecs=opus",
    "audio/webm",
    "audio/mp4",
    "audio/ogg;codecs=opus",
  ];
  for (const mime of candidates) {
    try {
      if (MediaRecorder.isTypeSupported(mime)) {
        return mime;
      }
    } catch {
      // ignore unsupported query
    }
  }
  return "";
}

export function formatMicrophoneError(err: unknown): string {
  const domErr = err as { name?: string; message?: string } | null;
  const name = domErr?.name || "";
  const msg = domErr?.message || "";

  switch (name) {
    case "NotAllowedError":
    case "PermissionDeniedError":
      return "Microphone permission denied. Allow microphone access in your browser or Windows privacy settings and try again.";
    case "NotFoundError":
    case "DevicesNotFoundError":
      return "No microphone found. Connect or enable an input microphone and try again.";
    case "NotReadableError":
    case "TrackStartError":
      return "Microphone is busy or could not be opened. Close other apps using the mic and try again.";
    case "OverconstrainedError":
    case "ConstraintNotSatisfiedError":
      return "The selected microphone does not support the requested audio constraints.";
    case "SecurityError":
      return "Microphone access is blocked in this context (requires localhost or HTTPS).";
    default:
      return msg ? `Microphone error: ${msg}` : "Unable to access the microphone.";
  }
}

export class AudioRecorderWithVad {
  private readonly silenceTimeoutMs: number;
  private readonly speechThreshold: number;
  private readonly minSpeechDurationMs: number;
  private readonly barCount: number;
  private readonly recordAudio: boolean;
  private readonly options: AudioRecorderWithVadOptions;

  private stream: MediaStream | null = null;
  private audioContext: AudioContext | null = null;
  private analyser: AnalyserNode | null = null;
  private recorder: MediaRecorder | null = null;
  private chunks: Blob[] = [];
  private mimeType = "";
  private rafId: number | null = null;
  private active = false;

  // VAD state
  private speechOnsetAt: number | null = null;
  private hasDetectedSpeech = false;
  private silenceStartedAt: number | null = null;
  private silenceTriggered = false;
  private smoothedBars: number[];

  constructor(options: AudioRecorderWithVadOptions = {}) {
    this.options = options;
    this.silenceTimeoutMs = Math.max(300, options.silenceTimeoutMs ?? 1400);
    this.speechThreshold = options.speechThreshold ?? 0.022;
    this.minSpeechDurationMs = Math.max(60, options.minSpeechDurationMs ?? 220);
    this.barCount = Math.max(4, options.barCount ?? 16);
    this.recordAudio = options.recordAudio ?? true;
    this.smoothedBars = new Array<number>(this.barCount).fill(0);
  }

  public isRecording(): boolean {
    return this.active;
  }

  public getMimeType(): string {
    return this.mimeType || "audio/webm";
  }

  public resetVad(): void {
    this.speechOnsetAt = null;
    this.hasDetectedSpeech = false;
    this.silenceStartedAt = null;
    this.silenceTriggered = false;
  }

  public async start(): Promise<void> {
    if (this.active) return;

    if (
      typeof navigator === "undefined" ||
      !navigator.mediaDevices ||
      typeof navigator.mediaDevices.getUserMedia !== "function"
    ) {
      const msg =
        "Microphone recording is unavailable in this environment (navigator.mediaDevices.getUserMedia missing).";
      this.options.onError?.(msg);
      throw new Error(msg);
    }

    if (this.recordAudio && typeof MediaRecorder === "undefined") {
      const msg = "Audio recording (MediaRecorder) is not supported in this browser.";
      this.options.onError?.(msg);
      throw new Error(msg);
    }

    try {
      this.stream = await navigator.mediaDevices.getUserMedia({
        audio: {
          echoCancellation: true,
          noiseSuppression: true,
          autoGainControl: true,
        },
      });
    } catch (err) {
      const msg = formatMicrophoneError(err);
      this.options.onError?.(msg, err);
      throw new Error(msg);
    }

    this.chunks = [];
    this.resetVad();
    this.smoothedBars.fill(0);

    // Set up Web Audio AnalyserNode for waveform + VAD
    try {
      const AudioCtx =
        window.AudioContext ||
        (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext;
      if (AudioCtx) {
        const ctx = new AudioCtx();
        if (ctx.state === "suspended") {
          await ctx.resume().catch(() => undefined);
        }
        const source = ctx.createMediaStreamSource(this.stream);
        const analyser = ctx.createAnalyser();
        analyser.fftSize = 256;
        analyser.smoothingTimeConstant = 0.72;
        source.connect(analyser);
        this.audioContext = ctx;
        this.analyser = analyser;
      }
    } catch (err) {
      // Analyser failure shouldn't silently swallow; report and abort cleanly
      this.cleanupResources();
      const msg = `Failed to initialize audio analyser: ${err instanceof Error ? err.message : String(err)}`;
      this.options.onError?.(msg, err);
      throw new Error(msg);
    }

    // Set up MediaRecorder when recording audio
    if (this.recordAudio) {
      this.mimeType = pickSupportedAudioMimeType();
      try {
        const recorderOptions: MediaRecorderOptions = this.mimeType
          ? { mimeType: this.mimeType }
          : {};
        const recorder = new MediaRecorder(this.stream, recorderOptions);
        this.mimeType = recorder.mimeType || this.mimeType || "audio/webm";
        recorder.ondataavailable = (ev: BlobEvent) => {
          if (ev.data && ev.data.size > 0) {
            this.chunks.push(ev.data);
          }
        };
        recorder.onerror = (ev: Event) => {
          const recErr = (ev as unknown as { error?: Error }).error;
          const msg = recErr?.message
            ? `Audio recorder error: ${recErr.message}`
            : "Audio recorder encountered an unexpected error.";
          this.options.onError?.(msg, recErr ?? ev);
        };
        recorder.start(120);
        this.recorder = recorder;
      } catch (err) {
        this.cleanupResources();
        const msg = `Failed to start audio recorder: ${err instanceof Error ? err.message : String(err)}`;
        this.options.onError?.(msg, err);
        throw new Error(msg);
      }
    }

    this.active = true;
    this.startAnalysisLoop();
  }

  private startAnalysisLoop(): void {
    const analyser = this.analyser;
    if (!analyser) return;

    const timeData = new Uint8Array(analyser.fftSize);
    const freqData = new Uint8Array(analyser.frequencyBinCount);

    const tick = () => {
      if (!this.active || !this.analyser) return;

      this.analyser.getByteTimeDomainData(timeData);
      this.analyser.getByteFrequencyData(freqData);

      // Compute normalized RMS (0..1) from time-domain samples
      let sumSquares = 0;
      for (let i = 0; i < timeData.length; i += 1) {
        const centered = (timeData[i] - 128) / 128;
        sumSquares += centered * centered;
      }
      const rms = Math.sqrt(sumSquares / timeData.length);

      // Build 16 voice-band waveform bars (focusing on lower 65% of bins where human speech sits)
      const usableBins = Math.max(this.barCount, Math.floor(freqData.length * 0.65));
      const binsPerBar = Math.max(1, Math.floor(usableBins / this.barCount));
      const bars: number[] = new Array<number>(this.barCount);

      for (let b = 0; b < this.barCount; b += 1) {
        const start = b * binsPerBar;
        const end = Math.min(usableBins, start + binsPerBar);
        let peak = 0;
        for (let k = start; k < end; k += 1) {
          if (freqData[k] > peak) peak = freqData[k];
        }
        // Blend frequency energy with subtle RMS floor so bars feel organic
        const rawLevel = Math.min(1, Math.max(peak / 230, rms * 2.2));
        const prev = this.smoothedBars[b] ?? 0;
        // Fast attack, smooth decay
        const smoothed = rawLevel > prev ? prev * 0.35 + rawLevel * 0.65 : prev * 0.72 + rawLevel * 0.28;
        this.smoothedBars[b] = smoothed;
        bars[b] = Number(smoothed.toFixed(3));
      }

      // VAD state machine with mild hysteresis
      const now = performance.now();
      const silenceExitThreshold = this.speechThreshold * 0.8;
      const isCurrentlySpeech = rms >= this.speechThreshold;

      if (isCurrentlySpeech) {
        this.silenceStartedAt = null;
        if (this.speechOnsetAt === null) {
          this.speechOnsetAt = now;
        }
        if (!this.hasDetectedSpeech && now - this.speechOnsetAt >= this.minSpeechDurationMs) {
          this.hasDetectedSpeech = true;
          this.options.onSpeechStart?.();
        }
      } else {
        if (!this.hasDetectedSpeech) {
          this.speechOnsetAt = null;
        } else if (rms < silenceExitThreshold) {
          if (this.silenceStartedAt === null) {
            this.silenceStartedAt = now;
          } else if (!this.silenceTriggered && now - this.silenceStartedAt >= this.silenceTimeoutMs) {
            this.silenceTriggered = true;
            this.options.onSilenceDetected?.();
          }
        }
      }

      this.options.onLevels?.(bars, rms, isCurrentlySpeech);

      if (this.active) {
        this.rafId = window.requestAnimationFrame(tick);
      }
    };

    this.rafId = window.requestAnimationFrame(tick);
  }

  /**
   * Stops recording and resolves with the captured audio Blob (or null if monitor-only / empty).
   */
  public async stop(): Promise<Blob | null> {
    if (!this.active && !this.recorder && !this.stream) {
      return null;
    }

    this.active = false;
    if (this.rafId !== null) {
      window.cancelAnimationFrame(this.rafId);
      this.rafId = null;
    }

    const recorder = this.recorder;
    this.recorder = null;

    let blob: Blob | null = null;
    if (recorder && recorder.state !== "inactive") {
      blob = await new Promise<Blob | null>((resolve) => {
        const finish = () => {
          const finalType = this.mimeType || recorder.mimeType || "audio/webm";
          if (this.chunks.length === 0) {
            resolve(null);
            return;
          }
          const combined = new Blob(this.chunks, { type: finalType });
          resolve(combined.size > 0 ? combined : null);
        };
        recorder.onstop = finish;
        try {
          recorder.stop();
        } catch {
          finish();
        }
      });
    } else if (this.chunks.length > 0) {
      const combined = new Blob(this.chunks, { type: this.mimeType || "audio/webm" });
      blob = combined.size > 0 ? combined : null;
    }

    this.chunks = [];
    this.cleanupResources();
    this.emitZeroLevels();
    return blob;
  }

  /**
   * Immediately cancels recording and releases all audio hardware resources.
   */
  public cancel(): void {
    this.active = false;
    if (this.rafId !== null) {
      window.cancelAnimationFrame(this.rafId);
      this.rafId = null;
    }

    if (this.recorder) {
      try {
        this.recorder.ondataavailable = null;
        this.recorder.onstop = null;
        if (this.recorder.state !== "inactive") {
          this.recorder.stop();
        }
      } catch {
        // ignore
      }
      this.recorder = null;
    }

    this.chunks = [];
    this.cleanupResources();
    this.emitZeroLevels();
  }

  private emitZeroLevels(): void {
    this.smoothedBars.fill(0);
    this.options.onLevels?.(new Array<number>(this.barCount).fill(0), 0, false);
  }

  private cleanupResources(): void {
    if (this.stream) {
      for (const track of this.stream.getTracks()) {
        try {
          track.stop();
        } catch {
          // ignore
        }
      }
      this.stream = null;
    }
    this.analyser = null;
    if (this.audioContext) {
      const ctx = this.audioContext;
      this.audioContext = null;
      if (ctx.state !== "closed") {
        ctx.close().catch(() => undefined);
      }
    }
  }
}

// ---------------------------------------------------------------------------
// BrowserSpeechFallback (Web Speech API SpeechRecognition fallback)
// ---------------------------------------------------------------------------

interface SpeechRecognitionAlternativeLike {
  transcript: string;
  confidence?: number;
}

interface SpeechRecognitionResultLike {
  isFinal: boolean;
  length: number;
  [index: number]: SpeechRecognitionAlternativeLike;
}

interface SpeechRecognitionEventLike {
  resultIndex: number;
  results: {
    length: number;
    [index: number]: SpeechRecognitionResultLike;
  };
}

interface SpeechRecognitionLike {
  lang: string;
  interimResults: boolean;
  continuous: boolean;
  maxAlternatives?: number;
  onresult: ((event: SpeechRecognitionEventLike) => void) | null;
  onerror: ((event: { error?: string; message?: string }) => void) | null;
  onend: (() => void) | null;
  start: () => void;
  stop: () => void;
  abort?: () => void;
}

type SpeechRecognitionCtor = new () => SpeechRecognitionLike;

function getSpeechRecognitionCtor(): SpeechRecognitionCtor | null {
  if (typeof window === "undefined") return null;
  const w = window as unknown as {
    SpeechRecognition?: SpeechRecognitionCtor;
    webkitSpeechRecognition?: SpeechRecognitionCtor;
  };
  return w.SpeechRecognition ?? w.webkitSpeechRecognition ?? null;
}

export function formatBrowserSpeechError(errorCode?: string): string {
  switch (errorCode) {
    case "not-allowed":
    case "service-not-allowed":
      return "Browser speech recognition was blocked. Allow microphone permission or configure Azure OpenAI, Gemini, OpenAI, Custom API, or Local Whisper in Settings -> Voice.";
    case "audio-capture":
      return "No microphone audio could be captured. Check that a microphone is connected and enabled.";
    case "no-speech":
      return "No speech was detected. Please try speaking again.";
    case "network":
      return "Browser dictation network service is unavailable in this webview. Configure Azure OpenAI, Gemini, OpenAI, Custom API, or Local Whisper in Settings -> Voice.";
    case "aborted":
      return "";
    case "language-not-supported":
      return "The selected dictation language is not supported by browser speech recognition.";
    default:
      return errorCode
        ? `Browser dictation error (${errorCode}).`
        : "Browser dictation encountered an unexpected error.";
  }
}

export interface BrowserSpeechFallbackOptions {
  lang?: string;
  continuous?: boolean;
  interimResults?: boolean;
  onInterim?: (transcript: string) => void;
  onFinal: (transcript: string) => void;
  onEnd?: () => void;
  onError: (message: string, errorCode?: string) => void;
}

export class BrowserSpeechFallback {
  private recognition: SpeechRecognitionLike | null = null;
  private active = false;
  private accumulatedFinal = "";
  private latestInterim = "";
  private emittedFinal = false;

  public static isSupported(): boolean {
    return getSpeechRecognitionCtor() !== null;
  }

  public isListening(): boolean {
    return this.active;
  }

  public start(options: BrowserSpeechFallbackOptions): boolean {
    const Ctor = getSpeechRecognitionCtor();
    if (!Ctor) {
      options.onError(
        "No backend STT provider is configured and this browser does not support SpeechRecognition. Configure Azure OpenAI, Gemini, OpenAI, Custom API, or Local Whisper in Settings -> Voice."
      );
      return false;
    }

    this.abort();

    this.accumulatedFinal = "";
    this.latestInterim = "";
    this.emittedFinal = false;

    const recognition = new Ctor();
    recognition.lang =
      options.lang ||
      (typeof navigator !== "undefined" && navigator.language ? navigator.language : "en-US");
    recognition.interimResults = options.interimResults ?? true;
    recognition.continuous = options.continuous ?? false;

    recognition.onresult = (event: SpeechRecognitionEventLike) => {
      let finalSegment = "";
      let interimSegment = "";
      for (let i = event.resultIndex; i < event.results.length; i += 1) {
        const result = event.results[i];
        const transcript = result[0]?.transcript ?? "";
        if (result.isFinal) {
          finalSegment += transcript;
        } else {
          interimSegment += transcript;
        }
      }

      if (finalSegment.trim()) {
        this.accumulatedFinal = `${this.accumulatedFinal} ${finalSegment}`.trim();
      }
      this.latestInterim = interimSegment.trim();

      const combinedPreview = `${this.accumulatedFinal} ${this.latestInterim}`.trim();
      if (combinedPreview) {
        options.onInterim?.(combinedPreview);
      }

      if (!recognition.continuous && finalSegment.trim()) {
        this.emittedFinal = true;
        options.onFinal(this.accumulatedFinal);
      }
    };

    recognition.onerror = (event) => {
      const code = event?.error;
      if (code === "aborted") return;
      const message = formatBrowserSpeechError(code);
      if (message) {
        options.onError(message, code);
      }
    };

    recognition.onend = () => {
      const wasActive = this.active;
      this.active = false;
      this.recognition = null;
      if (wasActive && !this.emittedFinal) {
        const combined = `${this.accumulatedFinal} ${this.latestInterim}`.trim();
        if (combined) {
          this.emittedFinal = true;
          options.onFinal(combined);
        }
      }
      options.onEnd?.();
    };

    try {
      this.recognition = recognition;
      this.active = true;
      recognition.start();
      return true;
    } catch (err) {
      this.active = false;
      this.recognition = null;
      const msg = err instanceof Error ? err.message : "Failed to start browser speech recognition.";
      options.onError(msg);
      return false;
    }
  }

  public stop(): void {
    if (!this.recognition) return;
    try {
      this.recognition.stop();
    } catch {
      this.active = false;
      this.recognition = null;
    }
  }

  public abort(): void {
    const rec = this.recognition;
    this.active = false;
    this.recognition = null;
    if (!rec) return;
    try {
      if (typeof rec.abort === "function") {
        rec.abort();
      } else {
        rec.stop();
      }
    } catch {
      // ignore
    }
  }
}
