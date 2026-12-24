import type { BudgetPresetsMap, MissionBudget } from "./missions";
import type { AutonomyTier } from "./policy";

export interface HealthResponse {
  status: string;
  version: string;
  default_provider: string;
  loaded_agents: number;
  pending_approvals: number;
  uptime_secs: number;
}

export interface ProviderInfo {
  id: string;
  label: string;
  kind: string;
  default_model: string;
  available_models: string[];
  models_live?: boolean;
  configured: boolean;
  active: boolean;
  status_note?: string | null;
}

export interface ProvidersStatusResponse {
  active_provider: string;
  active_model: string;
  active_label: string;
  providers: ProviderInfo[];
}

export interface HarnessToolSummary {
  name: string;
  description: string;
}

export interface HarnessStatusResponse {
  active_harness: string;
  capabilities: {
    filesystem: boolean;
    shell: boolean;
    mcp: boolean;
    subagents: boolean;
    streaming: boolean;
    approvals: boolean;
    clarifications: boolean;
    infinite_sessions: boolean;
  };
  builtin_tools: HarnessToolSummary[];
  default_working_directory: string;
}

export interface SettingsDaemonInfo {
  version: string;
  bind_addr: string;
  uptime_secs: number;
  active_harness: string;
  agents_dir: string;
  db_path: string;
  mcp_config_path: string;
  knowledge_dir: string;
}

export interface SettingsSecurityInfo {
  redact_secrets_in_logs: boolean;
  api_token_env: string;
  api_token_configured: boolean;
  inbox_secret_env: string;
  inbox_secret_configured: boolean;
  teams_webhook_env: string;
  teams_webhook_configured: boolean;
  relay_signing_secret_env?: string;
  relay_signing_secret_configured?: boolean;
  slack_webhook_env?: string;
  slack_webhook_configured?: boolean;
  telegram_bot_token_env?: string;
  telegram_bot_token_configured?: boolean;
}

export interface ProviderEnvStatus {
  id: string;
  label: string;
  env_var: string;
  configured: boolean;
  endpoint?: string | null;
  byok_type?: string | null;
}

export interface NotificationsSettings {
  enabled: boolean;
  teams_webhook_url_env: string;
  notify_on_approval: boolean;
  notify_on_clarification: boolean;
  notify_on_auth_required: boolean;
  notify_on_failure: boolean;
  ui_base_url: string;
  quiet_hours_start: number | null;
  quiet_hours_end: number | null;
  weekdays_only: boolean;
  dedup_window_secs: number;
  // Phase 3B: Interactive Remote Approval Relays
  relay_enabled?: boolean;
  public_callback_base_url?: string;
  relay_signing_secret_env?: string;
  relay_token_ttl_secs?: number;
  slack_webhook_url_env?: string;
  telegram_bot_token_env?: string;
  telegram_chat_id?: string;
  notify_on_mission_budget_paused?: boolean;
  notify_on_mission_completed?: boolean;
}

export interface RelayChannelTestResult {
  channel: "teams" | "slack" | "telegram" | string;
  configured: boolean;
  sent: boolean;
  detail: string;
}

export interface RelayTestResponse {
  ok: boolean;
  any_configured: boolean;
  any_sent: boolean;
  relay_enabled: boolean;
  public_callback_base_url: string;
  channels: RelayChannelTestResult[];
}

export interface SchedulerSettings {
  single_flight_per_agent: boolean;
  quiet_hours_start: number | null;
  quiet_hours_end: number | null;
  weekdays_only: boolean;
  failure_backoff_base_secs: number;
  failure_backoff_max_secs: number;
}

export interface GuardrailsSettings {
  max_event_hops: number;
  default_max_steps: number;
  approval_timeout_secs: number;
  // Phase 2 live-configurable safety envelope fields
  budgets_enabled?: boolean;
  max_concurrent_runs?: number;
  max_concurrent_workers_per_mission?: number;
  idempotency_ttl_secs?: number;
  default_mission_budget?: MissionBudget;
  budget_presets?: BudgetPresetsMap;
}

export interface AutonomySettings {
  default_tier?: AutonomyTier;
}

export interface CopilotAuthStatus {
  is_authenticated: boolean;
  auth_type?: string | null;
  host?: string | null;
  login?: string | null;
  status_message?: string | null;
}

export interface CopilotByokSettings {
  type: "openai" | "azure" | "anthropic" | string;
  wire_api: "completions" | "responses" | string;
  base_url: string;
  api_key_env: string;
  api_key_configured: boolean;
  bearer_token_env?: string | null;
  bearer_token_configured: boolean;
  azure_api_version?: string | null;
}

export interface CopilotSettings {
  mode: "github" | "byok" | string;
  model: string;
  mock_mode: boolean;
  github_token_configured: boolean;
  native_auth?: CopilotAuthStatus | null;
  byok?: CopilotByokSettings | null;
}

export type VoiceSttProvider =
  | "azure_openai"
  | "openai"
  | "gemini"
  | "custom_openai"
  | "local_whisper"
  | "browser"
  | "none"
  | (string & {});

export type VoiceSttProviderPreference =
  | "auto"
  | "azure_openai"
  | "openai"
  | "gemini"
  | "custom_openai"
  | "local_whisper"
  | "browser"
  | (string & {});

