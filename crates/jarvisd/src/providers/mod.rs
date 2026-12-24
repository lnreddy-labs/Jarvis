pub mod copilot_sidecar;
pub mod gemini;
pub mod openai_compat;

use crate::harness::{AgentHarness, HarnessAuthStatus};
use crate::secrets::SecretStore;
use anyhow::{anyhow, Result};
use async_trait::async_trait;
use jarvis_core::config::{CopilotSidecarConfig, ProvidersConfig};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCallRequest {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderResponse {
    pub content: Option<String>,
    pub tool_calls: Vec<ToolCallRequest>,
    pub provider_name: String,
    pub model: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderMetadata {
    pub id: String,
    pub label: String,
    pub kind: String,
    pub default_model: String,
    pub available_models: Vec<String>,
    pub configured: bool,
    pub status_note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderInfo {
    #[serde(flatten)]
    pub meta: ProviderMetadata,
    pub active: bool,
    pub models_live: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProvidersStatusResponse {
    pub active_provider: String,
    pub active_model: String,
    pub active_label: String,
    pub providers: Vec<ProviderInfo>,
}

#[async_trait]
pub trait ModelProvider: Send + Sync {
    fn name(&self) -> &str;
    fn metadata(&self) -> ProviderMetadata;

    async fn fetch_models(&self) -> Result<Vec<String>> {
        Ok(self.metadata().available_models)
    }

    async fn complete(
        &self,
        model_override: Option<&str>,
        messages: &[ChatMessage],
        tools: &[ToolSpec],
    ) -> Result<ProviderResponse>;
}

#[derive(Debug, Clone)]
struct ActiveProviderState {
    provider_id: String,
    model: Option<String>,
}

pub struct ProviderRegistry {
    active: RwLock<ActiveProviderState>,
    providers: HashMap<String, Arc<dyn ModelProvider>>,
    /// Internal-only direct HTTP providers used solely for fast background utility calls
    /// (e.g. thread auto-titling) without exposing standalone non-harness providers in the UI.
    utility_providers: HashMap<String, Arc<dyn ModelProvider>>,
    discovered_models: RwLock<HashMap<String, Vec<String>>>,
}

impl ProviderRegistry {
    pub fn from_config(
        cfg: &ProvidersConfig,
        copilot_cfg: Arc<RwLock<CopilotSidecarConfig>>,
        copilot_auth: Arc<RwLock<Option<HarnessAuthStatus>>>,
        harness: Arc<dyn AgentHarness>,
        secrets: Arc<SecretStore>,
    ) -> Self {
        let mut providers: HashMap<String, Arc<dyn ModelProvider>> = HashMap::new();
        providers.insert(
            "copilot".to_string(),
            Arc::new(copilot_sidecar::CopilotSidecarProvider::new(
                copilot_cfg,
                harness,
                copilot_auth,
                Arc::clone(&secrets),
            )),
        );

        let mut utility_providers: HashMap<String, Arc<dyn ModelProvider>> = HashMap::new();
        utility_providers.insert(
            "gemini".to_string(),
            Arc::new(gemini::GeminiProvider::new(
                cfg.gemini.clone(),
                Arc::clone(&secrets),
            )),
        );
        utility_providers.insert(
            "openai_compat".to_string(),
            Arc::new(openai_compat::OpenAiCompatProvider::new(
                "openai_compat".to_string(),
                cfg.openai_compat.clone(),
                Arc::clone(&secrets),
            )),
        );
        if let Some(ref byok) = cfg.copilot.byok {
            let base_url = byok.base_url.trim();
            if !base_url.is_empty() && byok.provider_type.eq_ignore_ascii_case("openai") {
                let byok_model = cfg.copilot.model.trim();
                let key_env = byok
                    .bearer_token_env
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| byok.api_key_env.trim())
                    .to_string();
                let byok_cfg = jarvis_core::config::OpenAiCompatConfig {
                    label: Some("Copilot BYOK".to_string()),
                    base_url: base_url.to_string(),
                    api_key_env: key_env,
                    model: if byok_model.is_empty() {
                        "gpt-4o-mini".to_string()
                    } else {
                        byok_model.to_string()
                    },
                    available_models: cfg.copilot.available_models.clone(),
                };
                utility_providers.insert(
                    "copilot_byok".to_string(),
                    Arc::new(openai_compat::OpenAiCompatProvider::new(
                        "copilot_byok".to_string(),
                        byok_cfg,
                        Arc::clone(&secrets),
                    )),
                );
            }
        }
        for (id, custom_cfg) in &cfg.custom {
            let trimmed = id.trim();
            if trimmed.is_empty() {
                continue;
            }
            utility_providers.insert(
                trimmed.to_string(),
                Arc::new(openai_compat::OpenAiCompatProvider::new(
                    trimmed.to_string(),
                    custom_cfg.clone(),
                    Arc::clone(&secrets),
                )),
            );
        }

        let initial_model = match cfg.default.split_once(':') {
            Some((p, m)) if p.trim() == "copilot" => {
                Some(m.trim().to_string()).filter(|s| !s.is_empty())
            }
            _ => None,
        };

        Self {
            active: RwLock::new(ActiveProviderState {
                provider_id: "copilot".to_string(),
                model: initial_model,
            }),
            providers,
            utility_providers,
            discovered_models: RwLock::new(HashMap::new()),
        }
    }

    pub fn default_name(&self) -> String {
        self.active
            .read()
            .expect("active provider rwlock poisoned")
            .provider_id
            .clone()
    }

    pub fn active_label(&self) -> String {
        let state = self
            .active
            .read()
            .expect("active provider rwlock poisoned");
        let active_model = state
            .model
            .clone()
            .or_else(|| {
                self.providers
                    .get(&state.provider_id)
                    .map(|p| p.metadata().default_model)
            })
            .unwrap_or_default();
        format!("{} ({})", state.provider_id, active_model)
    }

    pub async fn status_with_refresh(&self, force_refresh: bool) -> ProvidersStatusResponse {
        let candidates: Vec<(String, Arc<dyn ModelProvider>)> = {
            let cache = self
                .discovered_models
                .read()
                .expect("discovered models rwlock poisoned");
            self.providers
                .iter()
                .filter(|(id, provider)| {
                    provider.metadata().configured
                        && (force_refresh || !cache.contains_key(id.as_str()))
                })
                .map(|(id, provider)| (id.clone(), Arc::clone(provider)))
                .collect()
        };

        let fetches = candidates.into_iter().map(|(id, provider)| async move {
            match provider.fetch_models().await {
                Ok(models) if !models.is_empty() => Some((id, models)),
                Ok(_) => {
                    tracing::debug!(
                        provider = %id,
                        "live model discovery returned empty list; keeping fallback"
                    );
                    None
                }
                Err(err) => {
                    tracing::debug!(
                        provider = %id,
                        error = %err,
                        "live model discovery failed; keeping fallback"
                    );
                    None
                }
            }
        });

        let results = futures_util::future::join_all(fetches).await;

        if results.iter().any(|r| r.is_some()) {
            let mut cache = self
                .discovered_models
                .write()
                .expect("discovered models rwlock poisoned");
            for (id, models) in results.into_iter().flatten() {
                cache.insert(id, models);
            }
        }

        self.status()
    }

    pub fn status(&self) -> ProvidersStatusResponse {
        let state = self
            .active
            .read()
            .expect("active provider rwlock poisoned")
            .clone();
        let discovered = self
            .discovered_models
            .read()
            .expect("discovered models rwlock poisoned")
            .clone();
        let active_provider = state.provider_id;
        let active_model = state
            .model
            .or_else(|| {
                self.providers
                    .get(&active_provider)
                    .map(|p| p.metadata().default_model)
            })
            .unwrap_or_default();
        let active_label = format!("{} ({})", active_provider, active_model);

        let mut providers: Vec<ProviderInfo> = self
            .providers
            .values()
            .map(|p| {
                let mut meta = p.metadata();
                let active = meta.id == active_provider;
                let models_live = match discovered.get(&meta.id) {
                    Some(live_models) if !live_models.is_empty() => {
                        meta.available_models = live_models.clone();
                        true
                    }
                    _ => false,
                };
                ProviderInfo {
                    meta,
                    active,
                    models_live,
                }
            })
            .collect();

        providers.sort_by(|a, b| {
            let rank = |id: &str| -> u8 {
                match id {
                    "gemini" => 0,
                    "openai_compat" => 1,
                    "copilot" => 3,
                    _ => 2,
                }
            };
            rank(&a.meta.id)
                .cmp(&rank(&b.meta.id))
                .then_with(|| a.meta.id.cmp(&b.meta.id))
        });

        ProvidersStatusResponse {
            active_provider,
            active_model,
            active_label,
            providers,
        }
    }

    pub fn set_active(
        &self,
        provider_id: &str,
        model: Option<String>,
    ) -> Result<ProvidersStatusResponse> {
        let key = provider_id.trim();
        if !self.providers.contains_key(key) {
            return Err(anyhow!("unknown model provider `{key}`"));
        }
        let normalized_model = model
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty());
        {
            let mut guard = self
                .active
                .write()
                .expect("active provider rwlock poisoned");
            guard.provider_id = key.to_string();
            guard.model = normalized_model;
        }
        Ok(self.status())
    }

    /// Clear cached live-discovered models for a provider (e.g. after switching Copilot Native <-> BYOK).
    pub fn invalidate_discovered_models(&self, provider_id: &str) {
        if let Ok(mut cache) = self.discovered_models.write() {
            cache.remove(provider_id);
        }
    }

    /// Update the active model only if `provider_id` is currently the active provider.
    pub fn set_active_model_if_provider(&self, provider_id: &str, model: Option<String>) {
        if let Ok(mut guard) = self.active.write() {
            if guard.provider_id == provider_id {
                guard.model = model
                    .map(|m| m.trim().to_string())
                    .filter(|m| !m.is_empty());
            }
        }
    }

    pub fn resolve(
        &self,
        override_name: Option<&str>,
    ) -> Result<(Arc<dyn ModelProvider>, Option<String>)> {
        let trimmed_override = override_name.map(|s| s.trim()).filter(|s| !s.is_empty());
        let (key, model_override) = if let Some(raw) = trimmed_override {
            match raw.split_once(':') {
                Some((prov, model)) => (
                    prov.trim().to_string(),
                    Some(model.trim().to_string()).filter(|m| !m.is_empty()),
                ),
                None => (raw.to_string(), None),
            }
        } else {
            let state = self
                .active
                .read()
                .expect("active provider rwlock poisoned");
            (state.provider_id.clone(), state.model.clone())
        };

        let provider = self
            .providers
            .get(&key)
            .or_else(|| self.providers.get("copilot"))
            .cloned()
            .ok_or_else(|| anyhow!("unknown model provider `{key}`"))?;

        Ok((provider, model_override))
    }

    /// Resolve a lightweight direct HTTP provider (non-sidecar) for fast background utility
    /// tasks like auto-titling threads without spinning up a full Copilot SDK session.
    pub fn resolve_fast_utility(&self) -> Option<(Arc<dyn ModelProvider>, Option<String>)> {
        for preferred in ["copilot_byok", "gemini", "openai_compat"] {
            if let Some(p) = self.utility_providers.get(preferred) {
                if p.metadata().configured {
                    return Some((Arc::clone(p), None));
                }
            }
        }
        for p in self.utility_providers.values() {
            if p.metadata().configured {
                return Some((Arc::clone(p), None));
            }
        }
        None
    }
}
