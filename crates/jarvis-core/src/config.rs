use crate::missions::MissionBudget;
use crate::policy::AutonomyTier;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JarvisConfig {
    #[serde(default)]
    pub daemon: DaemonConfig,
    #[serde(default)]
    pub guardrails: GuardrailsConfig,
    #[serde(default)]
    pub autonomy: AutonomyConfig,
    #[serde(default)]
    pub notifications: NotificationsConfig,
    #[serde(default)]
    pub security: SecurityConfig,
    #[serde(default)]
    pub secrets: SecretsConfig,
    #[serde(default)]
    pub scheduler: SchedulerConfig,
    #[serde(default)]
    pub memory: MemoryConfig,
    #[serde(default)]
    pub voice: VoiceConfig,
    #[serde(default)]
    pub providers: ProvidersConfig,
    #[serde(default)]
    pub mcp_servers: Vec<McpServerConfig>,
}

impl Default for JarvisConfig {
    fn default() -> Self {
        Self {
            daemon: DaemonConfig::default(),
            guardrails: GuardrailsConfig::default(),
            autonomy: AutonomyConfig::default(),
            notifications: NotificationsConfig::default(),
            security: SecurityConfig::default(),
            secrets: SecretsConfig::default(),
            scheduler: SchedulerConfig::default(),
            memory: MemoryConfig::default(),
            voice: VoiceConfig::default(),
            providers: ProvidersConfig::default(),
            mcp_servers: Vec::new(),
        }
    }
}

