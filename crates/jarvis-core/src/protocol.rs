use crate::agent::TriggerSpec;
use crate::missions::{MissionDeliverable, MissionRecord, MissionUsageBreakdown};
use crate::policy::{ActionCategory, AutonomyTier, RiskLevel};
use crate::workforce::{ArchetypeId, MemoryScopeConfig, SpecialistBudgetDefaults};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthResponse {
    pub status: String,
    pub version: String,
    pub default_provider: String,
    pub loaded_agents: usize,
    pub pending_approvals: usize,
    pub uptime_secs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentSummary {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub enabled: bool,
    pub provider: String,
    pub triggers: Vec<TriggerSpec>,
    pub tools: Vec<String>,
    pub mcp_servers: Vec<String>,
    #[serde(default)]
    pub archived: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<String>,
    #[serde(default)]
    pub is_one_time: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archetype: Option<ArchetypeId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub autonomy_tier: Option<AutonomyTier>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_budget: Option<SpecialistBudgetDefaults>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_scope: Option<MemoryScopeConfig>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default)]
    pub draft: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_dry_run_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_dry_run_passed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub active_mission_count: usize,
}

fn default_harness() -> String {
    "copilot".to_string()
}

fn default_permission_mode() -> String {
    "manual".to_string()
}

