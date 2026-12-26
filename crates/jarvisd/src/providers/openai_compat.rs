#[cfg(test)]
use crate::providers::build_pooled_http_client;
use crate::providers::{
    read_response_text_capped, send_with_retry, ChatMessage, ModelProvider, ProviderMetadata,
    ProviderResponse, ToolCallRequest, ToolSpec, DEFAULT_MAX_HTTP_RETRIES, MAX_JSON_RESPONSE_BYTES,
};
use crate::secrets::SecretStore;
use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use jarvis_core::config::OpenAiCompatConfig;
use reqwest::Client;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

const OPENAI_MODELS_TIMEOUT_SECS: u64 = 5;
const OPENAI_COMPLETE_TIMEOUT_SECS: u64 = 90;

/// Direct OpenAI-compatible HTTP provider.
/// Works with OpenAI, Azure OpenAI, Gemini OpenAI-compat endpoints, and local Ollama.
pub struct OpenAiCompatProvider {
    id: String,
    cfg: OpenAiCompatConfig,
    client: Client,
    secrets: Arc<SecretStore>,
}

impl OpenAiCompatProvider {
    #[cfg(test)]
    pub fn new(id: String, cfg: OpenAiCompatConfig, secrets: Arc<SecretStore>) -> Self {
        Self::with_client(id, cfg, secrets, build_pooled_http_client())
    }

    pub fn with_client(
        id: String,
        cfg: OpenAiCompatConfig,
        secrets: Arc<SecretStore>,
        client: Client,
    ) -> Self {
        Self {
            id,
            cfg,
            client,
            secrets,
        }
    }

    fn api_key(&self) -> String {
        self.secrets
            .get(&self.cfg.api_key_env)
            .unwrap_or_default()
    }

    fn is_local_endpoint(&self) -> bool {
        self.cfg.base_url.contains("localhost") || self.cfg.base_url.contains("127.0.0.1")
    }
}

const OPENAI_EXCLUDED_SUBSTRINGS: &[&str] = &[
    "embedding",
    "whisper",
    "tts",
    "dall-e",
    "moderation",
    "davinci",
    "babbage",
];

fn is_excluded_openai_model(id: &str) -> bool {
    let lower = id.to_ascii_lowercase();
    OPENAI_EXCLUDED_SUBSTRINGS
        .iter()
        .any(|needle| lower.contains(needle))
}

fn openai_model_sort_key(id: &str) -> (u8, String) {
    let lower = id.to_ascii_lowercase();
    let rank: u8 = if lower.starts_with("gpt-5") {
        0
    } else if lower.starts_with("gpt-4.1") {
        1
    } else if lower.starts_with("gpt-4o") {
        2
    } else if lower.starts_with("o4") || lower.starts_with("o3") || lower.starts_with("o1") {
        3
    } else if lower.starts_with("gpt-4") {
        4
    } else if lower.contains("claude") {
        5
    } else if lower.contains("gemini") {
        6
    } else {
        7
    };
    (rank, lower)
}

#[async_trait]
impl ModelProvider for OpenAiCompatProvider {
    fn name(&self) -> &str {
        &self.id
    }

    fn metadata(&self) -> ProviderMetadata {
        let api_key = self.api_key();
        let is_local = self.is_local_endpoint();
        let configured = is_local || !api_key.trim().is_empty();
        let mut models = self.cfg.available_models.clone();
        if !models.contains(&self.cfg.model) {
            models.insert(0, self.cfg.model.clone());
        }
        let label = self
            .cfg
            .label
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| {
                if self.id == "openai_compat" {
                    "OpenAI-Compatible".to_string()
                } else {
                    self.id.clone()
                }
            });
        let status_note = if configured {
            if is_local {
                Some(format!("Local endpoint ({})", self.cfg.base_url))
            } else {
                None
            }
        } else {
            Some(format!("Configure {} in Settings → Secrets", self.cfg.api_key_env))
        };

