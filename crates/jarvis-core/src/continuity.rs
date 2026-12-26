use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::fmt;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash, Default)]
#[serde(rename_all = "snake_case")]
pub enum MemoryCategory {
    Identity,
    Episodic,
    #[default]
    Semantic,
    Goal,
    Procedural,
}

impl MemoryCategory {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Identity => "identity",
            Self::Episodic => "episodic",
            Self::Semantic => "semantic",
            Self::Goal => "goal",
            Self::Procedural => "procedural",
        }
    }

    pub fn from_str_loose(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "identity" | "profile" | "user" | "preference" | "preferences" => Self::Identity,
            "episodic" | "episode" | "event" | "decision" | "decisions" => Self::Episodic,
            "semantic" | "fact" | "facts" | "knowledge" | "project" => Self::Semantic,
            "goal" | "goals" | "open_loop" | "open_loops" | "commitment" | "task" => Self::Goal,
            "procedural" | "procedure" | "playbook" | "workflow" | "rule" => Self::Procedural,
            _ => Self::Semantic,
        }
    }
}

impl fmt::Display for MemoryCategory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash, Default)]
#[serde(rename_all = "snake_case")]
pub enum MemoryStatus {
    #[default]
    Active,
    Superseded,
    Resolved,
    Archived,
    Contested,
}

impl MemoryStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Superseded => "superseded",
            Self::Resolved => "resolved",
            Self::Archived => "archived",
            Self::Contested => "contested",
        }
    }

    pub fn from_str_loose(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "active" | "open" => Self::Active,
            "superseded" | "replaced" => Self::Superseded,
            "resolved" | "done" | "completed" | "closed" => Self::Resolved,
            "archived" | "archive" => Self::Archived,
            "contested" | "conflict" | "disputed" => Self::Contested,
            _ => Self::Active,
        }
    }
}

impl fmt::Display for MemoryStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash, Default)]
#[serde(rename_all = "snake_case")]
pub enum MemoryVisibility {
    #[default]
    Orchestrator,
    Workforce,
    SpecialistOnly,
}

impl MemoryVisibility {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Orchestrator => "orchestrator",
            Self::Workforce => "workforce",
            Self::SpecialistOnly => "specialist_only",
        }
    }

    pub fn from_str_loose(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "orchestrator" | "jarvis" => Self::Orchestrator,
            "workforce" | "shared" | "all" | "team" => Self::Workforce,
            "specialist_only" | "specialist" | "private" => Self::SpecialistOnly,
            _ => Self::Orchestrator,
        }
    }
}

impl fmt::Display for MemoryVisibility {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash, Default)]
#[serde(rename_all = "snake_case")]
pub enum ContextZone {
    #[default]
    Global,
    Enterprise,
    Personal,
}

impl ContextZone {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Enterprise => "enterprise",
            Self::Personal => "personal",
        }
    }

    pub fn from_str_loose(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "enterprise" | "work" | "corp" | "company" => Self::Enterprise,
            "personal" | "private" | "home" => Self::Personal,
            "global" | "all" | "shared" => Self::Global,
            _ => Self::Global,
        }
    }
}

impl fmt::Display for ContextZone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash, Default)]
#[serde(rename_all = "snake_case")]
pub enum InjectionProfile {
    #[default]
    OrchestratorFull,
    OrchestratorDelta,
    SpecialistScoped,
    SwarmWorkerMinimal,
    SpokenExecutive,
}

impl InjectionProfile {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::OrchestratorFull => "orchestrator_full",
            Self::OrchestratorDelta => "orchestrator_delta",
            Self::SpecialistScoped => "specialist_scoped",
            Self::SwarmWorkerMinimal => "swarm_worker_minimal",
            Self::SpokenExecutive => "spoken_executive",
        }
    }

    pub fn from_str_loose(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "orchestrator_full" | "full" => Self::OrchestratorFull,
            "orchestrator_delta" | "delta" => Self::OrchestratorDelta,
            "specialist_scoped" | "specialist" => Self::SpecialistScoped,
            "swarm_worker_minimal" | "swarm" | "worker" => Self::SwarmWorkerMinimal,
            "spoken_executive" | "voice" | "spoken" => Self::SpokenExecutive,
            _ => Self::OrchestratorFull,
        }
    }
}

