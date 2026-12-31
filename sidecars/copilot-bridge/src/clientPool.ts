import fs from "node:fs";
import type {
  ClientObservabilityOptions,
  CopilotClient,
  CopilotClientOptions,
  ModelCapabilitiesOverride,
  NamedProviderConfig,
} from "@microsoft/copilot-sdk";
import {
  getMockAuthStatus,
  getMockModels,
  getMockQuota,
  MOCK_BUILTIN_TOOLS,
} from "./mockMode.js";
import {
  activeRequests,
  activeSessions,
  cancelPendingForTarget,
  type HarnessToolsParams,
  type IncomingByokProvider,
} from "./protocol.js";

// ---------------------------------------------------------------------------
// BYOK Provider Resolution (e.g., Gemini OpenAI-Compatible Endpoint)
// ---------------------------------------------------------------------------

export const DEFAULT_BYOK_PROVIDER_NAME = "jarvis-byok";

export const DEFAULT_BYOK_VISION_CAPABILITIES: ModelCapabilitiesOverride = {
  supports: {
    vision: true,
  },
  limits: {
    vision: {
      supported_media_types: [
        "image/png",
        "image/jpeg",
        "image/webp",
        "image/gif",
      ],
      max_prompt_images: 16,
      max_prompt_image_size: 20 * 1024 * 1024,
    },
  },
};

export function resolveByokVision(
  param?: IncomingByokProvider | null
): boolean {
  if (typeof param?.vision === "boolean") {
    return param.vision;
  }
  const envVal = (process.env.JARVIS_COPILOT_BYOK_VISION ?? "")
    .trim()
    .toLowerCase();
  if (envVal === "0" || envVal === "false" || envVal === "no" || envVal === "off") {
    return false;
  }
  return true;
}

export function resolveByokProvider(
  param?: IncomingByokProvider | null
): NamedProviderConfig | undefined {
  // Explicit `null` means the caller selected native GitHub Copilot mode — do not fall back to env vars.
  if (param === null) {
    return undefined;
  }

  const baseUrl = (
    param?.baseUrl ??
    param?.base_url ??
    process.env.JARVIS_COPILOT_BYOK_BASE_URL ??
    ""
  ).trim();

  if (!baseUrl) {
    return undefined;
  }

  const rawType = (
    param?.type ??
    process.env.JARVIS_COPILOT_BYOK_TYPE ??
    "openai"
  )
    .trim()
    .toLowerCase();
  const type: "openai" | "azure" | "anthropic" =
    rawType === "azure" || rawType === "anthropic" ? rawType : "openai";

  const rawWireApi = (
    param?.wireApi ??
    param?.wire_api ??
    process.env.JARVIS_COPILOT_BYOK_WIRE_API ??
    "completions"
  )
    .trim()
    .toLowerCase();
  const wireApi: "completions" | "responses" =
    rawWireApi === "responses" ? "responses" : "completions";

  const envKeyName = process.env.JARVIS_COPILOT_BYOK_API_KEY_ENV?.trim();
  const apiKey = (
    param?.apiKey ??
    param?.api_key ??
    process.env.JARVIS_COPILOT_BYOK_API_KEY ??
    (envKeyName ? process.env[envKeyName] : undefined) ??
    ""
  ).trim();

  const bearerToken = (
    param?.bearerToken ??
    param?.bearer_token ??
    process.env.JARVIS_COPILOT_BYOK_BEARER_TOKEN ??
    ""
  ).trim();

  const config: NamedProviderConfig = {
    name: DEFAULT_BYOK_PROVIDER_NAME,
    type,
    baseUrl,
  };

  if (type === "openai" || type === "azure") {
    config.wireApi = wireApi;
  }

  if (bearerToken) {
    config.bearerToken = bearerToken;
  } else if (apiKey) {
    config.apiKey = apiKey;
  }

  if (type === "azure") {
    const apiVersion = (
      param?.azure?.apiVersion ??
      param?.azure?.api_version ??
      process.env.JARVIS_COPILOT_BYOK_AZURE_API_VERSION ??
      ""
    ).trim();
    if (apiVersion) {
      config.azure = { apiVersion };
    }
  }

  return config;
}