export interface VoiceSettings {
  stt_provider: VoiceSttProviderPreference;
  azure_endpoint: string;
  azure_deployment: string;
  azure_api_version: string;
  azure_api_key_env: string;
  azure_api_key_configured: boolean;
  openai_base_url: string;
  openai_stt_model: string;
  openai_api_key_env: string;
  openai_api_key_configured: boolean;
  gemini_base_url: string;
  gemini_stt_model: string;
  gemini_api_key_env: string;
  gemini_api_key_configured: boolean;
  custom_label: string;
  custom_base_url: string;
  custom_stt_model: string;
  custom_api_key_env: string;
  custom_api_key_configured: boolean;
  whisper_cli_path: string | null;
  whisper_model_path: string | null;
  local_whisper_available: boolean;
  auto_send_after_dictation: boolean;
  auto_speak_responses: boolean;
  silence_timeout_ms: number;
  active_provider: string;
  stt_available: boolean;
}

export interface VoiceStatusResponse {
  stt_available: boolean;
  active_provider: VoiceSttProvider;
  available_providers: string[];
  azure_openai_available?: boolean;
  openai_stt_available: boolean;
  gemini_stt_available: boolean;
  custom_openai_available?: boolean;
  local_whisper_available: boolean;
  default_auto_send: boolean;
  default_auto_speak: boolean;
  silence_timeout_ms: number;
}

export interface MemoryConfig {
  proactive_wiki_recall: boolean;
  auto_librarian_enabled: boolean;
  librarian_hour_local: number;
}

export interface SettingsResponse {
  config_path: string;
  daemon: SettingsDaemonInfo;
  default_working_directory: string;
  copilot: CopilotSettings;
  voice?: VoiceSettings;
  memory?: MemoryConfig;
  notifications: NotificationsSettings;
  scheduler: SchedulerSettings;
  guardrails: GuardrailsSettings;
  autonomy?: AutonomySettings;
  security: SettingsSecurityInfo;
  providers_env_status: ProviderEnvStatus[];
}

export interface UpdateSettingsRequest {
  default_working_directory?: string;
  redact_secrets_in_logs?: boolean;
  copilot?: {
    mode?: "github" | "byok";
    model?: string;
    byok?: {
      type?: "openai" | "azure" | "anthropic" | string;
      wire_api?: "completions" | "responses" | string;
      base_url?: string;
      api_key_env?: string;
      bearer_token_env?: string;
      azure_api_version?: string;
    };
  };
  voice?: {
    stt_provider?: VoiceSttProviderPreference;
    azure_endpoint?: string;
    azure_deployment?: string;
    azure_api_version?: string;
    azure_api_key_env?: string;
    openai_base_url?: string;
    openai_stt_model?: string;
    openai_api_key_env?: string;
    gemini_base_url?: string;
    gemini_stt_model?: string;
    gemini_api_key_env?: string;
    custom_label?: string;
    custom_base_url?: string;
    custom_stt_model?: string;
    custom_api_key_env?: string;
    whisper_cli_path?: string | null;
    whisper_model_path?: string | null;
    auto_send_after_dictation?: boolean;
    auto_speak_responses?: boolean;
    silence_timeout_ms?: number;
  };
  notifications?: {
    enabled?: boolean;
    notify_on_approval?: boolean;
    notify_on_clarification?: boolean;
    notify_on_auth_required?: boolean;
    notify_on_failure?: boolean;
    ui_base_url?: string;
    quiet_hours_start?: number;
    quiet_hours_end?: number;
    clear_quiet_hours?: boolean;
    weekdays_only?: boolean;
    dedup_window_secs?: number;
    relay_enabled?: boolean;
    public_callback_base_url?: string;
    relay_signing_secret_env?: string;
    relay_token_ttl_secs?: number;
    slack_webhook_url_env?: string;
    telegram_bot_token_env?: string;
    telegram_chat_id?: string;
    notify_on_mission_budget_paused?: boolean;
    notify_on_mission_completed?: boolean;
  };
  scheduler?: {
    single_flight_per_agent?: boolean;
    quiet_hours_start?: number;
    quiet_hours_end?: number;
    clear_quiet_hours?: boolean;
    weekdays_only?: boolean;
    failure_backoff_base_secs?: number;
    failure_backoff_max_secs?: number;
  };
  guardrails?: {
    budgets_enabled?: boolean;
    max_event_hops?: number;
    default_max_steps?: number;
    approval_timeout_secs?: number;
    max_concurrent_runs?: number;
    max_concurrent_workers_per_mission?: number;
    idempotency_ttl_secs?: number;
    default_mission_budget?: MissionBudget;
    budget_presets?: BudgetPresetsMap;
  };
  autonomy?: {
    default_tier?: AutonomyTier;
  };
  memory?: Partial<MemoryConfig>;
}

export type SecretScope = "provider" | "voice" | "mcp" | "notification" | "security" | "custom";
export type SecretSource = "vault" | "env" | "dotenv" | "missing";

export interface SecretSummary {
  name: string;
  scope: SecretScope;
  description: string;
  source: SecretSource;
  configured: boolean;
  stored_in_vault: boolean;
  masked_hint: string | null;
  referenced_by: string[];
  updated_at: string | null;
}

export interface SecretsListResponse {
  backend: string;
  backend_label: string;
  backend_healthy: boolean;
  backend_detail: string;
  scrub_subprocess_env: boolean;
  dotenv_migratable_count: number;
  dotenv_migratable_keys: string[];
  secrets: SecretSummary[];
}

export interface UpsertSecretRequest {
  value: string;
  scope?: SecretScope;
  description?: string;
}

export interface ImportDotenvResponse {
  imported: string[];
  skipped: string[];
  scrubbed_dotenv: boolean;
  dotenv_path: string | null;
}
