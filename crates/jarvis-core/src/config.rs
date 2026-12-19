use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JarvisConfig {
    #[serde(default)]
    pub daemon: DaemonConfig,
    #[serde(default)]
    pub guardrails: GuardrailsConfig,
    #[serde(default)]
    pub providers: ProvidersConfig,
    #[serde(default)]
    pub docker: DockerConfig,
    #[serde(default)]
    pub mcp_servers: Vec<McpServerConfig>,
}

impl Default for JarvisConfig {
    fn default() -> Self {
        Self {
            daemon: DaemonConfig::default(),
            guardrails: GuardrailsConfig::default(),
            providers: ProvidersConfig::default(),
            docker: DockerConfig::default(),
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
        }

        Ok(cfg)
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
    #[serde(default = "default_log_level")]
    pub log_level: String,
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self {
            bind_addr: default_bind_addr(),
            db_path: default_db_path(),
            agents_dir: default_agents_dir(),
            log_level: default_log_level(),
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

fn default_log_level() -> String {
    "info".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GuardrailsConfig {
    #[serde(default = "default_max_hops")]
    pub max_event_hops: u8,
    #[serde(default = "default_max_steps")]
    pub default_max_steps: usize,
    #[serde(default = "default_approval_timeout")]
    pub approval_timeout_secs: u64,
}

impl Default for GuardrailsConfig {
    fn default() -> Self {
        Self {
            max_event_hops: default_max_hops(),
            default_max_steps: default_max_steps(),
            approval_timeout_secs: default_approval_timeout(),
        }
    }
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
    "gemini".to_string()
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
    #[serde(default = "default_copilot_model")]
    pub model: String,
    #[serde(default)]
    pub available_models: Vec<String>,
    #[serde(default)]
    pub mock_mode: bool,
    /// Optional BYOK provider passed through to `@github/copilot-sdk` `createSession({ provider })`.
    #[serde(default)]
    pub byok: Option<CopilotByokConfig>,
}

impl Default for CopilotSidecarConfig {
    fn default() -> Self {
        Self {
            label: None,
            command: default_node_cmd(),
            args: default_copilot_args(),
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DockerConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_python_image")]
    pub python_image: String,
    #[serde(default = "default_memory_limit")]
    pub memory_limit: String,
    #[serde(default = "default_cpu_limit")]
    pub cpu_limit: String,
    #[serde(default = "default_docker_timeout")]
    pub timeout_secs: u64,
}

impl Default for DockerConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            python_image: default_python_image(),
            memory_limit: default_memory_limit(),
            cpu_limit: default_cpu_limit(),
            timeout_secs: default_docker_timeout(),
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_python_image() -> String {
    "jarvis-python-sandbox:latest".to_string()
}

fn default_memory_limit() -> String {
    "512m".to_string()
}

fn default_cpu_limit() -> String {
    "1.0".to_string()
}

fn default_docker_timeout() -> u64 {
    60
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}
