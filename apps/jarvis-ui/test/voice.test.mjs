import assert from "node:assert/strict";
import path from "node:path";
import { after, before, beforeEach, describe, it } from "node:test";
import { fileURLToPath } from "node:url";
import { createServer } from "vite";

const appRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

const storageMap = new Map();
const mockLocalStorage = {
  getItem: (key) => (storageMap.has(String(key)) ? storageMap.get(String(key)) : null),
  setItem: (key, value) => {
    storageMap.set(String(key), String(value));
  },
  removeItem: (key) => {
    storageMap.delete(String(key));
  },
  clear: () => {
    storageMap.clear();
  },
};

const originalFetch = globalThis.fetch;
const originalWindow = globalThis.window;
const originalLocalStorage = globalThis.localStorage;
const originalDocument = globalThis.document;

function installBrowserGlobals() {
  globalThis.localStorage = mockLocalStorage;
  globalThis.window = {
    localStorage: mockLocalStorage,
    location: {
      search: "",
      origin: "http://127.0.0.1:4789",
      href: "http://127.0.0.1:4789/",
      protocol: "http:",
      host: "127.0.0.1:4789",
      hostname: "127.0.0.1",
      port: "4789",
      pathname: "/",
    },
    addEventListener() {},
    removeEventListener() {},
    dispatchEvent() {
      return true;
    },
  };
  globalThis.document = {
    hidden: false,
    documentElement: { dataset: {}, style: {} },
  };
}

let viteServer;
let realtimeVoiceMod;
let voiceMod;
let homeVoiceDockMod;
let daemonConnectionMod;

