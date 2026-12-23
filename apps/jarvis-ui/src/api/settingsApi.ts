import type {
  CopilotAuthStatus,
  HarnessStatusResponse,
  HealthResponse,
  ImportDotenvResponse,
  ProvidersStatusResponse,
  SecretsListResponse,
  SecretSummary,
  SettingsResponse,
  UpdateSettingsRequest,
  UpsertSecretRequest,
} from "../types/jarvis";
import type { ApiTransport } from "./http";

export function createSettingsApi(http: ApiTransport) {
  return {
    health(): Promise<HealthResponse> {
      return http.request("/api/health");
    },

    getSettings(): Promise<SettingsResponse> {
      return http.request("/api/settings");
    },

    updateSettings(patch: UpdateSettingsRequest): Promise<SettingsResponse> {
      return http.request("/api/settings", {
        method: "PATCH",
        body: JSON.stringify(patch),
      });
    },

    listSecrets(): Promise<SecretsListResponse> {
      return http.request("/api/secrets");
    },

    upsertSecret(name: string, payload: UpsertSecretRequest): Promise<SecretSummary> {
      return http.request(`/api/secrets/${encodeURIComponent(name)}`, {
        method: "PUT",
        body: JSON.stringify(payload),
      });
    },

    deleteSecret(name: string): Promise<{ deleted: boolean; name: string }> {
      return http.request(`/api/secrets/${encodeURIComponent(name)}`, {
        method: "DELETE",
      });
    },

    importDotenvSecrets(scrubDotenv = true): Promise<ImportDotenvResponse> {
      return http.request("/api/secrets/import-dotenv", {
        method: "POST",
        body: JSON.stringify({ scrub_dotenv: scrubDotenv }),
      });
    },

    checkCopilotAuthStatus(): Promise<CopilotAuthStatus> {
      return http.request("/api/copilot/auth-status", { method: "POST" });
    },

    getHarnessStatus(): Promise<HarnessStatusResponse> {
      return http.request("/api/harness/status");
    },

    listProviders(refresh = false): Promise<ProvidersStatusResponse> {
      return http.request(`/api/providers${refresh ? "?refresh=true" : ""}`);
    },

    selectProvider(provider: string, model?: string): Promise<ProvidersStatusResponse> {
      return http.request("/api/providers/select", {
        method: "POST",
        body: JSON.stringify({ provider, model }),
      });
    },
  };
}