impl JarvisConfig {
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)
            .with_context(|| format!("failed to read config {}", path.display()))?;
        let mut cfg: JarvisConfig =
            toml::from_str(&raw).with_context(|| format!("invalid TOML in {}", path.display()))?;

        // Allow environment overrides for quick Windows setup
        if let Ok(default_provider) = std::env::var("JARVIS_DEFAULT_PROVIDER") {
            if !default_provider.trim().is_empty() {
                cfg.providers.default = default_provider;
            }
        }
        if let Ok(base_url) = std::env::var("JARVIS_OPENAI_BASE_URL") {
            if !base_url.trim().is_empty() {
                cfg.providers.openai_compat.base_url = base_url;
            }
        }
        if let Ok(model) = std::env::var("JARVIS_OPENAI_MODEL") {
            if !model.trim().is_empty() {
                cfg.providers.openai_compat.model = model;
            }
        }
        if let Ok(model) = std::env::var("JARVIS_GEMINI_MODEL") {
            if !model.trim().is_empty() {
                cfg.providers.gemini.model = model;
            }
        }
        if let Ok(base_url) = std::env::var("JARVIS_GEMINI_BASE_URL") {
            if !base_url.trim().is_empty() {
                cfg.providers.gemini.base_url = base_url;
            }
        }
        if let Ok(model) = std::env::var("JARVIS_COPILOT_MODEL") {
            if !model.trim().is_empty() {
                cfg.providers.copilot.model = model;
            }
        }
        if let Ok(mock) = std::env::var("JARVIS_COPILOT_MOCK") {
            let v = mock.trim().to_ascii_lowercase();
            if v == "1" || v == "true" {
                cfg.providers.copilot.mock_mode = true;
            }
        }
        if let Ok(mode) = std::env::var("JARVIS_COPILOT_MODE") {
            let trimmed = mode.trim().to_ascii_lowercase();
            if matches!(trimmed.as_str(), "github" | "native" | "default" | "copilot") {
                cfg.providers.copilot.mode = Some("github".to_string());
            } else if trimmed == "byok" {
                cfg.providers.copilot.mode = Some("byok".to_string());
            }
        }
        if let Ok(base_url) = std::env::var("JARVIS_COPILOT_BYOK_BASE_URL") {
            let trimmed = base_url.trim().to_string();
            if !trimmed.is_empty() {
                let byok = cfg
                    .providers
                    .copilot
                    .byok
                    .get_or_insert_with(|| CopilotByokConfig {
                        provider_type: default_copilot_byok_type(),
                        wire_api: default_copilot_byok_wire_api(),
                        base_url: trimmed.clone(),
                        api_key_env: default_gemini_key_env(),
                        bearer_token_env: None,
                        azure_api_version: None,
                        vision: true,
                    });
                byok.base_url = trimmed;
            }
        }
        if let Some(byok) = cfg.providers.copilot.byok.as_mut() {
            if let Ok(provider_type) = std::env::var("JARVIS_COPILOT_BYOK_TYPE") {
                if !provider_type.trim().is_empty() {
                    byok.provider_type = provider_type.trim().to_string();
                }
            }
            if let Ok(wire_api) = std::env::var("JARVIS_COPILOT_BYOK_WIRE_API") {
                if !wire_api.trim().is_empty() {
                    byok.wire_api = wire_api.trim().to_string();
                }
            }
            if let Ok(key_env) = std::env::var("JARVIS_COPILOT_BYOK_API_KEY_ENV") {
                if !key_env.trim().is_empty() {
                    byok.api_key_env = key_env.trim().to_string();
                }
            }
            if let Ok(bearer_env) = std::env::var("JARVIS_COPILOT_BYOK_BEARER_TOKEN_ENV") {
                if !bearer_env.trim().is_empty() {
                    byok.bearer_token_env = Some(bearer_env.trim().to_string());
                }
            }
            if let Ok(vision_env) = std::env::var("JARVIS_COPILOT_BYOK_VISION") {
                let norm = vision_env.trim().to_ascii_lowercase();
                if matches!(norm.as_str(), "0" | "false" | "no" | "off") {
                    byok.vision = false;
                } else if matches!(norm.as_str(), "1" | "true" | "yes" | "on") {
                    byok.vision = true;
                }
            }
        }

        if let Ok(ui_base_url) = std::env::var("JARVIS_UI_BASE_URL") {
            if !ui_base_url.trim().is_empty() {
                cfg.notifications.ui_base_url = ui_base_url.trim().to_string();
            }
        }
        if let Ok(origins) = std::env::var("JARVIS_ALLOWED_ORIGINS") {
            let parsed: Vec<String> = origins
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if !parsed.is_empty() {
                cfg.security.allowed_origins = parsed;
            }
        }
        if let Ok(skill_dirs) = std::env::var("JARVIS_SKILLS_DIRS") {
            let parsed: Vec<String> = skill_dirs
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if !parsed.is_empty() {
                cfg.daemon.skills_dirs = parsed;
            }
        }
        if let Ok(stt_provider) = std::env::var("JARVIS_VOICE_STT_PROVIDER") {
            if !stt_provider.trim().is_empty() {
                cfg.voice.stt_provider = stt_provider.trim().to_string();
            }
        }
        if let Ok(azure_ep) = std::env::var("JARVIS_VOICE_AZURE_ENDPOINT") {
            if !azure_ep.trim().is_empty() {
                cfg.voice.azure_endpoint = azure_ep.trim().to_string();
            }
        }
        if let Ok(azure_dep) = std::env::var("JARVIS_VOICE_AZURE_DEPLOYMENT") {
            if !azure_dep.trim().is_empty() {
                cfg.voice.azure_deployment = azure_dep.trim().to_string();
            }
        }
        if let Ok(azure_ver) = std::env::var("JARVIS_VOICE_AZURE_API_VERSION") {
            if !azure_ver.trim().is_empty() {
                cfg.voice.azure_api_version = azure_ver.trim().to_string();
            }
        }
        if let Ok(whisper_cli) = std::env::var("JARVIS_WHISPER_CLI_PATH") {
            if !whisper_cli.trim().is_empty() {
                cfg.voice.whisper_cli_path = Some(whisper_cli.trim().to_string());
            }
        }
        if let Ok(whisper_model) = std::env::var("JARVIS_WHISPER_MODEL_PATH") {
            if !whisper_model.trim().is_empty() {
                cfg.voice.whisper_model_path = Some(whisper_model.trim().to_string());
            }
        }

        Ok(cfg)
    }

    /// Parse a config file without applying environment overrides (used before persisting edits).
    pub fn load_raw(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)
            .with_context(|| format!("failed to read config {}", path.display()))?;
        toml::from_str(&raw).with_context(|| format!("invalid TOML in {}", path.display()))
    }

    /// Persist this configuration cleanly as pretty TOML (atomic temp-file rename with fallback).
    pub fn save(&self, path: &Path) -> Result<()> {
        let serialized = toml::to_string_pretty(self)
            .with_context(|| format!("failed to serialize config {}", path.display()))?;
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let tmp_path = path.with_extension("toml.tmp");
        fs::write(&tmp_path, &serialized)?;
        if fs::rename(&tmp_path, path).is_err() {
            fs::write(path, &serialized)?;
            let _ = fs::remove_file(&tmp_path);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonConfig {
    #[serde(default = "default_bind_addr")]
    pub bind_addr: String,
    #[serde(default = "default_db_path")]
    pub db_path: String,
    #[serde(default = "default_agents_dir")]
    pub agents_dir: String,
    /// Directories scanned by the Copilot SDK for `SKILL.md` Agent Skills.
    #[serde(default = "default_skills_dirs")]
    pub skills_dirs: Vec<String>,
    /// Globally disabled skill names (matched against `SKILL.md` frontmatter `name`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disabled_skills: Vec<String>,
    #[serde(default = "default_mcp_config_path")]
    pub mcp_config_path: String,
    #[serde(default = "default_knowledge_dir")]
    pub knowledge_dir: String,
    #[serde(default = "default_log_level")]
    pub log_level: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_working_directory: Option<String>,
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self {
            bind_addr: default_bind_addr(),
            db_path: default_db_path(),
            agents_dir: default_agents_dir(),
            skills_dirs: default_skills_dirs(),
            disabled_skills: Vec::new(),
            mcp_config_path: default_mcp_config_path(),
            knowledge_dir: default_knowledge_dir(),
            log_level: default_log_level(),
            default_working_directory: None,
        }
    }
}

fn default_bind_addr() -> String {
    "127.0.0.1:4789".to_string()
}

fn default_db_path() -> String {
    "./data/jarvis.db".to_string()
}

fn default_agents_dir() -> String {
    "./agents".to_string()
}

fn default_skills_dirs() -> Vec<String> {
    vec!["./skills".to_string()]
}

fn default_mcp_config_path() -> String {
    "./data/mcp.json".to_string()
}

fn default_knowledge_dir() -> String {
    "./data/knowledge".to_string()
}

fn default_log_level() -> String {
    "info".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GuardrailsConfig {
    /// Enable per-mission token/tool-call/wall-clock budget limits and UI meters.
    /// Set to `false` to work freely without budget caps, warnings, or budget UI chrome.
    #[serde(default = "default_budgets_enabled")]
    pub budgets_enabled: bool,
    #[serde(default = "default_max_hops")]
    pub max_event_hops: u8,
    #[serde(default = "default_max_steps")]
    pub default_max_steps: usize,
    #[serde(default = "default_approval_timeout")]
    pub approval_timeout_secs: u64,
    /// Global active background run cap (Phase 0 Decision 1 default: 6).
    #[serde(default = "default_max_concurrent_runs")]
    pub max_concurrent_runs: usize,
    /// Per-mission concurrent worker cap in swarm mode (Phase 0 Decision 1 default: 3).
    #[serde(default = "default_max_workers_per_mission")]
    pub max_concurrent_workers_per_mission: u32,
    /// Retention TTL (seconds) for SQLite `idempotency_records` entries (default: 86,400 = 24h).
    #[serde(default = "default_idempotency_ttl_secs")]
    pub idempotency_ttl_secs: u64,
    /// Default hard budget applied to Missions when neither request nor specialist specifies one.
    #[serde(default)]
    pub default_mission_budget: MissionBudget,
    /// Live-configurable named Mission budget presets (`quick`, `standard`, `deep`).
    #[serde(default = "default_budget_presets")]
    pub budget_presets: BTreeMap<String, MissionBudget>,
}

impl Default for GuardrailsConfig {
    fn default() -> Self {
        Self {
            budgets_enabled: default_budgets_enabled(),
            max_event_hops: default_max_hops(),
            default_max_steps: default_max_steps(),
            approval_timeout_secs: default_approval_timeout(),
            max_concurrent_runs: default_max_concurrent_runs(),
            max_concurrent_workers_per_mission: default_max_workers_per_mission(),
            idempotency_ttl_secs: default_idempotency_ttl_secs(),
            default_mission_budget: MissionBudget::standard(),
            budget_presets: default_budget_presets(),
        }
    }
}

impl GuardrailsConfig {
    /// Resolve a named budget preset from live config (`budget_presets`), falling back to built-in
    /// defaults and finally `default_mission_budget`.
    pub fn resolve_budget_preset(&self, profile: &str) -> MissionBudget {
        let key = profile.trim().to_ascii_lowercase();
        if let Some(configured) = self.budget_presets.get(&key) {
            return configured.clone();
        }
        MissionBudget::preset(&key).unwrap_or_else(|| self.default_mission_budget.clone())
    }
}

fn default_budgets_enabled() -> bool {
    true
}

fn default_max_hops() -> u8 {
    3
}

fn default_max_steps() -> usize {
    12
}

fn default_approval_timeout() -> u64 {
    86_400
}

fn default_max_concurrent_runs() -> usize {
    6
}

fn default_max_workers_per_mission() -> u32 {
    3
}

fn default_idempotency_ttl_secs() -> u64 {
    86_400
}

fn default_budget_presets() -> BTreeMap<String, MissionBudget> {
    MissionBudget::default_presets_map()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AutonomyConfig {
    /// Global default autonomy tier for new specialists and Missions (`observe` | `recommend` | `execute`).
    #[serde(default)]
    pub default_tier: AutonomyTier,
}

impl Default for AutonomyConfig {
    fn default() -> Self {
        Self {
            default_tier: AutonomyTier::Recommend,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProvidersConfig {
    #[serde(default = "default_provider_name")]
    pub default: String,
    #[serde(default)]
    pub gemini: GeminiConfig,
    #[serde(default)]
    pub openai_compat: OpenAiCompatConfig,
    #[serde(default)]
    pub copilot: CopilotSidecarConfig,
    /// Additional user-defined OpenAI-compatible provider profiles (e.g. ollama, openrouter, groq, azure).
    #[serde(default)]
    pub custom: HashMap<String, OpenAiCompatConfig>,
}

impl Default for ProvidersConfig {
    fn default() -> Self {
        Self {
            default: default_provider_name(),
            gemini: GeminiConfig::default(),
            openai_compat: OpenAiCompatConfig::default(),
            copilot: CopilotSidecarConfig::default(),
            custom: HashMap::new(),
        }
    }
}

fn default_provider_name() -> String {
    "copilot".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GeminiConfig {
    #[serde(default = "default_gemini_base")]
    pub base_url: String,
    #[serde(default = "default_gemini_model")]
    pub model: String,
    #[serde(default = "default_gemini_key_env")]
    pub api_key_env: String,
    #[serde(default = "default_gemini_models")]
    pub available_models: Vec<String>,
}

impl Default for GeminiConfig {
    fn default() -> Self {
        Self {
            base_url: default_gemini_base(),
            model: default_gemini_model(),
            api_key_env: default_gemini_key_env(),
            available_models: default_gemini_models(),
        }
    }
}

fn default_gemini_base() -> String {
    "https://generativelanguage.googleapis.com/v1beta".to_string()
}

fn default_gemini_model() -> String {
    "gemini-2.5-flash".to_string()
}

fn default_gemini_key_env() -> String {
    "GEMINI_API_KEY".to_string()
}

fn default_gemini_models() -> Vec<String> {
    vec![
        "gemini-2.5-flash".to_string(),
        "gemini-2.5-pro".to_string(),
        "gemini-3.1-pro-preview".to_string(),
        "gemini-3.5-flash-lite".to_string(),
        "gemini-3.8-flash".to_string(),
        "gemini-4-hydrogen".to_string(),
        "gemini-4-neon".to_string(),
        "gemini-4-carbon".to_string(),
    ]
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenAiCompatConfig {
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default = "default_openai_base")]
    pub base_url: String,
    #[serde(default = "default_openai_model")]
    pub model: String,
    #[serde(default = "default_openai_key_env")]
    pub api_key_env: String,
    #[serde(default)]
    pub available_models: Vec<String>,
}

impl Default for OpenAiCompatConfig {
    fn default() -> Self {
        Self {
            label: None,
            base_url: default_openai_base(),
            model: default_openai_model(),
            api_key_env: default_openai_key_env(),
            available_models: vec![
                "gpt-4o-mini".to_string(),
                "gpt-4o".to_string(),
                "gpt-4.1".to_string(),
            ],
        }
    }
}

fn default_openai_base() -> String {
    "https://api.openai.com/v1".to_string()
}

fn default_openai_model() -> String {
    "gpt-4o-mini".to_string()
}

fn default_openai_key_env() -> String {
    "JARVIS_OPENAI_API_KEY".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CopilotByokConfig {
    /// Copilot SDK BYOK provider type: "openai", "azure", or "anthropic"
    #[serde(rename = "type", default = "default_copilot_byok_type")]
    pub provider_type: String,
    /// Wire API format for openai/azure providers: "completions" (default) or "responses"
    #[serde(default = "default_copilot_byok_wire_api")]
    pub wire_api: String,
    /// OpenAI-compatible or provider API base URL
    /// (e.g. "https://generativelanguage.googleapis.com/v1beta/openai")
    pub base_url: String,
    /// Environment variable holding the BYOK API key (e.g. "GEMINI_API_KEY")
    #[serde(default)]
    pub api_key_env: String,
    /// Optional environment variable holding a bearer token (takes precedence over api_key_env)
    #[serde(default)]
    pub bearer_token_env: Option<String>,
    /// Optional Azure OpenAI API version (only applies when type = "azure")
    #[serde(default)]
    pub azure_api_version: Option<String>,
    /// Whether the BYOK model supports vision/image inputs (defaults to true).
    /// Passed to Copilot SDK v2 via `inference.capabilities.supports.vision`.
    #[serde(default = "default_true")]
    pub vision: bool,
}

fn default_copilot_byok_type() -> String {
    "openai".to_string()
}

fn default_copilot_byok_wire_api() -> String {
    "completions".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CopilotSidecarConfig {
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default = "default_node_cmd")]
    pub command: String,
    #[serde(default = "default_copilot_args")]
    pub args: Vec<String>,
    /// Authentication mode: `"byok"` or `"github"` (native GitHub Copilot subscription).
    /// When omitted, defaults to `"byok"` if `[providers.copilot.byok]` has a non-empty `base_url`,
    /// otherwise `"github"`. Keeping `mode` separate lets users toggle between Native Copilot and
    /// BYOK in Settings without losing their saved BYOK endpoint configuration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default = "default_copilot_model")]
    pub model: String,
    #[serde(default)]
    pub available_models: Vec<String>,
    #[serde(default)]
    pub mock_mode: bool,
    /// Optional BYOK provider passed through to `@microsoft/copilot-sdk` `createSession({ inference: { providers, defaultProvider } })`.
    #[serde(default)]
    pub byok: Option<CopilotByokConfig>,
}

impl CopilotSidecarConfig {
    /// Returns `"byok"` when BYOK mode is active and configured, otherwise `"github"`.
    pub fn effective_mode(&self) -> &'static str {
        let has_byok_url = self
            .byok
            .as_ref()
            .is_some_and(|b| !b.base_url.trim().is_empty());
        match self
            .mode
            .as_deref()
            .map(|m| m.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("github") | Some("native") | Some("default") | Some("copilot") => "github",
            Some("byok") => {
                if has_byok_url {
                    "byok"
                } else {
                    "github"
                }
            }
            _ => {
                if has_byok_url {
                    "byok"
                } else {
                    "github"
                }
            }
        }
    }

    /// Whether BYOK mode is currently active.
    pub fn is_byok_mode(&self) -> bool {
        self.effective_mode() == "byok"
    }

    /// Returns the active BYOK configuration only when BYOK mode is enabled.
    pub fn active_byok(&self) -> Option<&CopilotByokConfig> {
        if !self.is_byok_mode() {
            return None;
        }
        self.byok
            .as_ref()
            .filter(|b| !b.base_url.trim().is_empty())
    }
}

impl Default for CopilotSidecarConfig {
    fn default() -> Self {
        Self {
            label: None,
            command: default_node_cmd(),
            args: default_copilot_args(),
            mode: None,
            model: default_copilot_model(),
            available_models: Vec::new(),
            mock_mode: false,
            byok: None,
        }
    }
}

fn default_node_cmd() -> String {
    "node".to_string()
}

fn default_copilot_args() -> Vec<String> {
    vec!["./sidecars/copilot-bridge/dist/index.js".to_string()]
}

fn default_copilot_model() -> String {
    "gemini-4-hydrogen".to_string()
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub name: String,
    /// Transport type: "stdio" (default when command set), "local", "http", or "sse"
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub transport_type: Option<String>,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub headers: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub env: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl McpServerConfig {
    pub fn effective_transport(&self) -> &'static str {
        if let Some(t) = self.transport_type.as_deref().map(str::trim) {
            match t.to_ascii_lowercase().as_str() {
                "http" => return "http",
                "sse" => return "sse",
                "stdio" | "local" => return "stdio",
                _ => {}
            }
        }
        if self.command.trim().is_empty()
            && self.url.as_deref().map(str::trim).is_some_and(|u| !u.is_empty())
        {
            "http"
        } else {
            "stdio"
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotificationsConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_teams_webhook_env")]
    pub teams_webhook_url_env: String,
    #[serde(default = "default_true")]
    pub notify_on_approval: bool,
    #[serde(default = "default_true")]
    pub notify_on_clarification: bool,
    #[serde(default = "default_true")]
    pub notify_on_auth_required: bool,
    #[serde(default = "default_true")]
    pub notify_on_failure: bool,
    #[serde(default = "default_ui_base_url")]
    pub ui_base_url: String,
    /// Optional start hour (0..=23 local time) for notification quiet hours.
    #[serde(default)]
    pub quiet_hours_start: Option<u8>,
    /// Optional end hour (0..=23 local time) for notification quiet hours.
    #[serde(default)]
    pub quiet_hours_end: Option<u8>,
    #[serde(default)]
    pub weekdays_only: bool,
    #[serde(default = "default_dedup_window_secs")]
    pub dedup_window_secs: u64,
    /// Phase 3B: Interactive remote approval relays (Teams / Slack / Telegram).
    #[serde(default)]
    pub relay_enabled: bool,
    /// Publicly reachable HTTPS base URL for signed remote approval callbacks
    /// (e.g., Tailscale Funnel, Cloudflare Tunnel, or reverse proxy URL).
    #[serde(default)]
    pub public_callback_base_url: String,
    /// Env var / SecretStore key holding the HMAC-SHA256 signing secret for relay tokens.
    #[serde(default = "default_relay_signing_secret_env")]
    pub relay_signing_secret_env: String,
    /// Single-use relay token lifetime in seconds (default: 3600 = 1 hour).
    #[serde(default = "default_relay_token_ttl_secs")]
    pub relay_token_ttl_secs: u64,
    /// Env var / SecretStore key holding the Slack Incoming Webhook URL.
    #[serde(default = "default_slack_webhook_env")]
    pub slack_webhook_url_env: String,
    /// Env var / SecretStore key holding the Telegram Bot API token.
    #[serde(default = "default_telegram_bot_token_env")]
    pub telegram_bot_token_env: String,
    /// Target Telegram chat ID (user, group, or channel) for approval & mission alerts.
    #[serde(default)]
    pub telegram_chat_id: String,
    /// Emit notifications when a Mission pauses due to a hard budget breach.
    #[serde(default = "default_true")]
    pub notify_on_mission_budget_paused: bool,
    /// Emit notifications when a Mission transitions to `completed`.
    #[serde(default)]
    pub notify_on_mission_completed: bool,
}

impl Default for NotificationsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            teams_webhook_url_env: default_teams_webhook_env(),
            notify_on_approval: true,
            notify_on_clarification: true,
            notify_on_auth_required: true,
            notify_on_failure: true,
            ui_base_url: default_ui_base_url(),
            quiet_hours_start: None,
            quiet_hours_end: None,
            weekdays_only: false,
            dedup_window_secs: default_dedup_window_secs(),
            relay_enabled: false,
            public_callback_base_url: String::new(),
            relay_signing_secret_env: default_relay_signing_secret_env(),
            relay_token_ttl_secs: default_relay_token_ttl_secs(),
            slack_webhook_url_env: default_slack_webhook_env(),
            telegram_bot_token_env: default_telegram_bot_token_env(),
            telegram_chat_id: String::new(),
            notify_on_mission_budget_paused: true,
            notify_on_mission_completed: false,
        }
    }
}

fn default_teams_webhook_env() -> String {
    "TEAMS_WEBHOOK_URL".to_string()
}

fn default_ui_base_url() -> String {
    "http://127.0.0.1:3000".to_string()
}

fn default_dedup_window_secs() -> u64 {
    300
}

pub fn default_relay_signing_secret_env() -> String {
    "JARVIS_RELAY_SECRET".to_string()
}

pub fn default_relay_token_ttl_secs() -> u64 {
    3600
}

pub fn default_slack_webhook_env() -> String {
    "SLACK_WEBHOOK_URL".to_string()
}

pub fn default_telegram_bot_token_env() -> String {
    "TELEGRAM_BOT_TOKEN".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecurityConfig {
    #[serde(default = "default_allowed_origins")]
    pub allowed_origins: Vec<String>,
    /// Optional env var holding a bearer token to protect `/api/*` and `/ws`.
    /// When unset or empty, local requests from allowed origins proceed without a token.
    #[serde(default = "default_api_token_env")]
    pub api_token_env: String,
    /// Optional env var holding a shared secret for `POST /api/inbox/:source`.
    #[serde(default = "default_inbox_secret_env")]
    pub inbox_secret_env: String,
    #[serde(default = "default_true")]
    pub redact_secrets_in_logs: bool,
}

impl Default for SecurityConfig {
    fn default() -> Self {
        Self {
            allowed_origins: default_allowed_origins(),
            api_token_env: default_api_token_env(),
            inbox_secret_env: default_inbox_secret_env(),
            redact_secrets_in_logs: true,
        }
    }
}

fn default_allowed_origins() -> Vec<String> {
    vec![
        "http://127.0.0.1:3000".to_string(),
        "http://localhost:3000".to_string(),
        "http://127.0.0.1:5173".to_string(),
        "http://localhost:5173".to_string(),
        "http://127.0.0.1:1420".to_string(),
        "http://localhost:1420".to_string(),
        "http://127.0.0.1:4789".to_string(),
        "http://localhost:4789".to_string(),
        "tauri://localhost".to_string(),
        "http://tauri.localhost".to_string(),
        "https://tauri.localhost".to_string(),
    ]
}

fn default_api_token_env() -> String {
    "JARVIS_API_TOKEN".to_string()
}

fn default_inbox_secret_env() -> String {
    "JARVIS_INBOX_SECRET".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecretsConfig {
    /// Master key backend: "auto" | "keyring" | "dpapi" | "env_only"
    #[serde(default = "default_secrets_backend")]
    pub backend: String,
    /// Credential target namespace / service name (e.g. "jarvisd" -> "jarvisd:master-key")
    #[serde(default = "default_secrets_service_name")]
    pub service_name: String,
    /// Strip sensitive ambient environment variables when spawning child subprocesses (sidecars/MCP).
    #[serde(default = "default_true")]
    pub scrub_subprocess_env: bool,
}

impl Default for SecretsConfig {
    fn default() -> Self {
        Self {
            backend: default_secrets_backend(),
            service_name: default_secrets_service_name(),
            scrub_subprocess_env: true,
        }
    }
}

fn default_secrets_backend() -> String {
    "auto".to_string()
}

fn default_secrets_service_name() -> String {
    "jarvisd".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SchedulerConfig {
    /// Prevent overlapping scheduled runs while an agent already has a running or blocked run.
    #[serde(default = "default_true")]
    pub single_flight_per_agent: bool,
    /// Optional quiet hours start (0..=23 local time) during which cron/interval runs are skipped.
    #[serde(default)]
    pub quiet_hours_start: Option<u8>,
    /// Optional quiet hours end (0..=23 local time) during which cron/interval runs are skipped.
    #[serde(default)]
    pub quiet_hours_end: Option<u8>,
    #[serde(default)]
    pub weekdays_only: bool,
    #[serde(default = "default_failure_backoff_base_secs")]
    pub failure_backoff_base_secs: u64,
    #[serde(default = "default_failure_backoff_max_secs")]
    pub failure_backoff_max_secs: u64,
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        Self {
            single_flight_per_agent: true,
            quiet_hours_start: None,
            quiet_hours_end: None,
            weekdays_only: false,
            failure_backoff_base_secs: default_failure_backoff_base_secs(),
            failure_backoff_max_secs: default_failure_backoff_max_secs(),
        }
    }
}

fn default_failure_backoff_base_secs() -> u64 {
    60
}

fn default_failure_backoff_max_secs() -> u64 {
    1800
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContinuityConfig {
    /// Enable the Continuity Engine for cross-session memory, snapshots, and context resolution.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Allow LLM-assisted extraction of memories and entities from signals.
    #[serde(default = "default_true")]
    pub llm_extraction_enabled: bool,
    /// Mirror high-salience Continuity memories into the compiled LLM Wiki.
    #[serde(default = "default_true")]
    pub wiki_sync_enabled: bool,
    /// Default context zone ("global" | "enterprise" | "personal").
    #[serde(default = "default_continuity_zone")]
    pub default_zone: String,
    /// Token budget for full orchestrator context injection.
    #[serde(default = "default_continuity_full_budget_tokens")]
    pub full_budget_tokens: usize,
    /// Token budget for delta orchestrator context injection.
    #[serde(default = "default_continuity_delta_budget_tokens")]
    pub delta_budget_tokens: usize,
    /// Token budget for specialist-scoped context injection.
    #[serde(default = "default_continuity_specialist_budget_tokens")]
    pub specialist_budget_tokens: usize,
    /// Token budget for minimal swarm worker context injection.
    #[serde(default = "default_continuity_swarm_budget_tokens")]
    pub swarm_budget_tokens: usize,
    /// Token budget for spoken executive voice context injection.
    #[serde(default = "default_continuity_voice_budget_tokens")]
    pub voice_budget_tokens: usize,
    /// Background maintenance interval in seconds (decay, snapshot refresh, wiki sync).
    #[serde(default = "default_continuity_maintenance_interval_secs")]
    pub maintenance_interval_secs: u64,
    /// Days after which an untouched active open loop is treated as stale and surfaced.
    #[serde(default = "default_continuity_open_loop_stale_days")]
    pub open_loop_stale_days: u32,
    /// Rate limit for LLM-based continuity extractions per hour.
    #[serde(default = "default_continuity_max_extractions_per_hour")]
    pub max_extractions_per_hour: u32,
}

impl Default for ContinuityConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            llm_extraction_enabled: true,
            wiki_sync_enabled: true,
            default_zone: default_continuity_zone(),
            full_budget_tokens: default_continuity_full_budget_tokens(),
            delta_budget_tokens: default_continuity_delta_budget_tokens(),
            specialist_budget_tokens: default_continuity_specialist_budget_tokens(),
            swarm_budget_tokens: default_continuity_swarm_budget_tokens(),
            voice_budget_tokens: default_continuity_voice_budget_tokens(),
            maintenance_interval_secs: default_continuity_maintenance_interval_secs(),
            open_loop_stale_days: default_continuity_open_loop_stale_days(),
            max_extractions_per_hour: default_continuity_max_extractions_per_hour(),
        }
    }
}

fn default_continuity_zone() -> String {
    "global".to_string()
}

fn default_continuity_full_budget_tokens() -> usize {
    2000
}

fn default_continuity_delta_budget_tokens() -> usize {
    700
}

fn default_continuity_specialist_budget_tokens() -> usize {
    1200
}

fn default_continuity_swarm_budget_tokens() -> usize {
    600
}

fn default_continuity_voice_budget_tokens() -> usize {
    350
}

fn default_continuity_maintenance_interval_secs() -> u64 {
    900
}

fn default_continuity_open_loop_stale_days() -> u32 {
    3
}

fn default_continuity_max_extractions_per_hour() -> u32 {
    60
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryConfig {
    /// Automatically inject relevant compiled Wiki pages into each turn's system context.
    #[serde(default = "default_true")]
    pub proactive_wiki_recall: bool,
    /// Periodically compile uncompiled `raw/` sources into `wiki/` pages via the Wiki Librarian.
    #[serde(default = "default_true")]
    pub auto_librarian_enabled: bool,
    /// Local hour (0..=23, default 2 -> 02:00 local) for the nightly Wiki Librarian sweep.
    #[serde(default = "default_librarian_hour")]
    pub librarian_hour_local: u8,
    /// Continuity Engine configuration (cross-session memory, snapshots, and context budgets).
    #[serde(default)]
    pub continuity: ContinuityConfig,
}

impl Default for MemoryConfig {
    fn default() -> Self {
        Self {
            proactive_wiki_recall: true,
            auto_librarian_enabled: true,
            librarian_hour_local: default_librarian_hour(),
            continuity: ContinuityConfig::default(),
        }
    }
}

fn default_librarian_hour() -> u8 {
    2
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VoiceConfig {
    /// STT provider selection:
    /// "auto" | "azure_openai" | "openai" | "gemini" | "custom_openai" | "local_whisper" | "browser"
    #[serde(default = "default_voice_stt_provider")]
    pub stt_provider: String,

    // --- Azure OpenAI Voice STT ---
    /// Azure OpenAI resource endpoint (e.g. `https://<resource>.openai.azure.com`)
    #[serde(default)]
    pub azure_endpoint: String,
    /// Azure OpenAI STT deployment name (e.g. `whisper` or `gpt-4o-mini-transcribe`)
    #[serde(default)]
    pub azure_deployment: String,
    /// Azure OpenAI REST API version
    #[serde(default = "default_voice_azure_api_version")]
    pub azure_api_version: String,
    /// Dedicated secret/env var name holding the Azure OpenAI Voice API key
    #[serde(default = "default_voice_azure_api_key_env")]
    pub azure_api_key_env: String,

    // --- OpenAI Voice STT ---
    #[serde(default = "default_voice_openai_base_url")]
    pub openai_base_url: String,
    #[serde(default = "default_voice_openai_stt_model")]
    pub openai_stt_model: String,
    /// Dedicated secret/env var name holding the OpenAI Voice API key (falls back to providers.openai_compat)
    #[serde(default = "default_voice_openai_api_key_env")]
    pub openai_api_key_env: String,

    // --- Gemini Voice STT ---
    #[serde(default = "default_voice_gemini_base_url")]
    pub gemini_base_url: String,
    #[serde(default = "default_voice_gemini_stt_model")]
    pub gemini_stt_model: String,
    /// Dedicated secret/env var name holding the Gemini Voice API key (falls back to providers.gemini)
    #[serde(default = "default_voice_gemini_api_key_env")]
    pub gemini_api_key_env: String,

    // --- Custom / Other OpenAI-Compatible Voice API (Groq, faster-whisper-server/speaches, OpenRouter, etc.) ---
    #[serde(default = "default_voice_custom_label")]
    pub custom_label: String,
    #[serde(default)]
    pub custom_base_url: String,
    #[serde(default = "default_voice_custom_stt_model")]
    pub custom_stt_model: String,
    #[serde(default = "default_voice_custom_api_key_env")]
    pub custom_api_key_env: String,

    // --- Local Whisper (Offline) & UX Behavior ---
    /// Optional path to `whisper-cli` / `whisper` / `faster-whisper` executable
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub whisper_cli_path: Option<String>,
    /// Optional path to local `.bin` ggml model for `whisper-cli` (or model name for `whisper`)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub whisper_model_path: Option<String>,
    #[serde(default)]
    pub auto_send_after_dictation: bool,
    #[serde(default)]
    pub auto_speak_responses: bool,
    #[serde(default = "default_voice_silence_timeout_ms")]
    pub silence_timeout_ms: u64,
}

impl Default for VoiceConfig {
    fn default() -> Self {
        Self {
            stt_provider: default_voice_stt_provider(),
            azure_endpoint: String::new(),
            azure_deployment: String::new(),
            azure_api_version: default_voice_azure_api_version(),
            azure_api_key_env: default_voice_azure_api_key_env(),
            openai_base_url: default_voice_openai_base_url(),
            openai_stt_model: default_voice_openai_stt_model(),
            openai_api_key_env: default_voice_openai_api_key_env(),
            gemini_base_url: default_voice_gemini_base_url(),
            gemini_stt_model: default_voice_gemini_stt_model(),
            gemini_api_key_env: default_voice_gemini_api_key_env(),
            custom_label: default_voice_custom_label(),
            custom_base_url: String::new(),
            custom_stt_model: default_voice_custom_stt_model(),
            custom_api_key_env: default_voice_custom_api_key_env(),
            whisper_cli_path: None,
            whisper_model_path: None,
            auto_send_after_dictation: false,
            auto_speak_responses: false,
            silence_timeout_ms: default_voice_silence_timeout_ms(),
        }
    }
}

fn default_voice_stt_provider() -> String {
    "auto".to_string()
}

pub fn default_voice_azure_api_version() -> String {
    "2025-03-01-preview".to_string()
}

pub fn default_voice_azure_api_key_env() -> String {
    "VOICE_AZURE_OPENAI_API_KEY".to_string()
}

pub fn default_voice_openai_base_url() -> String {
    "https://api.openai.com/v1".to_string()
}

pub fn default_voice_openai_stt_model() -> String {
    "whisper-1".to_string()
}

pub fn default_voice_openai_api_key_env() -> String {
    "VOICE_OPENAI_API_KEY".to_string()
}

pub fn default_voice_gemini_base_url() -> String {
    "https://generativelanguage.googleapis.com/v1beta".to_string()
}

pub fn default_voice_gemini_stt_model() -> String {
    "gemini-2.5-flash".to_string()
}

pub fn default_voice_gemini_api_key_env() -> String {
    "VOICE_GEMINI_API_KEY".to_string()
}

pub fn default_voice_custom_label() -> String {
    "Custom Voice API".to_string()
}

pub fn default_voice_custom_stt_model() -> String {
    "whisper-1".to_string()
}

pub fn default_voice_custom_api_key_env() -> String {
    "VOICE_CUSTOM_API_KEY".to_string()
}

fn default_voice_silence_timeout_ms() -> u64 {
    1400
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_save_and_load_raw_round_trip() {
        let dir = std::env::temp_dir().join(format!(
            "jarvis_cfg_test_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = dir.join("jarvis.toml");

        let mut cfg = JarvisConfig::default();
        cfg.daemon.default_working_directory = Some("D:/Projects/Demo".to_string());
        cfg.notifications.enabled = false;
        cfg.notifications.quiet_hours_start = Some(22);
        cfg.notifications.quiet_hours_end = Some(7);
        cfg.notifications.weekdays_only = true;
        cfg.scheduler.single_flight_per_agent = false;
        cfg.scheduler.quiet_hours_start = Some(23);
        cfg.scheduler.quiet_hours_end = Some(6);
        cfg.security.redact_secrets_in_logs = false;
        cfg.secrets.backend = "dpapi".to_string();
        cfg.secrets.service_name = "jarvisd-custom".to_string();
        cfg.secrets.scrub_subprocess_env = false;
        cfg.voice.stt_provider = "azure_openai".to_string();
        cfg.voice.azure_endpoint = "https://demo-voice.openai.azure.com".to_string();
        cfg.voice.azure_deployment = "whisper".to_string();
        cfg.voice.azure_api_version = "2024-06-01".to_string();
        cfg.voice.azure_api_key_env = "VOICE_AZURE_OPENAI_API_KEY".to_string();
        cfg.voice.openai_base_url = "https://api.openai.com/v1".to_string();
        cfg.voice.openai_stt_model = "gpt-4o-mini-transcribe".to_string();
        cfg.voice.openai_api_key_env = "VOICE_OPENAI_API_KEY".to_string();
        cfg.voice.gemini_base_url = "https://generativelanguage.googleapis.com/v1beta".to_string();
        cfg.voice.gemini_stt_model = "gemini-2.5-flash".to_string();
        cfg.voice.gemini_api_key_env = "VOICE_GEMINI_API_KEY".to_string();
        cfg.voice.custom_label = "Groq Whisper".to_string();
        cfg.voice.custom_base_url = "https://api.groq.com/openai/v1".to_string();
        cfg.voice.custom_stt_model = "whisper-large-v3-turbo".to_string();
        cfg.voice.custom_api_key_env = "VOICE_CUSTOM_API_KEY".to_string();
        cfg.voice.whisper_cli_path = Some("C:/tools/whisper-cli.exe".to_string());
        cfg.voice.whisper_model_path = Some("C:/models/ggml-base.en.bin".to_string());
        cfg.voice.auto_send_after_dictation = true;
        cfg.voice.auto_speak_responses = true;
        cfg.voice.silence_timeout_ms = 1800;

        cfg.save(&path).expect("save config");
        let loaded = JarvisConfig::load_raw(&path).expect("load_raw config");

        assert_eq!(
            loaded.daemon.default_working_directory.as_deref(),
            Some("D:/Projects/Demo")
        );
        assert!(!loaded.notifications.enabled);
        assert_eq!(loaded.notifications.quiet_hours_start, Some(22));
        assert_eq!(loaded.notifications.quiet_hours_end, Some(7));
        assert!(loaded.notifications.weekdays_only);
        assert!(!loaded.scheduler.single_flight_per_agent);
        assert_eq!(loaded.scheduler.quiet_hours_start, Some(23));
        assert_eq!(loaded.scheduler.quiet_hours_end, Some(6));
        assert!(!loaded.security.redact_secrets_in_logs);
        assert_eq!(loaded.secrets.backend, "dpapi");
        assert_eq!(loaded.secrets.service_name, "jarvisd-custom");
        assert!(!loaded.secrets.scrub_subprocess_env);
        assert_eq!(loaded.voice.stt_provider, "azure_openai");
        assert_eq!(
            loaded.voice.azure_endpoint,
            "https://demo-voice.openai.azure.com"
        );
        assert_eq!(loaded.voice.azure_deployment, "whisper");
        assert_eq!(loaded.voice.azure_api_version, "2024-06-01");
        assert_eq!(loaded.voice.azure_api_key_env, "VOICE_AZURE_OPENAI_API_KEY");
        assert_eq!(loaded.voice.openai_base_url, "https://api.openai.com/v1");
        assert_eq!(loaded.voice.openai_stt_model, "gpt-4o-mini-transcribe");
        assert_eq!(loaded.voice.openai_api_key_env, "VOICE_OPENAI_API_KEY");
        assert_eq!(
            loaded.voice.gemini_base_url,
            "https://generativelanguage.googleapis.com/v1beta"
        );
        assert_eq!(loaded.voice.gemini_stt_model, "gemini-2.5-flash");
        assert_eq!(loaded.voice.gemini_api_key_env, "VOICE_GEMINI_API_KEY");
        assert_eq!(loaded.voice.custom_label, "Groq Whisper");
        assert_eq!(
            loaded.voice.custom_base_url,
            "https://api.groq.com/openai/v1"
        );
        assert_eq!(loaded.voice.custom_stt_model, "whisper-large-v3-turbo");
        assert_eq!(loaded.voice.custom_api_key_env, "VOICE_CUSTOM_API_KEY");
        assert_eq!(
            loaded.voice.whisper_cli_path.as_deref(),
            Some("C:/tools/whisper-cli.exe")
        );
        assert_eq!(
            loaded.voice.whisper_model_path.as_deref(),
            Some("C:/models/ggml-base.en.bin")
        );
        assert!(loaded.voice.auto_send_after_dictation);
        assert!(loaded.voice.auto_speak_responses);
        assert_eq!(loaded.voice.silence_timeout_ms, 1800);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn voice_config_defaults_from_empty_and_partial_toml() {
        let default_cfg: JarvisConfig = toml::from_str("").expect("parse empty toml");
        assert_eq!(default_cfg.voice.stt_provider, "auto");
        assert_eq!(default_cfg.voice.azure_endpoint, "");
        assert_eq!(default_cfg.voice.azure_deployment, "");
        assert_eq!(default_cfg.voice.azure_api_version, "2025-03-01-preview");
        assert_eq!(
            default_cfg.voice.azure_api_key_env,
            "VOICE_AZURE_OPENAI_API_KEY"
        );
        assert_eq!(default_cfg.voice.openai_base_url, "https://api.openai.com/v1");
        assert_eq!(default_cfg.voice.openai_stt_model, "whisper-1");
        assert_eq!(default_cfg.voice.openai_api_key_env, "VOICE_OPENAI_API_KEY");
        assert_eq!(
            default_cfg.voice.gemini_base_url,
            "https://generativelanguage.googleapis.com/v1beta"
        );
        assert_eq!(default_cfg.voice.gemini_stt_model, "gemini-2.5-flash");
        assert_eq!(default_cfg.voice.gemini_api_key_env, "VOICE_GEMINI_API_KEY");
        assert_eq!(default_cfg.voice.custom_label, "Custom Voice API");
        assert_eq!(default_cfg.voice.custom_base_url, "");
        assert_eq!(default_cfg.voice.custom_stt_model, "whisper-1");
        assert_eq!(default_cfg.voice.custom_api_key_env, "VOICE_CUSTOM_API_KEY");
        assert!(default_cfg.voice.whisper_cli_path.is_none());
        assert!(default_cfg.voice.whisper_model_path.is_none());
        assert!(!default_cfg.voice.auto_send_after_dictation);
        assert!(!default_cfg.voice.auto_speak_responses);
        assert_eq!(default_cfg.voice.silence_timeout_ms, 1400);

        let partial: JarvisConfig = toml::from_str(
            r#"
            [voice]
            auto_send_after_dictation = true
            "#,
        )
        .expect("parse partial voice toml");
        assert_eq!(partial.voice.stt_provider, "auto");
        assert_eq!(
            partial.voice.azure_api_key_env,
            "VOICE_AZURE_OPENAI_API_KEY"
        );
        assert_eq!(partial.voice.openai_api_key_env, "VOICE_OPENAI_API_KEY");
        assert_eq!(partial.voice.gemini_api_key_env, "VOICE_GEMINI_API_KEY");
        assert_eq!(partial.voice.custom_api_key_env, "VOICE_CUSTOM_API_KEY");
        assert!(partial.voice.auto_send_after_dictation);
        assert!(!partial.voice.auto_speak_responses);
        assert_eq!(partial.voice.silence_timeout_ms, 1400);
    }

    #[test]
    fn copilot_mode_preserves_byok_when_switched_to_github() {
        let mut cfg = CopilotSidecarConfig::default();
        assert_eq!(cfg.effective_mode(), "github");
        assert!(cfg.active_byok().is_none());

        cfg.byok = Some(CopilotByokConfig {
            provider_type: "openai".to_string(),
            wire_api: "completions".to_string(),
            base_url: "https://generativelanguage.googleapis.com/v1beta/openai".to_string(),
            api_key_env: "GEMINI_API_KEY".to_string(),
            bearer_token_env: None,
            azure_api_version: None,
            vision: true,
        });
        // Backward-compatible default: mode omitted with BYOK present -> byok
        assert_eq!(cfg.effective_mode(), "byok");
        assert!(cfg.active_byok().is_some());

        // Switching to native github mode disables active_byok while preserving saved byok settings
        cfg.mode = Some("github".to_string());
        assert_eq!(cfg.effective_mode(), "github");
        assert!(cfg.active_byok().is_none());
        assert!(cfg.byok.is_some());

        // Switching back to byok restores it immediately
        cfg.mode = Some("byok".to_string());
        assert_eq!(cfg.effective_mode(), "byok");
        assert!(cfg.active_byok().is_some());
    }

    #[test]
    fn guardrails_mission_budget_and_presets_toml_round_trip() {
        let default_cfg: JarvisConfig = toml::from_str("").expect("parse empty toml");
        assert_eq!(default_cfg.guardrails.max_concurrent_runs, 6);
        assert_eq!(default_cfg.guardrails.max_concurrent_workers_per_mission, 3);
        assert_eq!(default_cfg.guardrails.idempotency_ttl_secs, 86_400);
        assert_eq!(
            default_cfg.guardrails.default_mission_budget.max_tokens,
            Some(500_000)
        );
        assert_eq!(
            default_cfg.guardrails.default_mission_budget.max_tool_calls,
            Some(60)
        );
        assert_eq!(
            default_cfg
                .guardrails
                .default_mission_budget
                .max_wall_clock_secs,
            Some(900)
        );
        assert_eq!(
            default_cfg.guardrails.default_mission_budget.max_workers,
            Some(3)
        );
        assert_eq!(
            default_cfg.guardrails.default_mission_budget.warn_threshold_pct,
            80
        );
        assert!(default_cfg.guardrails.budget_presets.contains_key("quick"));
        assert!(default_cfg.guardrails.budget_presets.contains_key("standard"));
        assert!(default_cfg.guardrails.budget_presets.contains_key("deep"));

        let custom: JarvisConfig = toml::from_str(
            r#"
            [guardrails]
            max_concurrent_runs = 8
            max_concurrent_workers_per_mission = 4

            [guardrails.default_mission_budget]
            profile = "custom"
            max_tokens = 750000
            max_tool_calls = 90
            max_wall_clock_secs = 1200
            max_workers = 4
            warn_threshold_pct = 85

            [guardrails.budget_presets.quick]
            profile = "quick"
            max_tokens = 100000
            max_tool_calls = 15
            max_wall_clock_secs = 180
            max_workers = 1
            warn_threshold_pct = 75
            "#,
        )
        .expect("parse custom guardrails toml");
        assert_eq!(custom.guardrails.max_concurrent_runs, 8);
        assert_eq!(custom.guardrails.max_concurrent_workers_per_mission, 4);
        assert_eq!(
            custom.guardrails.resolve_budget_preset("quick").max_tokens,
            Some(100_000)
        );
        assert_eq!(
            custom.guardrails.resolve_budget_preset("deep").max_tokens,
            Some(1_500_000)
        );
    }

    #[test]
    fn autonomy_config_defaults_and_toml_round_trip() {
        let default_cfg: JarvisConfig = toml::from_str("").expect("parse empty toml");
        assert_eq!(default_cfg.autonomy.default_tier, AutonomyTier::Recommend);

        let custom: JarvisConfig = toml::from_str(
            r#"
            [autonomy]
            default_tier = "observe"
            "#,
        )
        .expect("parse custom autonomy toml");
        assert_eq!(custom.autonomy.default_tier, AutonomyTier::Observe);
    }

    #[test]
    fn notifications_relay_config_defaults_and_toml_round_trip() {
        let default_cfg: JarvisConfig = toml::from_str("").expect("parse empty toml");
        assert!(!default_cfg.notifications.relay_enabled);
        assert_eq!(default_cfg.notifications.public_callback_base_url, "");
        assert_eq!(
            default_cfg.notifications.relay_signing_secret_env,
            "JARVIS_RELAY_SECRET"
        );
        assert_eq!(default_cfg.notifications.relay_token_ttl_secs, 3600);
        assert_eq!(
            default_cfg.notifications.slack_webhook_url_env,
            "SLACK_WEBHOOK_URL"
        );
        assert_eq!(
            default_cfg.notifications.telegram_bot_token_env,
            "TELEGRAM_BOT_TOKEN"
        );
        assert_eq!(default_cfg.notifications.telegram_chat_id, "");
        assert!(default_cfg.notifications.notify_on_mission_budget_paused);
        assert!(!default_cfg.notifications.notify_on_mission_completed);

        let custom: JarvisConfig = toml::from_str(
            r#"
            [notifications]
            relay_enabled = true
            public_callback_base_url = "https://jarvis.example.ts.net"
            relay_token_ttl_secs = 900
            telegram_chat_id = "123456789"
            notify_on_mission_budget_paused = false
            notify_on_mission_completed = true
            "#,
        )
        .expect("parse custom relay notifications toml");
        assert!(custom.notifications.relay_enabled);
        assert_eq!(
            custom.notifications.public_callback_base_url,
            "https://jarvis.example.ts.net"
        );
        assert_eq!(custom.notifications.relay_token_ttl_secs, 900);
        assert_eq!(custom.notifications.telegram_chat_id, "123456789");
        assert!(!custom.notifications.notify_on_mission_budget_paused);
        assert!(custom.notifications.notify_on_mission_completed);
        assert_eq!(
            custom.notifications.relay_signing_secret_env,
            "JARVIS_RELAY_SECRET"
        );
    }

    #[test]
    fn continuity_config_defaults_and_toml_round_trip() {
        let default_cfg: JarvisConfig = toml::from_str("").expect("parse empty toml");
        let c = &default_cfg.memory.continuity;
        assert!(c.enabled);
        assert!(c.llm_extraction_enabled);
        assert!(c.wiki_sync_enabled);
        assert_eq!(c.default_zone, "global");
        assert_eq!(c.full_budget_tokens, 2000);
        assert_eq!(c.delta_budget_tokens, 700);
        assert_eq!(c.specialist_budget_tokens, 1200);
        assert_eq!(c.swarm_budget_tokens, 600);
        assert_eq!(c.voice_budget_tokens, 350);
        assert_eq!(c.maintenance_interval_secs, 900);
        assert_eq!(c.open_loop_stale_days, 3);
        assert_eq!(c.max_extractions_per_hour, 60);

        let custom: JarvisConfig = toml::from_str(
            r#"
            [memory.continuity]
            enabled = false
            llm_extraction_enabled = false
            wiki_sync_enabled = false
            default_zone = "enterprise"
            full_budget_tokens = 2400
            delta_budget_tokens = 800
            specialist_budget_tokens = 1400
            swarm_budget_tokens = 500
            voice_budget_tokens = 300
            maintenance_interval_secs = 600
            open_loop_stale_days = 5
            max_extractions_per_hour = 30
            "#,
        )
        .expect("parse custom continuity toml");
        let cc = &custom.memory.continuity;
        assert!(!cc.enabled);
        assert!(!cc.llm_extraction_enabled);
        assert!(!cc.wiki_sync_enabled);
        assert_eq!(cc.default_zone, "enterprise");
        assert_eq!(cc.full_budget_tokens, 2400);
        assert_eq!(cc.delta_budget_tokens, 800);
        assert_eq!(cc.specialist_budget_tokens, 1400);
        assert_eq!(cc.swarm_budget_tokens, 500);
        assert_eq!(cc.voice_budget_tokens, 300);
        assert_eq!(cc.maintenance_interval_secs, 600);
        assert_eq!(cc.open_loop_stale_days, 5);
        assert_eq!(cc.max_extractions_per_hour, 30);
    }
}
