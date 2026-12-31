pub mod copilot_sidecar;
pub mod gemini;
pub mod openai_compat;

use crate::harness::{AgentHarness, HarnessAuthStatus};
use crate::secrets::SecretStore;
use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use chrono::Utc;
use jarvis_core::config::{CopilotSidecarConfig, ProvidersConfig};
use reqwest::{Client, RequestBuilder, Response, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Default maximum transient HTTP retries (total attempts = 1 + DEFAULT_MAX_HTTP_RETRIES = 3).
pub(crate) const DEFAULT_MAX_HTTP_RETRIES: usize = 2;

/// Maximum allowed upstream JSON/text response body size (10 MiB).
pub(crate) const MAX_JSON_RESPONSE_BYTES: usize = 10 * 1024 * 1024;

/// Maximum allowed upstream audio response body size (25 MiB).
pub(crate) const MAX_AUDIO_RESPONSE_BYTES: usize = 25 * 1024 * 1024;

const RETRY_BASE_DELAY_MS: u64 = 200;
const RETRY_MAX_DELAY_MS: u64 = 4_000;
const HTTP_CONNECT_TIMEOUT_SECS: u64 = 10;

/// Builds a shared, connection-pooled `reqwest::Client` with a bounded connect timeout.
/// Callers apply per-request timeouts on each `RequestBuilder`.
pub(crate) fn build_pooled_http_client() -> Client {
    Client::builder()
        .connect_timeout(Duration::from_secs(HTTP_CONNECT_TIMEOUT_SECS))
        .pool_idle_timeout(Duration::from_secs(90))
        .pool_max_idle_per_host(8)
        .build()
        .unwrap_or_else(|_| Client::new())
}

pub(crate) fn is_retryable_status(status: StatusCode) -> bool {
    matches!(status.as_u16(), 429 | 500 | 502 | 503 | 504)
}

pub(crate) fn is_retryable_reqwest_error(err: &reqwest::Error) -> bool {
    err.is_timeout() || err.is_connect() || err.is_request() || err.is_body()
}

pub(crate) fn parse_retry_after_capped(
    headers: &reqwest::header::HeaderMap,
    cap: Duration,
) -> Option<Duration> {
    let raw = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?.trim();
    if raw.is_empty() {
        return None;
    }
    if let Ok(secs) = raw.parse::<u64>() {
        return Some(Duration::from_secs(secs).min(cap));
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc2822(raw) {
        let delta = dt.with_timezone(&Utc) - Utc::now();
        let secs = delta.num_seconds().max(0) as u64;
        return Some(Duration::from_secs(secs).min(cap));
    }
    None
}

fn compute_retry_backoff(attempt: usize, retry_after: Option<Duration>, cap: Duration) -> Duration {
    if let Some(ra) = retry_after {
        return ra.min(cap);
    }
    let exp_ms = RETRY_BASE_DELAY_MS.saturating_mul(1u64 << attempt.min(6));
    let jitter_byte = Uuid::new_v4().as_bytes()[0] as u64;
    let jitter_ms = (exp_ms / 2).saturating_mul(jitter_byte) / 255;
    Duration::from_millis(exp_ms.saturating_add(jitter_ms)).min(cap)
}

/// Executes an HTTP request with bounded transient retries on `429 | 500 | 502 | 503 | 504`
/// and transport errors, using exponential backoff + jitter + capped `Retry-After`.
///
/// `build_req` receives the remaining time until `deadline` (if any) so per-attempt timeouts
/// never exceed the aggregate deadline.
pub(crate) async fn send_with_retry<F>(
    max_retries: usize,
    deadline: Option<Instant>,
    mut build_req: F,
) -> std::result::Result<Response, reqwest::Error>
where
    F: FnMut(Option<Duration>) -> RequestBuilder,
{
    let cap = Duration::from_millis(RETRY_MAX_DELAY_MS);
    let mut attempt = 0usize;
    loop {
        let remaining = deadline.map(|d| d.saturating_duration_since(Instant::now()));
        let req = build_req(remaining);
        match req.send().await {
            Ok(resp) => {
                if attempt < max_retries && is_retryable_status(resp.status()) {
                    let retry_after = parse_retry_after_capped(resp.headers(), cap);
                    let delay = compute_retry_backoff(attempt, retry_after, cap);
                    if let Some(d) = deadline {
                        if Instant::now() + delay >= d {
                            return Ok(resp);
                        }
                    }
                    tracing::debug!(
                        attempt = attempt + 1,
                        status = resp.status().as_u16(),
                        delay_ms = delay.as_millis() as u64,
                        "transient HTTP status; retrying request"
                    );
                    drop(resp);
                    if !delay.is_zero() {
                        tokio::time::sleep(delay).await;
                    }
                    attempt += 1;
                    continue;
                }
                return Ok(resp);
            }
            Err(err) => {
                if attempt < max_retries && is_retryable_reqwest_error(&err) {
                    let delay = compute_retry_backoff(attempt, None, cap);
                    if let Some(d) = deadline {
                        if Instant::now() + delay >= d {
                            return Err(err);
                        }
                    }
                    tracing::debug!(
                        attempt = attempt + 1,
                        delay_ms = delay.as_millis() as u64,
                        error = %err,
                        "transient HTTP transport error; retrying request"
                    );
                    if !delay.is_zero() {
                        tokio::time::sleep(delay).await;
                    }
                    attempt += 1;
                    continue;
                }
                return Err(err);
            }
        }
    }
}

/// Reads an upstream HTTP response body into memory while enforcing a hard byte cap.
pub(crate) async fn read_response_bytes_capped(
    mut resp: Response,
    max_bytes: usize,
    label: &str,
) -> Result<Vec<u8>> {
    if let Some(len) = resp.content_length() {
        if len > max_bytes as u64 {
            return Err(anyhow!(
                "{label} response body ({len} bytes) exceeds maximum allowed size of {max_bytes} bytes"
            ));
        }
    }
    let initial_cap = resp
        .content_length()
        .map(|n| (n as usize).min(max_bytes).min(64 * 1024))
        .unwrap_or(0);
    let mut buf = Vec::with_capacity(initial_cap);
    while let Some(chunk) = resp
        .chunk()
        .await
        .with_context(|| format!("failed to read {label} response body"))?
    {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(anyhow!(
                "{label} response body exceeds maximum allowed size of {max_bytes} bytes"
            ));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

/// Reads an upstream HTTP response body as UTF-8 text while enforcing a hard byte cap.
pub(crate) async fn read_response_text_capped(
    resp: Response,
    max_bytes: usize,
    label: &str,
) -> Result<String> {
    let bytes = read_response_bytes_capped(resp, max_bytes, label).await?;
    Ok(String::from_utf8(bytes)
        .unwrap_or_else(|err| String::from_utf8_lossy(err.as_bytes()).into_owned()))
}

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

/// Multi-provider fallback wrapper returned by `ProviderRegistry::resolve_fast_utility`
/// when more than one direct HTTP utility provider is configured.
struct FallbackUtilityProvider {
    providers: Vec<Arc<dyn ModelProvider>>,
}

impl FallbackUtilityProvider {
    fn new(providers: Vec<Arc<dyn ModelProvider>>) -> Self {
        Self { providers }
    }
}

#[async_trait]
impl ModelProvider for FallbackUtilityProvider {
    fn name(&self) -> &str {
        self.providers
            .first()
            .map(|p| p.name())
            .unwrap_or("utility_fallback")
    }

    fn metadata(&self) -> ProviderMetadata {
        if let Some(primary) = self.providers.first() {
            return primary.metadata();
        }
        ProviderMetadata {
            id: "utility_fallback".to_string(),
            label: "Utility Fallback".to_string(),
            kind: "fallback".to_string(),
            default_model: String::new(),
            available_models: Vec::new(),
            configured: false,
            status_note: None,
        }
    }

    async fn complete(
        &self,
        model_override: Option<&str>,
        messages: &[ChatMessage],
        tools: &[ToolSpec],
    ) -> Result<ProviderResponse> {
        let mut errors = Vec::new();
        for (idx, provider) in self.providers.iter().enumerate() {
            let effective_override = if idx == 0 { model_override } else { None };
            match provider.complete(effective_override, messages, tools).await {
                Ok(resp) => return Ok(resp),
                Err(err) => {
                    tracing::warn!(
                        provider = provider.name(),
                        error = %err,
                        "fast utility provider failed; trying next configured fallback"
                    );
                    errors.push(format!("{}: {err}", provider.name()));
                }
            }
        }
        Err(anyhow!(
            "all fast utility providers failed: {}",
            errors.join(" | ")
        ))
    }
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
    /// (e.g. thread auto-titling, continuity extraction) without exposing standalone non-harness providers in the UI.
    utility_providers: HashMap<String, Arc<dyn ModelProvider>>,
    live_copilot: Arc<RwLock<CopilotSidecarConfig>>,
    secrets: Arc<SecretStore>,
    http_client: Client,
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
        let http_client = build_pooled_http_client();

        let mut providers: HashMap<String, Arc<dyn ModelProvider>> = HashMap::new();
        providers.insert(
            "copilot".to_string(),
            Arc::new(copilot_sidecar::CopilotSidecarProvider::with_client(
                Arc::clone(&copilot_cfg),
                harness,
                copilot_auth,
                Arc::clone(&secrets),
                http_client.clone(),
            )),
        );

        let mut utility_providers: HashMap<String, Arc<dyn ModelProvider>> = HashMap::new();
        utility_providers.insert(
            "gemini".to_string(),
            Arc::new(gemini::GeminiProvider::with_client(
                cfg.gemini.clone(),
                Arc::clone(&secrets),
                http_client.clone(),
            )),
        );
        utility_providers.insert(
            "openai_compat".to_string(),
            Arc::new(openai_compat::OpenAiCompatProvider::with_client(
                "openai_compat".to_string(),
                cfg.openai_compat.clone(),
                Arc::clone(&secrets),
                http_client.clone(),
            )),
        );
        for (id, custom_cfg) in &cfg.custom {
            let trimmed = id.trim();
            if trimmed.is_empty() {
                continue;
            }
            utility_providers.insert(
                trimmed.to_string(),
                Arc::new(openai_compat::OpenAiCompatProvider::with_client(
                    trimmed.to_string(),
                    custom_cfg.clone(),
                    Arc::clone(&secrets),
                    http_client.clone(),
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
            live_copilot: copilot_cfg,
            secrets,
            http_client,
            discovered_models: RwLock::new(HashMap::new()),
        }
    }

    /// Returns the shared connection-pooled HTTP client for reuse across providers and voice transports.
    pub fn http_client(&self) -> &Client {
        &self.http_client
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

        let provider = if trimmed_override.is_some() {
            self.providers
                .get(&key)
                .cloned()
                .ok_or_else(|| anyhow!("unknown model provider `{key}`"))?
        } else {
            self.providers
                .get(&key)
                .or_else(|| self.providers.get("copilot"))
                .cloned()
                .ok_or_else(|| anyhow!("unknown model provider `{key}`"))?
        };

        Ok((provider, model_override))
    }

    fn resolve_live_copilot_byok_utility(&self) -> Option<Arc<dyn ModelProvider>> {
        let cfg = self.live_copilot.read().ok()?.clone();
        let byok = cfg.active_byok()?;
        let base_url = byok.base_url.trim();
        if base_url.is_empty() || !byok.provider_type.eq_ignore_ascii_case("openai") {
            return None;
        }
        let byok_model = cfg.model.trim();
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
            available_models: cfg.available_models.clone(),
        };
        let provider: Arc<dyn ModelProvider> =
            Arc::new(openai_compat::OpenAiCompatProvider::with_client(
                "copilot_byok".to_string(),
                byok_cfg,
                Arc::clone(&self.secrets),
                self.http_client.clone(),
            ));
        provider.metadata().configured.then_some(provider)
    }

    /// Resolve a lightweight direct HTTP provider (non-sidecar) for fast background utility
    /// tasks like auto-titling threads without spinning up a full Copilot SDK session.
    ///
    /// Dynamically reflects live Copilot BYOK <-> Native mode switches and wraps multiple
    /// configured utility providers in a fallback chain so a failing primary falls back cleanly.
    pub fn resolve_fast_utility(&self) -> Option<(Arc<dyn ModelProvider>, Option<String>)> {
        let mut candidates: Vec<Arc<dyn ModelProvider>> = Vec::new();

        if let Some(byok_provider) = self.resolve_live_copilot_byok_utility() {
            candidates.push(byok_provider);
        }

        for preferred in ["gemini", "openai_compat"] {
            if let Some(p) = self.utility_providers.get(preferred) {
                if p.metadata().configured {
                    candidates.push(Arc::clone(p));
                }
            }
        }

        let mut custom_keys: Vec<&String> = self
            .utility_providers
            .keys()
            .filter(|k| k.as_str() != "gemini" && k.as_str() != "openai_compat")
            .collect();
        custom_keys.sort();
        for key in custom_keys {
            if let Some(p) = self.utility_providers.get(key) {
                if p.metadata().configured {
                    candidates.push(Arc::clone(p));
                }
            }
        }

        match candidates.len() {
            0 => None,
            1 => candidates.into_iter().next().map(|p| (p, None)),
            _ => Some((Arc::new(FallbackUtilityProvider::new(candidates)), None)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Database;
    use crate::harness::{HarnessEvent, HarnessTurnRequest, HarnessTurnResult};
    use axum::body::Body;
    use axum::http::{header, HeaderMap, StatusCode as AxumStatus};
    use axum::routing::{get, post};
    use axum::Router;
    use jarvis_core::config::{CopilotByokConfig, GeminiConfig, OpenAiCompatConfig};
    use jarvis_core::{HarnessCapabilities, HarnessToolSummary};
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::net::TcpListener;
    use tokio::sync::mpsc;

    struct DummyHarness;

    #[async_trait]
    impl AgentHarness for DummyHarness {
        fn name(&self) -> &str {
            "copilot"
        }
        fn capabilities(&self) -> HarnessCapabilities {
            HarnessCapabilities {
                filesystem: false,
                shell: false,
                mcp: false,
                subagents: false,
                streaming: false,
                approvals: false,
                clarifications: false,
                infinite_sessions: false,
            }
        }
        async fn list_builtin_tools(&self) -> Result<Vec<HarnessToolSummary>> {
            Ok(Vec::new())
        }
        async fn send_turn(
            &self,
            req: HarnessTurnRequest,
            _event_tx: mpsc::UnboundedSender<HarnessEvent>,
        ) -> Result<HarnessTurnResult> {
            Ok(HarnessTurnResult {
                session_id: req.session_id,
                content: "ok".to_string(),
                reasoning_text: None,
                already_committed: false,
                tool_executions: Vec::new(),
            })
        }
        async fn respond_permission(&self, _: &str, _: bool, _: &str, _: Option<String>) -> Result<()> {
            Ok(())
        }
        async fn configure_session(&self, _: &str, _: Option<&str>, _: Option<&str>) -> Result<()> {
            Ok(())
        }
        async fn respond_user_input(&self, _: &str, _: String, _: bool, _: bool) -> Result<()> {
            Ok(())
        }
        async fn respond_tool_invocation(&self, _: &str, _: bool, _: String, _: Option<String>) -> Result<()> {
            Ok(())
        }
        async fn cancel_session(&self, _: &str, _: Option<&str>) -> Result<()> {
            Ok(())
        }
        async fn delete_session(&self, _: &str) -> Result<()> {
            Ok(())
        }
    }

    fn make_test_secrets(tag: &str) -> (std::path::PathBuf, Arc<SecretStore>) {
        let dir = std::env::temp_dir().join(format!("jarvis-prov-{tag}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
        let secrets = Arc::new(SecretStore::new_in_memory(db, true));
        (dir, secrets)
    }

    async fn spawn_stub_server(router: Router) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        (format!("http://{addr}"), handle)
    }

    fn sample_user_msg() -> Vec<ChatMessage> {
        vec![ChatMessage {
            role: "user".to_string(),
            content: "Say hello".to_string(),
            images: Vec::new(),
            tool_call_id: None,
            name: None,
        }]
    }

    #[tokio::test]
    async fn openai_and_gemini_retry_transient_429_503_and_fail_fast_on_400_401() {
        let (dir, secrets) = make_test_secrets("retry");
        let suffix = Uuid::new_v4().simple().to_string();
        let oai_env = format!("TEST_OAI_RETRY_{suffix}");
        let gem_env = format!("TEST_GEM_RETRY_{suffix}");
        secrets.set_secret(&oai_env, "sk-test-oai-1234", "provider", "test").unwrap();
        secrets.set_secret(&gem_env, "AIzaTestGem1234", "provider", "test").unwrap();

        let oai_hits = Arc::new(AtomicUsize::new(0));
        let oai_fail_hits = Arc::new(AtomicUsize::new(0));
        let gem_hits = Arc::new(AtomicUsize::new(0));
        let gem_fail_hits = Arc::new(AtomicUsize::new(0));

        let app = Router::new()
            .route(
                "/retry-oai/chat/completions",
                post({
                    let hits = Arc::clone(&oai_hits);
                    move || {
                        let hits = Arc::clone(&hits);
                        async move {
                            let n = hits.fetch_add(1, Ordering::SeqCst);
                            if n < 2 {
                                let mut headers = HeaderMap::new();
                                headers.insert(header::RETRY_AFTER, "0".parse().unwrap());
                                return (AxumStatus::TOO_MANY_REQUESTS, headers, "rate limited".to_string());
                            }
                            let body = json!({
                                "choices": [{ "message": { "content": "oai-recovered" } }]
                            })
                            .to_string();
                            (AxumStatus::OK, HeaderMap::new(), body)
                        }
                    }
                }),
            )
            .route(
                "/fail400-oai/chat/completions",
                post({
                    let hits = Arc::clone(&oai_fail_hits);
                    move || {
                        let hits = Arc::clone(&hits);
                        async move {
                            hits.fetch_add(1, Ordering::SeqCst);
                            (AxumStatus::BAD_REQUEST, "bad request payload")
                        }
                    }
                }),
            )
            .route(
                "/retry-gem/models/gemini-2.5-flash:generateContent",
                post({
                    let hits = Arc::clone(&gem_hits);
                    move || {
                        let hits = Arc::clone(&hits);
                        async move {
                            let n = hits.fetch_add(1, Ordering::SeqCst);
                            if n < 2 {
                                let mut headers = HeaderMap::new();
                                headers.insert(header::RETRY_AFTER, "0".parse().unwrap());
                                return (AxumStatus::SERVICE_UNAVAILABLE, headers, "overloaded".to_string());
                            }
                            let body = json!({
                                "candidates": [{
                                    "content": { "parts": [{ "text": "gem-recovered" }] }
                                }]
                            })
                            .to_string();
                            (AxumStatus::OK, HeaderMap::new(), body)
                        }
                    }
                }),
            )
            .route(
                "/fail401-gem/models/gemini-2.5-flash:generateContent",
                post({
                    let hits = Arc::clone(&gem_fail_hits);
                    move || {
                        let hits = Arc::clone(&hits);
                        async move {
                            hits.fetch_add(1, Ordering::SeqCst);
                            (AxumStatus::UNAUTHORIZED, "invalid key")
                        }
                    }
                }),
            );

        let (base_url, handle) = spawn_stub_server(app).await;

        // 1. OpenAI: two 429s then 200 succeeds on 3rd attempt
        let oai_ok = openai_compat::OpenAiCompatProvider::new(
            "openai_compat".to_string(),
            OpenAiCompatConfig {
                label: None,
                base_url: format!("{base_url}/retry-oai"),
                api_key_env: oai_env.clone(),
                model: "gpt-4o-mini".to_string(),
                available_models: Vec::new(),
            },
            Arc::clone(&secrets),
        );
        let resp = oai_ok.complete(None, &sample_user_msg(), &[]).await.unwrap();
        assert_eq!(resp.content.as_deref(), Some("oai-recovered"));
        assert_eq!(oai_hits.load(Ordering::SeqCst), 3);

        // 2. OpenAI: 400 fails immediately without retry
        let oai_400 = openai_compat::OpenAiCompatProvider::new(
            "openai_compat".to_string(),
            OpenAiCompatConfig {
                label: None,
                base_url: format!("{base_url}/fail400-oai"),
                api_key_env: oai_env,
                model: "gpt-4o-mini".to_string(),
                available_models: Vec::new(),
            },
            Arc::clone(&secrets),
        );
        assert!(oai_400.complete(None, &sample_user_msg(), &[]).await.is_err());
        assert_eq!(oai_fail_hits.load(Ordering::SeqCst), 1);

        // 3. Gemini: two 503s then 200 succeeds on 3rd attempt
        let gem_ok = gemini::GeminiProvider::new(
            GeminiConfig {
                base_url: format!("{base_url}/retry-gem"),
                api_key_env: gem_env.clone(),
                model: "gemini-2.5-flash".to_string(),
                available_models: Vec::new(),
            },
            Arc::clone(&secrets),
        );
        let gresp = gem_ok.complete(None, &sample_user_msg(), &[]).await.unwrap();
        assert_eq!(gresp.content.as_deref(), Some("gem-recovered"));
        assert_eq!(gem_hits.load(Ordering::SeqCst), 3);

        // 4. Gemini: 401 fails immediately without retry
        let gem_401 = gemini::GeminiProvider::new(
            GeminiConfig {
                base_url: format!("{base_url}/fail401-gem"),
                api_key_env: gem_env,
                model: "gemini-2.5-flash".to_string(),
                available_models: Vec::new(),
            },
            Arc::clone(&secrets),
        );
        assert!(gem_401.complete(None, &sample_user_msg(), &[]).await.is_err());
        assert_eq!(gem_fail_hits.load(Ordering::SeqCst), 1);

        handle.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn oversized_upstream_response_body_is_rejected() {
        let (dir, secrets) = make_test_secrets("oversized");
        let suffix = Uuid::new_v4().simple().to_string();
        let oai_env = format!("TEST_OAI_BIG_{suffix}");
        secrets.set_secret(&oai_env, "sk-test-big-1234", "provider", "test").unwrap();

        let app = Router::new()
            .route(
                "/big/chat/completions",
                post(|| async {
                    let huge = vec![b'a'; MAX_JSON_RESPONSE_BYTES + 64];
                    (AxumStatus::OK, Body::from(huge))
                }),
            )
            .route(
                "/small-limit",
                get(|| async { (AxumStatus::OK, "0123456789ABCDEF") }),
            );

        let (base_url, handle) = spawn_stub_server(app).await;

        let provider = openai_compat::OpenAiCompatProvider::new(
            "openai_compat".to_string(),
            OpenAiCompatConfig {
                label: None,
                base_url: format!("{base_url}/big"),
                api_key_env: oai_env,
                model: "gpt-4o-mini".to_string(),
                available_models: Vec::new(),
            },
            Arc::clone(&secrets),
        );
        let err = provider
            .complete(None, &sample_user_msg(), &[])
            .await
            .expect_err("oversized >10 MiB JSON response must be rejected");
        assert!(
            err.to_string().contains("exceeds maximum allowed size"),
            "unexpected error: {err}"
        );

        // Also directly test helper with a small cap
        let client = build_pooled_http_client();
        let resp = client.get(format!("{base_url}/small-limit")).send().await.unwrap();
        let cap_err = read_response_bytes_capped(resp, 8, "test")
            .await
            .expect_err("body > cap must error");
        assert!(cap_err.to_string().contains("exceeds maximum allowed size"));

        handle.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn provider_registry_resolve_rejects_unknown_explicit_provider() {
        let (dir, secrets) = make_test_secrets("resolve");
        let cfg = ProvidersConfig::default();
        let live_copilot = Arc::new(RwLock::new(cfg.copilot.clone()));
        let registry = ProviderRegistry::from_config(
            &cfg,
            live_copilot,
            Arc::new(RwLock::new(None)),
            Arc::new(DummyHarness),
            secrets,
        );

        let err = registry
            .resolve(Some("unknown:bad"))
            .err()
            .expect("explicit unknown provider prefix must return Err");
        assert!(err.to_string().contains("unknown model provider"));

        let err_bare = registry
            .resolve(Some("does_not_exist"))
            .err()
            .expect("explicit unknown provider name must return Err");
        assert!(err_bare.to_string().contains("unknown model provider"));

        let (p, model) = registry.resolve(Some("copilot:gpt-4.1")).unwrap();
        assert_eq!(p.name(), "copilot");
        assert_eq!(model.as_deref(), Some("gpt-4.1"));

        let (p_default, _) = registry.resolve(None).unwrap();
        assert_eq!(p_default.name(), "copilot");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn resolve_fast_utility_tracks_live_copilot_byok_and_falls_back_on_failure() {
        let (dir, secrets) = make_test_secrets("utility");
        let suffix = Uuid::new_v4().simple().to_string();
        let byok_env = format!("TEST_UTILITY_BYOK_{suffix}");
        let gem_env = format!("TEST_UTILITY_GEM_{suffix}");
        let oai_env = format!("TEST_UTILITY_OAI_{suffix}");

        secrets.set_secret(&byok_env, "sk-byok-1234", "provider", "test").unwrap();

        let app = Router::new()
            .route(
                "/failing-byok/chat/completions",
                post(|| async { (AxumStatus::BAD_REQUEST, "byok broken") }),
            )
            .route(
                "/working-gem/models/gemini-2.5-flash:generateContent",
                post(|| async {
                    let body = json!({
                        "candidates": [{
                            "content": { "parts": [{ "text": "gemini-fallback-title" }] }
                        }]
                    })
                    .to_string();
                    (AxumStatus::OK, body)
                }),
            );
        let (base_url, handle) = spawn_stub_server(app).await;

        let mut cfg = ProvidersConfig::default();
        cfg.gemini.base_url = format!("{base_url}/working-gem");
        cfg.gemini.api_key_env = gem_env.clone();
        cfg.gemini.model = "gemini-2.5-flash".to_string();
        cfg.openai_compat.base_url = "https://api.example.invalid/v1".to_string();
        cfg.openai_compat.api_key_env = oai_env;
        cfg.copilot.mode = Some("github".to_string());
        cfg.copilot.byok = None;

        let live_copilot = Arc::new(RwLock::new(cfg.copilot.clone()));
        let registry = ProviderRegistry::from_config(
            &cfg,
            Arc::clone(&live_copilot),
            Arc::new(RwLock::new(None)),
            Arc::new(DummyHarness),
            Arc::clone(&secrets),
        );

        // 1. Initially Native mode + no Gemini/OpenAI keys -> no fast utility provider
        assert!(registry.resolve_fast_utility().is_none());

        // 2. Mutate live_copilot from Native -> BYOK -> resolve_fast_utility picks up copilot_byok live!
        {
            let mut guard = live_copilot.write().unwrap();
            guard.mode = Some("byok".to_string());
            guard.model = "gpt-4o-mini".to_string();
            guard.byok = Some(CopilotByokConfig {
                provider_type: "openai".to_string(),
                base_url: format!("{base_url}/failing-byok"),
                api_key_env: byok_env.clone(),
                bearer_token_env: None,
                wire_api: "completions".to_string(),
                azure_api_version: None,
                vision: true,
            });
        }
        let (u1, _) = registry
            .resolve_fast_utility()
            .expect("live BYOK mutation must activate fast utility provider");
        assert_eq!(u1.name(), "copilot_byok");

        // 3. Mutate live_copilot back to Native -> resolve_fast_utility drops copilot_byok live!
        {
            let mut guard = live_copilot.write().unwrap();
            guard.mode = Some("github".to_string());
        }
        assert!(
            registry.resolve_fast_utility().is_none(),
            "switching back to Native must immediately stop returning copilot_byok"
        );

        // 4. Enable BOTH failing copilot_byok AND working gemini -> primary is copilot_byok,
        //    calling complete() falls back cleanly to gemini!
        secrets.set_secret(&gem_env, "AIzaFallbackGem1234", "provider", "test").unwrap();
        {
            let mut guard = live_copilot.write().unwrap();
            guard.mode = Some("byok".to_string());
        }
        let (u2, _) = registry
            .resolve_fast_utility()
            .expect("both copilot_byok and gemini configured");
        assert_eq!(u2.name(), "copilot_byok");
        let resp = u2
            .complete(None, &sample_user_msg(), &[])
            .await
            .expect("fallback utility provider should succeed via gemini");
        assert_eq!(resp.provider_name, "gemini");
        assert_eq!(resp.content.as_deref(), Some("gemini-fallback-title"));

        handle.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