fn default_agent_mode() -> String {
    "interactive".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThreadRecord {
    pub id: String,
    pub agent_id: String,
    pub title: String,
    pub status: String,
    #[serde(default = "default_harness")]
    pub harness: String,
    #[serde(default)]
    pub harness_session_id: Option<String>,
    #[serde(default)]
    pub working_directory: Option<String>,
    #[serde(default = "default_permission_mode")]
    pub permission_mode: String,
    #[serde(default = "default_agent_mode")]
    pub agent_mode: String,
    #[serde(default)]
    pub enabled_mcp_servers: Vec<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mission_id: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AttachmentRecord {
    #[serde(default)]
    pub id: String,
    /// "image" | "file" | "directory" | "pasted_text"
    #[serde(default)]
    pub kind: String,
    #[serde(default, alias = "label")]
    pub name: String,
    #[serde(default)]
    pub mime_type: String,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MessageRecord {
    pub id: String,
    pub thread_id: String,
    pub role: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_text: Option<String>,
    pub tool_name: Option<String>,
    pub tool_args: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<AttachmentRecord>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalStatus {
    Pending,
    Approved,
    Rejected,
    Expired,
}

impl ApprovalStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Rejected => "rejected",
            Self::Expired => "expired",
        }
    }

    pub fn from_db(s: &str) -> Self {
        match s {
            "approved" => Self::Approved,
            "rejected" => Self::Rejected,
            "expired" => Self::Expired,
            _ => Self::Pending,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalRecord {
    pub id: String,
    pub run_id: String,
    pub thread_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mission_id: Option<String>,
    pub agent_id: String,
    pub tool_name: String,
    pub tool_args: Value,
    pub reason: String,
    pub status: ApprovalStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk: Option<RiskLevel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<ActionCategory>,
    pub decision_note: Option<String>,
    pub created_at: DateTime<Utc>,
    pub decided_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Running,
    WaitingApproval,
    WaitingInput,
    WaitingAuth,
    Interrupted,
    Completed,
    Failed,
    Canceled,
}

impl RunStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::WaitingApproval => "waiting_approval",
            Self::WaitingInput => "waiting_input",
            Self::WaitingAuth => "waiting_auth",
            Self::Interrupted => "interrupted",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Canceled => "canceled",
        }
    }

    pub fn from_db(s: &str) -> Self {
        match s {
            "waiting_approval" => Self::WaitingApproval,
            "waiting_input" => Self::WaitingInput,
            "waiting_auth" => Self::WaitingAuth,
            "interrupted" => Self::Interrupted,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "canceled" => Self::Canceled,
            _ => Self::Running,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunRecord {
    pub id: String,
    pub agent_id: String,
    pub thread_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mission_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mission_step_id: Option<String>,
    pub correlation_id: String,
    pub trigger_source: String,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default)]
    pub hop_count: u8,
    pub status: RunStatus,
    pub steps_taken: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<UsageSummary>,
    pub error: Option<String>,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ContextUsageSnapshot {
    pub current_tokens: u64,
    pub token_limit: u64,
    #[serde(default)]
    pub messages_length: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_definitions_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ModelUsageBreakdown {
    pub model: String,
    #[serde(default)]
    pub is_byok: bool,
    pub calls: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub reasoning_tokens: u64,
    pub total_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub premium_requests: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai_credits: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UsageSummary {
    pub calls: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub reasoning_tokens: u64,
    pub total_tokens: u64,
    #[serde(default)]
    pub subagent_tokens: u64,
    #[serde(default)]
    pub subagent_calls: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub premium_requests: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai_credits: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai_credits_status: Option<String>,
    #[serde(default)]
    pub has_byok: bool,
    #[serde(default)]
    pub has_copilot: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub by_model: Vec<ModelUsageBreakdown>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThreadUsageResponse {
    pub thread_id: String,
    pub summary: UsageSummary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<ContextUsageSnapshot>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountQuotaSnapshotRecord {
    pub key: String,
    pub label: String,
    pub is_unlimited: bool,
    pub entitlement_requests: f64,
    pub used_requests: f64,
    pub remaining_percentage: f64,
    pub overage: f64,
    pub overage_allowed: bool,
    pub usage_allowed_when_exhausted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_date: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountQuotaResponse {
    pub available: bool,
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default)]
    pub snapshots: Vec<AccountQuotaSnapshotRecord>,
    pub fetched_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AgentUsageBreakdown {
    pub agent_id: String,
    pub agent_name: String,
    pub runs: u64,
    pub calls: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub reasoning_tokens: u64,
    pub total_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub premium_requests: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai_credits: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DailyUsageBucket {
    pub date: String,
    pub calls: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub total_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub premium_requests: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai_credits: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThreadUsageRankItem {
    pub thread_id: String,
    pub title: String,
    pub agent_id: String,
    pub agent_name: String,
    pub calls: u64,
    pub total_tokens: u64,
    pub cache_read_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub premium_requests: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai_credits: Option<f64>,
    pub last_used_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GlobalUsageResponse {
    pub range: String,
    pub summary: UsageSummary,
    pub runs: u64,
    pub active_threads: u64,
    #[serde(default)]
    pub by_agent: Vec<AgentUsageBreakdown>,
    #[serde(default)]
    pub by_day: Vec<DailyUsageBucket>,
    #[serde(default)]
    pub top_threads: Vec<ThreadUsageRankItem>,
    #[serde(default)]
    pub by_mission: Vec<MissionUsageBreakdown>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClarificationRecord {
    pub id: String,
    pub run_id: String,
    pub thread_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mission_id: Option<String>,
    pub parent_thread_id: Option<String>,
    pub parent_run_id: Option<String>,
    pub correlation_id: String,
    pub agent_id: String,
    pub agent_name: String,
    pub question: String,
    pub context: Option<String>,
    pub options: Vec<String>,
    pub remember_key: Option<String>,
    pub status: String, // "pending" | "answered" | "dismissed"
    pub answer: Option<String>,
    pub remembered: bool,
    pub created_at: DateTime<Utc>,
    pub answered_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TriggerAgentRequest {
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default)]
    pub fresh_thread: Option<bool>,
    #[serde(default)]
    pub attachments: Vec<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateMessageRequest {
    pub content: String,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default)]
    pub attachments: Vec<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_agent_id: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateThreadRequest {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub working_directory: Option<String>,
    #[serde(default)]
    pub permission_mode: Option<String>,
    #[serde(default)]
    pub agent_mode: Option<String>,
    #[serde(default)]
    pub enabled_mcp_servers: Option<Vec<String>>,
    #[serde(default)]
    pub model: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ApprovalGrantRule {
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub ttl_hours: Option<u64>,
    #[serde(default)]
    pub resource_pattern: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalDecisionRequest {
    pub approved: bool,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub grant_rule: Option<ApprovalGrantRule>,
}

impl ApprovalDecisionRequest {
    pub fn resolved_scope(&self) -> &'static str {
        let candidate = self
            .scope
            .as_deref()
            .or_else(|| self.grant_rule.as_ref().and_then(|r| r.scope.as_deref()))
            .map(str::trim)
            .unwrap_or("once");
        if candidate.eq_ignore_ascii_case("session")
            || candidate.eq_ignore_ascii_case("agent_tool")
            || candidate.eq_ignore_ascii_case("approve-for-session")
        {
            "session"
        } else {
            "once"
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HarnessCapabilities {
    pub filesystem: bool,
    pub shell: bool,
    pub mcp: bool,
    pub subagents: bool,
    pub streaming: bool,
    pub approvals: bool,
    pub clarifications: bool,
    pub infinite_sessions: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HarnessToolSummary {
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HarnessStatusResponse {
    pub active_harness: String,
    pub capabilities: HarnessCapabilities,
    pub builtin_tools: Vec<HarnessToolSummary>,
    pub default_working_directory: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentToolCallRecord {
    pub tool_call_id: String,
    pub tool_name: String,
    #[serde(default)]
    pub arguments: Value,
    pub status: String,
    #[serde(default)]
    pub result_preview: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    pub started_at: DateTime<Utc>,
    #[serde(default)]
    pub finished_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentRunRecord {
    pub id: String,
    pub subagent_id: String,
    pub run_id: String,
    pub thread_id: String,
    #[serde(default)]
    pub parent_subagent_id: Option<String>,
    #[serde(default)]
    pub tool_call_id: Option<String>,
    pub name: String,
    pub display_name: String,
    #[serde(default)]
    pub agent_type: Option<String>,
    #[serde(default)]
    pub execution_mode: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub prompt: Option<String>,
    pub status: String,
    #[serde(default)]
    pub tool_calls: Vec<SubagentToolCallRecord>,
    #[serde(default)]
    pub output_text: Option<String>,
    #[serde(default)]
    pub reasoning_text: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub total_tool_calls: usize,
    #[serde(default)]
    pub total_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<UsageSummary>,
    #[serde(default)]
    pub duration_ms: Option<u64>,
    pub started_at: DateTime<Utc>,
    #[serde(default)]
    pub finished_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutomationRunSummary {
    pub id: String,
    pub thread_id: String,
    pub trigger_source: String,
    pub status: RunStatus,
    pub steps_taken: usize,
    pub error: Option<String>,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    pub duration_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutomationRecord {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub enabled: bool,
    pub instructions: String,
    pub triggers: Vec<TriggerSpec>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub working_directory: Option<String>,
    pub permission_mode: String,
    pub agent_mode: String,
    pub fresh_thread_per_run: bool,
    pub max_steps: usize,
    pub mcp_servers: Vec<String>,
    pub tools: Vec<String>,
    pub next_run_at: Option<DateTime<Utc>>,
    pub last_run: Option<AutomationRunSummary>,
    pub recent_runs: Vec<AutomationRunSummary>,
    pub total_runs: usize,
    pub failed_runs: usize,
    pub active_run_id: Option<String>,
    #[serde(default)]
    pub archived: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<String>,
    #[serde(default)]
    pub is_one_time: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archetype: Option<ArchetypeId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub autonomy_tier: Option<AutonomyTier>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_budget: Option<SpecialistBudgetDefaults>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_scope: Option<MemoryScopeConfig>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default)]
    pub draft: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_dry_run_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_dry_run_passed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub active_mission_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpsertAutomationRequest {
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_automation_enabled")]
    pub enabled: bool,
    pub instructions: String,
    #[serde(default)]
    pub triggers: Vec<TriggerSpec>,
    #[serde(default)]
    pub working_directory: Option<String>,
    #[serde(default)]
    pub permission_mode: Option<String>,
    #[serde(default)]
    pub agent_mode: Option<String>,
    #[serde(default)]
    pub fresh_thread_per_run: Option<bool>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub mcp_servers: Vec<String>,
    #[serde(default)]
    pub max_steps: Option<usize>,
    /// Optional explicit archive flag. When omitted, an archived automation that is
    /// re-enabled with a new future `once` trigger is automatically un-archived.
    #[serde(default)]
    pub archived: Option<bool>,
}

fn default_automation_enabled() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToggleAutomationRequest {
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArchiveAutomationRequest {
    pub archived: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalThreadRecord {
    pub id: String,
    pub source: String,
    pub external_id: String,
    pub thread_id: String,
    pub run_id: Option<String>,
    pub agent_id: String,
    pub title: Option<String>,
    #[serde(default)]
    pub metadata: Value,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InboxEventRequest {
    /// Stable external conversation/entity identifier (e.g. "PROJ-123", "org/repo#42", Teams thread ID).
    #[serde(default)]
    pub external_id: Option<String>,
    /// Optional event type (e.g. "issue_assigned", "pr_commented", "reply", "approval_decision").
    #[serde(default)]
    pub event_type: Option<String>,
    /// Optional explicit bus topic override (defaults to `inbox.<source>.<event_type>`).
    #[serde(default)]
    pub topic: Option<String>,
    /// Optional target agent ID when starting a new thread; falls back to source defaults or "jarvis".
    #[serde(default)]
    pub agent_id: Option<String>,
    /// Optional thread title when creating a new thread.
    #[serde(default)]
    pub title: Option<String>,
    /// Optional human or system sender display name.
    #[serde(default)]
    pub sender: Option<String>,
    /// Main event or human reply body.
    #[serde(default)]
    pub message: String,
    /// Optional approval ID + decision to resolve a paused approval directly from an external channel.
    #[serde(default)]
    pub approval_id: Option<String>,
    #[serde(default)]
    pub approval_decision: Option<bool>,
    /// Optional clarification ID to answer a paused clarification directly from an external channel.
    #[serde(default)]
    pub clarification_id: Option<String>,
    #[serde(default)]
    pub metadata: Value,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mission_id: Option<String>,
    #[serde(default)]
    pub create_mission: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InboxEventResponse {
    pub accepted: bool,
    pub action: String,
    pub topic: String,
    pub correlation_id: String,
    pub thread_id: Option<String>,
    pub run_id: Option<String>,
    pub agent_id: Option<String>,
    pub external_thread: Option<ExternalThreadRecord>,
    #[serde(default)]
    pub deduplicated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mission_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunAuditBundle {
    pub exported_at: DateTime<Utc>,
    pub run: RunRecord,
    pub thread: Option<ThreadRecord>,
    pub messages: Vec<MessageRecord>,
    pub approvals: Vec<ApprovalRecord>,
    pub clarifications: Vec<ClarificationRecord>,
    pub events: Vec<crate::events::BusEvent>,
    pub subagents: Vec<SubagentRunRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwarmWorkerRecord {
    pub id: String,
    pub swarm_id: String,
    pub roster_name: String,
    pub agent_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archetype: Option<ArchetypeId>,
    pub role: String,
    #[serde(default)]
    pub model: Option<String>,
    /// "inherit" | "worktree"
    pub workspace_mode: String,
    #[serde(default)]
    pub worktree_path: Option<String>,
    #[serde(default)]
    pub base_commit_sha: Option<String>,
    /// "waiting" | "working" | "blocked" | "done" | "error" | "stopped"
    pub status: String,
    pub thread_id: String,
    #[serde(default)]
    pub active_run_id: Option<String>,
    #[serde(default)]
    pub last_seen_seq: i64,
    #[serde(default)]
    pub last_summary: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwarmMessageRecord {
    pub id: String,
    pub swarm_id: String,
    pub seq: i64,
    pub sender: String,
    #[serde(default)]
    pub mentions: Vec<String>,
    pub content: String,
    /// "brief" | "update" | "done" | "review" | "user_steer"
    pub kind: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwarmRecord {
    pub id: String,
    pub title: String,
    pub goal: String,
    /// "active" | "paused" | "completed" | "failed"
    pub status: String,
    #[serde(default)]
    pub coordinator_thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mission_id: Option<String>,
    #[serde(default)]
    pub working_directory: Option<String>,
    #[serde(default)]
    pub workers: Vec<SwarmWorkerRecord>,
    #[serde(default)]
    pub message_count: usize,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwarmDetailResponse {
    pub swarm: SwarmRecord,
    #[serde(default)]
    pub messages: Vec<SwarmMessageRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddSwarmWorkerRequest {
    pub roster_name: String,
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archetype: Option<ArchetypeId>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub workspace_mode: Option<String>,
    #[serde(default)]
    pub brief: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateSwarmRequest {
    #[serde(default)]
    pub title: Option<String>,
    pub goal: String,
    #[serde(default)]
    pub working_directory: Option<String>,
    #[serde(default)]
    pub coordinator_thread_id: Option<String>,
    #[serde(default)]
    pub workers: Vec<AddSwarmWorkerRequest>,
    #[serde(default)]
    pub auto_start_coordinator: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PostSwarmMessageRequest {
    #[serde(default)]
    pub sender: Option<String>,
    pub content: String,
    #[serde(default)]
    pub kind: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateSwarmStatusRequest {
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwarmWorktreeDiffResponse {
    pub swarm_id: String,
    pub worker_id: String,
    pub roster_name: String,
    pub worktree_path: String,
    #[serde(default)]
    pub changed_files: Vec<String>,
    pub stat: String,
    pub diff: String,
    pub has_changes: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MergeSwarmWorktreeRequest {
    #[serde(default)]
    pub commit_message: Option<String>,
    #[serde(default)]
    pub cleanup_worktree: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MergeSwarmWorktreeResponse {
    pub merged: bool,
    #[serde(default)]
    pub commit_sha: Option<String>,
    pub summary: String,
    #[serde(default)]
    pub conflicts: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateSwarmWorkerModelRequest {
    pub model: String,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub resume: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StopSwarmRequest {
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RetrySwarmWorkerRequest {
    #[serde(default)]
    pub instruction: Option<String>,
}

// ---------------------------------------------------------------------------
// Today Command Center (Pillar 3)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TodayAutomationRunItem {
    pub run_id: String,
    pub agent_id: String,
    pub agent_name: String,
    pub thread_id: String,
    pub status: String,
    pub summary: String,
    pub started_at: DateTime<Utc>,
    #[serde(default)]
    pub finished_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TodayUpcomingItem {
    pub agent_id: String,
    pub agent_name: String,
    pub description: String,
    #[serde(default)]
    pub next_run_at: Option<DateTime<Utc>>,
    pub schedule_label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TodayWikiPulseItem {
    pub path: String,
    pub title: String,
    pub category: String,
    pub summary: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TodayBriefingDigest {
    pub available: bool,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub generated_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub content: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TodayBriefingResponse {
    pub generated_at: DateTime<Utc>,
    #[serde(default)]
    pub pending_approvals: Vec<ApprovalRecord>,
    #[serde(default)]
    pub pending_clarifications: Vec<ClarificationRecord>,
    #[serde(default)]
    pub recent_runs: Vec<TodayAutomationRunItem>,
    #[serde(default)]
    pub upcoming_automations: Vec<TodayUpcomingItem>,
    #[serde(default)]
    pub active_swarms: Vec<SwarmRecord>,
    #[serde(default)]
    pub active_missions: Vec<MissionRecord>,
    #[serde(default)]
    pub recent_deliverables: Vec<MissionDeliverable>,
    #[serde(default)]
    pub recent_wiki_pages: Vec<TodayWikiPulseItem>,
    #[serde(default)]
    pub uncompiled_raw_count: usize,
    #[serde(default)]
    pub latest_briefing: TodayBriefingDigest,
    #[serde(default)]
    pub pending_tasks: Vec<TaskRecord>,
    #[serde(default)]
    pub task_summary: TaskListSummary,
}

// ---------------------------------------------------------------------------
// Native Tasks & Smart Reminders Engine
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskRecord {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub notes: String,
    /// "todo" | "in_progress" | "waiting" | "done" | "canceled"
    pub status: String,
    /// "urgent" | "high" | "medium" | "low"
    pub priority: String,
    #[serde(default)]
    pub due_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub remind_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub reminded_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default = "default_task_notify_teams")]
    pub notify_teams: bool,
    #[serde(default)]
    pub source_thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mission_id: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(default)]
    pub completed_at: Option<DateTime<Utc>>,
}

fn default_task_notify_teams() -> bool {
    true
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TaskListSummary {
    pub open: usize,
    pub overdue: usize,
    pub due_today: usize,
    pub no_due_date: usize,
    pub completed: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateTaskItem {
    pub title: String,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub priority: Option<String>,
    #[serde(default)]
    pub due_at: Option<String>,
    #[serde(default)]
    pub remind_at: Option<String>,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub notify_teams: Option<bool>,
    #[serde(default)]
    pub source_thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mission_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum CreateTasksRequest {
    Batch { tasks: Vec<CreateTaskItem> },
    Single(CreateTaskItem),
}

impl CreateTasksRequest {
    pub fn into_items(self) -> Vec<CreateTaskItem> {
        match self {
            Self::Batch { tasks } => tasks,
            Self::Single(item) => vec![item],
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateTaskRequest {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub notes: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub priority: Option<String>,
    /// Empty string clears `due_at`.
    #[serde(default)]
    pub due_at: Option<String>,
    /// Empty string clears `remind_at`.
    #[serde(default)]
    pub remind_at: Option<String>,
    #[serde(default)]
    pub snooze_minutes: Option<i64>,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    #[serde(default)]
    pub notify_teams: Option<bool>,
    /// Empty string clears `mission_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mission_id: Option<String>,
}

// ---------------------------------------------------------------------------
// Compounding Personal & Work Memory (Pillar 4)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureToWikiRequest {
    pub title: String,
    pub content: String,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub compile: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureToWikiResponse {
    pub saved_path: String,
    pub compiled: bool,
    #[serde(default)]
    pub compile_thread_id: Option<String>,
    #[serde(default)]
    pub compile_run_id: Option<String>,
}

// ---------------------------------------------------------------------------
// Event-Driven Automations & Wiki Librarian
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestEventRequest {
    pub topic: String,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub payload: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestEventResponse {
    pub published: bool,
    pub event_id: String,
    pub topic: String,
    pub matched_agents: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebhookRecipeItem {
    pub id: String,
    pub label: String,
    pub source: String,
    pub topic_pattern: String,
    pub url: String,
    pub sample_payload: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventRecipesResponse {
    pub bind_addr: String,
    pub inbox_secret_required: bool,
    pub inbox_secret_header: String,
    pub recipes: Vec<WebhookRecipeItem>,
    pub active_event_agents: Vec<String>,
    pub active_watch_agents: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WikiLibrarianRunResponse {
    pub triggered: bool,
    pub uncompiled_count: usize,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub run_id: Option<String>,
    pub message: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::EventKind;
    use serde_json::json;

    #[test]
    fn message_record_and_create_request_are_backwards_compatible() {
        let req: CreateMessageRequest =
            serde_json::from_value(json!({ "content": "hello" })).expect("deserialize req");
        assert_eq!(req.content, "hello");
        assert!(!req.dry_run);
        assert!(req.attachments.is_empty());
        assert_eq!(req.target_agent_id, None);
        let serialized_req = serde_json::to_value(&req).expect("serialize req");
        assert!(serialized_req.get("target_agent_id").is_none());

        let targeted_req: CreateMessageRequest = serde_json::from_value(json!({
            "content": "@coder fix tests",
            "target_agent_id": "coder"
        }))
        .expect("deserialize targeted req");
        assert_eq!(targeted_req.target_agent_id.as_deref(), Some("coder"));

        let legacy_msg: MessageRecord = serde_json::from_value(json!({
            "id": "m1",
            "thread_id": "t1",
            "role": "assistant",
            "content": "hi",
            "tool_name": null,
            "tool_args": null,
            "created_at": "2026-01-01T00:00:00Z"
        }))
        .expect("deserialize legacy message");
        assert_eq!(legacy_msg.agent_id, None);
        let serialized_msg = serde_json::to_value(&legacy_msg).expect("serialize msg");
        assert!(serialized_msg.get("agent_id").is_none());
    }

    #[test]
    fn swarm_protocol_and_events_round_trip() {
        let create_req: CreateSwarmRequest = serde_json::from_value(json!({
            "goal": "Ship multi-agent swarm",
            "workers": [
                { "roster_name": "coder-1", "agent_id": "coder", "workspace_mode": "worktree" }
            ]
        }))
        .expect("deserialize CreateSwarmRequest");
        assert_eq!(create_req.title, None);
        assert!(!create_req.auto_start_coordinator);
        assert_eq!(create_req.workers.len(), 1);
        assert_eq!(create_req.workers[0].roster_name, "coder-1");

        let now = Utc::now();
        let detail = SwarmDetailResponse {
            swarm: SwarmRecord {
                id: "sw-1".into(),
                title: "Swarm".into(),
                goal: "Goal".into(),
                status: "active".into(),
                coordinator_thread_id: Some("t-coord".into()),
                mission_id: Some("m-1".into()),
                working_directory: Some("/repo".into()),
                workers: vec![SwarmWorkerRecord {
                    id: "w-1".into(),
                    swarm_id: "sw-1".into(),
                    roster_name: "coder-1".into(),
                    agent_id: "coder".into(),
                    archetype: Some(ArchetypeId::Engineer),
                    role: "implementer".into(),
                    model: None,
                    workspace_mode: "worktree".into(),
                    worktree_path: Some("/repo/.worktrees/coder-1".into()),
                    base_commit_sha: None,
                    status: "waiting".into(),
                    thread_id: "t-w1".into(),
                    active_run_id: None,
                    last_seen_seq: 0,
                    last_summary: None,
                    created_at: now,
                    updated_at: now,
                }],
                message_count: 1,
                created_at: now,
                updated_at: now,
            },
            messages: vec![SwarmMessageRecord {
                id: "sm-1".into(),
                swarm_id: "sw-1".into(),
                seq: 1,
                sender: "coordinator".into(),
                mentions: vec!["coder-1".into()],
                content: "@coder-1 start".into(),
                kind: "brief".into(),
                created_at: now,
            }],
        };

        let val = serde_json::to_value(&detail).expect("serialize SwarmDetailResponse");
        let parsed: SwarmDetailResponse =
            serde_json::from_value(val).expect("deserialize SwarmDetailResponse");
        assert_eq!(parsed.swarm.id, "sw-1");
        assert_eq!(parsed.messages.len(), 1);
        assert_eq!(parsed.messages[0].seq, 1);

        assert_eq!(
            serde_json::to_value(EventKind::SwarmCreated).unwrap(),
            json!("swarm_created")
        );
        assert_eq!(
            serde_json::to_value(EventKind::SwarmUpdated).unwrap(),
            json!("swarm_updated")
        );
        assert_eq!(
            serde_json::to_value(EventKind::SwarmWorkerUpdated).unwrap(),
            json!("swarm_worker_updated")
        );
        assert_eq!(
            serde_json::to_value(EventKind::SwarmMessagePosted).unwrap(),
            json!("swarm_message_posted")
        );

        let merge_req: MergeSwarmWorktreeRequest =
            serde_json::from_value(json!({})).expect("deserialize empty MergeSwarmWorktreeRequest");
        assert_eq!(merge_req.commit_message, None);
        assert!(!merge_req.cleanup_worktree);

        let diff_resp = SwarmWorktreeDiffResponse {
            swarm_id: "sw-1".into(),
            worker_id: "w-1".into(),
            roster_name: "coder-1".into(),
            worktree_path: "/repo/.jarvis-worktrees/sw-1-coder-1".into(),
            changed_files: vec!["src/lib.rs".into()],
            stat: " 1 file changed, 2 insertions(+)".into(),
            diff: "+fn hi() {}".into(),
            has_changes: true,
        };
        let diff_parsed: SwarmWorktreeDiffResponse =
            serde_json::from_value(serde_json::to_value(&diff_resp).unwrap()).unwrap();
        assert_eq!(diff_parsed.changed_files, vec!["src/lib.rs"]);
        assert!(diff_parsed.has_changes);

        let merge_resp = MergeSwarmWorktreeResponse {
            merged: true,
            commit_sha: Some("abc1234".into()),
            summary: "Merged 1 commit".into(),
            conflicts: vec![],
        };
        let merge_parsed: MergeSwarmWorktreeResponse =
            serde_json::from_value(serde_json::to_value(&merge_resp).unwrap()).unwrap();
        assert!(merge_parsed.merged);
        assert_eq!(merge_parsed.commit_sha.as_deref(), Some("abc1234"));

        let model_req: UpdateSwarmWorkerModelRequest = serde_json::from_value(json!({
            "model": "claude-sonnet-4.5"
        }))
        .expect("deserialize UpdateSwarmWorkerModelRequest");
        assert_eq!(model_req.model, "claude-sonnet-4.5");
        assert_eq!(model_req.reason, None);
    }

    #[test]
    fn today_briefing_and_capture_protocol_round_trip() {
        let now = Utc::now();
        let resp = TodayBriefingResponse {
            generated_at: now,
            pending_approvals: vec![],
            pending_clarifications: vec![],
            recent_runs: vec![TodayAutomationRunItem {
                run_id: "r-1".into(),
                agent_id: "daily-briefing".into(),
                agent_name: "Daily Briefing".into(),
                thread_id: "t-1".into(),
                status: "completed".into(),
                summary: "All good".into(),
                started_at: now,
                finished_at: Some(now),
            }],
            upcoming_automations: vec![TodayUpcomingItem {
                agent_id: "daily-briefing".into(),
                agent_name: "Daily Briefing".into(),
                description: "Morning digest".into(),
                next_run_at: Some(now),
                schedule_label: "cron 0 0 8 * * *".into(),
            }],
            active_swarms: vec![],
            active_missions: vec![],
            recent_deliverables: vec![],
            recent_wiki_pages: vec![TodayWikiPulseItem {
                path: "wiki/projects/jarvis.md".into(),
                title: "Jarvis".into(),
                category: "projects".into(),
                summary: "Control plane".into(),
                updated_at: now.to_rfc3339(),
            }],
            uncompiled_raw_count: 2,
            latest_briefing: TodayBriefingDigest {
                available: true,
                thread_id: Some("t-1".into()),
                run_id: Some("r-1".into()),
                generated_at: Some(now),
                content: Some("# Briefing".into()),
            },
            pending_tasks: vec![],
            task_summary: TaskListSummary::default(),
        };
        let val = serde_json::to_value(&resp).expect("serialize TodayBriefingResponse");
        assert_eq!(val["uncompiled_raw_count"], 2);
        assert_eq!(val["latest_briefing"]["available"], true);
        assert_eq!(val["recent_runs"][0]["agent_name"], "Daily Briefing");
        let parsed: TodayBriefingResponse =
            serde_json::from_value(val).expect("deserialize TodayBriefingResponse");
        assert_eq!(parsed.recent_runs.len(), 1);
        assert_eq!(parsed.upcoming_automations[0].schedule_label, "cron 0 0 8 * * *");
        assert_eq!(parsed.latest_briefing.content.as_deref(), Some("# Briefing"));

        // Minimal payload falls back to defaults
        let minimal: TodayBriefingResponse =
            serde_json::from_value(json!({ "generated_at": "2026-01-01T00:00:00Z" }))
                .expect("deserialize minimal TodayBriefingResponse");
        assert!(minimal.recent_runs.is_empty());
        assert!(!minimal.latest_briefing.available);
        assert_eq!(minimal.uncompiled_raw_count, 0);

        let cap: CaptureToWikiRequest =
            serde_json::from_value(json!({ "title": "Idea", "content": "Body" }))
                .expect("deserialize CaptureToWikiRequest");
        assert_eq!(cap.title, "Idea");
        assert!(!cap.compile);
        assert_eq!(cap.source, None);
        assert_eq!(cap.category, None);
        assert_eq!(cap.thread_id, None);

        let cap_resp = CaptureToWikiResponse {
            saved_path: "raw/2026-01-01-idea.md".into(),
            compiled: true,
            compile_thread_id: Some("t-2".into()),
            compile_run_id: Some("r-2".into()),
        };
        let cap_parsed: CaptureToWikiResponse =
            serde_json::from_value(serde_json::to_value(&cap_resp).unwrap()).unwrap();
        assert!(cap_parsed.compiled);
        assert_eq!(cap_parsed.compile_run_id.as_deref(), Some("r-2"));

        assert_eq!(
            serde_json::to_value(EventKind::TaskUpdated).unwrap(),
            json!("task_updated")
        );
        assert_eq!(
            serde_json::to_value(EventKind::TaskReminderDue).unwrap(),
            json!("task_reminder_due")
        );

        let batch_req: CreateTasksRequest = serde_json::from_value(json!({
            "tasks": [{ "title": "Ship tasks", "priority": "high" }]
        }))
        .expect("deserialize batch CreateTasksRequest");
        assert_eq!(batch_req.into_items().len(), 1);

        let single_req: CreateTasksRequest = serde_json::from_value(json!({
            "title": "Single task"
        }))
        .expect("deserialize single CreateTasksRequest");
        assert_eq!(single_req.into_items()[0].title, "Single task");
    }
}
