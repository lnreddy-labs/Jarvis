use crate::harness::{
    is_local_byok, resolve_byok_credentials, AgentHarness, HarnessAttachment, HarnessAuthStatus,
    HarnessEvent, HarnessTurnRequest,
};
#[cfg(test)]
use crate::providers::build_pooled_http_client;
use crate::providers::{
    read_response_text_capped, send_with_retry, ChatMessage, ModelProvider, ProviderMetadata,
    ProviderResponse, ToolSpec, DEFAULT_MAX_HTTP_RETRIES, MAX_JSON_RESPONSE_BYTES,
};
use crate::secrets::SecretStore;
use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use jarvis_core::config::{CopilotByokConfig, CopilotSidecarConfig};
use reqwest::Client;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::sync::mpsc;
use uuid::Uuid;

/// Provider registry entry for the GitHub Copilot SDK (BYOK or native).
/// Reuses the single shared `AgentHarness` worker instead of spawning a duplicate sidecar process.
pub struct CopilotSidecarProvider {
    cfg: Arc<RwLock<CopilotSidecarConfig>>,
    http: Client,
    harness: Arc<dyn AgentHarness>,
    cached_native_auth: Arc<RwLock<Option<HarnessAuthStatus>>>,
    secrets: Arc<SecretStore>,
}

impl CopilotSidecarProvider {
    #[cfg(test)]
    pub fn new(
        cfg: Arc<RwLock<CopilotSidecarConfig>>,
        harness: Arc<dyn AgentHarness>,
        cached_native_auth: Arc<RwLock<Option<HarnessAuthStatus>>>,
        secrets: Arc<SecretStore>,
    ) -> Self {
        Self::with_client(
            cfg,
            harness,
            cached_native_auth,
            secrets,
            build_pooled_http_client(),
        )
    }

    pub fn with_client(
        cfg: Arc<RwLock<CopilotSidecarConfig>>,
        harness: Arc<dyn AgentHarness>,
        cached_native_auth: Arc<RwLock<Option<HarnessAuthStatus>>>,
        secrets: Arc<SecretStore>,
        http: Client,
    ) -> Self {
        Self {
            cfg,
            http,
            harness,
            cached_native_auth,
            secrets,
        }
    }

    fn current_cfg(&self) -> CopilotSidecarConfig {
        self.cfg
            .read()
            .expect("copilot config rwlock poisoned")
            .clone()
    }

    pub fn has_real_github_token_in(secrets: &SecretStore) -> bool {
        secrets.get_non_placeholder("GITHUB_TOKEN").is_some()
    }

    fn has_real_github_token(&self) -> bool {
        Self::has_real_github_token_in(&self.secrets)
    }

