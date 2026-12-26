#[cfg(test)]
use crate::providers::build_pooled_http_client;
use crate::providers::{
    read_response_text_capped, send_with_retry, ChatMessage, ModelProvider, ProviderMetadata,
    ProviderResponse, ToolCallRequest, ToolSpec, DEFAULT_MAX_HTTP_RETRIES, MAX_JSON_RESPONSE_BYTES,
};
use crate::secrets::SecretStore;
use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use jarvis_core::config::GeminiConfig;
use reqwest::Client;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

const GEMINI_MODELS_TIMEOUT_SECS: u64 = 6;
const GEMINI_COMPLETE_TIMEOUT_SECS: u64 = 90;

/// Native Google Gemini REST API provider (`generateContent`).
/// Supports system instructions, multi-turn chat, multimodal inlineData images, and native tool calling.
pub struct GeminiProvider {
    cfg: GeminiConfig,
    client: Client,
    secrets: Arc<SecretStore>,
}

impl GeminiProvider {
    #[cfg(test)]
    pub fn new(cfg: GeminiConfig, secrets: Arc<SecretStore>) -> Self {
        Self::with_client(cfg, secrets, build_pooled_http_client())
    }

    pub fn with_client(cfg: GeminiConfig, secrets: Arc<SecretStore>, client: Client) -> Self {
        Self {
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
}

fn parse_data_url(data_url: &str) -> Option<(String, String)> {
    let rest = data_url.strip_prefix("data:")?;
    let (meta, data) = rest.split_once(',')?;
    let mime = meta.split(';').next().unwrap_or("image/png").to_string();
    Some((mime, data.to_string()))
}

const GEMINI_EXCLUDED_SUBSTRINGS: &[&str] = &[
    "1.0",
    "1.5",
    "2.0",
    "embedding",
    "aqa",
    "imagen",
    "veo",
    "lyria",
    "tts",
    "robotics",
    "learnlm",
    "gemma",
    "-001",
    "-002",
    "bisect",
    "vision",
];

fn is_excluded_gemini_model(id: &str) -> bool {
    let lower = id.to_ascii_lowercase();
    GEMINI_EXCLUDED_SUBSTRINGS
        .iter()
        .any(|needle| lower.contains(needle))
}

fn gemini_model_sort_key(id: &str) -> (u8, u8, u8, String) {
    let lower = id.to_ascii_lowercase();

    let gen_rank: u8 = if lower.starts_with("gemini-4") {
        0
    } else if lower.starts_with("gemini-3") {
        1
    } else if lower.starts_with("gemini-2.5") {
        2
    } else {
        3
    };

    let is_unstable: u8 = if lower.contains("preview") || lower.contains("exp") {
        1
    } else {
        0
    };

    let sub_rank: u8 = if lower.starts_with("gemini-4") {
        if lower.contains("carbon") {
            0
        } else if lower.contains("neon") {
            1
        } else if lower.contains("hydrogen") {
            2
        } else {
            3
        }
    } else if let Some(rest) = lower.strip_prefix("gemini-3.") {
        let minor: u8 = rest
            .split(|c: char| !c.is_ascii_digit())
            .next()
            .and_then(|s| s.parse::<u8>().ok())
            .unwrap_or(0);
        u8::MAX.saturating_sub(minor)
    } else if lower.contains("flash-lite") {
        2
    } else if lower.contains("flash") {
        1
    } else if lower.contains("pro") {
        0
    } else {
        3
    };

    (gen_rank, is_unstable, sub_rank, lower)
}

#[async_trait]
impl ModelProvider for GeminiProvider {
    fn name(&self) -> &str {
        "gemini"
    }

    fn metadata(&self) -> ProviderMetadata {
        let configured = !self.api_key().trim().is_empty();
        let mut models = self.cfg.available_models.clone();
        if !models.contains(&self.cfg.model) {
            models.insert(0, self.cfg.model.clone());
        }
        ProviderMetadata {
            id: "gemini".to_string(),
            label: "Google Gemini".to_string(),
            kind: "gemini".to_string(),
            default_model: self.cfg.model.clone(),
            available_models: models,
            configured,
            status_note: if configured {
                None
            } else {
                Some(format!("Configure {} in Settings → Secrets", self.cfg.api_key_env))
            },
        }
    }

    async fn fetch_models(&self) -> Result<Vec<String>> {
        let api_key = self.api_key();
        if api_key.trim().is_empty() {
            return Err(anyhow!(
                "missing API key in env var `{}` for gemini provider",
                self.cfg.api_key_env
            ));
        }

        let endpoint = format!(
            "{}/models?pageSize=100",
            self.cfg.base_url.trim_end_matches('/')
        );

        let resp = send_with_retry(DEFAULT_MAX_HTTP_RETRIES, None, |_| {
            self.client
                .get(&endpoint)
                .header("x-goog-api-key", api_key.trim())
                .timeout(Duration::from_secs(GEMINI_MODELS_TIMEOUT_SECS))
        })
        .await
        .with_context(|| format!("failed to fetch Gemini models from {endpoint}"))?;

        let status = resp.status();
        let raw_text =
            read_response_text_capped(resp, MAX_JSON_RESPONSE_BYTES, "Gemini models").await?;
        if !status.is_success() {
            return Err(anyhow!("Gemini models API error ({status}): {raw_text}"));
        }

        let parsed: Value = serde_json::from_str(&raw_text)
            .context("failed to parse Gemini models JSON response")?;

        let items = parsed
            .get("models")
            .and_then(|v| v.as_array())
            .ok_or_else(|| anyhow!("missing `models` array in Gemini response"))?;

        let mut seen = HashSet::new();
        let mut models = Vec::new();

        for item in items {
            let supports_generate = item
                .get("supportedGenerationMethods")
                .and_then(|v| v.as_array())
                .map(|methods| {
                    methods
                        .iter()
                        .any(|m| m.as_str() == Some("generateContent"))
                })
                .unwrap_or(false);
            if !supports_generate {
                continue;
            }

            let Some(raw_name) = item.get("name").and_then(|v| v.as_str()) else {
                continue;
            };
            let id = raw_name.strip_prefix("models/").unwrap_or(raw_name).trim();
            if id.is_empty() || is_excluded_gemini_model(id) {
                continue;
            }

            if seen.insert(id.to_ascii_lowercase()) {
                models.push(id.to_string());
            }
        }

        if models.is_empty() {
            return Err(anyhow!(
                "no usable Gemini chat models returned from {endpoint}"
            ));
        }

        models.sort_by_key(|id| gemini_model_sort_key(id));
        Ok(models)
    }

    async fn complete(
        &self,
        model_override: Option<&str>,
        messages: &[ChatMessage],
        tools: &[ToolSpec],
    ) -> Result<ProviderResponse> {
        let api_key = self.api_key();
        if api_key.trim().is_empty() {
            return Err(anyhow!(
                "missing API key `{}` for gemini provider — add it in Settings → Secrets",
                self.cfg.api_key_env
            ));
        }

        let model = model_override
            .filter(|m| !m.trim().is_empty())
            .unwrap_or(&self.cfg.model)
            .to_string();

        let endpoint = format!(
            "{}/models/{}:generateContent",
            self.cfg.base_url.trim_end_matches('/'),
            model
        );

        let mut system_parts: Vec<Value> = Vec::new();
        let mut contents: Vec<Value> = Vec::new();

        for m in messages {
            match m.role.as_str() {
                "system" => {
                    if !m.content.trim().is_empty() {
                        system_parts.push(json!({ "text": m.content }));
                    }
                }
                "tool" => {
                    let tool_name = m
                        .name
                        .clone()
                        .unwrap_or_else(|| "tool_result".to_string());
                    let response_val: Value = serde_json::from_str(&m.content)
                        .unwrap_or_else(|_| json!({ "output": m.content }));
                    let response_obj = if response_val.is_object() {
                        response_val
                    } else {
                        json!({ "output": response_val })
                    };

                    let mut parts = vec![json!({
                        "functionResponse": {
                            "name": tool_name,
                            "response": response_obj,
                        }
                    })];
                    for img in &m.images {
                        if let Some((mime, data)) = parse_data_url(img) {
                            parts.push(json!({
                                "inlineData": {
                                    "mimeType": mime,
                                    "data": data,
                                }
                            }));
                        }
                    }
                    contents.push(json!({
                        "role": "user",
                        "parts": parts,
                    }));
                }
                role => {
                    let gemini_role = if role == "assistant" || role == "model" {
                        "model"
                    } else {
                        "user"
                    };

                    let mut parts: Vec<Value> = Vec::new();
                    if !m.content.is_empty() {
                        parts.push(json!({ "text": m.content }));
                    }
                    for img in &m.images {
                        if let Some((mime, data)) = parse_data_url(img) {
                            parts.push(json!({
                                "inlineData": {
                                    "mimeType": mime,
                                    "data": data,
                                }
                            }));
                        }
                    }
                    if parts.is_empty() {
                        parts.push(json!({ "text": "" }));
                    }
                    contents.push(json!({
                        "role": gemini_role,
                        "parts": parts,
                    }));
                }
            }
        }

        if contents.is_empty() {
            contents.push(json!({
                "role": "user",
                "parts": [{ "text": "Hello" }],
            }));
        }

        let mut body = json!({
            "contents": contents,
        });

        if !system_parts.is_empty() {
            body["systemInstruction"] = json!({
                "parts": system_parts,
            });
        }

        if !tools.is_empty() {
            let declarations: Vec<Value> = tools
                .iter()
                .map(|t| {
                    json!({
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.parameters,
                    })
                })
                .collect();
            body["tools"] = json!([{
                "functionDeclarations": declarations,
            }]);
        }

        let resp = send_with_retry(DEFAULT_MAX_HTTP_RETRIES, None, |_| {
            self.client
                .post(&endpoint)
                .header("x-goog-api-key", api_key.trim())
                .timeout(Duration::from_secs(GEMINI_COMPLETE_TIMEOUT_SECS))
                .json(&body)
        })
        .await
        .with_context(|| format!("failed to call Gemini endpoint {endpoint}"))?;

        let status = resp.status();
        let raw_text = read_response_text_capped(resp, MAX_JSON_RESPONSE_BYTES, "Gemini").await?;
        if !status.is_success() {
            return Err(anyhow!("Gemini API error ({status}): {raw_text}"));
        }

        let parsed: Value = serde_json::from_str(&raw_text)
            .context("failed to parse Gemini JSON response")?;

        let parts = parsed
            .pointer("/candidates/0/content/parts")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();

        let mut text_chunks: Vec<String> = Vec::new();
        let mut tool_calls: Vec<ToolCallRequest> = Vec::new();

        for part in parts {
            if let Some(txt) = part.get("text").and_then(|v| v.as_str()) {
                if !txt.is_empty() {
                    text_chunks.push(txt.to_string());
                }
            }
            if let Some(fc) = part.get("functionCall") {
                if let Some(name) = fc.get("name").and_then(|v| v.as_str()) {
                    let arguments = fc.get("args").cloned().unwrap_or_else(|| json!({}));
                    tool_calls.push(ToolCallRequest {
                        id: format!("call_{}", Uuid::new_v4().simple()),
                        name: name.to_string(),
                        arguments,
                    });
                }
            }
        }

        let content = if text_chunks.is_empty() {
            None
        } else {
            Some(text_chunks.join("\n"))
        };

        Ok(ProviderResponse {
            content,
            tool_calls,
            provider_name: self.name().to_string(),
            model,
        })
    }
}