// ---------------------------------------------------------------------------
// Persistent Shared CopilotClient (supports parallel sessions & A2A fan-out)
// ---------------------------------------------------------------------------

export type ClientAuthMode = "byok" | "github";
type CopilotClientConstructor = new (options: CopilotClientOptions) => CopilotClient;

export interface CopilotSdkModule {
  CopilotClient?: CopilotClientConstructor;
  default?: {
    CopilotClient?: CopilotClientConstructor;
  };
}

let sharedSdkModule: CopilotSdkModule | null = null;
let sharedClient: CopilotClient | null = null;
let sharedClientMode: ClientAuthMode | null = null;
let clientStartPromise: Promise<CopilotClient> | null = null;
let clientLifecycleChain: Promise<void> = Promise.resolve();

function runClientTransition<T>(fn: () => Promise<T>): Promise<T> {
  const next = clientLifecycleChain.then(fn, fn);
  clientLifecycleChain = next.then(
    () => undefined,
    () => undefined
  );
  return next;
}

export function setCopilotSdkForTests(sdk: CopilotSdkModule | null): void {
  sharedSdkModule = sdk;
}

export async function getCopilotSdk(): Promise<CopilotSdkModule> {
  if (sharedSdkModule) return sharedSdkModule;
  const sdk: CopilotSdkModule = await import("@microsoft/copilot-sdk");
  sharedSdkModule = sdk;
  return sdk;
}

export function buildClientLogLevel(): NonNullable<
  ClientObservabilityOptions["logLevel"]
> {
  const raw = (process.env.JARVIS_COPILOT_LOG_LEVEL ?? "error").trim().toLowerCase();
  if (
    raw === "none" ||
    raw === "error" ||
    raw === "warning" ||
    raw === "info" ||
    raw === "debug" ||
    raw === "all"
  ) {
    return raw;
  }
  return "error";
}

export async function disconnectAllManagedSessions(): Promise<void> {
  cancelPendingForTarget({ all: true });
  const sessions = Array.from(activeSessions.values());
  activeSessions.clear();
  for (const managed of sessions) {
    try {
      await managed.session.disconnect();
    } catch {
      // ignore disconnect race
    }
  }
}

export function resolveGithubToken(): string | undefined {
  const raw = process.env.GITHUB_TOKEN?.trim();
  if (!raw) return undefined;
  const lower = raw.toLowerCase();
  if (
    lower === "ghp_your_token_here" ||
    lower.includes("your_token_here") ||
    lower.includes("replace_me")
  ) {
    return undefined;
  }
  return raw;
}

export function getCurrentSharedClient(): CopilotClient | null {
  return sharedClient;
}

export function getCurrentSharedClientMode(): ClientAuthMode | null {
  return sharedClientMode;
}

async function createAndStartCopilotClient(
  sdk: CopilotSdkModule,
  isByok: boolean
): Promise<CopilotClient> {
  const CopilotClientCtor = sdk.CopilotClient ?? sdk.default?.CopilotClient;
  if (!CopilotClientCtor) {
    throw new Error(
      "Could not find CopilotClient export in @microsoft/copilot-sdk. Verify package version or set JARVIS_COPILOT_MOCK=1."
    );
  }
  const clientOpts: CopilotClientOptions = {
    mode: "coding-agent",
    observability: {
      logLevel: buildClientLogLevel(),
    },
  };
  const cliOverride = process.env.JARVIS_COPILOT_CLI_PATH?.trim();
  if (cliOverride && fs.existsSync(cliOverride)) {
    clientOpts.runtime = { kind: "spawned-stdio", path: cliOverride };
  } else if (!process.env.COPILOT_SDK_DEFAULT_CONNECTION?.trim()) {
    // Keep child-process isolation by default (matching v1 behavior and preserving
    // independent BYOK/GitHub client lifetimes) unless explicitly opted in via env.
    clientOpts.runtime = { kind: "spawned-stdio" };
  }
  if (isByok) {
    // In BYOK mode, Copilot runtime does not need GitHub authentication;
    // disabling logged-in user auth ignores ambient GITHUB_TOKEN/GH_TOKEN env vars.
    clientOpts.github = { useLoggedInUser: false };
  } else {
    const ghToken = resolveGithubToken();
    if (ghToken) {
      clientOpts.github = { token: ghToken };
    }
  }
  const client: CopilotClient = new CopilotClientCtor(clientOpts);
  await client.start();
  return client;
}