    fn is_gemini_byok(byok: &CopilotByokConfig) -> bool {
        byok.base_url
            .to_ascii_lowercase()
            .contains("generativelanguage.googleapis.com")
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
        let cfg = self.current_cfg();
        let byok = cfg.active_byok().cloned();

        let (configured, status_note, default_label, fallback_models) = if let Some(ref byok) = byok
        {
            let (api_key, bearer_token) = resolve_byok_credentials(&self.secrets, byok);
            let is_local = is_local_byok(byok);
            let is_gemini = Self::is_gemini_byok(byok);
            let ready =
                cfg.mock_mode || is_local || api_key.is_some() || bearer_token.is_some();

            let label = if is_gemini {
                "Copilot SDK (Gemini BYOK)".to_string()
            } else {
                format!("Copilot SDK (BYOK · {})", byok.provider_type)
            };

            let note = if cfg.mock_mode {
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
                Some(format!("Configure {key_env} in Settings → Secrets for Copilot BYOK"))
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
                vec![cfg.model.clone()]
            };

            (ready, note, label, models)
        } else {
            let cached_auth = self
                .cached_native_auth
                .read()
                .ok()
                .and_then(|g| g.clone());
            let has_token = self.has_real_github_token();
            let (ready, note) = if cfg.mock_mode {
                (true, Some("Mock mode enabled".to_string()))
            } else if let Some(auth) = cached_auth {
                if auth.is_authenticated {
                    let who = match (auth.login.as_deref(), auth.auth_type.as_deref()) {
                        (Some(login), Some(kind)) => format!("Signed in as @{login} ({kind})"),
                        (Some(login), None) => format!("Signed in as @{login}"),
                        (None, Some(kind)) => format!("GitHub Copilot authenticated ({kind})"),
                        (None, None) => "GitHub Copilot authenticated".to_string(),
                    };
                    (true, Some(who))
                } else {
                    let msg = auth.status_message.unwrap_or_else(|| {
                        "Not signed in — run `copilot /login`, `gh auth login`, or set GITHUB_TOKEN"
                            .to_string()
                    });
                    (false, Some(msg))
                }
            } else if has_token {
                (true, Some("Using GITHUB_TOKEN".to_string()))
            } else {
                // Assume Copilot CLI logged-in user may be available so live discovery runs
                (
                    true,
                    Some("Using GitHub Copilot CLI login (or GITHUB_TOKEN)".to_string()),
                )
            };
            (
                ready,
                note,
                "GitHub Copilot".to_string(),
                vec![
                    "gpt-4.1".to_string(),
                    "claude-sonnet-4.5".to_string(),
                    "gpt-5".to_string(),
                    "claude-opus-4.5".to_string(),
                    "gpt-4o".to_string(),
                ],
            )
        };

        let label = cfg
            .label
            .clone()
            .filter(|s| {
                let trimmed = s.trim();
                if trimmed.is_empty() {
                    return false;
                }
                // Don't show a stale "BYOK" label when switched to Native GitHub Copilot mode
                if byok.is_none() && trimmed.to_ascii_lowercase().contains("byok") {
                    return false;
                }
                true
            })
            .unwrap_or(default_label);

        let mut models = if !cfg.available_models.is_empty() {
            cfg.available_models.clone()
        } else {
            fallback_models
        };
        if !cfg.model.trim().is_empty() && !models.contains(&cfg.model) {
            models.insert(0, cfg.model.clone());
        }

        ProviderMetadata {
            id: "copilot".to_string(),
            label,
            kind: if byok.is_some() {
                "copilot_byok".to_string()
            } else {
                "copilot".to_string()
            },
            default_model: cfg.model.clone(),
            available_models: models,
            configured,
            status_note,
        }
    }

