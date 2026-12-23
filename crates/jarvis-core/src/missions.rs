use crate::policy::AutonomyTier;
use crate::protocol::{
    AddSwarmWorkerRequest, ApprovalRecord, ClarificationRecord, RunRecord, SwarmDetailResponse,
    TaskRecord,
};
use crate::workforce::ArchetypeId;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum MissionMode {
    #[default]
    Single,
    Swarm,
}

impl MissionMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Single => "single",
            Self::Swarm => "swarm",
        }
    }

    pub fn from_db(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "swarm" => Self::Swarm,
            _ => Self::Single,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum MissionStatus {
    Queued,
    Running,
    WaitingApproval,
    WaitingInput,
    PausedBudget,
    Interrupted,
    Completed,
    Failed,
    Canceled,
}

impl MissionStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::WaitingApproval => "waiting_approval",
            Self::WaitingInput => "waiting_input",
            Self::PausedBudget => "paused_budget",
            Self::Interrupted => "interrupted",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Canceled => "canceled",
        }
    }

    pub fn from_db(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "queued" => Self::Queued,
            "running" => Self::Running,
            "waiting_approval" => Self::WaitingApproval,
            "waiting_input" => Self::WaitingInput,
            "paused_budget" => Self::PausedBudget,
            "interrupted" => Self::Interrupted,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "canceled" => Self::Canceled,
            _ => Self::Interrupted,
        }
    }

    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Canceled)
    }

    pub fn is_active(&self) -> bool {
        matches!(
            self,
            Self::Queued | Self::Running | Self::WaitingApproval | Self::WaitingInput
        )
    }

    pub fn is_paused(&self) -> bool {
        matches!(
            self,
            Self::WaitingApproval | Self::WaitingInput | Self::PausedBudget | Self::Interrupted
        )
    }

    pub fn is_resumable(&self) -> bool {
        matches!(self, Self::PausedBudget | Self::Interrupted | Self::Queued)
    }

    /// Authoritative Mission state machine transition validator (`01-mission-schema.md` §3.2).
    pub fn can_transition_to(&self, next: Self) -> bool {
        if *self == next {
            return false;
        }
        match self {
            Self::Queued => matches!(
                next,
                Self::Running | Self::PausedBudget | Self::Failed | Self::Canceled
            ),
            Self::Running => matches!(
                next,
                Self::WaitingApproval
                    | Self::WaitingInput
                    | Self::PausedBudget
                    | Self::Interrupted
                    | Self::Completed
                    | Self::Failed
                    | Self::Canceled
            ),
            Self::WaitingApproval => matches!(
                next,
                Self::Running | Self::WaitingInput | Self::Interrupted | Self::Failed | Self::Canceled
            ),
            Self::WaitingInput => matches!(
                next,
                Self::Running | Self::WaitingApproval | Self::Interrupted | Self::Canceled
            ),
            Self::PausedBudget => matches!(
                next,
                Self::Running | Self::Completed | Self::Failed | Self::Canceled
            ),
            Self::Interrupted => matches!(
                next,
                Self::Running
                    | Self::PausedBudget
                    | Self::Completed
                    | Self::Failed
                    | Self::Canceled
            ),
            Self::Completed | Self::Failed | Self::Canceled => false,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum MissionSource {
    #[default]
    Chat,
    Automation,
    Inbox,
    Task,
    Api,
    Manual,
}

impl MissionSource {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Automation => "automation",
            Self::Inbox => "inbox",
            Self::Task => "task",
            Self::Api => "api",
            Self::Manual => "manual",
        }
    }

    pub fn from_db(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "automation" => Self::Automation,
            "inbox" => Self::Inbox,
            "task" => Self::Task,
            "api" => Self::Api,
            "manual" => Self::Manual,
            _ => Self::Chat,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum BudgetDimension {
    Tokens,
    ToolCalls,
    WallClockSecs,
    AiCredits,
    PremiumRequests,
    Workers,
}

fn default_warn_threshold_pct() -> u8 {
    80
}

fn default_true() -> bool {
    true
}

/// Hard safety budget for a Mission (Phase 2 Safety Envelope).
///
/// Default `standard` preset (Phase 0 Decision 1):
/// - `500,000` tokens, `60` tool calls, `900s` active wall-clock, `3` max workers, `80%` warn threshold.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MissionBudget {
    /// Named profile: `"quick" | "standard" | "deep" | "custom"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// Hard cap on cumulative (`input_tokens + output_tokens`) across all runs/workers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,
    /// Hard cap on cumulative `ToolCallStarted` events (including subagent tool calls).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tool_calls: Option<u32>,
    /// Hard cap on active wall-clock seconds (excludes `waiting_approval`/`waiting_input`/`paused_*` time).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_wall_clock_secs: Option<u64>,
    /// Max concurrent workers in `swarm` mode (clamped by `GuardrailsConfig.max_concurrent_workers_per_mission`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_workers: Option<u32>,
    /// Optional hard cap on Copilot AI credits (ignored when BYOK reports `None`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_ai_credits: Option<f64>,
    /// Optional hard cap on Copilot premium requests (ignored when BYOK reports `None`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_premium_requests: Option<f64>,
    /// Percentage (`1..=99`, default `80`) at which a one-shot `MissionBudgetWarning` is emitted.
    #[serde(default = "default_warn_threshold_pct")]
    pub warn_threshold_pct: u8,
}

impl Default for MissionBudget {
    fn default() -> Self {
        Self::standard()
    }
}

impl MissionBudget {
    pub fn quick() -> Self {
        Self {
            profile: Some("quick".to_string()),
            max_tokens: Some(150_000),
            max_tool_calls: Some(20),
            max_wall_clock_secs: Some(300),
            max_workers: Some(1),
            max_ai_credits: None,
            max_premium_requests: None,
            warn_threshold_pct: default_warn_threshold_pct(),
        }
    }

    pub fn standard() -> Self {
        Self {
            profile: Some("standard".to_string()),
            max_tokens: Some(500_000),
            max_tool_calls: Some(60),
            max_wall_clock_secs: Some(900),
            max_workers: Some(3),
            max_ai_credits: None,
            max_premium_requests: None,
            warn_threshold_pct: default_warn_threshold_pct(),
        }
    }

    pub fn deep() -> Self {
        Self {
            profile: Some("deep".to_string()),
            max_tokens: Some(1_500_000),
            max_tool_calls: Some(180),
            max_wall_clock_secs: Some(3_600),
            max_workers: Some(4),
            max_ai_credits: None,
            max_premium_requests: None,
            warn_threshold_pct: default_warn_threshold_pct(),
        }
    }

    pub fn custom() -> Self {
        Self {
            profile: Some("custom".to_string()),
            ..Self::standard()
        }
    }

    /// Resolve a built-in named preset (`"quick" | "standard" | "deep" | "custom"`).
    pub fn preset(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "quick" => Some(Self::quick()),
            "standard" => Some(Self::standard()),
            "deep" => Some(Self::deep()),
            "custom" => Some(Self::custom()),
            _ => None,
        }
    }

    /// Built-in default preset catalog (`quick`, `standard`, `deep`) used to seed `GuardrailsConfig`.
    pub fn default_presets_map() -> BTreeMap<String, Self> {
        let mut map = BTreeMap::new();
        map.insert("quick".to_string(), Self::quick());
        map.insert("standard".to_string(), Self::standard());
        map.insert("deep".to_string(), Self::deep());
        map
    }

    /// Merge non-`None` overrides from `overrides` onto `self`.
    pub fn merge_overrides(&self, overrides: &Self) -> Self {
        let mut merged = self.clone();
        if overrides.profile.is_some() {
            merged.profile = overrides.profile.clone();
        }
        if overrides.max_tokens.is_some() {
            merged.max_tokens = overrides.max_tokens;
        }
        if overrides.max_tool_calls.is_some() {
            merged.max_tool_calls = overrides.max_tool_calls;
        }
        if overrides.max_wall_clock_secs.is_some() {
            merged.max_wall_clock_secs = overrides.max_wall_clock_secs;
        }
        if overrides.max_workers.is_some() {
            merged.max_workers = overrides.max_workers;
        }
        if overrides.max_ai_credits.is_some() {
            merged.max_ai_credits = overrides.max_ai_credits;
        }
        if overrides.max_premium_requests.is_some() {
            merged.max_premium_requests = overrides.max_premium_requests;
        }
        if overrides.warn_threshold_pct > 0 {
            merged.warn_threshold_pct = overrides.warn_threshold_pct.clamp(1, 99);
        }
        merged
    }

    /// Returns `true` if `self` strictly raises (or clears to `None`) the breached dimension above
    /// `breach.observed` and `breach.limit`. Used to validate `ResumeMissionRequest.budget_override`
    /// when resuming from `paused_budget`.
    pub fn satisfies_breach_override(&self, breach: &BudgetBreachInfo) -> bool {
        let floor = breach.limit.max(breach.observed);
        match breach.dimension {
            BudgetDimension::Tokens => self.max_tokens.map_or(true, |v| (v as f64) > floor),
            BudgetDimension::ToolCalls => self.max_tool_calls.map_or(true, |v| (v as f64) > floor),
            BudgetDimension::WallClockSecs => {
                self.max_wall_clock_secs.map_or(true, |v| (v as f64) > floor)
            }
            BudgetDimension::Workers => self.max_workers.map_or(true, |v| (v as f64) > floor),
            BudgetDimension::AiCredits => self.max_ai_credits.map_or(true, |v| v > floor),
            BudgetDimension::PremiumRequests => {
                self.max_premium_requests.map_or(true, |v| v > floor)
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BudgetBreachInfo {
    pub dimension: BudgetDimension,
    pub limit: f64,
    pub observed: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    pub triggered_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct MissionUsageSnapshot {
    #[serde(default)]
    pub calls: u64,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub reasoning_tokens: u64,
    #[serde(default)]
    pub total_tokens: u64,
    #[serde(default)]
    pub tool_calls: u32,
    #[serde(default)]
    pub elapsed_active_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai_credits: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub premium_requests: Option<f64>,
    #[serde(default)]
    pub active_workers: u32,
    #[serde(default)]
    pub total_workers_spawned: u32,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MissionStepKind {
    Plan,
    Turn,
    Worker,
    Review,
    Gate,
}

impl MissionStepKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::Turn => "turn",
            Self::Worker => "worker",
            Self::Review => "review",
            Self::Gate => "gate",
        }
    }

    pub fn from_db(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "plan" => Self::Plan,
            "worker" => Self::Worker,
            "review" => Self::Review,
            "gate" => Self::Gate,
            _ => Self::Turn,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MissionStepStatus {
    Pending,
    Running,
    WaitingApproval,
    WaitingInput,
    PausedBudget,
    Interrupted,
    Completed,
    Failed,
    Canceled,
}

impl MissionStepStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::WaitingApproval => "waiting_approval",
            Self::WaitingInput => "waiting_input",
            Self::PausedBudget => "paused_budget",
            Self::Interrupted => "interrupted",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Canceled => "canceled",
        }
    }

    pub fn from_db(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "running" => Self::Running,
            "waiting_approval" => Self::WaitingApproval,
            "waiting_input" => Self::WaitingInput,
            "paused_budget" => Self::PausedBudget,
            "interrupted" => Self::Interrupted,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "canceled" => Self::Canceled,
            _ => Self::Pending,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MissionStepRecord {
    pub id: String,
    pub mission_id: String,
    pub step_index: i64,
    pub step_kind: MissionStepKind,
    pub title: String,
    pub agent_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archetype: Option<ArchetypeId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roster_name: Option<String>,
    pub status: MissionStepStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub swarm_worker_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default)]
    pub tool_calls_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DeliverableKind {
    MarkdownReport,
    FileArtifact,
    GitDiff,
    WikiPage,
    PrReview,
    ExternalLink,
    JsonData,
    TableCsv,
}

impl DeliverableKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::MarkdownReport => "markdown_report",
            Self::FileArtifact => "file_artifact",
            Self::GitDiff => "git_diff",
            Self::WikiPage => "wiki_page",
            Self::PrReview => "pr_review",
            Self::ExternalLink => "external_link",
            Self::JsonData => "json_data",
            Self::TableCsv => "table_csv",
        }
    }

    pub fn from_db(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "file_artifact" => Self::FileArtifact,
            "git_diff" => Self::GitDiff,
            "wiki_page" => Self::WikiPage,
            "pr_review" => Self::PrReview,
            "external_link" => Self::ExternalLink,
            "json_data" => Self::JsonData,
            "table_csv" => Self::TableCsv,
            _ => Self::MarkdownReport,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum DeliverableStatus {
    Draft,
    #[default]
    Ready,
    Approved,
    Superseded,
    Archived,
}

impl DeliverableStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Ready => "ready",
            Self::Approved => "approved",
            Self::Superseded => "superseded",
            Self::Archived => "archived",
        }
    }

    pub fn from_db(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "draft" => Self::Draft,
            "approved" => Self::Approved,
            "superseded" => Self::Superseded,
            "archived" => Self::Archived,
            _ => Self::Ready,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MissionDeliverable {
    pub id: String,
    pub mission_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    pub kind: DeliverableKind,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uri: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checksum_sha256: Option<String>,
    pub status: DeliverableStatus,
    #[serde(default)]
    pub metadata: Value,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MissionEventRecord {
    pub id: String,
    pub mission_id: String,
    pub seq: i64,
    pub kind: String,
    pub actor: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_status: Option<MissionStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_status: Option<MissionStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_id: Option<String>,
    pub summary: String,
    #[serde(default)]
    pub payload: Value,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MissionRecord {
    pub id: String,
    pub title: String,
    pub goal: String,
    pub mode: MissionMode,
    pub status: MissionStatus,
    pub source: MissionSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    pub owner_agent_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coordinator_thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub swarm_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_directory: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default)]
    pub autonomy_tier: AutonomyTier,
    pub priority: String,
    #[serde(default)]
    pub budget: MissionBudget,
    #[serde(default)]
    pub usage: MissionUsageSnapshot,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resumed_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_breach: Option<BudgetBreachInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub correlation_id: String,
    #[serde(default)]
    pub metadata: Value,
    #[serde(default)]
    pub step_count: usize,
    #[serde(default)]
    pub completed_step_count: usize,
    #[serde(default)]
    pub deliverable_count: usize,
    #[serde(default)]
    pub pending_approval_count: usize,
    #[serde(default)]
    pub pending_clarification_count: usize,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MissionDetailResponse {
    pub mission: MissionRecord,
    #[serde(default)]
    pub steps: Vec<MissionStepRecord>,
    #[serde(default)]
    pub runs: Vec<RunRecord>,
    #[serde(default)]
    pub deliverables: Vec<MissionDeliverable>,
    #[serde(default)]
    pub events: Vec<MissionEventRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub swarm: Option<SwarmDetailResponse>,
    #[serde(default)]
    pub pending_approvals: Vec<ApprovalRecord>,
    #[serde(default)]
    pub pending_clarifications: Vec<ClarificationRecord>,
    #[serde(default)]
    pub linked_tasks: Vec<TaskRecord>,
}

/// Per-mission usage attribution item returned in `GlobalUsageResponse.by_mission`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MissionUsageBreakdown {
    pub mission_id: String,
    pub title: String,
    pub mode: MissionMode,
    pub status: MissionStatus,
    pub owner_agent_id: String,
    pub runs: u64,
    pub calls: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub reasoning_tokens: u64,
    pub total_tokens: u64,
    pub tool_calls: u32,
    pub elapsed_active_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub premium_requests: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai_credits: Option<f64>,
    #[serde(default)]
    pub budget_paused_count: u32,
    pub last_used_at: DateTime<Utc>,
}

// ---------------------------------------------------------------------------
// Mission API Request / Response DTOs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateMissionRequest {
    #[serde(default)]
    pub title: Option<String>,
    pub goal: String,
    #[serde(default)]
    pub mode: MissionMode,
    #[serde(default)]
    pub source: Option<MissionSource>,
    #[serde(default)]
    pub source_ref: Option<String>,
    #[serde(default)]
    pub idempotency_key: Option<String>,
    #[serde(default)]
    pub owner_agent_id: Option<String>,
    #[serde(default)]
    pub coordinator_thread_id: Option<String>,
    #[serde(default)]
    pub working_directory: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub autonomy_tier: Option<AutonomyTier>,
    #[serde(default)]
    pub priority: Option<String>,
    #[serde(default)]
    pub budget: Option<MissionBudget>,
    #[serde(default)]
    pub workers: Vec<AddSwarmWorkerRequest>,
    #[serde(default)]
    pub task_ids: Vec<String>,
    #[serde(default = "default_true")]
    pub auto_start: bool,
    #[serde(default)]
    pub metadata: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateMissionResponse {
    pub mission: MissionRecord,
    pub deduplicated: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateMissionRequest {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub priority: Option<String>,
    #[serde(default)]
    pub working_directory: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub autonomy_tier: Option<AutonomyTier>,
    #[serde(default)]
    pub budget: Option<MissionBudget>,
}

/// Request payload for `PATCH /api/missions/:id/budget`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateMissionBudgetRequest {
    #[serde(default)]
    pub profile: Option<String>,
    #[serde(default)]
    pub max_tokens: Option<u64>,
    #[serde(default)]
    pub max_tool_calls: Option<u32>,
    #[serde(default)]
    pub max_wall_clock_secs: Option<u64>,
    #[serde(default)]
    pub max_workers: Option<u32>,
    #[serde(default)]
    pub max_ai_credits: Option<f64>,
    #[serde(default)]
    pub max_premium_requests: Option<f64>,
    #[serde(default)]
    pub warn_threshold_pct: Option<u8>,
}

impl UpdateMissionBudgetRequest {
    pub fn apply_to(&self, current: &MissionBudget) -> MissionBudget {
        let mut next = match self.profile.as_deref() {
            Some(p) if !p.trim().is_empty() && !p.eq_ignore_ascii_case("custom") => {
                MissionBudget::preset(p).unwrap_or_else(|| current.clone())
            }
            _ => current.clone(),
        };
        if let Some(ref p) = self.profile {
            next.profile = Some(p.clone());
        }
        if self.max_tokens.is_some() {
            next.max_tokens = self.max_tokens;
        }
        if self.max_tool_calls.is_some() {
            next.max_tool_calls = self.max_tool_calls;
        }
        if self.max_wall_clock_secs.is_some() {
            next.max_wall_clock_secs = self.max_wall_clock_secs;
        }
        if self.max_workers.is_some() {
            next.max_workers = self.max_workers;
        }
        if self.max_ai_credits.is_some() {
            next.max_ai_credits = self.max_ai_credits;
        }
        if self.max_premium_requests.is_some() {
            next.max_premium_requests = self.max_premium_requests;
        }
        if let Some(w) = self.warn_threshold_pct {
            next.warn_threshold_pct = w.clamp(1, 99);
        }
        next
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ResumeMissionRequest {
    #[serde(default)]
    pub instruction: Option<String>,
    /// Required when resuming from `paused_budget`; must strictly raise or clear breached dimension(s).
    #[serde(default)]
    pub budget_override: Option<MissionBudget>,
    #[serde(default = "default_true")]
    pub retry_interrupted_steps: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CancelMissionRequest {
    #[serde(default)]
    pub reason: Option<String>,
}

/// Request payload for `POST /api/missions/:id/fail` (accepts both `reason` and `error` per §3 Nit 1).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FailMissionRequest {
    #[serde(default, alias = "error")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CompleteMissionRequest {
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub accept_partial: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PromoteThreadToMissionRequest {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub goal: Option<String>,
    #[serde(default)]
    pub mode: MissionMode,
    #[serde(default)]
    pub owner_agent_id: Option<String>,
    #[serde(default)]
    pub budget: Option<MissionBudget>,
    #[serde(default)]
    pub workers: Vec<AddSwarmWorkerRequest>,
    #[serde(default = "default_true")]
    pub auto_start: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateMissionDeliverableRequest {
    #[serde(default)]
    pub step_id: Option<String>,
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub agent_id: Option<String>,
    pub kind: DeliverableKind,
    pub title: String,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub file_path: Option<String>,
    #[serde(default)]
    pub uri: Option<String>,
    #[serde(default)]
    pub mime_type: Option<String>,
    #[serde(default)]
    pub status: Option<DeliverableStatus>,
    #[serde(default)]
    pub metadata: Value,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateMissionDeliverableRequest {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub status: Option<DeliverableStatus>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SaveDeliverableToWikiRequest {
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub compile: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn mission_status_state_machine_transitions() {
        use MissionStatus::*;

        // Queued transitions
        assert!(Queued.can_transition_to(Running));
        assert!(Queued.can_transition_to(PausedBudget));
        assert!(Queued.can_transition_to(Failed));
        assert!(Queued.can_transition_to(Canceled));
        assert!(!Queued.can_transition_to(Completed));
        assert!(!Queued.can_transition_to(WaitingApproval));
        assert!(!Queued.can_transition_to(Queued));

        // Running transitions
        assert!(Running.can_transition_to(WaitingApproval));
        assert!(Running.can_transition_to(WaitingInput));
        assert!(Running.can_transition_to(PausedBudget));
        assert!(Running.can_transition_to(Interrupted));
        assert!(Running.can_transition_to(Completed));
        assert!(Running.can_transition_to(Failed));
        assert!(Running.can_transition_to(Canceled));
        assert!(!Running.can_transition_to(Queued));

        // WaitingApproval / WaitingInput
        assert!(WaitingApproval.can_transition_to(Running));
        assert!(WaitingApproval.can_transition_to(WaitingInput));
        assert!(WaitingApproval.can_transition_to(Interrupted));
        assert!(WaitingApproval.can_transition_to(Failed));
        assert!(WaitingApproval.can_transition_to(Canceled));
        assert!(!WaitingApproval.can_transition_to(Completed));

        assert!(WaitingInput.can_transition_to(Running));
        assert!(WaitingInput.can_transition_to(WaitingApproval));
        assert!(WaitingInput.can_transition_to(Interrupted));
        assert!(WaitingInput.can_transition_to(Canceled));
        assert!(!WaitingInput.can_transition_to(Completed));

        // PausedBudget & Interrupted
        assert!(PausedBudget.can_transition_to(Running));
        assert!(PausedBudget.can_transition_to(Completed));
        assert!(PausedBudget.can_transition_to(Failed));
        assert!(PausedBudget.can_transition_to(Canceled));
        assert!(!PausedBudget.can_transition_to(Interrupted));

        assert!(Interrupted.can_transition_to(Running));
        assert!(Interrupted.can_transition_to(PausedBudget));
        assert!(Interrupted.can_transition_to(Completed));
        assert!(Interrupted.can_transition_to(Failed));
        assert!(Interrupted.can_transition_to(Canceled));
        assert!(!Interrupted.can_transition_to(WaitingApproval));

        // Terminal states cannot transition anywhere
        for terminal in [Completed, Failed, Canceled] {
            assert!(terminal.is_terminal());
            for target in [
                Queued,
                Running,
                WaitingApproval,
                WaitingInput,
                PausedBudget,
                Interrupted,
                Completed,
                Failed,
                Canceled,
            ] {
                assert!(
                    !terminal.can_transition_to(target),
                    "terminal {terminal:?} must not transition to {target:?}"
                );
            }
        }
    }

    #[test]
    fn mission_budget_presets_and_breach_override() {
        let std_b = MissionBudget::default();
        assert_eq!(std_b.profile.as_deref(), Some("standard"));
        assert_eq!(std_b.max_tokens, Some(500_000));
        assert_eq!(std_b.max_tool_calls, Some(60));
        assert_eq!(std_b.max_wall_clock_secs, Some(900));
        assert_eq!(std_b.max_workers, Some(3));
        assert_eq!(std_b.warn_threshold_pct, 80);

        let quick = MissionBudget::preset("quick").unwrap();
        assert_eq!(quick.max_tokens, Some(150_000));
        assert_eq!(quick.max_tool_calls, Some(20));
        assert_eq!(quick.max_wall_clock_secs, Some(300));
        assert_eq!(quick.max_workers, Some(1));

        let deep = MissionBudget::preset("deep").unwrap();
        assert_eq!(deep.max_tokens, Some(1_500_000));
        assert_eq!(deep.max_tool_calls, Some(180));
        assert_eq!(deep.max_wall_clock_secs, Some(3_600));
        assert_eq!(deep.max_workers, Some(4));

        let breach = BudgetBreachInfo {
            dimension: BudgetDimension::ToolCalls,
            limit: 60.0,
            observed: 61.0,
            run_id: Some("run-1".into()),
            triggered_at: Utc::now(),
        };
        assert!(!std_b.satisfies_breach_override(&breach));
        let mut raised = std_b.clone();
        raised.max_tool_calls = Some(61);
        assert!(!raised.satisfies_breach_override(&breach));
        raised.max_tool_calls = Some(90);
        assert!(raised.satisfies_breach_override(&breach));
        raised.max_tool_calls = None;
        assert!(raised.satisfies_breach_override(&breach));
    }

    #[test]
    fn fail_mission_request_accepts_reason_and_error_alias() {
        let via_reason: FailMissionRequest =
            serde_json::from_value(json!({ "reason": "operator aborted" })).unwrap();
        assert_eq!(via_reason.reason.as_deref(), Some("operator aborted"));

        let via_error: FailMissionRequest =
            serde_json::from_value(json!({ "error": "daemon crash unrecoverable" })).unwrap();
        assert_eq!(
            via_error.reason.as_deref(),
            Some("daemon crash unrecoverable")
        );

        let empty: FailMissionRequest = serde_json::from_value(json!({})).unwrap();
        assert!(empty.reason.is_none());
    }

    #[test]
    fn deliverable_kind_includes_table_csv_and_complete_accepts_partial() {
        assert_eq!(
            serde_json::to_value(DeliverableKind::TableCsv).unwrap(),
            json!("table_csv")
        );
        let parsed: DeliverableKind = serde_json::from_value(json!("table_csv")).unwrap();
        assert_eq!(parsed, DeliverableKind::TableCsv);

        let comp: CompleteMissionRequest =
            serde_json::from_value(json!({ "summary": "Good enough", "accept_partial": true }))
                .unwrap();
        assert!(comp.accept_partial);
        assert_eq!(comp.summary.as_deref(), Some("Good enough"));
    }
}