impl fmt::Display for InjectionProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContinuityMemory {
    pub id: String,
    pub category: MemoryCategory,
    pub subtype: String,
    pub zone: ContextZone,
    pub scope: String,
    pub visibility: MemoryVisibility,
    pub title: String,
    pub content: String,
    pub tags: Vec<String>,
    pub structured: serde_json::Value,
    pub status: MemoryStatus,
    pub superseded_by_id: Option<String>,
    pub pinned: bool,
    pub confidence: f32,
    pub salience: f32,
    pub evidence_count: u32,
    pub access_count: u32,
    pub observed_at: DateTime<Utc>,
    pub valid_from: DateTime<Utc>,
    pub valid_to: Option<DateTime<Utc>>,
    pub due_at: Option<DateTime<Utc>>,
    pub last_accessed_at: Option<DateTime<Utc>>,
    pub source_kind: String,
    pub source_thread_id: Option<String>,
    pub source_run_id: Option<String>,
    pub source_mission_id: Option<String>,
    pub wiki_path: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScoredMemory {
    pub memory: ContinuityMemory,
    pub score: f32,
    pub fts_score: f32,
    pub entity_score: f32,
    pub recency_score: f32,
    pub salience_score: f32,
    pub urgency_score: f32,
    pub matched_entities: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContinuityEntity {
    pub id: String,
    pub slug: String,
    pub kind: String,
    pub name: String,
    pub aliases: Vec<String>,
    pub zone: ContextZone,
    pub scope: String,
    pub summary: String,
    pub last_seen_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContinuityEdge {
    pub id: String,
    pub from_kind: String,
    pub from_id: String,
    pub relation: String,
    pub to_kind: String,
    pub to_id: String,
    pub weight: f32,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContinuitySnapshot {
    pub snapshot_key: String,
    pub zone: ContextZone,
    pub scope: String,
    pub content_md: String,
    pub token_estimate: usize,
    pub source_cursor_ts: Option<DateTime<Utc>>,
    pub stale: bool,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContinuitySignalRecord {
    pub id: String,
    pub event_id: String,
    pub source_kind: String,
    pub thread_id: Option<String>,
    pub run_id: Option<String>,
    pub agent_id: Option<String>,
    pub status: String,
    pub extracted_count: u32,
    pub error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub processed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContinuityInjectionRecord {
    pub id: String,
    pub run_id: Option<String>,
    pub thread_id: Option<String>,
    pub agent_id: String,
    pub profile: InjectionProfile,
    pub memory_ids: Vec<String>,
    pub snapshot_keys: Vec<String>,
    pub token_estimate: usize,
    pub latency_ms: u64,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContinuitySignal {
    pub event_id: String,
    pub source_kind: String,
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub mission_id: Option<String>,
    #[serde(default)]
    pub zone: ContextZone,
    #[serde(default = "default_scope_global")]
    pub scope: String,
    #[serde(default)]
    pub title: Option<String>,
    pub text: String,
    #[serde(default)]
    pub metadata: serde_json::Value,
    pub occurred_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct IngestOutcome {
    pub signal_id: String,
    pub deduped: bool,
    pub memories_created: usize,
    pub memories_updated: usize,
    pub memories_superseded: usize,
    pub entities_linked: usize,
    pub used_llm: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpsertContinuityMemory {
    pub category: MemoryCategory,
    #[serde(default)]
    pub subtype: String,
    #[serde(default)]
    pub zone: ContextZone,
    #[serde(default = "default_scope_global")]
    pub scope: String,
    #[serde(default)]
    pub visibility: Option<MemoryVisibility>,
    pub title: String,
    pub content: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub structured: Option<serde_json::Value>,
    #[serde(default)]
    pub pinned: Option<bool>,
    #[serde(default)]
    pub confidence: Option<f32>,
    #[serde(default)]
    pub salience: Option<f32>,
    #[serde(default)]
    pub due_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub source_kind: Option<String>,
    #[serde(default)]
    pub source_thread_id: Option<String>,
    #[serde(default)]
    pub source_run_id: Option<String>,
    #[serde(default)]
    pub source_mission_id: Option<String>,
    #[serde(default)]
    pub wiki_path: Option<String>,
    #[serde(default)]
    pub supersedes_id: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateContinuityMemoryRequest {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub category: Option<MemoryCategory>,
    #[serde(default)]
    pub subtype: Option<String>,
    #[serde(default)]
    pub zone: Option<ContextZone>,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub visibility: Option<MemoryVisibility>,
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    #[serde(default)]
    pub status: Option<MemoryStatus>,
    #[serde(default)]
    pub pinned: Option<bool>,
    #[serde(default)]
    pub salience: Option<f32>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub due_at: Option<Option<DateTime<Utc>>>,
    #[serde(default)]
    pub wiki_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContinuityQuery {
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub categories: Vec<MemoryCategory>,
    #[serde(default)]
    pub zones: Vec<ContextZone>,
    #[serde(default)]
    pub scopes: Vec<String>,
    #[serde(default)]
    pub statuses: Vec<MemoryStatus>,
    #[serde(default)]
    pub visibilities: Vec<MemoryVisibility>,
    #[serde(default = "default_query_limit")]
    pub limit: usize,
}

impl Default for ContinuityQuery {
    fn default() -> Self {
        Self {
            query: None,
            categories: Vec::new(),
            zones: Vec::new(),
            scopes: Vec::new(),
            statuses: Vec::new(),
            visibilities: Vec::new(),
            limit: default_query_limit(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContextRequest {
    pub agent_id: String,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub mission_id: Option<String>,
    pub user_prompt: String,
    #[serde(default)]
    pub working_directory: Option<String>,
    #[serde(default)]
    pub zone: ContextZone,
    #[serde(default)]
    pub allowed_zones: Vec<ContextZone>,
    #[serde(default)]
    pub allowed_scopes: Vec<String>,
    #[serde(default)]
    pub allowed_categories: Vec<MemoryCategory>,
    #[serde(default)]
    pub allowed_visibilities: Vec<MemoryVisibility>,
    #[serde(default)]
    pub profile: InjectionProfile,
    #[serde(default)]
    pub budget_tokens: Option<usize>,
    #[serde(default)]
    pub since_ts: Option<DateTime<Utc>>,
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LiveOperationalSummary {
    pub open_tasks_count: usize,
    pub overdue_tasks: Vec<String>,
    pub due_soon_tasks: Vec<String>,
    pub active_missions: Vec<String>,
    pub pending_approvals_count: usize,
    pub pending_clarifications_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TemporalCue {
    pub local_time_label: String,
    pub hours_since_last_interaction: Option<f32>,
    pub stale_open_loops_count: usize,
    pub upcoming_deadlines_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolvedContext {
    pub profile: InjectionProfile,
    pub zone: ContextZone,
    pub temporal: TemporalCue,
    pub snapshots: Vec<ContinuitySnapshot>,
    pub memories: Vec<ScoredMemory>,
    pub open_loops: Vec<ScoredMemory>,
    pub entities: Vec<ContinuityEntity>,
    pub live_overlay: LiveOperationalSummary,
    pub resolution_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenderedContextInjection {
    pub prompt_block: String,
    pub token_estimate: usize,
    pub memory_ids: Vec<String>,
    pub snapshot_keys: Vec<String>,
    pub profile: InjectionProfile,
    pub latency_ms: u64,
    pub provenance_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContinuityStateBrief {
    pub zone: Option<ContextZone>,
    pub counts_by_category: HashMap<String, usize>,
    pub active_open_loops_count: usize,
    pub entities_count: usize,
    pub snapshots_count: usize,
    pub identity_summary: Option<String>,
    pub active_work_summary: Option<String>,
    pub top_open_loops: Vec<ContinuityMemory>,
    pub recent_decisions: Vec<ContinuityMemory>,
    pub last_maintenance_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContinuityPreviewRequest {
    pub prompt: String,
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub zone: Option<ContextZone>,
    #[serde(default)]
    pub profile: Option<InjectionProfile>,
    #[serde(default)]
    pub budget_tokens: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContinuityPreviewResponse {
    pub resolved: ResolvedContext,
    pub rendered: RenderedContextInjection,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MaintenanceReport {
    pub decayed_count: usize,
    pub stale_loops_bumped: usize,
    pub snapshots_refreshed: usize,
    pub wiki_pages_synced: usize,
    pub ran_at: DateTime<Utc>,
}

fn default_scope_global() -> String {
    "global".to_string()
}

fn default_query_limit() -> usize {
    50
}

fn deserialize_double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Deserialize::deserialize(deserializer).map(Some)
}

const ENTERPRISE_PATH_HINTS: &[&str] = &[
    "corp",
    "enterprise",
    "company",
    "work",
    "client",
    "clients",
    "internal",
    "prod",
    "production",
    "org",
    "azure-devops",
    "jira",
    "confluence",
];

const PERSONAL_PATH_HINTS: &[&str] = &[
    "personal",
    "private",
    "homelab",
    "home-lab",
    "journal",
    "diary",
    "family",
    "hobby",
    "hobbies",
    "side-project",
    "sideprojects",
    "side-projects",
];

const GENERIC_DIR_NAMES: &[&str] = &[
    "users",
    "user",
    "home",
    "github",
    "git",
    "repos",
    "repo",
    "projects",
    "project",
    "work",
    "workspace",
    "workspaces",
    "code",
    "dev",
    "src",
    "tmp",
    "temp",
    "desktop",
    "documents",
    "downloads",
];

/// Normalize an arbitrary repository, project, or directory name into a lowercase slug.
pub fn slugify_scope(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    out.trim_end_matches('-').to_string()
}

/// Infer the active `ContextZone` from working directory, explicit scope hint, and configured default.
pub fn infer_zone_from_context(
    working_directory: Option<&str>,
    scope: Option<&str>,
    default_zone: &str,
) -> ContextZone {
    if let Some(sc) = scope.map(str::trim).filter(|s| !s.is_empty()) {
        let lower = sc.to_ascii_lowercase();
        if lower == "enterprise"
            || lower.starts_with("enterprise:")
            || lower.starts_with("work:")
            || lower.starts_with("corp:")
            || lower.starts_with("company:")
        {
            return ContextZone::Enterprise;
        }
        if lower == "personal"
            || lower.starts_with("personal:")
            || lower.starts_with("private:")
            || lower.starts_with("home:")
        {
            return ContextZone::Personal;
        }
    }

    if let Some(wd) = working_directory.map(str::trim).filter(|s| !s.is_empty()) {
        for seg in wd.split(['/', '\\']) {
            let clean = seg.trim().to_ascii_lowercase();
            if clean.is_empty() {
                continue;
            }
            if PERSONAL_PATH_HINTS.iter().any(|h| clean == *h) {
                return ContextZone::Personal;
            }
            if ENTERPRISE_PATH_HINTS.iter().any(|h| clean == *h) {
                return ContextZone::Enterprise;
            }
        }
    }

    ContextZone::from_str_loose(default_zone)
}

/// Extract a stable project/repo scope (`project:<slug>`) from working directory or metadata.
pub fn infer_scope_from_context(working_directory: Option<&str>, metadata: &Value) -> String {
    if let Some(s) = metadata
        .get("scope")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return s.to_string();
    }
    for key in ["project", "repo", "repository"] {
        if let Some(v) = metadata
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let slug = slugify_scope(v);
            if !slug.is_empty() {
                return format!("project:{slug}");
            }
        }
    }

    let wd = working_directory
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            metadata
                .get("working_directory")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });

    if let Some(dir) = wd {
        if let Some(last) = dir
            .split(['/', '\\'])
            .map(str::trim)
            .filter(|seg| !seg.is_empty() && !seg.ends_with(':'))
            .last()
        {
            let slug = slugify_scope(last);
            if !slug.is_empty() && !GENERIC_DIR_NAMES.iter().any(|g| *g == slug) {
                return format!("project:{slug}");
            }
        }
    }

    "global".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn continuity_enums_serialize_snake_case_and_parse_loosely() {
        assert_eq!(
            serde_json::to_value(MemoryCategory::Procedural).unwrap(),
            json!("procedural")
        );
        assert_eq!(MemoryCategory::from_str_loose("open_loop"), MemoryCategory::Goal);
        assert_eq!(
            serde_json::to_value(MemoryStatus::Superseded).unwrap(),
            json!("superseded")
        );
        assert_eq!(MemoryStatus::from_str_loose("done"), MemoryStatus::Resolved);
        assert_eq!(
            serde_json::to_value(MemoryVisibility::SpecialistOnly).unwrap(),
            json!("specialist_only")
        );
        assert_eq!(
            MemoryVisibility::from_str_loose("specialist_only"),
            MemoryVisibility::SpecialistOnly
        );
        assert_eq!(
            serde_json::to_value(ContextZone::Enterprise).unwrap(),
            json!("enterprise")
        );
        assert_eq!(ContextZone::from_str_loose("work"), ContextZone::Enterprise);
        assert_eq!(
            serde_json::to_value(InjectionProfile::SwarmWorkerMinimal).unwrap(),
            json!("swarm_worker_minimal")
        );
        assert_eq!(
            InjectionProfile::SpokenExecutive.as_str(),
            "spoken_executive"
        );
    }

    #[test]
    fn update_request_double_option_distinguishes_absent_and_null() {
        let absent: UpdateContinuityMemoryRequest = serde_json::from_value(json!({})).unwrap();
        assert!(absent.due_at.is_none());

        let cleared: UpdateContinuityMemoryRequest =
            serde_json::from_value(json!({ "due_at": null })).unwrap();
        assert_eq!(cleared.due_at, Some(None));

        let set: UpdateContinuityMemoryRequest =
            serde_json::from_value(json!({ "due_at": "2026-06-01T12:00:00Z" })).unwrap();
        assert!(matches!(set.due_at, Some(Some(_))));
    }

    #[test]
    fn infer_zone_and_scope_from_context_heuristics() {
        assert_eq!(
            infer_zone_from_context(Some("D:\\corp\\billing-service"), None, "global"),
            ContextZone::Enterprise
        );
        assert_eq!(
            infer_zone_from_context(Some("/Users/me/personal/journal"), None, "enterprise"),
            ContextZone::Personal
        );
        assert_eq!(
            infer_zone_from_context(None, Some("enterprise:ops"), "personal"),
            ContextZone::Enterprise
        );
        assert_eq!(
            infer_zone_from_context(None, None, "enterprise"),
            ContextZone::Enterprise
        );
        assert_eq!(
            infer_scope_from_context(Some("D:\\Github\\Jarvis"), &json!({})),
            "project:jarvis"
        );
        assert_eq!(
            infer_scope_from_context(None, &json!({ "repo": "acme/payments-api" })),
            "project:acme-payments-api"
        );
    }
}
