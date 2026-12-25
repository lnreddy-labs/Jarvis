pub mod approvals;
pub mod continuity;
pub mod events;
pub mod memory;
pub mod migrations;
pub mod missions;
pub mod runs;
pub mod secrets;
pub mod standing_rules;
pub mod swarms;
pub mod tasks;
pub mod threads;
pub mod usage;

#[cfg(test)]
mod tests;

#[allow(unused_imports)]
pub use missions::{
    DeliverableListFilter, IdempotencyRecord, MissionListFilter, MissionRecoveryReport,
};
pub use tasks::parse_task_timestamp;
pub use threads::{
    derive_thread_title_from_prompt, is_generic_thread_title, sanitize_llm_thread_title,
};

use anyhow::{Context, Result};
use chrono::{DateTime, Duration as ChronoDuration, Local, NaiveDate, NaiveDateTime, TimeZone, Utc};
use jarvis_core::{
    ActionCategory, AgentUsageBreakdown, ApprovalRecord, ApprovalStatus, ArchetypeId,
    AttachmentRecord, AutonomyTier, BudgetBreachInfo, BusEvent, ClarificationRecord,
    ContextUsageSnapshot, CorrelationContext, CreateMissionDeliverableRequest,
    CreateStandingRuleRequest, CreateTaskItem, DailyUsageBucket, DeliverableKind,
    DeliverableStatus, EventKind, ExternalThreadRecord, GlobalUsageResponse, MessageRecord,
    MissionBudget, MissionDeliverable, MissionEventRecord, MissionMode, MissionRecord,
    MissionSource, MissionStatus, MissionStepKind, MissionStepRecord, MissionStepStatus,
    MissionUsageBreakdown, MissionUsageSnapshot, ModelUsageBreakdown, RiskLevel, RunRecord,
    RunStatus, StandingRuleRecord, SubagentRunRecord, SubagentToolCallRecord, SwarmMessageRecord,
    SwarmRecord, SwarmWorkerRecord, TaskListSummary, TaskRecord, ThreadRecord,
    ThreadUsageRankItem, ThreadUsageResponse, UpdateMissionDeliverableRequest,
    UpdateStandingRuleRequest, UpdateTaskRequest, UpdateThreadRequest, UsageSummary,
};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::Mutex;
use uuid::Uuid;

pub(crate) const MIGRATION_001: &str = include_str!("migrations/001_initial.sql");

#[derive(Debug, Clone, Default)]
pub struct CreateThreadOptions {
    pub harness: Option<String>,
    pub working_directory: Option<String>,
    pub permission_mode: Option<String>,
    pub agent_mode: Option<String>,
    pub enabled_mcp_servers: Option<Vec<String>>,
    pub model: Option<String>,
}

#[derive(Debug, Clone)]
pub struct UsageRecordInput {
    pub thread_id: String,
    pub run_id: String,
    pub agent_id: String,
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
    pub premium_cost: Option<f64>,
    pub nano_aiu: Option<f64>,
    pub ai_credits_status: Option<String>,
    pub duration_ms: Option<u64>,
    pub api_call_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryRecord {
    pub id: String,
    pub scope: String,
    pub key: String,
    pub value: String,
    pub embedding_model: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct EncryptedSecretRow {
    pub name: String,
    pub scope: String,
    pub description: String,
    pub nonce: Vec<u8>,
    pub ciphertext: Vec<u8>,
    pub masked_hint: String,
    #[allow(dead_code)]
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Default)]
pub struct TaskQueryFilter {
    /// `"open"` (default: `todo`, `in_progress`, `waiting`), `"all"`, or an exact status.
    pub status: Option<String>,
    pub overdue_only: bool,
    pub due_before: Option<DateTime<Utc>>,
    pub due_after: Option<DateTime<Utc>>,
    pub no_due_date: bool,
    pub priority: Option<String>,
    pub project: Option<String>,
    pub tag: Option<String>,
    pub search: Option<String>,
    pub limit: Option<usize>,
}

pub struct Database {
    pub(super) conn: Mutex<Connection>,
}

impl Database {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).with_context(|| {
                    format!("failed to create database directory {}", parent.display())
                })?;
            }
        }

        let conn = Connection::open(path)
            .with_context(|| format!("failed to open SQLite database at {}", path.display()))?;

        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;",
        )?;

        conn.execute_batch(MIGRATION_001)
            .context("failed to apply 001_initial.sql migration")?;

        migrations::apply_additive_migrations(&conn)
            .context("failed to apply additive schema migrations")?;

        Ok(Self {
            conn: Mutex::new(conn),
        })
    }
}

pub(super) fn parse_dt(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s)
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now())
}

pub(super) fn normalize_permission_mode(raw: Option<&str>) -> String {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("allow-all") | Some("allow_all") | Some("autopilot") | Some("auto") => {
            "allow-all".to_string()
        }
        Some("assisted") => "assisted".to_string(),
        _ => "manual".to_string(),
    }
}

pub(super) fn normalize_agent_mode(raw: Option<&str>) -> String {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("plan") => "plan".to_string(),
        Some("autopilot") => "autopilot".to_string(),
        _ => "interactive".to_string(),
    }
}