    async fn fetch_models(&self) -> Result<Vec<String>> {
        let cfg = self.current_cfg();
        let Some(byok) = cfg.active_byok().cloned() else {
            // Native GitHub Copilot subscription mode: discover models directly from @microsoft/copilot-sdk
            if let Ok(auth) = self.harness.copilot_auth_status().await {
                if let Ok(mut guard) = self.cached_native_auth.write() {
                    *guard = Some(auth);
                }
            }
            let models = self.harness.list_native_models().await?;
            if models.is_empty() {
                return Err(anyhow!(
                    "no models returned by GitHub Copilot SDK — verify Copilot login or subscription"
                ));
            }
            return Ok(models);
        };

        if !byok.provider_type.eq_ignore_ascii_case("openai") {
            return Err(anyhow!(
                "live model discovery is only supported for OpenAI-compatible BYOK endpoints"
            ));
        }

        let (api_key, bearer_token) = resolve_byok_credentials(&self.secrets, &byok);
        let auth_token = bearer_token.or(api_key);
        if auth_token.is_none() && !is_local_byok(&byok) {
            return Err(anyhow!(
                "missing BYOK credentials for Copilot SDK model discovery"
            ));
        }

        let endpoint = format!("{}/models", byok.base_url.trim_end_matches('/'));
        let resp = send_with_retry(DEFAULT_MAX_HTTP_RETRIES, None, |_| {
            let mut req = self.http.get(&endpoint).timeout(Duration::from_secs(6));
            if let Some(ref token) = auth_token {
                req = req.bearer_auth(token);
            }
            req
        })
        .await
        .with_context(|| format!("failed to fetch Copilot BYOK models from {endpoint}"))?;

        let status = resp.status();
        let raw_text =
            read_response_text_capped(resp, MAX_JSON_RESPONSE_BYTES, "Copilot BYOK models").await?;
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
        let default_model = self.current_cfg().model;
        let model = model_override
            .filter(|m| !m.trim().is_empty())
            .unwrap_or(&default_model)
            .to_string();

        let mut system_parts = Vec::new();
        let mut prompt_parts = Vec::new();
        let mut attachments: Vec<HarnessAttachment> = Vec::new();
        for m in messages {
            if m.role == "system" {
                if !m.content.trim().is_empty() {
                    system_parts.push(m.content.trim().to_string());
                }
            } else {
                prompt_parts.push(format!("[{}]\n{}", m.role.to_ascii_uppercase(), m.content));
            }
            for img in &m.images {
                attachments.push(HarnessAttachment {
                    kind: "image".to_string(),
                    path: None,
                    display_name: None,
                    mime_type: None,
                    data_url: Some(img.clone()),
                });
            }
        }

        let session_id = format!("jarvis-oneshot-{}", Uuid::new_v4());
        let cleanup_guard =
            OneshotSessionCleanupGuard::new(Arc::clone(&self.harness), session_id.clone());
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let req_model = if model.trim().is_empty() {
            None
        } else {
            Some(model.clone())
        };
        let res = self
            .harness
            .send_turn(
                HarnessTurnRequest {
                    session_id: session_id.clone(),
                    thread_id: session_id.clone(),
                    run_id: Uuid::new_v4().to_string(),
                    model: req_model,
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
                    turn_context: None,
                    working_directory: None,
                    additional_directories: Vec::new(),
                    skill_directories: Vec::new(),
                    disabled_skills: Vec::new(),
                    permission_mode: "allow-all".to_string(),
                    agent_mode: "interactive".to_string(),
                    mcp_servers: HashMap::new(),
                    custom_tools: Vec::new(),
                    custom_agents: Vec::new(),
                    selected_agent: None,
                    timeout_ms: Some(120_000),
                    idle_timeout_ms: None,
                },
                event_tx,
            )
            .await;

        let mut committed_messages: Vec<String> = Vec::new();
        let mut streamed_deltas = String::new();
        while let Ok(ev) = event_rx.try_recv() {
            match ev {
                HarnessEvent::AssistantMessage { content, .. } => {
                    if !content.trim().is_empty() {
                        committed_messages.push(content);
                    }
                }
                HarnessEvent::Delta {
                    delta,
                    subagent_id: None,
                } => {
                    streamed_deltas.push_str(&delta);
                }
                _ => {}
            }
        }

        cleanup_guard.cleanup_now().await;
        let turn = res?;

        let content = if !turn.content.trim().is_empty() {
            turn.content
        } else if let Some(last) = committed_messages.into_iter().last() {
            last
        } else {
            streamed_deltas
        };

        Ok(ProviderResponse {
            content: if content.trim().is_empty() {
                None
            } else {
                Some(content)
            },
            tool_calls: Vec::new(),
            provider_name: self.name().to_string(),
            model,
        })
    }
}

/// Drop guard that ensures ephemeral `jarvis-oneshot-*` sidecar sessions are canceled
/// and deleted even when `CopilotSidecarProvider::complete` is cancelled mid-flight.
struct OneshotSessionCleanupGuard {
    harness: Arc<dyn AgentHarness>,
    session_id: String,
    cleaned_up: bool,
}

impl OneshotSessionCleanupGuard {
    fn new(harness: Arc<dyn AgentHarness>, session_id: String) -> Self {
        Self {
            harness,
            session_id,
            cleaned_up: false,
        }
    }

    async fn cleanup_now(mut self) {
        self.cleaned_up = true;
        let _ = self.harness.delete_session(&self.session_id).await;
    }
}

