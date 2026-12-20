use crate::harness::{AgentHarness, HarnessTurnRequest};
use crate::providers::{
    ChatMessage, ModelProvider, ProviderMetadata, ProviderResponse, ToolSpec,
};
use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use jarvis_core::config::{CopilotByokConfig, CopilotSidecarConfig};
use reqwest::Client;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use uuid::Uuid;

/// Provider registry entry for the GitHub Copilot SDK (BYOK or native).
/// Reuses the single shared `AgentHarness` worker instead of spawning a duplicate sidecar process.
pub struct CopilotSidecarProvider {
    cfg: CopilotSidecarConfig,
    http: Client,
    harness: Arc<dyn AgentHarness>,
}

impl CopilotSidecarProvider {
    pub fn new(cfg: CopilotSidecarConfig, harness: Arc<dyn AgentHarness>) -> Self {
        let http = Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .expect("failed to build reqwest client");
        Self { cfg, http, harness }
    }

    fn is_local_byok(byok: &CopilotByokConfig) -> bool {
        byok.base_url.contains("localhost") || byok.base_url.contains("127.0.0.1")
    }

    fn is_gemini_byok(byok: &CopilotByokConfig) -> bool {
        byok.base_url
            .to_ascii_lowercase()
            .contains("generativelanguage.googleapis.com")
    }

    fn resolve_byok_credentials(byok: &CopilotByokConfig) -> (Option<String>, Option<String>) {
        let api_key = if !byok.api_key_env.trim().is_empty() {
            std::env::var(byok.api_key_env.trim())
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        } else {
            None
        };
        let bearer_token = byok
            .bearer_token_env
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .and_then(|name| std::env::var(name).ok())
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());
        (api_key, bearer_token)
    }
}

const BYOK_EXCLUDED_SUBSTRINGS: &[&str] = &[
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
    "whisper",
    "dall-e",
    "moderation",
    "davinci",
    "babbage",
    "-001",
    "-002",
    "bisect",
    "vision",
    "-image",
    "-live",
    "transcribe",
    "native-audio",
    "computer-use",
    "deep-research",
    "genie-",
    "antigravity",
    "decision-",
    "nano-banana",
    "omni-",
    "customtools",
    "-latest",
];

fn is_excluded_byok_model(id: &str) -> bool {
    let lower = id.to_ascii_lowercase();
    BYOK_EXCLUDED_SUBSTRINGS
        .iter()
        .any(|needle| lower.contains(needle))
}