async function getOrStartSharedClientUnlocked(
  sdk: CopilotSdkModule,
  isByok: boolean
): Promise<CopilotClient> {
  const desiredMode: ClientAuthMode = isByok ? "byok" : "github";

  if (sharedClient && sharedClientMode === desiredMode) {
    return sharedClient;
  }

  // If switching between BYOK and GitHub Copilot modes, close active sessions and stop old client cleanly
  if (sharedClient && sharedClientMode !== desiredMode) {
    await disconnectAllManagedSessions();
    const oldClient = sharedClient;
    sharedClient = null;
    sharedClientMode = null;
    clientStartPromise = null;
    try {
      await oldClient.stop();
    } catch {
      // ignore stop race when switching auth mode
    }
  }

  sharedClientMode = desiredMode;
  clientStartPromise = (async () => {
    const client = await createAndStartCopilotClient(sdk, isByok);
    sharedClient = client;
    return client;
  })().catch((err) => {
    clientStartPromise = null;
    sharedClient = null;
    sharedClientMode = null;
    throw err;
  });

  try {
    return await clientStartPromise;
  } finally {
    clientStartPromise = null;
  }
}

export async function stopSharedClient(): Promise<void> {
  await runClientTransition(async () => {
    const client = sharedClient;
    sharedClient = null;
    sharedClientMode = null;
    clientStartPromise = null;
    if (!client) return;
    try {
      await client.stop();
    } catch {
      // ignore stop race
    }
  });
}

export async function getSharedClient(
  isByok: boolean
): Promise<{ sdk: CopilotSdkModule; client: CopilotClient }> {
  return await runClientTransition(async () => {
    const sdk = await getCopilotSdk();
    const client = await getOrStartSharedClientUnlocked(sdk, isByok);
    return { sdk, client };
  });
}

async function withIsolatedTempClient<T>(
  sdk: CopilotSdkModule,
  isByok: boolean,
  fn: (client: CopilotClient) => Promise<T>
): Promise<T> {
  const tempClient = await createAndStartCopilotClient(sdk, isByok);
  try {
    return await fn(tempClient);
  } finally {
    try {
      await tempClient.stop();
    } catch {
      // ignore stop race on isolated temporary client
    }
  }
}

async function withGithubQueryClient<T>(
  fn: (client: CopilotClient) => Promise<T>
): Promise<T> {
  // Atomically inspect mode (serialized after any in-flight lifecycle transition)
  // so GitHub status/quota/model queries NEVER clobber an active BYOK shared client
  // or disconnect active BYOK sessions.
  const resolution = await runClientTransition(async () => {
    const sdk = await getCopilotSdk();
    if (sharedClientMode === "byok") {
      return { sdk, client: null as CopilotClient | null };
    }
    const client = await getOrStartSharedClientUnlocked(sdk, false);
    return { sdk, client };
  });

  if (resolution.client) {
    return await fn(resolution.client);
  }

  return await withIsolatedTempClient(resolution.sdk, false, fn);
}

// ---------------------------------------------------------------------------
// Health, Account, Quota, Model & Built-In Tool Queries
// ---------------------------------------------------------------------------