        ProviderMetadata {
            id: self.id.clone(),
            label,
            kind: "openai_compat".to_string(),
            default_model: self.cfg.model.clone(),
            available_models: models,
            configured,
            status_note,
        }
    }

    async fn fetch_models(&self) -> Result<Vec<String>> {
        let api_key = self.api_key();
        if api_key.trim().is_empty() && !self.is_local_endpoint() {
            return Err(anyhow!(
                "missing API key in env var `{}` for `{}` provider",
                self.cfg.api_key_env,
                self.id
            ));
        }

        let endpoint = format!("{}/models", self.cfg.base_url.trim_end_matches('/'));
        let resp = send_with_retry(DEFAULT_MAX_HTTP_RETRIES, None, |_| {
            let mut req = self
                .client
                .get(&endpoint)
                .timeout(Duration::from_secs(OPENAI_MODELS_TIMEOUT_SECS));
            if !api_key.trim().is_empty() {
                req = req.bearer_auth(api_key.trim());
            }
            req
        })
        .await
        .with_context(|| format!("failed to fetch {} models from {endpoint}", self.id))?;

        let status = resp.status();
        let raw_text = read_response_text_capped(
            resp,
            MAX_JSON_RESPONSE_BYTES,
            &format!("{} models", self.id),
        )
        .await?;
        if !status.is_success() {
            return Err(anyhow!(
                "{} models API error ({status}): {raw_text}",
                self.id
            ));
        }

        let parsed: Value = serde_json::from_str(&raw_text)
            .with_context(|| format!("failed to parse {} models JSON response", self.id))?;

        let items = parsed
            .get("data")
            .and_then(|v| v.as_array())
            .ok_or_else(|| anyhow!("missing `data` array in {} models response", self.id))?;

        let mut seen = HashSet::new();
        let mut models = Vec::new();

        for item in items {
            let Some(raw_id) = item.get("id").and_then(|v| v.as_str()) else {
                continue;
            };
            let id = raw_id.trim();
            if id.is_empty() || is_excluded_openai_model(id) {
                continue;
            }
            if seen.insert(id.to_ascii_lowercase()) {
                models.push(id.to_string());
            }
        }

        if models.is_empty() {
            return Err(anyhow!(
                "no usable chat models returned from {} ({endpoint})",
                self.id
            ));
        }

        models.sort_by_key(|id| openai_model_sort_key(id));
        models.truncate(40);
        Ok(models)
    }

    async fn complete(
        &self,
        model_override: Option<&str>,
        messages: &[ChatMessage],
        tools: &[ToolSpec],
    ) -> Result<ProviderResponse> {
        let api_key = self.api_key();
        if api_key.trim().is_empty() && !self.is_local_endpoint() {
            return Err(anyhow!(
                "missing API key in env var `{}` for `{}` provider",
                self.cfg.api_key_env,
                self.id
            ));
        }

        let model = model_override
            .filter(|m| !m.trim().is_empty())
            .unwrap_or(&self.cfg.model)
            .to_string();
        let endpoint = format!(
            "{}/chat/completions",
            self.cfg.base_url.trim_end_matches('/')
        );

        let wire_messages: Vec<Value> = messages
            .iter()
            .map(|m| {
                let content_val = if m.images.is_empty() {
                    json!(m.content)
                } else {
                    let mut parts = vec![json!({
                        "type": "text",
                        "text": m.content,
                    })];
                    for img_url in &m.images {
                        parts.push(json!({
                            "type": "image_url",
                            "image_url": { "url": img_url },
                        }));
                    }
                    json!(parts)
                };

                let mut obj = json!({
                    "role": m.role,
                    "content": content_val,
                });
                if let Some(id) = &m.tool_call_id {
                    obj["tool_call_id"] = json!(id);
                }
                if let Some(name) = &m.name {
                    obj["name"] = json!(name);
                }
                obj
            })
            .collect();

        let mut body = json!({
            "model": model,
            "messages": wire_messages,
        });

        if !tools.is_empty() {
            let wire_tools: Vec<Value> = tools
                .iter()
                .map(|t| {
                    json!({
                        "type": "function",
                        "function": {
                            "name": t.name,
                            "description": t.description,
                            "parameters": t.parameters,
                        }
                    })
                })
                .collect();
            body["tools"] = json!(wire_tools);
        }

        let resp = send_with_retry(DEFAULT_MAX_HTTP_RETRIES, None, |_| {
            let mut req = self
                .client
                .post(&endpoint)
                .timeout(Duration::from_secs(OPENAI_COMPLETE_TIMEOUT_SECS))
                .json(&body);
            if !api_key.trim().is_empty() {
                req = req.bearer_auth(api_key.trim());
            }
            req
        })
        .await
        .with_context(|| format!("failed to call {} endpoint {endpoint}", self.id))?;

        let status = resp.status();
        let raw_text =
            read_response_text_capped(resp, MAX_JSON_RESPONSE_BYTES, &self.id).await?;
        if !status.is_success() {
            return Err(anyhow!("{} API error ({status}): {raw_text}", self.id));
        }

        let parsed: Value = serde_json::from_str(&raw_text)
            .with_context(|| format!("failed to parse {} JSON response", self.id))?;

        let msg = parsed
            .pointer("/choices/0/message")
            .ok_or_else(|| anyhow!("missing choices[0].message in response"))?;

        let content = msg
            .get("content")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());

        let mut tool_calls = Vec::new();
        if let Some(arr) = msg.get("tool_calls").and_then(|v| v.as_array()) {
            for item in arr {
                let id = item
                    .get("id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("call_0")
                    .to_string();
                let name = item
                    .pointer("/function/name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let raw_args = item
                    .pointer("/function/arguments")
                    .and_then(|v| v.as_str())
                    .unwrap_or("{}");
                let arguments: Value =
                    serde_json::from_str(raw_args).unwrap_or_else(|_| json!({ "raw": raw_args }));
                if !name.is_empty() {
                    tool_calls.push(ToolCallRequest {
                        id,
                        name,
                        arguments,
                    });
                }
            }
        }

        Ok(ProviderResponse {
            content,
            tool_calls,
            provider_name: self.name().to_string(),
            model,
        })
    }
}
