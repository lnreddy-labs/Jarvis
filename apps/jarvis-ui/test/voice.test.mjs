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
});