export function handleCopilotHealth(): {
  ok: true;
  mode: ClientAuthMode | null;
  mock_mode: boolean;
  model: string;
  byok:
    | {
        enabled: true;
        type: string;
        wire_api: string;
        base_url: string;
        has_key: boolean;
      }
    | { enabled: false };
  capabilities: {
    streaming: boolean;
    tools: boolean;
    vision_attachments: boolean;
    cancellation: boolean;
    concurrent_requests: boolean;
    byok: boolean;
    session_harness: boolean;
    mcp: boolean;
    permissions: boolean;
    user_input: boolean;
  };
  active_requests: number;
  active_sessions: number;
} {
  const envByok = resolveByokProvider();
  return {
    ok: true,
    mode: sharedClientMode,
    mock_mode: process.env.JARVIS_COPILOT_MOCK === "1",
    model:
      process.env.JARVIS_COPILOT_MODEL ||
      (envByok ? "gemini-4-hydrogen" : "gpt-4.1"),
    byok: envByok
      ? {
          enabled: true,
          type: envByok.type ?? "openai",
          wire_api: envByok.wireApi ?? "completions",
          base_url: envByok.baseUrl,
          has_key: Boolean(envByok.apiKey || envByok.bearerToken),
        }
      : { enabled: false },
    capabilities: {
      streaming: true,
      tools: true,
      vision_attachments: true,
      cancellation: true,
      concurrent_requests: true,
      byok: true,
      session_harness: true,
      mcp: true,
      permissions: true,
      user_input: true,
    },
    active_requests: activeRequests.size,
    active_sessions: activeSessions.size,
  };
}

export async function handleCopilotAuthStatus(): Promise<{
  is_authenticated: boolean;
  auth_type: string | null;
  host: string | null;
  login: string | null;
  status_message: string | null;
}> {
  if (process.env.JARVIS_COPILOT_MOCK === "1") {
    return getMockAuthStatus();
  }

  return await withGithubQueryClient(async (client) => {
    const auth = await client.getAuthStatus();
    return {
      is_authenticated: Boolean(auth?.isAuthenticated),
      auth_type: auth?.authType ?? null,
      host: auth?.host ?? null,
      login: auth?.login ?? null,
      status_message: auth?.statusMessage ?? null,
    };
  });
}

export function formatQuotaLabel(key: string): string {
  switch (key.trim().toLowerCase()) {
    case "premium_interactions":
      return "Premium Requests";
    case "chat":
      return "Chat";
    case "completions":
      return "Code Completions";
    default:
      return key
        .split(/[_\-\s]+/)
        .filter(Boolean)
        .map((part) => part.charAt(0).toUpperCase() + part.slice(1))
        .join(" ");
  }
}

export async function handleCopilotQuota(): Promise<{
  available: boolean;
  mode: string;
  note: string | null;
  snapshots: Array<{
    key: string;
    label: string;
    is_unlimited: boolean;
    entitlement_requests: number;
    used_requests: number;
    remaining_percentage: number;
    overage: number;
    overage_allowed: boolean;
    usage_allowed_when_exhausted: boolean;
    reset_date: string | null;
  }>;
}> {
  if (process.env.JARVIS_COPILOT_MOCK === "1") {
    return getMockQuota();
  }

  return await withGithubQueryClient(async (client) => {
    const rpcAccount = client.rpc?.account;
    if (!rpcAccount || typeof rpcAccount.getQuota !== "function") {
      return {
        available: false,
        mode: "unavailable",
        note: "account.getQuota RPC is not supported by this Copilot runtime version.",
        snapshots: [],
      };
    }

    const res = await rpcAccount.getQuota({});
    const rawMap = res?.quotaSnapshots ?? {};

    const snapshots = Object.entries(rawMap)
      .filter(
        (entry): entry is [string, NonNullable<(typeof rawMap)[string]>] =>
          Boolean(entry[1] && typeof entry[1] === "object")
      )
      .map(([key, snap]) => ({
        key,
        label: formatQuotaLabel(key),
        is_unlimited: Boolean(snap.isUnlimitedEntitlement),
        entitlement_requests:
          typeof snap.entitlementRequests === "number" &&
          Number.isFinite(snap.entitlementRequests)
            ? snap.entitlementRequests
            : 0,
        used_requests:
          typeof snap.usedRequests === "number" && Number.isFinite(snap.usedRequests)
            ? snap.usedRequests
            : 0,
        remaining_percentage:
          typeof snap.remainingPercentage === "number" &&
          Number.isFinite(snap.remainingPercentage)
            ? Math.max(0, Math.min(100, snap.remainingPercentage))
            : 0,
        overage:
          typeof snap.overage === "number" && Number.isFinite(snap.overage)
            ? snap.overage
            : 0,
        overage_allowed: Boolean(snap.overageAllowedWithExhaustedQuota),
        usage_allowed_when_exhausted: Boolean(snap.usageAllowedWithExhaustedQuota),
        reset_date:
          typeof snap.resetDate === "string" && snap.resetDate.trim()
            ? snap.resetDate
            : null,
      }))
      .sort((a, b) => {
        const rank = (k: string) =>
          k === "premium_interactions" ? 0 : k === "chat" ? 1 : k === "completions" ? 2 : 3;
        return rank(a.key) - rank(b.key) || a.key.localeCompare(b.key);
      });

    return {
      available: snapshots.length > 0,
      mode: "github",
      note:
        snapshots.length > 0
          ? null
          : "No quota snapshots returned for the signed-in GitHub account.",
      snapshots,
    };
  });
}