describe("voice remediation (SEC-01 & VOC-01)", () => {
  before(async () => {
    globalThis.fetch = async () => Promise.reject(new Error("network disabled in unit tests"));

    viteServer = await createServer({
      root: appRoot,
      configFile: false,
      server: { middlewareMode: true, ws: false, hmr: false, watch: null },
      appType: "custom",
      logLevel: "silent",
      optimizeDeps: { noDiscovery: true },
    });

    daemonConnectionMod = await viteServer.ssrLoadModule("/src/lib/daemonConnection.ts");
    voiceMod = await viteServer.ssrLoadModule("/src/lib/voice.ts");
    realtimeVoiceMod = await viteServer.ssrLoadModule("/src/lib/realtimeVoice.ts");
    homeVoiceDockMod = await viteServer.ssrLoadModule("/src/surfaces/home/HomeVoiceDock.tsx");

    installBrowserGlobals();
  });

  after(async () => {
    if (viteServer) {
      await viteServer.close();
    }
    globalThis.fetch = originalFetch;
    globalThis.window = originalWindow;
    globalThis.localStorage = originalLocalStorage;
    globalThis.document = originalDocument;
  });

  beforeEach(() => {
    storageMap.clear();
    globalThis.window.location.origin = "http://127.0.0.1:4789";
    globalThis.window.location.protocol = "http:";
    globalThis.window.location.host = "127.0.0.1:4789";
    globalThis.window.location.hostname = "127.0.0.1";
    globalThis.window.location.port = "4789";
    globalThis.fetch = async () => Promise.reject(new Error("network disabled in unit tests"));
  });

  describe("SEC-01: buildGeminiProxyWsUrl", () => {
    it("resolves relative daemon proxy path to ws:// without ?key= or ?token= when unauthenticated", () => {
      const url = realtimeVoiceMod.buildGeminiProxyWsUrl("/ws/voice/realtime/gemini", {
        baseUrl: "http://127.0.0.1:4789",
      });
      assert.equal(url, "ws://127.0.0.1:4789/ws/voice/realtime/gemini");
      assert.ok(!url.includes("key="), "must never include raw Gemini ?key=");
    });

    it("resolves https:// daemon base to wss:// and appends encoded Jarvis ?token= (never ?key=)", () => {
      const url = realtimeVoiceMod.buildGeminiProxyWsUrl("/ws/voice/realtime/gemini", {
        baseUrl: "https://jarvis.tailnet.ts.net:4789/",
        apiToken: "jarvis+secret/token=1",
      });
      assert.equal(
        url,
        "wss://jarvis.tailnet.ts.net:4789/ws/voice/realtime/gemini?token=jarvis%2Bsecret%2Ftoken%3D1"
      );
      assert.ok(!url.includes("key="), "must never include raw Gemini ?key=");
    });

    it("picks up configured Jarvis API token from daemon connection storage", () => {
      daemonConnectionMod.saveDaemonConnection({
        mode: "remote",
        remoteUrl: "https://remote-jarvis.example.com:4789",
        apiToken: "remote-tok-99",
      });

      const url = realtimeVoiceMod.buildGeminiProxyWsUrl("/ws/voice/realtime/gemini");
      assert.equal(
        url,
        "wss://remote-jarvis.example.com:4789/ws/voice/realtime/gemini?token=remote-tok-99"
      );
      assert.ok(!url.includes("key="));
    });

    it("falls back to legacy jarvis_api_token in localStorage when daemon profile has no token", () => {
      storageMap.set("jarvis_api_token", "legacy-tok-42");
      const url = realtimeVoiceMod.buildGeminiProxyWsUrl("/ws/voice/realtime/gemini", {
        baseUrl: "http://127.0.0.1:4789",
      });
      assert.equal(url, "ws://127.0.0.1:4789/ws/voice/realtime/gemini?token=legacy-tok-42");
      assert.ok(!url.includes("key="));
    });

    it("does not duplicate ?token= if already present and rejects blank ws_url", () => {
      const existing = realtimeVoiceMod.buildGeminiProxyWsUrl(
        "wss://daemon.local/ws/voice/realtime/gemini?token=already",
        { apiToken: "ignored" }
      );
      assert.equal(existing, "wss://daemon.local/ws/voice/realtime/gemini?token=already");
      assert.throws(() => realtimeVoiceMod.buildGeminiProxyWsUrl("   "));
    });
  });

  describe("VOC-01: resolveHomeVoiceThreadId", () => {
    it("prefers mainStreamThreadId over a different selectedThreadId to avoid split-brain", () => {
      const resolved = homeVoiceDockMod.resolveHomeVoiceThreadId({
        mainStreamThreadId: "jarvis-main-stream",
        selectedThreadId: "secondary-thread-99",
        threads: [
          { id: "secondary-thread-99", title: "Other chat", is_main_stream: false },
          { id: "jarvis-main-stream", title: "Jarvis", is_main_stream: true },
        ],
      });
      assert.equal(resolved, "jarvis-main-stream");
    });

    it("detects main stream thread from threads list when mainStreamThreadId is null", () => {
      const resolved = homeVoiceDockMod.resolveHomeVoiceThreadId({
        mainStreamThreadId: null,
        selectedThreadId: "other-thread",
        threads: [
          { id: "other-thread", title: "Other chat", is_main_stream: false },
          { id: "thread-main-1", title: "Main", is_main_stream: true },
        ],
      });
      assert.equal(resolved, "thread-main-1");
    });

    it("falls back to selectedThreadId when no main stream thread is present", () => {
      const resolved = homeVoiceDockMod.resolveHomeVoiceThreadId({
        mainStreamThreadId: null,
        selectedThreadId: "chat-thread-7",
        threads: [{ id: "chat-thread-7", title: "Chat 7", is_main_stream: false }],
      });
      assert.equal(resolved, "chat-thread-7");
    });

    it("returns null when no thread is available", () => {
      const resolved = homeVoiceDockMod.resolveHomeVoiceThreadId({
        mainStreamThreadId: null,
        selectedThreadId: null,
        threads: [],
      });
      assert.equal(resolved, null);
    });
  });

  describe("VOC-01: realtime session thread_id & transcript persistence helpers", () => {
    it("sends thread_id in createRealtimeVoiceSession payload", async () => {
      let capturedUrl = "";
      let capturedBody = null;
      globalThis.fetch = async (url, init) => {
        capturedUrl = String(url);
        capturedBody = JSON.parse(String(init.body));
        return {
          ok: true,
          status: 200,
          text: async () =>
            JSON.stringify({
              provider: "gemini",
              transport: "websocket",
              model: "gemini-2.5-flash",
              voice: "Aoede",
              ws_url: "/ws/voice/realtime/gemini",
              instructions: "Test instructions",
              tools: [],
            }),
        };
      };

      const session = await voiceMod.createRealtimeVoiceSession(
        { provider: "gemini", voice: "Kore", thread_id: "thread-abc-123" },
        { baseUrl: "http://127.0.0.1:4789" }
      );

      assert.equal(capturedUrl, "http://127.0.0.1:4789/api/voice/realtime/session");
      assert.deepEqual(capturedBody, {
        provider: "gemini",
        voice: "Kore",
        thread_id: "thread-abc-123",
      });
      assert.equal(session.ws_url, "/ws/voice/realtime/gemini");
      assert.equal(session.api_key_ephemeral_token_or_ws_auth, undefined);
    });

    it("persists finalized transcripts to POST /api/voice/realtime/transcript and skips blanks", async () => {
      let calls = 0;
      let capturedBody = null;
      let capturedAuth = null;
      storageMap.set("jarvis_api_token", "tok-persist-1");
      globalThis.fetch = async (url, init) => {
        calls += 1;
        assert.equal(String(url), "http://127.0.0.1:4789/api/voice/realtime/transcript");
        capturedBody = JSON.parse(String(init.body));
        capturedAuth = init.headers.get("Authorization");
        return {
          ok: true,
          status: 201,
          json: async () => ({
            ok: true,
            message: {
              id: "msg-1",
              thread_id: "thread-abc-123",
              role: "user",
              content: "Ship the release today.",
            },
          }),
        };
      };

      assert.equal(
        await voiceMod.persistRealtimeTranscript("", "user", "hello", {
          baseUrl: "http://127.0.0.1:4789",
        }),
        null
      );
      assert.equal(
        await voiceMod.persistRealtimeTranscript("thread-abc-123", "user", "   ", {
          baseUrl: "http://127.0.0.1:4789",
        }),
        null
      );
      assert.equal(calls, 0);

      const res = await voiceMod.persistRealtimeTranscript(
        "thread-abc-123",
        "user",
        "  Ship the release today.  ",
        { provider: "gemini", baseUrl: "http://127.0.0.1:4789" }
      );
      assert.equal(calls, 1);
      assert.equal(capturedAuth, "Bearer tok-persist-1");
      assert.deepEqual(capturedBody, {
        thread_id: "thread-abc-123",
        role: "user",
        text: "Ship the release today.",
        provider: "gemini",
      });
      assert.equal(res?.ok, true);
      assert.equal(res?.message?.id, "msg-1");
    });
  });

  let voiceOverlayMod;
  let threadChatMod;

  describe("VOC-02: remote daemonConnection URL + token in voice.ts", () => {
      it("uses remote daemonConnection URL and Bearer token in resolveVoiceApiBase and voice API requests", async () => {
        daemonConnectionMod.saveDaemonConnection({
          mode: "remote",
          remoteUrl: "https://remote-voice.tailnet.ts.net:4789/",
          apiToken: "voice-remote-secret-77",
        });

        assert.equal(
          voiceMod.resolveVoiceApiBase(),
          "https://remote-voice.tailnet.ts.net:4789"
        );

        let capturedUrl = "";
        let capturedAuth = null;
        globalThis.fetch = async (url, init) => {
          capturedUrl = String(url);
          capturedAuth = init.headers.get("Authorization");
          return {
            ok: true,
            status: 200,
            json: async () => ({
              stt_available: true,
              active_provider: "openai",
              available_providers: ["openai"],
              tts_available: true,
              tts_provider: "openai",
            }),
          };
        };

        const status = await voiceMod.fetchVoiceStatus();
        assert.equal(capturedUrl, "https://remote-voice.tailnet.ts.net:4789/api/voice/status");
        assert.equal(capturedAuth, "Bearer voice-remote-secret-77");
        assert.equal(status.stt_available, true);
      });
    });

    describe("VOC-02: Gemini post-interrupt PCM suppression", () => {
      it("suppresses late in-flight Gemini PCM chunks after interrupt() until turnComplete or interrupted", async () => {
        const origWebSocket = globalThis.WebSocket;
        const origNavigator = globalThis.navigator;
        const origWindowAtob = globalThis.window.atob;
        const origWindowBtoa = globalThis.window.btoa;
        const origWindowAudioCtx = globalThis.window.AudioContext;
        const origRaf = globalThis.window.requestAnimationFrame;
        const origCaf = globalThis.window.cancelAnimationFrame;

        let createdWs = null;
        let startedSources = 0;
        let stoppedSources = 0;

        class MockWebSocket {
          static CONNECTING = 0;
          static OPEN = 1;
          static CLOSING = 2;
          static CLOSED = 3;
          constructor(url) {
            this.url = url;
            this.readyState = MockWebSocket.OPEN;
            this.sent = [];
            createdWs = this;
            queueMicrotask(() => {
              this.onopen?.();
            });
          }
          send(data) {
            this.sent.push(data);
          }
          close() {
            this.readyState = MockWebSocket.CLOSED;
          }
        }

        class MockAudioContext {
          constructor() {
            this.state = "running";
            this.sampleRate = 16000;
            this.currentTime = 0;
            this.destination = {};
          }
          resume() {
            return Promise.resolve();
          }
          close() {
            this.state = "closed";
            return Promise.resolve();
          }
          createMediaStreamSource() {
            return { connect() {}, disconnect() {} };
          }
          createGain() {
            return { gain: { value: 0 }, connect() {}, disconnect() {} };
          }
          createScriptProcessor() {
            return { connect() {}, disconnect() {}, onaudioprocess: null };
          }
          createAnalyser() {
            return {
              fftSize: 256,
              frequencyBinCount: 128,
              smoothingTimeConstant: 0.72,
              connect() {},
              getByteFrequencyData() {},
              getByteTimeDomainData(arr) {
                arr.fill(128);
              },
            };
          }
          createBuffer(_ch, len, rate) {
            const data = new Float32Array(len);
            return {
              duration: len / rate,
              getChannelData: () => data,
            };
          }
          createBufferSource() {
            return {
              buffer: null,
              onended: null,
              connect() {},
              disconnect() {},
              start() {
                startedSources += 1;
              },
              stop() {
                stoppedSources += 1;
              },
            };
          }
        }

        try {
          globalThis.WebSocket = MockWebSocket;
          Object.defineProperty(globalThis, "navigator", {
            configurable: true,
            value: {
              mediaDevices: {
                getUserMedia: async () => ({
                  getTracks: () => [{ stop() {} }],
                  getAudioTracks: () => [{ stop() {} }],
                }),
              },
            },
          });
          globalThis.window.AudioContext = MockAudioContext;
          globalThis.window.atob = (b64) => Buffer.from(b64, "base64").toString("binary");
          globalThis.window.btoa = (bin) => Buffer.from(bin, "binary").toString("base64");
          globalThis.window.requestAnimationFrame = () => 1;
          globalThis.window.cancelAnimationFrame = () => {};

          const client = new realtimeVoiceMod.RealtimeVoiceClient({
            baseUrl: "http://127.0.0.1:4789",
          });
          await client.connect({
            provider: "gemini",
            transport: "websocket",
            model: "gemini-2.5-flash",
            voice: "Aoede",
            ws_url: "/ws/voice/realtime/gemini",
            instructions: "Test",
            tools: [],
          });

          assert.ok(createdWs, "mock WebSocket should be created");
          // 1. Setup complete -> listening
          createdWs.onmessage({ data: JSON.stringify({ setupComplete: {} }) });
          await new Promise((r) => setTimeout(r, 0));
          assert.equal(client.getState(), "listening");

          // 2. First audio chunk plays normally -> speaking
          const pcmB64 = Buffer.from(new Uint8Array([0, 0, 10, 0, 20, 0, 30, 0])).toString("base64");
          const audioMsg = JSON.stringify({
            serverContent: {
              modelTurn: {
                parts: [{ inlineData: { mimeType: "audio/pcm;rate=24000", data: pcmB64 } }],
              },
            },
          });
          createdWs.onmessage({ data: audioMsg });
          await new Promise((r) => setTimeout(r, 0));
          assert.equal(startedSources, 1);
          assert.equal(client.getState(), "speaking");

          // 3. User calls interrupt() -> stops current audio and suppresses subsequent late chunks
          client.interrupt();
          assert.equal(stoppedSources, 1);
          assert.equal(client.getState(), "listening");

          createdWs.onmessage({ data: audioMsg });
          await new Promise((r) => setTimeout(r, 0));
          assert.equal(startedSources, 1, "late PCM chunk after interrupt() must be suppressed");
          assert.equal(client.getState(), "listening");

          // 4. turnComplete clears suppression so next turn's PCM plays normally
          createdWs.onmessage({
            data: JSON.stringify({ serverContent: { turnComplete: true } }),
          });
          await new Promise((r) => setTimeout(r, 0));

          createdWs.onmessage({ data: audioMsg });
          await new Promise((r) => setTimeout(r, 0));
          assert.equal(startedSources, 2, "next turn PCM after turnComplete must play");
          assert.equal(client.getState(), "speaking");

          // 5. interrupt() again, then serverContent.interrupted clears suppression too
          client.interrupt();
          createdWs.onmessage({ data: audioMsg });
          await new Promise((r) => setTimeout(r, 0));
          assert.equal(startedSources, 2, "late PCM chunk after 2nd interrupt() must be suppressed");

          createdWs.onmessage({
            data: JSON.stringify({ serverContent: { interrupted: true } }),
          });
          await new Promise((r) => setTimeout(r, 0));

          createdWs.onmessage({ data: audioMsg });
          await new Promise((r) => setTimeout(r, 0));
          assert.equal(startedSources, 3, "PCM after serverContent.interrupted must play");

          client.disconnect();
        } finally {
          globalThis.WebSocket = origWebSocket;
          Object.defineProperty(globalThis, "navigator", {
            configurable: true,
            value: origNavigator,
          });
          globalThis.window.AudioContext = origWindowAudioCtx;
          globalThis.window.atob = origWindowAtob;
          globalThis.window.btoa = origWindowBtoa;
          globalThis.window.requestAnimationFrame = origRaf;
          globalThis.window.cancelAnimationFrame = origCaf;
        }
      });
    });

    describe("VOC-02: WebRTC disconnected -> connected 4s grace survival", () => {
      it("survives transient disconnected -> connected within 4s grace period and disconnects after grace expiry", async (t) => {
        const origRtc = globalThis.RTCPeerConnection;
        const origNavigator = globalThis.navigator;
        const origCreateEl = globalThis.document.createElement;
        const origRaf = globalThis.window.requestAnimationFrame;
        const origCaf = globalThis.window.cancelAnimationFrame;

        let createdPc = null;
        let createdDc = null;

        class MockRtcPeerConnection {
          constructor() {
            this.connectionState = "new";
            this.ontrack = null;
            this.onconnectionstatechange = null;
            this.closed = false;
            createdPc = this;
          }
          addTrack() {}
          createDataChannel() {
            createdDc = {
              readyState: "open",
              onopen: null,
              onmessage: null,
              onerror: null,
              onclose: null,
              send() {},
              close() {
                this.readyState = "closed";
              },
            };
            return createdDc;
          }
          async createOffer() {
            return { type: "offer", sdp: "v=0-offer" };
          }
          async setLocalDescription() {}
          async setRemoteDescription() {}
          close() {
            this.closed = true;
            this.connectionState = "closed";
          }
        }

        try {
          t.mock.timers.enable({ apis: ["setTimeout"] });
          globalThis.RTCPeerConnection = MockRtcPeerConnection;
          Object.defineProperty(globalThis, "navigator", {
            configurable: true,
            value: {
              mediaDevices: {
                getUserMedia: async () => ({
                  getTracks: () => [{ stop() {} }],
                  getAudioTracks: () => [{ stop() {} }],
                }),
              },
            },
          });
          globalThis.document.createElement = () => ({
            autoplay: false,
            srcObject: null,
            setAttribute() {},
            play: () => Promise.resolve(),
            pause() {},
          });
          globalThis.window.requestAnimationFrame = () => 1;
          globalThis.window.cancelAnimationFrame = () => {};
          globalThis.fetch = async () => ({
            ok: true,
            status: 200,
            text: async () => "v=0-answer",
          });

          const client = new realtimeVoiceMod.RealtimeVoiceClient({
            baseUrl: "http://127.0.0.1:4789",
          });
          await client.connect({
            provider: "openai",
            transport: "webrtc",
            model: "gpt-4o-realtime-preview",
            voice: "verse",
            client_secret: "ek_test_123",
            endpoint_url: "https://api.openai.com/v1/realtime?model=gpt-4o-realtime-preview",
            instructions: "Test",
            tools: [],
          });

          createdPc.connectionState = "connected";
          createdDc.onopen();
          assert.equal(client.getState(), "listening");

          // 1. Transient "disconnected" for 2.5s then back to "connected" -> survives!
          createdPc.connectionState = "disconnected";
          createdPc.onconnectionstatechange();
          t.mock.timers.tick(2500);
          assert.equal(
            client.getState(),
            "listening",
            "must NOT tear down before 4s grace expires"
          );
          assert.equal(createdPc.closed, false);

          createdPc.connectionState = "connected";
          createdPc.onconnectionstatechange();
          t.mock.timers.tick(5000);
          assert.equal(
            client.getState(),
            "listening",
            "grace timer must be cleared once connected returns"
          );
          assert.equal(createdPc.closed, false);

          // 2. Sustained "disconnected" past 4s grace -> tears down cleanly
          createdPc.connectionState = "disconnected";
          createdPc.onconnectionstatechange();
          t.mock.timers.tick(4000);
          assert.equal(
            client.getState(),
            "disconnected",
            "must disconnect cleanly when still disconnected after 4s grace"
          );
          assert.equal(createdPc.closed, true);
        } finally {
          t.mock.timers.reset();
          globalThis.RTCPeerConnection = origRtc;
          Object.defineProperty(globalThis, "navigator", {
            configurable: true,
            value: origNavigator,
          });
          globalThis.document.createElement = origCreateEl;
          globalThis.window.requestAnimationFrame = origRaf;
          globalThis.window.cancelAnimationFrame = origCaf;
        }
      });
    });

    describe("VOC-02: VoiceModeOverlay thread-switch & ThreadChat isBusy helpers", () => {
      it("resets awaitingResponse, stops active TTS, and seeds spokenMessageIds on thread switch", async () => {
        voiceOverlayMod =
          voiceOverlayMod ?? (await viteServer.ssrLoadModule("/src/components/VoiceModeOverlay.tsx"));
        const refs = {
          awaitingResponse: true,
          promptedApprovalId: "apr-1",
          waitingApprovalReply: true,
          wasBusy: true,
          spokenMessageIds: new Set(["old-msg-1"]),
        };
        let stopped = 0;
        let streamReset = 0;

        voiceOverlayMod.applyVoiceThreadSwitchReset(refs, {
          isBusy: false,
          lastAssistantMessageId: "new-thread-existing-msg-9",
          stopSpeech: () => {
            stopped += 1;
          },
          resetSpeechStream: () => {
            streamReset += 1;
          },
        });

        assert.equal(refs.awaitingResponse, false);
        assert.equal(refs.promptedApprovalId, null);
        assert.equal(refs.waitingApprovalReply, false);
        assert.equal(refs.wasBusy, false);
        assert.equal(stopped, 1);
        assert.equal(streamReset, 1);
        assert.ok(refs.spokenMessageIds.has("new-thread-existing-msg-9"));
      });

      it("throws from validateVoiceSendReady when isBusy blocks send and dispatchVoiceTranscriptSend never sticks in thinking", async () => {
        voiceOverlayMod =
          voiceOverlayMod ?? (await viteServer.ssrLoadModule("/src/components/VoiceModeOverlay.tsx"));
        threadChatMod =
          threadChatMod ?? (await viteServer.ssrLoadModule("/src/components/ThreadChat.tsx"));

        assert.throws(
          () => threadChatMod.validateVoiceSendReady({ id: "t1" }, true, "Hello Jarvis"),
          /still responding/i
        );
        assert.throws(
          () => threadChatMod.validateVoiceSendReady(null, false, "Hello Jarvis"),
          /No active thread/i
        );
        assert.throws(
          () => threadChatMod.validateVoiceSendReady({ id: "t1" }, false, "   "),
          /empty/i
        );
        assert.equal(
          threadChatMod.validateVoiceSendReady({ id: "t1" }, false, "  Check status  "),
          "Check status"
        );

        // Blocked via isBusy flag
        const busyOutcome = await voiceOverlayMod.dispatchVoiceTranscriptSend(
          "Hi",
          async () => {
            throw new Error("should not be called while busy");
          },
          true
        );
        assert.equal(busyOutcome.sent, false);
        assert.ok(busyOutcome.error);

        // Blocked via returning false
        const falseOutcome = await voiceOverlayMod.dispatchVoiceTranscriptSend(
          "Hi",
          async () => false,
          false
        );
        assert.equal(falseOutcome.sent, false);

        // Blocked via throwing (e.g. ThreadChat.handleVoiceSendMessage throwing when isBusy)
        const throwOutcome = await voiceOverlayMod.dispatchVoiceTranscriptSend(
          "Hi",
          async (msg) => {
            threadChatMod.validateVoiceSendReady({ id: "t1" }, true, msg);
          },
          false
        );
        assert.equal(throwOutcome.sent, false);
        assert.match(throwOutcome.error ?? "", /still responding/i);

        // Normal send succeeds
        let sentPayload = "";
        const okOutcome = await voiceOverlayMod.dispatchVoiceTranscriptSend(
          "Summarize builds",
          async (msg) => {
            sentPayload = threadChatMod.validateVoiceSendReady({ id: "t1" }, false, msg);
          },
          false
        );
        assert.equal(okOutcome.sent, true);
        assert.equal(sentPayload, "Summarize builds");
      });
    });

    describe("VOC-03: matchVoiceMission", () => {
      it("returns null when a non-empty query does not match any candidate instead of targeting candidates[0]", () => {
        const candidates = [{ id: "1", title: "Database backup", status: "running" }];
        assert.equal(voiceMod.matchVoiceMission(candidates, "deployment"), null);
        assert.equal(voiceMod.matchVoiceMission(candidates, "  DEPLOYMENT  "), null);
      });

      it("returns the matching mission via case-insensitive substring match", () => {
        const candidates = [
          { id: "1", title: "Database backup", status: "running" },
          { id: "2", title: "Production Deployment Pipeline", status: "running" },
        ];
        assert.deepEqual(voiceMod.matchVoiceMission(candidates, "deployment"), candidates[1]);
        assert.deepEqual(voiceMod.matchVoiceMission(candidates, "  BACKUP "), candidates[0]);
      });

      it("returns candidates[0] when query is empty or undefined, and null when candidates is empty", () => {
        const candidates = [
          { id: "1", title: "Database backup", status: "running" },
          { id: "2", title: "Nightly audit", status: "running" },
        ];
        assert.deepEqual(voiceMod.matchVoiceMission(candidates, undefined), candidates[0]);
        assert.deepEqual(voiceMod.matchVoiceMission(candidates, ""), candidates[0]);
        assert.deepEqual(voiceMod.matchVoiceMission(candidates, "   "), candidates[0]);
        assert.equal(voiceMod.matchVoiceMission([], undefined), null);
        assert.equal(voiceMod.matchVoiceMission([], "backup"), null);
      });
    });
});
