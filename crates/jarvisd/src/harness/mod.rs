pub mod copilot;

use crate::secrets::SecretStore;
use anyhow::Result;
use async_trait::async_trait;
use jarvis_core::config::CopilotByokConfig;
use jarvis_core::{AccountQuotaResponse, HarnessCapabilities, HarnessToolSummary};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use tokio::sync::mpsc;

/// Returns `true` when the BYOK endpoint targets a loopback host (`localhost` / `127.0.0.1`)
/// where API credentials may legitimately be omitted.
pub fn is_local_byok(byok: &CopilotByokConfig) -> bool {
    byok.base_url.contains("localhost") || byok.base_url.contains("127.0.0.1")
}

/// Resolves `(api_key, bearer_token)` for a Copilot BYOK profile from `SecretStore`.
pub fn resolve_byok_credentials(
    secrets: &SecretStore,
    byok: &CopilotByokConfig,
) -> (Option<String>, Option<String>) {
    let api_key = if !byok.api_key_env.trim().is_empty() {
        secrets.get(byok.api_key_env.trim())
    } else {
        None
    };
    let bearer_token = byok
        .bearer_token_env
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .and_then(|name| secrets.get(name));
    (api_key, bearer_token)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HarnessAdvisoryJudge {
    pub status: Option<String>,
    pub recommendation: Option<String>,
    pub rationale: Option<String>,
}

#[cfg(test)]
impl HarnessAdvisoryJudge {
    pub fn is_approved(&self) -> bool {
        self.status
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case("completed"))
            && self
                .recommendation
                .as_deref()
                .is_some_and(|r| r.eq_ignore_ascii_case("approve"))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HarnessMcpServer {
    #[serde(rename = "type")]
    pub transport_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub headers: Option<HashMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env: Option<HashMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HarnessCustomToolSpec {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub description: String,
    pub parameters: Value,
    #[serde(default)]
    pub skip_permission: bool,
    #[serde(default)]
    pub idempotent: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HarnessCustomAgentConfig {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub prompt: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub mcp_servers: HashMap<String, HarnessMcpServer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default)]
    pub infer: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HarnessAttachment {
    /// "file" | "directory" | "image" | "pasted_text"
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_url: Option<String>,
}

#[derive(Debug, Clone)]
pub struct HarnessTurnRequest {
    pub session_id: String,
    pub thread_id: String,
    pub run_id: String,
    pub model: Option<String>,
    pub prompt: String,
    pub attachments: Vec<HarnessAttachment>,
    pub system_instruction: Option<String>,
    pub turn_context: Option<String>,
    pub working_directory: Option<String>,
    pub additional_directories: Vec<String>,
    pub skill_directories: Vec<String>,
    pub disabled_skills: Vec<String>,
    pub permission_mode: String,
    pub agent_mode: String,
    pub mcp_servers: HashMap<String, HarnessMcpServer>,
    pub custom_tools: Vec<HarnessCustomToolSpec>,
    pub custom_agents: Vec<HarnessCustomAgentConfig>,
    pub selected_agent: Option<String>,
    pub timeout_ms: Option<u64>,
    pub idle_timeout_ms: Option<u64>,
}

#[derive(Debug, Clone)]
pub enum HarnessEvent {
    Delta {
        delta: String,
        subagent_id: Option<String>,
    },
    ReasoningDelta {
        delta: String,
        is_snapshot: bool,
        subagent_id: Option<String>,
    },
    AssistantMessage {
        content: String,
        reasoning_text: Option<String>,
    },
    ToolStart {
        tool_call_id: String,
        tool_name: String,
        arguments: Value,
        subagent_id: Option<String>,
        parent_tool_call_id: Option<String>,
    },
    ToolComplete {
        tool_call_id: String,
        tool_name: String,
        success: bool,
        result_preview: String,
        error: Option<String>,
        subagent_id: Option<String>,
        parent_tool_call_id: Option<String>,
        spawned_subagent_id: Option<String>,
    },
    Subagent {
        event_type: String,
        agent_id: Option<String>,
        agent_name: Option<String>,
        summary: Option<String>,
        raw: Value,
    },
    SkillsLoaded {
        subagent_id: Option<String>,
        skills: Value,
        warnings: Vec<String>,
        errors: Vec<String>,
    },
    SkillInvoked {
        subagent_id: Option<String>,
        name: String,
        path: String,
        description: Option<String>,
        source: Option<String>,
        trigger: Option<String>,
        allowed_tools: Vec<String>,
        arguments: Option<String>,
    },
    PermissionRequest {
        approval_id: String,
        kind: String,
        tool_name: String,
        tool_args: Value,
        reason: String,
        outside_workspace: bool,
        advisory_judge: Option<HarnessAdvisoryJudge>,
    },
    UserInputRequest {
        clarification_id: String,
        question: String,
        choices: Vec<String>,
        allow_freeform: bool,
    },
    ToolInvoke {
        invocation_id: String,
        tool_name: String,
        arguments: Value,
    },
    Usage(HarnessUsageEvent),
    ContextUsage(HarnessContextUsageEvent),
}

#[derive(Debug, Clone)]
pub struct HarnessUsageEvent {
    pub subagent_id: Option<String>,
    pub model: String,
    pub is_byok: bool,
    pub interaction_type: Option<String>,
    pub initiator: Option<String>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub reasoning_tokens: u64,
    pub cost: Option<f64>,
    pub nano_aiu: Option<f64>,
    pub ai_credits_status: Option<String>,
    pub duration_ms: Option<u64>,
    pub api_call_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct HarnessContextUsageEvent {
    pub subagent_id: Option<String>,
    pub current_tokens: u64,
    pub token_limit: u64,
    pub messages_length: u64,
    pub system_tokens: Option<u64>,
    pub conversation_tokens: Option<u64>,
    pub tool_definitions_tokens: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HarnessToolExecution {
    #[serde(default)]
    pub tool_call_id: String,
    #[serde(default)]
    pub tool_name: String,
    #[serde(default)]
    pub arguments: Value,
    #[serde(default)]
    pub success: bool,
    #[serde(default)]
    pub result_preview: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct HarnessTurnResult {
    pub session_id: String,
    pub content: String,
    pub reasoning_text: Option<String>,
    pub already_committed: bool,
    pub tool_executions: Vec<HarnessToolExecution>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HarnessAuthStatus {
    pub is_authenticated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub login: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_message: Option<String>,
}

/// Pluggable agent execution harness (Copilot SDK now; AGY or other runtimes later).
#[async_trait]
pub trait AgentHarness: Send + Sync {
    fn name(&self) -> &str;

    fn capabilities(&self) -> HarnessCapabilities;

    async fn list_builtin_tools(&self) -> Result<Vec<HarnessToolSummary>>;

    async fn send_turn(
        &self,
        req: HarnessTurnRequest,
        event_tx: mpsc::UnboundedSender<HarnessEvent>,
    ) -> Result<HarnessTurnResult>;

    /// Sends a turn with an optional distributed-tracing `correlation_id` forwarded to the sidecar.
    /// Defaults to delegating to `send_turn` for harnesses/mocks that do not propagate trace headers.
    async fn send_turn_with_correlation(
        &self,
        req: HarnessTurnRequest,
        event_tx: mpsc::UnboundedSender<HarnessEvent>,
        _correlation_id: Option<&str>,
    ) -> Result<HarnessTurnResult> {
        self.send_turn(req, event_tx).await
    }

    async fn respond_permission(
        &self,
        approval_id: &str,
        approved: bool,
        scope: &str,
        note: Option<String>,
    ) -> Result<()>;

    async fn configure_session(
        &self,
        session_id: &str,
        permission_mode: Option<&str>,
        agent_mode: Option<&str>,
    ) -> Result<()>;

    async fn respond_user_input(
        &self,
        clarification_id: &str,
        answer: String,
        was_freeform: bool,
        dismissed: bool,
    ) -> Result<()>;

    async fn respond_tool_invocation(
        &self,
        invocation_id: &str,
        ok: bool,
        result_text: String,
        error: Option<String>,
    ) -> Result<()>;

    async fn cancel_session(&self, session_id: &str, request_id: Option<&str>) -> Result<()>;

    async fn delete_session(&self, session_id: &str) -> Result<()>;

    /// Gracefully shuts down any underlying sidecar process or transport resources.
    async fn shutdown(&self) {}

    async fn copilot_auth_status(&self) -> Result<HarnessAuthStatus> {
        Ok(HarnessAuthStatus {
            is_authenticated: false,
            auth_type: None,
            host: None,
            login: None,
            status_message: Some("Native auth check is not supported by this harness".to_string()),
        })
    }

    async fn list_native_models(&self) -> Result<Vec<String>> {
        Ok(Vec::new())
    }

    async fn copilot_quota(&self) -> Result<AccountQuotaResponse> {
        Ok(AccountQuotaResponse {
            available: false,
            mode: "unavailable".to_string(),
            note: Some("Account quota is not supported by this harness".to_string()),
            snapshots: Vec::new(),
            fetched_at: chrono::Utc::now(),
        })
    }

    async fn list_session_skills(&self, _session_id: Option<&str>) -> Result<Value> {
        Ok(serde_json::json!({ "session_id": _session_id, "skills": [] }))
    }

    async fn reload_skills(&self, _session_id: Option<&str>) -> Result<Value> {
        Ok(serde_json::json!({
            "reloaded_sessions": [],
            "warnings": [],
            "errors": []
        }))
    }

    async fn toggle_skill(
        &self,
        name: &str,
        enabled: bool,
        _session_id: Option<&str>,
    ) -> Result<Value> {
        Ok(serde_json::json!({
            "name": name,
            "enabled": enabled,
            "updated_sessions": [],
            "errors": []
        }))
    }
}