export async function handleCopilotModels(): Promise<{
  models: Array<{
    id: string;
    name: string;
    policy_state: string | null;
    billing_multiplier: number | null;
    supports_vision: boolean;
    supports_reasoning_effort: boolean;
  }>;
}> {
  if (process.env.JARVIS_COPILOT_MOCK === "1") {
    return getMockModels();
  }

  return await withGithubQueryClient(async (client) => {
    const rawModels = await client.listModels();
    const list = Array.isArray(rawModels) ? rawModels : [];
    const filtered = list.filter((m) => {
      const id = typeof m?.id === "string" ? m.id.trim() : "";
      if (!id) return false;
      const state = m?.policy?.state;
      return state !== "disabled";
    });

    return {
      models: filtered.map((m) => ({
        id: m.id.trim(),
        name: (m.name ?? m.id).trim(),
        policy_state: m.policy?.state ?? null,
        billing_multiplier:
          typeof m.billing?.multiplier === "number" ? m.billing.multiplier : null,
        supports_vision: Boolean(m.capabilities?.supports?.vision),
        supports_reasoning_effort: Boolean(m.capabilities?.supports?.reasoningEffort),
      })),
    };
  });
}

export async function handleHarnessTools(params: HarnessToolsParams): Promise<{
  tools: Array<{ name: string; description: string }>;
}> {
  if (process.env.JARVIS_COPILOT_MOCK === "1") {
    return { tools: MOCK_BUILTIN_TOOLS };
  }

  const byokProvider = resolveByokProvider(params.provider);
  const wantByok = Boolean(byokProvider);
  const desiredMode: ClientAuthMode = wantByok ? "byok" : "github";
  const listParams = params.model?.trim() ? { model: params.model.trim() } : {};

  const queryTools = async (client: CopilotClient) => {
    const result = await client.rpc.tools.list(listParams);
    const tools = Array.isArray(result?.tools) ? result.tools : [];
    return {
      tools: tools.map((t) => ({
        name: t.name,
        description: t.description ?? "",
      })),
    };
  };

  const resolution = await runClientTransition(async () => {
    const sdk = await getCopilotSdk();
    if (
      sharedClientMode !== null &&
      sharedClientMode !== desiredMode &&
      activeSessions.size > 0
    ) {
      return { sdk, client: null as CopilotClient | null };
    }
    const client = await getOrStartSharedClientUnlocked(sdk, wantByok);
    return { sdk, client };
  });

  if (resolution.client) {
    return await queryTools(resolution.client);
  }
  return await withIsolatedTempClient(resolution.sdk, wantByok, queryTools);
}