impl Drop for OneshotSessionCleanupGuard {
    fn drop(&mut self) {
        if self.cleaned_up {
            return;
        }
        let harness = Arc::clone(&self.harness);
        let session_id = self.session_id.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let _ = harness
                    .cancel_session(&session_id, Some("oneshot future dropped"))
                    .await;
                let _ = harness.delete_session(&session_id).await;
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Database;
    use crate::harness::HarnessTurnResult;
    use jarvis_core::{HarnessCapabilities, HarnessToolSummary};
    use std::sync::Mutex;

    struct CommittedEventHarness;

    #[async_trait]
    impl AgentHarness for CommittedEventHarness {
        fn name(&self) -> &str {
            "copilot"
        }
        fn capabilities(&self) -> HarnessCapabilities {
            HarnessCapabilities {
                filesystem: true,
                shell: true,
                mcp: true,
                subagents: true,
                streaming: true,
                approvals: true,
                clarifications: true,
                infinite_sessions: true,
            }
        }
        async fn list_builtin_tools(&self) -> Result<Vec<HarnessToolSummary>> {
            Ok(Vec::new())
        }
        async fn send_turn(
            &self,
            req: HarnessTurnRequest,
            event_tx: mpsc::UnboundedSender<HarnessEvent>,
        ) -> Result<HarnessTurnResult> {
            assert!(req.custom_agents.is_empty());
            assert!(req.selected_agent.is_none());
            // Mimic native Copilot SDK mode where assistant.message commits the text via event
            // and send_turn returns content="" with already_committed=true.
            let _ = event_tx.send(HarnessEvent::AssistantMessage {
                content: "---\nid: test-bot\nname: Test Bot\n---\n\n# Runbook\nCheck status."
                    .to_string(),
                reasoning_text: None,
            });
            Ok(HarnessTurnResult {
                session_id: req.session_id,
                content: String::new(),
                reasoning_text: None,
                already_committed: true,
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

    struct SlowTrackingHarness {
        deleted_sessions: Arc<Mutex<Vec<String>>>,
        notify_deleted: Arc<tokio::sync::Notify>,
    }

    #[async_trait]
    impl AgentHarness for SlowTrackingHarness {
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
            _req: HarnessTurnRequest,
            _event_tx: mpsc::UnboundedSender<HarnessEvent>,
        ) -> Result<HarnessTurnResult> {
            tokio::time::sleep(Duration::from_secs(30)).await;
            Err(anyhow!("should have been cancelled"))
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
        async fn delete_session(&self, session_id: &str) -> Result<()> {
            self.deleted_sessions
                .lock()
                .unwrap()
                .push(session_id.to_string());
            self.notify_deleted.notify_one();
            Ok(())
        }
    }

    #[tokio::test]
    async fn complete_recovers_assistant_message_when_already_committed() {
        let dir = std::env::temp_dir().join(format!("jarvis-copilot-oneshot-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
        let secrets = Arc::new(SecretStore::new_in_memory(db, true));
        let mut cfg = CopilotSidecarConfig::default();
        cfg.mode = Some("github".to_string());
        cfg.byok = None;

        let provider = CopilotSidecarProvider::new(
            Arc::new(RwLock::new(cfg)),
            Arc::new(CommittedEventHarness),
            Arc::new(RwLock::new(None)),
            secrets,
        );

        let resp = provider
            .complete(
                None,
                &[ChatMessage {
                    role: "user".to_string(),
                    content: "Generate test bot".to_string(),
                    images: Vec::new(),
                    tool_call_id: None,
                    name: None,
                }],
                &[],
            )
            .await
            .expect("complete should succeed in native copilot mode without BYOK");

        let body = resp.content.expect("content should be recovered from AssistantMessage event");
        assert!(body.contains("id: test-bot"));
        assert!(body.contains("# Runbook"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn complete_drop_guard_cleans_up_oneshot_session_on_cancellation() {
        let dir = std::env::temp_dir().join(format!("jarvis-copilot-drop-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
        let secrets = Arc::new(SecretStore::new_in_memory(db, true));
        let deleted_sessions = Arc::new(Mutex::new(Vec::new()));
        let notify_deleted = Arc::new(tokio::sync::Notify::new());

        let provider = CopilotSidecarProvider::new(
            Arc::new(RwLock::new(CopilotSidecarConfig::default())),
            Arc::new(SlowTrackingHarness {
                deleted_sessions: Arc::clone(&deleted_sessions),
                notify_deleted: Arc::clone(&notify_deleted),
            }),
            Arc::new(RwLock::new(None)),
            secrets,
        );

        let timed_out = tokio::time::timeout(
            Duration::from_millis(30),
            provider.complete(
                None,
                &[ChatMessage {
                    role: "user".to_string(),
                    content: "slow request".to_string(),
                    images: Vec::new(),
                    tool_call_id: None,
                    name: None,
                }],
                &[],
            ),
        )
        .await;
        assert!(timed_out.is_err(), "expected timeout cancellation");

        tokio::time::timeout(Duration::from_secs(2), notify_deleted.notified())
            .await
            .expect("drop guard should asynchronously delete jarvis-oneshot session");

        let deleted = deleted_sessions.lock().unwrap();
        assert_eq!(deleted.len(), 1);
        assert!(
            deleted[0].starts_with("jarvis-oneshot-"),
            "expected jarvis-oneshot-* session cleanup, got {}",
            deleted[0]
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