fn byok_model_sort_key(id: &str) -> (u8, u8, u8, String) {
    let lower = id.to_ascii_lowercase();
    let gen_rank: u8 = if lower.starts_with("gemini-4") {
        0
    } else if lower.starts_with("gemini-3") {
        1
    } else if lower.starts_with("gemini-2.5") {
        2
    } else if lower.starts_with("gpt-5") || lower.starts_with("gpt-4.1") {
        3
    } else {
        4
    };

    let is_unstable: u8 = if lower.contains("preview") || lower.contains("exp") {
        1
    } else {
        0
    };

    let sub_rank: u8 = if lower.starts_with("gemini-4") {
        if lower.contains("hydrogen") {
            0
        } else if lower.contains("neon") {
            1
        } else if lower.contains("carbon") {
            2
        } else if lower.contains("argon") {
            3
        } else {
            4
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
impl ModelProvider for CopilotSidecarProvider {
    fn name(&self) -> &str {
        "copilot"
    }

    fn metadata(&self) -> ProviderMetadata {
        let byok = self
            .cfg
            .byok
            .as_ref()
            .filter(|b| !b.base_url.trim().is_empty());

        let (configured, status_note, default_label, fallback_models) = if let Some(byok) = byok {
            let (api_key, bearer_token) = Self::resolve_byok_credentials(byok);
            let is_local = Self::is_local_byok(byok);
            let is_gemini = Self::is_gemini_byok(byok);
            let ready =
                self.cfg.mock_mode || is_local || api_key.is_some() || bearer_token.is_some();

            let label = if is_gemini {
                "Copilot SDK (Gemini BYOK)".to_string()
            } else {
                format!("Copilot SDK (BYOK · {})", byok.provider_type)
            };

            let note = if self.cfg.mock_mode {
                Some("Mock mode enabled (BYOK)".to_string())
            } else if ready {
                Some(format!(
                    "BYOK · {} ({})",
                    byok.provider_type,
                    if is_gemini {
                        "Gemini OpenAI-compat"
                    } else {
                        byok.base_url.trim()
                    }
                ))
            } else {
                let key_env = byok
                    .bearer_token_env
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(if byok.api_key_env.trim().is_empty() {
                        "GEMINI_API_KEY"
                    } else {
                        byok.api_key_env.trim()
                    });
                Some(format!("Set {key_env} in .env for Copilot BYOK"))
            };

            let models = if is_gemini {
                vec![
                    "gemini-4-hydrogen".to_string(),
                    "gemini-4-neon".to_string(),
                    "gemini-4-carbon".to_string(),
                    "gemini-4-argon".to_string(),
                    "gemini-3.8-flash".to_string(),
                    "gemini-3.5-flash".to_string(),
                    "gemini-3.5-flash-lite".to_string(),
                    "gemini-3.1-pro-preview".to_string(),
                ]
            } else {
                vec![self.cfg.model.clone()]
            };

            (ready, note, label, models)
        } else {
            let ready = self.cfg.mock_mode
                || std::env::var("GITHUB_TOKEN")
                    .map(|v| !v.trim().is_empty() && v.trim() != "ghp_your_token_here")
                    .unwrap_or(false);
            let note = if self.cfg.mock_mode {
                Some("Mock mode enabled".to_string())
            } else if ready {
                None
            } else {
                Some(
                    "Optional: configure [providers.copilot.byok], GitHub Copilot CLI login, or GITHUB_TOKEN"
                        .to_string(),
                )
            };
            (
                ready,
                note,
                "GitHub Copilot SDK".to_string(),
                vec![
                    "gpt-4.1".to_string(),
                    "gpt-4o".to_string(),
                    "claude-sonnet-4".to_string(),
                ],
            )
        };

        let label = self
            .cfg
            .label
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(default_label);

        let mut models = if !self.cfg.available_models.is_empty() {
            self.cfg.available_models.clone()
        } else {
            fallback_models
        };
        if !models.contains(&self.cfg.model) {
            models.insert(0, self.cfg.model.clone());
        }

        ProviderMetadata {
            id: "copilot".to_string(),
            label,
            kind: if byok.is_some() {
                "copilot_byok".to_string()
            } else {
                "copilot".to_string()
            },
            default_model: self.cfg.model.clone(),
            available_models: models,
            configured,
            status_note,
        }
    }

    async fn fetch_models(&self) -> Result<Vec<String>> {
        let Some(byok) = self
            .cfg
            .byok
            .as_ref()
            .filter(|b| !b.base_url.trim().is_empty())
        else {
            return Err(anyhow!(
                "live model discovery requires [providers.copilot.byok] OpenAI-compatible endpoint"
            ));
        };

        if !byok.provider_type.eq_ignore_ascii_case("openai") {
            return Err(anyhow!(
                "live model discovery is only supported for OpenAI-compatible BYOK endpoints"
            ));
        }

        let (api_key, bearer_token) = Self::resolve_byok_credentials(byok);
        let auth_token = bearer_token.or(api_key);
        if auth_token.is_none() && !Self::is_local_byok(byok) {
            return Err(anyhow!(
                "missing BYOK credentials for Copilot SDK model discovery"
            ));
        }

        let endpoint = format!("{}/models", byok.base_url.trim_end_matches('/'));
        let mut req = self.http.get(&endpoint).timeout(Duration::from_secs(6));
        if let Some(token) = auth_token {
            req = req.bearer_auth(token);
        }

        let resp = req
            .send()
            .await
            .with_context(|| format!("failed to fetch Copilot BYOK models from {endpoint}"))?;

        let status = resp.status();
        let raw_text = resp.text().await?;
        if !status.is_success() {
            return Err(anyhow!(
                "Copilot BYOK models API error ({status}): {raw_text}"
            ));
        }

        let parsed: Value = serde_json::from_str(&raw_text)
            .context("failed to parse Copilot BYOK models JSON response")?;

        let items = parsed
            .get("data")
            .and_then(|v| v.as_array())
            .ok_or_else(|| anyhow!("missing `data` array in Copilot BYOK models response"))?;

        let mut seen = HashSet::new();
        let mut models = Vec::new();

        for item in items {
            let Some(raw_id) = item.get("id").and_then(|v| v.as_str()) else {
                continue;
            };
            // Gemini's OpenAI-compatible /models endpoint prefixes IDs with "models/"
            let id = raw_id.strip_prefix("models/").unwrap_or(raw_id).trim();
            if id.is_empty() || is_excluded_byok_model(id) {
                continue;
            }
            if seen.insert(id.to_ascii_lowercase()) {
                models.push(id.to_string());
            }
        }

        if models.is_empty() {
            return Err(anyhow!(
                "no usable chat models returned from Copilot BYOK endpoint ({endpoint})"
            ));
        }

        models.sort_by_key(|id| byok_model_sort_key(id));
        models.truncate(40);
        Ok(models)
    }

    async fn complete(
        &self,
        model_override: Option<&str>,
        messages: &[ChatMessage],
        _tools: &[ToolSpec],
    ) -> Result<ProviderResponse> {
        let model = model_override
            .filter(|m| !m.trim().is_empty())
            .unwrap_or(&self.cfg.model)
            .to_string();

        let mut system_parts = Vec::new();
        let mut prompt_parts = Vec::new();
        let mut attachments = Vec::new();
        for m in messages {
            if m.role == "system" {
                if !m.content.trim().is_empty() {
                    system_parts.push(m.content.trim().to_string());
                }
            } else {
                prompt_parts.push(format!("[{}]\n{}", m.role.to_ascii_uppercase(), m.content));
            }
            attachments.extend(m.images.iter().cloned());
        }

        let session_id = format!("jarvis-oneshot-{}", Uuid::new_v4());
        let (event_tx, _event_rx) = mpsc::unbounded_channel();
        let res = self
            .harness
            .send_turn(
                HarnessTurnRequest {
                    session_id: session_id.clone(),
                    thread_id: session_id.clone(),
                    run_id: Uuid::new_v4().to_string(),
                    model: Some(model.clone()),
                    prompt: if prompt_parts.is_empty() {
                        "Follow your system instructions.".to_string()
                    } else {
                        prompt_parts.join("\n\n")
                    },
                    attachments,
                    system_instruction: if system_parts.is_empty() {
                        None
                    } else {
                        Some(system_parts.join("\n\n"))
                    },
                    working_directory: None,
                    additional_directories: Vec::new(),
                    permission_mode: "allow-all".to_string(),
                    agent_mode: "interactive".to_string(),
                    mcp_servers: HashMap::new(),
                    custom_tools: Vec::new(),
                    timeout_ms: Some(120_000),
                },
                event_tx,
            )
            .await;

        let _ = self.harness.delete_session(&session_id).await;
        let turn = res?;

        Ok(ProviderResponse {
            content: if turn.content.is_empty() {
                None
            } else {
                Some(turn.content)
            },
            tool_calls: Vec::new(),
            provider_name: self.name().to_string(),
            model,
        })
    }
}
