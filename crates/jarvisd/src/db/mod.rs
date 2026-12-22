use anyhow::{Context, Result};
use chrono::{DateTime, Duration as ChronoDuration, Local, NaiveDate, NaiveDateTime, TimeZone, Utc};
use jarvis_core::{
    AgentUsageBreakdown, ApprovalRecord, ApprovalStatus, AttachmentRecord, BusEvent,
    ClarificationRecord, ContextUsageSnapshot, CorrelationContext, CreateTaskItem,
    DailyUsageBucket, EventKind, ExternalThreadRecord, GlobalUsageResponse, MessageRecord,
    ModelUsageBreakdown, RunRecord, RunStatus, SubagentRunRecord, SubagentToolCallRecord,
    SwarmMessageRecord, SwarmRecord, SwarmWorkerRecord, TaskListSummary, TaskRecord, ThreadRecord,
    ThreadUsageRankItem, ThreadUsageResponse, UpdateTaskRequest, UpdateThreadRequest, UsageSummary,
};
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::Mutex;
use uuid::Uuid;

const MIGRATION_001: &str = include_str!("migrations/001_initial.sql");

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
    conn: Mutex<Connection>,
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

        apply_additive_migrations(&conn).context("failed to apply additive schema migrations")?;

        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    #[allow(dead_code)]
    pub fn create_thread(&self, agent_id: &str, title: &str) -> Result<ThreadRecord> {
        let cwd = std::env::current_dir()
            .ok()
            .map(|p| p.to_string_lossy().to_string());
        self.create_thread_with_options(
            agent_id,
            title,
            CreateThreadOptions::default(),
            cwd.as_deref(),
            &[],
        )
    }

    pub fn create_thread_with_options(
        &self,
        agent_id: &str,
        title: &str,
        opts: CreateThreadOptions,
        default_workdir: Option<&str>,
        default_mcp_servers: &[String],
    ) -> Result<ThreadRecord> {
        let now = Utc::now();
        let harness = opts
            .harness
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "copilot".to_string());
        let permission_mode = normalize_permission_mode(opts.permission_mode.as_deref());
        let agent_mode = normalize_agent_mode(opts.agent_mode.as_deref());
        let working_directory = opts
            .working_directory
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                default_workdir
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string())
            })
            .or_else(|| {
                std::env::current_dir()
                    .ok()
                    .map(|p| p.to_string_lossy().to_string())
            });
        let enabled_mcp_servers = opts
            .enabled_mcp_servers
            .unwrap_or_else(|| default_mcp_servers.to_vec());
        let model = opts
            .model
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let record = ThreadRecord {
            id: Uuid::new_v4().to_string(),
            agent_id: agent_id.to_string(),
            title: title.to_string(),
            status: "active".to_string(),
            harness,
            harness_session_id: None,
            working_directory,
            permission_mode,
            agent_mode,
            enabled_mcp_servers,
            model,
            created_at: now,
            updated_at: now,
        };
        let mcp_json = serde_json::to_string(&record.enabled_mcp_servers)?;
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute(
            "INSERT INTO threads (
                id, agent_id, title, status, harness, harness_session_id,
                working_directory, permission_mode, agent_mode, enabled_mcp_servers_json, model,
                created_at, updated_at
             )
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            params![
                record.id,
                record.agent_id,
                record.title,
                record.status,
                record.harness,
                record.harness_session_id,
                record.working_directory,
                record.permission_mode,
                record.agent_mode,
                mcp_json,
                record.model,
                record.created_at.to_rfc3339(),
                record.updated_at.to_rfc3339(),
            ],
        )?;
        Ok(record)
    }

    #[allow(dead_code)]
    pub fn get_or_create_default_thread(
        &self,
        agent_id: &str,
        default_title: &str,
    ) -> Result<ThreadRecord> {
        let cwd = std::env::current_dir()
            .ok()
            .map(|p| p.to_string_lossy().to_string());
        self.get_or_create_default_thread_with_defaults(
            agent_id,
            default_title,
            cwd.as_deref(),
            &[],
        )
    }

    pub fn get_or_create_default_thread_with_defaults(
        &self,
        agent_id: &str,
        default_title: &str,
        default_workdir: Option<&str>,
        default_mcp_servers: &[String],
    ) -> Result<ThreadRecord> {
        {
            let conn = self.conn.lock().expect("db mutex poisoned");
            let mut stmt = conn.prepare(
                "SELECT id, agent_id, title, status, harness, harness_session_id,
                        working_directory, permission_mode, agent_mode, enabled_mcp_servers_json, model,
                        created_at, updated_at
                 FROM threads
                 WHERE agent_id = ?1 AND status != 'deleted'
                 ORDER BY updated_at DESC
                 LIMIT 1",
            )?;
            let existing = stmt
                .query_row(params![agent_id], row_to_thread)
                .optional()?;
            if let Some(thread) = existing {
                return Ok(thread);
            }
        }
        self.create_thread_with_options(
            agent_id,
            default_title,
            CreateThreadOptions::default(),
            default_workdir,
            default_mcp_servers,
        )
    }

    /// Fetch a visible (non-deleted) thread. Soft-deleted threads return `None`.
    pub fn get_thread(&self, thread_id: &str) -> Result<Option<ThreadRecord>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT id, agent_id, title, status, harness, harness_session_id,
                    working_directory, permission_mode, agent_mode, enabled_mcp_servers_json, model,
                    created_at, updated_at
             FROM threads WHERE id = ?1 AND status != 'deleted'",
        )?;
        let res = stmt
            .query_row(params![thread_id], row_to_thread)
            .optional()?;
        Ok(res)
    }

    /// Fetch a thread regardless of status (including soft-deleted threads), for audit/usage.
    #[allow(dead_code)]
    pub fn get_thread_any_status(&self, thread_id: &str) -> Result<Option<ThreadRecord>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT id, agent_id, title, status, harness, harness_session_id,
                    working_directory, permission_mode, agent_mode, enabled_mcp_servers_json, model,
                    created_at, updated_at
             FROM threads WHERE id = ?1",
        )?;
        let res = stmt
            .query_row(params![thread_id], row_to_thread)
            .optional()?;
        Ok(res)
    }

    pub fn list_threads(&self) -> Result<Vec<ThreadRecord>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT id, agent_id, title, status, harness, harness_session_id,
                    working_directory, permission_mode, agent_mode, enabled_mcp_servers_json, model,
                    created_at, updated_at
             FROM threads
             WHERE status != 'deleted'
             ORDER BY updated_at DESC
             LIMIT 100",
        )?;
        let rows = stmt.query_map([], row_to_thread)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn update_thread(
        &self,
        thread_id: &str,
        patch: &UpdateThreadRequest,
    ) -> Result<Option<ThreadRecord>> {
        let Some(mut current) = self.get_thread(thread_id)? else {
            return Ok(None);
        };

        if let Some(title) = patch.title.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            current.title = title.to_string();
        }
        if let Some(workdir) = patch.working_directory.as_deref() {
            let trimmed = workdir.trim();
            current.working_directory = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            };
        }
        if let Some(mode) = patch.permission_mode.as_deref() {
            current.permission_mode = normalize_permission_mode(Some(mode));
        }
        if let Some(mode) = patch.agent_mode.as_deref() {
            current.agent_mode = normalize_agent_mode(Some(mode));
        }
        if let Some(servers) = patch.enabled_mcp_servers.as_ref() {
            current.enabled_mcp_servers = servers.clone();
        }
        if let Some(model) = patch.model.as_deref() {
            let trimmed = model.trim();
            current.model = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            };
        }

        current.updated_at = Utc::now();
        let mcp_json = serde_json::to_string(&current.enabled_mcp_servers)?;

        {
            let conn = self.conn.lock().expect("db mutex poisoned");
            conn.execute(
                "UPDATE threads
                 SET title = ?1,
                     working_directory = ?2,
                     permission_mode = ?3,
                     agent_mode = ?4,
                     enabled_mcp_servers_json = ?5,
                     model = ?6,
                     updated_at = ?7
                 WHERE id = ?8",
                params![
                    current.title,
                    current.working_directory,
                    current.permission_mode,
                    current.agent_mode,
                    mcp_json,
                    current.model,
                    current.updated_at.to_rfc3339(),
                    thread_id,
                ],
            )?;
        }

        Ok(Some(current))
    }

    /// Soft-delete a thread: it disappears from all thread listings/lookups, but the row (and
    /// therefore its `usage_records`, runs, and messages) is preserved so usage/billing history
    /// never disappears. Returns the thread as it was before deletion (including its harness
    /// session id so callers can tear the session down).
    pub fn delete_thread(&self, thread_id: &str) -> Result<Option<ThreadRecord>> {
        let existing = self.get_thread(thread_id)?;
        if existing.is_none() {
            return Ok(None);
        }
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute("DELETE FROM events WHERE thread_id = ?1", params![thread_id])?;
        let changed = conn.execute(
            "UPDATE threads
             SET status = 'deleted', harness_session_id = NULL, updated_at = ?1
             WHERE id = ?2 AND status != 'deleted'",
            params![now, thread_id],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        Ok(existing)
    }

    /// Thread id -> display title for every thread (all statuses). Soft-deleted threads are
    /// suffixed with ` (deleted)` so historical traces/usage stay readable.
    pub fn list_thread_titles_map(&self) -> Result<std::collections::HashMap<String, String>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT id,
                    CASE WHEN status = 'deleted' THEN title || ' (deleted)' ELSE title END
             FROM threads",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut map = std::collections::HashMap::new();
        for r in rows {
            let (id, title) = r?;
            map.insert(id, title);
        }
        Ok(map)
    }

    pub fn get_latest_user_prompt_for_thread(&self, thread_id: &str) -> Result<Option<String>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.query_row(
            "SELECT content FROM messages
             WHERE thread_id = ?1 AND role = 'user'
             ORDER BY created_at DESC
             LIMIT 1",
            params![thread_id],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn update_thread_title_preserve_time(
        &self,
        thread_id: &str,
        title: &str,
    ) -> Result<bool> {
        let clean = title.trim();
        if clean.is_empty() {
            return Ok(false);
        }
        let conn = self.conn.lock().expect("db mutex poisoned");
        let changed = conn.execute(
            "UPDATE threads SET title = ?1 WHERE id = ?2",
            params![clean, thread_id],
        )?;
        Ok(changed > 0)
    }

    /// Backfill existing threads that still have generic placeholder titles ("Jarvis", "New thread")
    /// using a clean derived title from their first user message, without altering timestamps.
    pub fn backfill_generic_thread_titles(&self) -> Result<usize> {
        let candidates: Vec<(String, String)> = {
            let conn = self.conn.lock().expect("db mutex poisoned");
            let mut stmt = conn.prepare(
                "SELECT id, title FROM threads
                 WHERE LOWER(TRIM(title)) IN ('jarvis', 'jarvis session', 'new thread', 'new chat', 'new session')",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            out
        };

        let mut updated = 0usize;
        for (thread_id, _) in candidates {
            let first_user_msg: Option<String> = {
                let conn = self.conn.lock().expect("db mutex poisoned");
                conn.query_row(
                    "SELECT content FROM messages
                     WHERE thread_id = ?1 AND role = 'user'
                     ORDER BY created_at ASC
                     LIMIT 1",
                    params![&thread_id],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
            };

            let Some(prompt) = first_user_msg else {
                // Empty generic thread: normalize "Jarvis" -> "New thread"
                let _ = self.update_thread_title_preserve_time(&thread_id, "New thread");
                continue;
            };

            if prompt.trim_start().starts_with("Proactive `") {
                continue;
            }

            let derived = derive_thread_title_from_prompt(&prompt);
            if !derived.is_empty() && !is_generic_thread_title(&derived) {
                if self.update_thread_title_preserve_time(&thread_id, &derived)? {
                    updated += 1;
                }
            }
        }
        Ok(updated)
    }

    pub fn set_thread_harness_session_id(
        &self,
        thread_id: &str,
        session_id: Option<&str>,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute(
            "UPDATE threads SET harness_session_id = ?1, updated_at = ?2 WHERE id = ?3",
            params![session_id, now, thread_id],
        )?;
        Ok(())
    }

    pub fn append_message(
        &self,
        thread_id: &str,
        role: &str,
        content: &str,
        tool_name: Option<String>,
        tool_args: Option<Value>,
    ) -> Result<MessageRecord> {
        self.append_message_with_reasoning(thread_id, role, content, None, tool_name, tool_args)
    }

    pub fn append_message_with_agent(
        &self,
        thread_id: &str,
        role: &str,
        content: &str,
        agent_id: Option<String>,
        reasoning_text: Option<String>,
        tool_name: Option<String>,
        tool_args: Option<Value>,
    ) -> Result<MessageRecord> {
        self.append_message_full_with_agent(
            thread_id,
            role,
            content,
            agent_id,
            reasoning_text,
            tool_name,
            tool_args,
            Vec::new(),
        )
    }

    pub fn append_message_with_reasoning(
        &self,
        thread_id: &str,
        role: &str,
        content: &str,
        reasoning_text: Option<String>,
        tool_name: Option<String>,
        tool_args: Option<Value>,
    ) -> Result<MessageRecord> {
        self.append_message_full(
            thread_id,
            role,
            content,
            reasoning_text,
            tool_name,
            tool_args,
            Vec::new(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn append_message_full(
        &self,
        thread_id: &str,
        role: &str,
        content: &str,
        reasoning_text: Option<String>,
        tool_name: Option<String>,
        tool_args: Option<Value>,
        attachments: Vec<AttachmentRecord>,
    ) -> Result<MessageRecord> {
        self.append_message_full_with_agent(
            thread_id,
            role,
            content,
            None,
            reasoning_text,
            tool_name,
            tool_args,
            attachments,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn append_message_full_with_agent(
        &self,
        thread_id: &str,
        role: &str,
        content: &str,
        agent_id: Option<String>,
        reasoning_text: Option<String>,
        tool_name: Option<String>,
        tool_args: Option<Value>,
        attachments: Vec<AttachmentRecord>,
    ) -> Result<MessageRecord> {
        let now = Utc::now();
        let cleaned_agent_id = agent_id
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let cleaned_reasoning = reasoning_text
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let record = MessageRecord {
            id: Uuid::new_v4().to_string(),
            thread_id: thread_id.to_string(),
            role: role.to_string(),
            content: content.to_string(),
            agent_id: cleaned_agent_id,
            reasoning_text: cleaned_reasoning,
            tool_name,
            tool_args,
            attachments,
            created_at: now,
        };
        let tool_args_json = record
            .tool_args
            .as_ref()
            .map(|v| serde_json::to_string(v).unwrap_or_default());
        let attachments_json = if record.attachments.is_empty() {
            None
        } else {
            serde_json::to_string(&record.attachments).ok()
        };

        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute(
            "INSERT INTO messages (id, thread_id, role, content, agent_id, reasoning_text, tool_name, tool_args_json, attachments_json, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                record.id,
                record.thread_id,
                record.role,
                record.content,
                record.agent_id,
                record.reasoning_text,
                record.tool_name,
                tool_args_json,
                attachments_json,
                record.created_at.to_rfc3339(),
            ],
        )?;
        conn.execute(
            "UPDATE threads SET updated_at = ?1 WHERE id = ?2",
            params![now.to_rfc3339(), thread_id],
        )?;
        Ok(record)
    }

    pub fn list_messages(&self, thread_id: &str, limit: usize) -> Result<Vec<MessageRecord>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT id, thread_id, role, content, tool_name, tool_args_json, created_at, reasoning_text, attachments_json, agent_id
             FROM messages
             WHERE thread_id = ?1
             ORDER BY created_at ASC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![thread_id, limit as i64], |row| {
            let tool_args_str: Option<String> = row.get(5)?;
            let tool_args = tool_args_str.and_then(|s| serde_json::from_str(&s).ok());
            let reasoning_text: Option<String> = row
                .get::<_, Option<String>>(7)?
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let attachments_str: Option<String> = row.get(8)?;
            let attachments: Vec<AttachmentRecord> = attachments_str
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default();
            let agent_id: Option<String> = row
                .get::<_, Option<String>>(9)?
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            Ok(MessageRecord {
                id: row.get(0)?,
                thread_id: row.get(1)?,
                role: row.get(2)?,
                content: row.get(3)?,
                agent_id,
                reasoning_text,
                tool_name: row.get(4)?,
                tool_args,
                attachments,
                created_at: parse_dt(&row.get::<_, String>(6)?),
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    #[allow(dead_code)]
    pub fn create_run(
        &self,
        agent_id: &str,
        thread_id: &str,
        correlation_id: &str,
        trigger_source: &str,
    ) -> Result<RunRecord> {
        self.create_run_with_meta(agent_id, thread_id, correlation_id, trigger_source, false, 0)
    }

    pub fn create_run_with_meta(
        &self,
        agent_id: &str,
        thread_id: &str,
        correlation_id: &str,
        trigger_source: &str,
        dry_run: bool,
        hop_count: u8,
    ) -> Result<RunRecord> {
        let now = Utc::now();
        let record = RunRecord {
            id: Uuid::new_v4().to_string(),
            agent_id: agent_id.to_string(),
            thread_id: thread_id.to_string(),
            correlation_id: correlation_id.to_string(),
            trigger_source: trigger_source.to_string(),
            dry_run,
            hop_count,
            status: RunStatus::Running,
            steps_taken: 0,
            duration_ms: None,
            usage: None,
            error: None,
            started_at: now,
            finished_at: None,
        };
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute(
            "INSERT INTO runs (id, agent_id, thread_id, correlation_id, trigger_source, dry_run, hop_count, status, steps_taken, started_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0, ?9)",
            params![
                record.id,
                record.agent_id,
                record.thread_id,
                record.correlation_id,
                record.trigger_source,
                if record.dry_run { 1i64 } else { 0i64 },
                record.hop_count as i64,
                record.status.as_str(),
                record.started_at.to_rfc3339(),
            ],
        )?;
        Ok(record)
    }

    pub fn update_run(
        &self,
        run_id: &str,
        status: RunStatus,
        steps_taken: usize,
        error: Option<String>,
    ) -> Result<()> {
        let finished_at = match status {
            RunStatus::Completed | RunStatus::Failed | RunStatus::Canceled => {
                Some(Utc::now().to_rfc3339())
            }
            _ => None,
        };
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute(
            "UPDATE runs
             SET status = ?1, steps_taken = ?2, error = ?3, finished_at = COALESCE(?4, finished_at)
             WHERE id = ?5",
            params![
                status.as_str(),
                steps_taken as i64,
                error,
                finished_at,
                run_id,
            ],
        )?;
        Ok(())
    }

    pub fn list_runs(&self, limit: usize) -> Result<Vec<RunRecord>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT id, agent_id, thread_id, correlation_id, trigger_source, status, steps_taken, error, started_at, finished_at, dry_run, hop_count
             FROM runs
             WHERE thread_id NOT IN (SELECT id FROM threads WHERE status = 'deleted')
             ORDER BY started_at DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], row_to_run)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        drop(stmt);
        attach_run_usage(&conn, &mut out)?;
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_approval_with_id(
        &self,
        id: &str,
        run_id: &str,
        thread_id: &str,
        agent_id: &str,
        tool_name: &str,
        tool_args: Value,
        reason: &str,
    ) -> Result<ApprovalRecord> {
        let now = Utc::now();
        let record = ApprovalRecord {
            id: id.to_string(),
            run_id: run_id.to_string(),
            thread_id: thread_id.to_string(),
            agent_id: agent_id.to_string(),
            tool_name: tool_name.to_string(),
            tool_args,
            reason: reason.to_string(),
            status: ApprovalStatus::Pending,
            decision_note: None,
            created_at: now,
            decided_at: None,
        };
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute(
            "INSERT INTO approvals (id, run_id, thread_id, agent_id, tool_name, tool_args_json, reason, status, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending', ?8)",
            params![
                record.id,
                record.run_id,
                record.thread_id,
                record.agent_id,
                record.tool_name,
                serde_json::to_string(&record.tool_args)?,
                record.reason,
                record.created_at.to_rfc3339(),
            ],
        )?;
        Ok(record)
    }

    pub fn decide_approval(
        &self,
        approval_id: &str,
        approved: bool,
        note: Option<String>,
    ) -> Result<Option<ApprovalRecord>> {
        let status = if approved {
            ApprovalStatus::Approved
        } else {
            ApprovalStatus::Rejected
        };
        let now = Utc::now();
        {
            let conn = self.conn.lock().expect("db mutex poisoned");
            let updated = conn.execute(
                "UPDATE approvals
                 SET status = ?1, decision_note = ?2, decided_at = ?3
                 WHERE id = ?4 AND status = 'pending'",
                params![status.as_str(), note, now.to_rfc3339(), approval_id],
            )?;
            if updated == 0 {
                return Ok(None);
            }
        }
        self.get_approval(approval_id)
    }

    pub fn get_approval(&self, approval_id: &str) -> Result<Option<ApprovalRecord>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT id, run_id, thread_id, agent_id, tool_name, tool_args_json, reason, status, decision_note, created_at, decided_at
             FROM approvals WHERE id = ?1",
        )?;
        let res = stmt
            .query_row(params![approval_id], |row| {
                let args_str: String = row.get(5)?;
                let decided_str: Option<String> = row.get(10)?;
                Ok(ApprovalRecord {
                    id: row.get(0)?,
                    run_id: row.get(1)?,
                    thread_id: row.get(2)?,
                    agent_id: row.get(3)?,
                    tool_name: row.get(4)?,
                    tool_args: serde_json::from_str(&args_str).unwrap_or(Value::Null),
                    reason: row.get(6)?,
                    status: ApprovalStatus::from_db(&row.get::<_, String>(7)?),
                    decision_note: row.get(8)?,
                    created_at: parse_dt(&row.get::<_, String>(9)?),
                    decided_at: decided_str.map(|s| parse_dt(&s)),
                })
            })
            .optional()?;
        Ok(res)
    }

    pub fn list_approvals(&self, only_pending: bool) -> Result<Vec<ApprovalRecord>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let sql = if only_pending {
            "SELECT id, run_id, thread_id, agent_id, tool_name, tool_args_json, reason, status, decision_note, created_at, decided_at
             FROM approvals WHERE status = 'pending' ORDER BY created_at DESC LIMIT 100"
        } else {
            "SELECT id, run_id, thread_id, agent_id, tool_name, tool_args_json, reason, status, decision_note, created_at, decided_at
             FROM approvals ORDER BY created_at DESC LIMIT 100"
        };
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt.query_map([], |row| {
            let args_str: String = row.get(5)?;
            let decided_str: Option<String> = row.get(10)?;
            Ok(ApprovalRecord {
                id: row.get(0)?,
                run_id: row.get(1)?,
                thread_id: row.get(2)?,
                agent_id: row.get(3)?,
                tool_name: row.get(4)?,
                tool_args: serde_json::from_str(&args_str).unwrap_or(Value::Null),
                reason: row.get(6)?,
                status: ApprovalStatus::from_db(&row.get::<_, String>(7)?),
                decision_note: row.get(8)?,
                created_at: parse_dt(&row.get::<_, String>(9)?),
                decided_at: decided_str.map(|s| parse_dt(&s)),
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn count_pending_approvals(&self) -> Result<usize> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM approvals WHERE status = 'pending'",
            [],
            |row| row.get(0),
        )?;
        Ok(count.max(0) as usize)
    }

    pub fn insert_event(&self, event: &BusEvent) -> Result<()> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute(
            "INSERT INTO events (id, topic, kind, agent_id, thread_id, run_id, correlation_id, hop_count, causation_event_id, payload_json, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                event.id,
                event.topic,
                serde_json::to_string(&event.kind)?.trim_matches('"'),
                event.agent_id,
                event.thread_id,
                event.run_id,
                event.correlation.correlation_id,
                event.correlation.hop_count as i64,
                event.correlation.causation_event_id,
                serde_json::to_string(&event.payload)?,
                event.created_at.to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    pub fn list_events(&self, limit: usize) -> Result<Vec<BusEvent>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT id, topic, kind, agent_id, thread_id, run_id, correlation_id, hop_count, causation_event_id, payload_json, created_at
             FROM events
             ORDER BY created_at DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |row| {
            let kind_str: String = row.get(2)?;
            let kind: EventKind = serde_json::from_str(&format!("\"{kind_str}\""))
                .unwrap_or(EventKind::CustomTopic);
            let payload_str: String = row.get(9)?;
            Ok(BusEvent {
                id: row.get(0)?,
                topic: row.get(1)?,
                kind,
                agent_id: row.get(3)?,
                thread_id: row.get(4)?,
                run_id: row.get(5)?,
                correlation: CorrelationContext {
                    correlation_id: row.get(6)?,
                    hop_count: row.get::<_, i64>(7)?.clamp(0, 255) as u8,
                    causation_event_id: row.get(8)?,
                },
                payload: serde_json::from_str(&payload_str).unwrap_or(Value::Null),
                created_at: parse_dt(&row.get::<_, String>(10)?),
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn list_memories(&self, scope: &str) -> Result<Vec<(String, String)>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT key, value FROM memories WHERE scope = ?1 OR scope IN ('global', 'workspace') ORDER BY updated_at DESC LIMIT 30",
        )?;
        let rows = stmt.query_map(params![scope], |row| Ok((row.get(0)?, row.get(1)?)))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn list_all_memories(&self, limit: usize) -> Result<Vec<MemoryRecord>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT id, scope, key, value, updated_at
             FROM memories
             ORDER BY updated_at DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |row| {
            let updated_at = parse_dt(&row.get::<_, String>(4)?);
            Ok(MemoryRecord {
                id: row.get(0)?,
                scope: row.get(1)?,
                key: row.get(2)?,
                value: row.get(3)?,
                embedding_model: None,
                created_at: updated_at,
                updated_at,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn upsert_memory_record(
        &self,
        scope: &str,
        key: &str,
        value: &str,
    ) -> Result<MemoryRecord> {
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        let new_id = Uuid::new_v4().to_string();
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute(
            "INSERT INTO memories (id, scope, key, value, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(scope, key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            params![new_id, scope, key, value, now_str],
        )?;
        let mut stmt = conn.prepare(
            "SELECT id, scope, key, value, updated_at
             FROM memories
             WHERE scope = ?1 AND key = ?2",
        )?;
        let record = stmt.query_row(params![scope, key], |row| {
            let updated_at = parse_dt(&row.get::<_, String>(4)?);
            Ok(MemoryRecord {
                id: row.get(0)?,
                scope: row.get(1)?,
                key: row.get(2)?,
                value: row.get(3)?,
                embedding_model: None,
                created_at: updated_at,
                updated_at,
            })
        })?;
        Ok(record)
    }

    pub fn delete_memory(&self, id: &str) -> Result<bool> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let affected = conn.execute("DELETE FROM memories WHERE id = ?1", params![id])?;
        Ok(affected > 0)
    }

    pub fn delete_memory_by_key(&self, scope: &str, key: &str) -> Result<bool> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let affected = conn.execute(
            "DELETE FROM memories WHERE scope = ?1 AND key = ?2",
            params![scope, key],
        )?;
        Ok(affected > 0)
    }

    pub fn count_messages_by_thread(&self) -> Result<std::collections::HashMap<String, usize>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut stmt =
            conn.prepare("SELECT thread_id, COUNT(*) FROM messages GROUP BY thread_id")?;
        let rows = stmt.query_map([], |row| {
            let tid: String = row.get(0)?;
            let count: i64 = row.get(1)?;
            Ok((tid, count.max(0) as usize))
        })?;
        let mut out = std::collections::HashMap::new();
        for r in rows {
            let (tid, count) = r?;
            out.insert(tid, count);
        }
        Ok(out)
    }

    pub fn search_memories(
        &self,
        query: &str,
        scope: Option<&str>,
        limit: usize,
    ) -> Result<Vec<MemoryRecord>> {
        let q_lower = query.trim().to_ascii_lowercase();
        let all = {
            let conn = self.conn.lock().expect("db mutex poisoned");
            let mut out = Vec::new();
            if let Some(sc) = scope.filter(|s| !s.trim().is_empty()) {
                let mut stmt = conn.prepare(
                    "SELECT id, scope, key, value, updated_at
                     FROM memories
                     WHERE scope = ?1 OR scope IN ('global', 'workspace')
                     ORDER BY updated_at DESC
                     LIMIT 500",
                )?;
                let rows = stmt.query_map(params![sc], |row| {
                    let updated_at = parse_dt(&row.get::<_, String>(4)?);
                    Ok(MemoryRecord {
                        id: row.get(0)?,
                        scope: row.get(1)?,
                        key: row.get(2)?,
                        value: row.get(3)?,
                        embedding_model: None,
                        created_at: updated_at,
                        updated_at,
                    })
                })?;
                for r in rows {
                    out.push(r?);
                }
            } else {
                let mut stmt = conn.prepare(
                    "SELECT id, scope, key, value, updated_at
                     FROM memories
                     ORDER BY updated_at DESC
                     LIMIT 500",
                )?;
                let rows = stmt.query_map([], |row| {
                    let updated_at = parse_dt(&row.get::<_, String>(4)?);
                    Ok(MemoryRecord {
                        id: row.get(0)?,
                        scope: row.get(1)?,
                        key: row.get(2)?,
                        value: row.get(3)?,
                        embedding_model: None,
                        created_at: updated_at,
                        updated_at,
                    })
                })?;
                for r in rows {
                    out.push(r?);
                }
            }
            out
        };

        if q_lower.is_empty() {
            return Ok(all.into_iter().take(limit).collect());
        }

        let terms: Vec<String> = q_lower
            .split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_' && c != '.')
            .filter(|t| t.len() >= 2)
            .map(|t| t.to_string())
            .collect();
        let effective_terms = if terms.is_empty() {
            vec![q_lower.clone()]
        } else {
            terms
        };

        let mut scored: Vec<(f32, MemoryRecord)> = Vec::new();
        for rec in all {
            let key_lower = rec.key.to_ascii_lowercase();
            let val_lower = rec.value.to_ascii_lowercase();
            let scope_lower = rec.scope.to_ascii_lowercase();
            let mut score = 0.0f32;
            if key_lower.contains(&q_lower) {
                score += 6.0;
            }
            if val_lower.contains(&q_lower) {
                score += 4.0;
            }
            for term in &effective_terms {
                if key_lower.contains(term) {
                    score += 3.0;
                }
                if val_lower.contains(term) {
                    score += 1.5;
                }
                if scope_lower == *term {
                    score += 1.0;
                }
            }
            if score > 0.0 {
                scored.push((score, rec));
            }
        }

        scored.sort_by(|a, b| {
            b.0.partial_cmp(&a.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.1.updated_at.cmp(&a.1.updated_at))
        });
        Ok(scored.into_iter().take(limit).map(|(_, r)| r).collect())
    }

    pub fn count_memories(&self) -> Result<usize> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let count: i64 = conn.query_row("SELECT COUNT(*) FROM memories", [], |row| row.get(0))?;
        Ok(count.max(0) as usize)
    }

    pub fn create_clarification(
        &self,
        record: ClarificationRecord,
    ) -> Result<ClarificationRecord> {
        let options_json = serde_json::to_string(&record.options)?;
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute(
            "INSERT INTO clarifications (
                id, run_id, thread_id, parent_thread_id, parent_run_id, correlation_id,
                agent_id, agent_name, question, context, options_json, remember_key,
                status, answer, remembered, created_at, answered_at
             )
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
            params![
                record.id,
                record.run_id,
                record.thread_id,
                record.parent_thread_id,
                record.parent_run_id,
                record.correlation_id,
                record.agent_id,
                record.agent_name,
                record.question,
                record.context,
                options_json,
                record.remember_key,
                record.status,
                record.answer,
                if record.remembered { 1i64 } else { 0i64 },
                record.created_at.to_rfc3339(),
                record.answered_at.map(|dt| dt.to_rfc3339()),
            ],
        )?;
        Ok(record)
    }

    pub fn get_clarification(&self, id: &str) -> Result<Option<ClarificationRecord>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT id, run_id, thread_id, parent_thread_id, parent_run_id, correlation_id,
                    agent_id, agent_name, question, context, options_json, remember_key,
                    status, answer, remembered, created_at, answered_at
             FROM clarifications WHERE id = ?1",
        )?;
        let res = stmt
            .query_row(params![id], row_to_clarification)
            .optional()?;
        Ok(res)
    }

    pub fn list_clarifications(&self, pending_only: bool) -> Result<Vec<ClarificationRecord>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let sql = if pending_only {
            "SELECT id, run_id, thread_id, parent_thread_id, parent_run_id, correlation_id,
                    agent_id, agent_name, question, context, options_json, remember_key,
                    status, answer, remembered, created_at, answered_at
             FROM clarifications WHERE status = 'pending' ORDER BY created_at DESC LIMIT 100"
        } else {
            "SELECT id, run_id, thread_id, parent_thread_id, parent_run_id, correlation_id,
                    agent_id, agent_name, question, context, options_json, remember_key,
                    status, answer, remembered, created_at, answered_at
             FROM clarifications ORDER BY created_at DESC LIMIT 100"
        };
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt.query_map([], row_to_clarification)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn answer_clarification(
        &self,
        id: &str,
        answer: Option<String>,
        remembered: bool,
        dismissed: bool,
    ) -> Result<Option<ClarificationRecord>> {
        let status = if dismissed { "dismissed" } else { "answered" };
        let now = Utc::now().to_rfc3339();
        {
            let conn = self.conn.lock().expect("db mutex poisoned");
            let updated = conn.execute(
                "UPDATE clarifications
                 SET status = ?1, answer = ?2, remembered = ?3, answered_at = ?4
                 WHERE id = ?5 AND status = 'pending'",
                params![
                    status,
                    answer,
                    if remembered { 1i64 } else { 0i64 },
                    now,
                    id,
                ],
            )?;
            if updated == 0 {
                return Ok(None);
            }
        }
        self.get_clarification(id)
    }

    pub fn upsert_subagent_run(&self, record: &SubagentRunRecord) -> Result<()> {
        let tool_calls_json = serde_json::to_string(&record.tool_calls)?;
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute(
            "INSERT INTO subagent_runs (
                id, subagent_id, run_id, thread_id, parent_subagent_id, tool_call_id,
                name, display_name, agent_type, execution_mode, model,
                description, prompt, status, tool_calls_json, output_text, reasoning_text,
                error, total_tool_calls, total_tokens, duration_ms, started_at, finished_at
             )
             VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6,
                ?7, ?8, ?9, ?10, ?11,
                ?12, ?13, ?14, ?15, ?16, ?17,
                ?18, ?19, ?20, ?21, ?22, ?23
             )
             ON CONFLICT(id) DO UPDATE SET
                parent_subagent_id = COALESCE(excluded.parent_subagent_id, subagent_runs.parent_subagent_id),
                tool_call_id = COALESCE(excluded.tool_call_id, subagent_runs.tool_call_id),
                name = excluded.name,
                display_name = excluded.display_name,
                agent_type = COALESCE(excluded.agent_type, subagent_runs.agent_type),
                execution_mode = COALESCE(excluded.execution_mode, subagent_runs.execution_mode),
                model = COALESCE(excluded.model, subagent_runs.model),
                description = COALESCE(excluded.description, subagent_runs.description),
                prompt = COALESCE(excluded.prompt, subagent_runs.prompt),
                status = excluded.status,
                tool_calls_json = excluded.tool_calls_json,
                output_text = COALESCE(excluded.output_text, subagent_runs.output_text),
                reasoning_text = COALESCE(excluded.reasoning_text, subagent_runs.reasoning_text),
                error = COALESCE(excluded.error, subagent_runs.error),
                total_tool_calls = excluded.total_tool_calls,
                total_tokens = COALESCE(excluded.total_tokens, subagent_runs.total_tokens),
                duration_ms = COALESCE(excluded.duration_ms, subagent_runs.duration_ms),
                finished_at = COALESCE(excluded.finished_at, subagent_runs.finished_at)",
            params![
                record.id,
                record.subagent_id,
                record.run_id,
                record.thread_id,
                record.parent_subagent_id,
                record.tool_call_id,
                record.name,
                record.display_name,
                record.agent_type,
                record.execution_mode,
                record.model,
                record.description,
                record.prompt,
                record.status,
                tool_calls_json,
                record.output_text,
                record.reasoning_text,
                record.error,
                record.total_tool_calls as i64,
                record.total_tokens.map(|v| v as i64),
                record.duration_ms.map(|v| v as i64),
                record.started_at.to_rfc3339(),
                record.finished_at.map(|dt| dt.to_rfc3339()),
            ],
        )?;
        Ok(())
    }

    pub fn list_subagent_runs(
        &self,
        thread_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<SubagentRunRecord>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let capped = limit.clamp(1, 500) as i64;
        let mut out = Vec::new();
        if let Some(tid) = thread_id.map(str::trim).filter(|s| !s.is_empty()) {
            let mut stmt = conn.prepare(
                "SELECT id, subagent_id, run_id, thread_id, parent_subagent_id, tool_call_id,
                        name, display_name, agent_type, execution_mode, model,
                        description, prompt, status, tool_calls_json, output_text, reasoning_text,
                        error, total_tool_calls, total_tokens, duration_ms, started_at, finished_at
                 FROM subagent_runs
                 WHERE thread_id = ?1
                 ORDER BY started_at DESC
                 LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![tid, capped], row_to_subagent_run)?;
            for r in rows {
                out.push(r?);
            }
            drop(stmt);
        } else {
            let mut stmt = conn.prepare(
                "SELECT id, subagent_id, run_id, thread_id, parent_subagent_id, tool_call_id,
                        name, display_name, agent_type, execution_mode, model,
                        description, prompt, status, tool_calls_json, output_text, reasoning_text,
                        error, total_tool_calls, total_tokens, duration_ms, started_at, finished_at
                 FROM subagent_runs
                 ORDER BY started_at DESC
                 LIMIT ?1",
            )?;
            let rows = stmt.query_map(params![capped], row_to_subagent_run)?;
            for r in rows {
                out.push(r?);
            }
            drop(stmt);
        }
        attach_subagent_usage(&conn, &mut out)?;
        Ok(out)
    }

    pub fn get_subagent_run(&self, id: &str) -> Result<Option<SubagentRunRecord>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut rec = conn
            .query_row(
                "SELECT id, subagent_id, run_id, thread_id, parent_subagent_id, tool_call_id,
                        name, display_name, agent_type, execution_mode, model,
                        description, prompt, status, tool_calls_json, output_text, reasoning_text,
                        error, total_tool_calls, total_tokens, duration_ms, started_at, finished_at
                 FROM subagent_runs
                 WHERE id = ?1",
                params![id],
                row_to_subagent_run,
            )
            .optional()?;
        if let Some(ref mut item) = rec {
            attach_subagent_usage(&conn, std::slice::from_mut(item))?;
        }
        Ok(rec)
    }

    pub fn finalize_running_subagents_for_run(
        &self,
        run_id: &str,
        final_status: &str,
        error: Option<&str>,
    ) -> Result<Vec<SubagentRunRecord>> {
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT id, subagent_id, run_id, thread_id, parent_subagent_id, tool_call_id,
                    name, display_name, agent_type, execution_mode, model,
                    description, prompt, status, tool_calls_json, output_text, reasoning_text,
                    error, total_tool_calls, total_tokens, duration_ms, started_at, finished_at
             FROM subagent_runs
             WHERE run_id = ?1 AND status = 'running'",
        )?;
        let rows = stmt.query_map(params![run_id], row_to_subagent_run)?;
        let mut updated = Vec::new();
        for r in rows {
            let mut rec = r?;
            rec.status = final_status.to_string();
            if let Some(err) = error {
                if rec.error.is_none() {
                    rec.error = Some(err.to_string());
                }
            }
            rec.finished_at = Some(now);
            if rec.duration_ms.is_none() {
                let elapsed = (now - rec.started_at).num_milliseconds().max(0) as u64;
                rec.duration_ms = Some(elapsed);
            }
            for tc in &mut rec.tool_calls {
                if tc.status == "running" {
                    tc.status = if final_status == "completed" {
                        "completed".to_string()
                    } else {
                        "failed".to_string()
                    };
                    tc.finished_at = Some(now);
                }
            }
            let tc_json = serde_json::to_string(&rec.tool_calls)?;
            conn.execute(
                "UPDATE subagent_runs
                 SET status = ?2, error = ?3, tool_calls_json = ?4, duration_ms = ?5, finished_at = ?6
                 WHERE id = ?1",
                params![
                    rec.id,
                    rec.status,
                    rec.error,
                    tc_json,
                    rec.duration_ms.map(|v| v as i64),
                    now_str,
                ],
            )?;
            updated.push(rec);
        }
        Ok(updated)
    }

    pub fn get_run(&self, run_id: &str) -> Result<Option<RunRecord>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT id, agent_id, thread_id, correlation_id, trigger_source, status, steps_taken, error, started_at, finished_at, dry_run, hop_count
             FROM runs
             WHERE id = ?1",
        )?;
        let mut res = stmt.query_row(params![run_id], row_to_run).optional()?;
        drop(stmt);
        if let Some(ref mut run) = res {
            attach_run_usage(&conn, std::slice::from_mut(run))?;
        }
        Ok(res)
    }

    pub fn has_active_or_blocked_run_for_agent(&self, agent_id: &str) -> Result<Option<RunRecord>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT id, agent_id, thread_id, correlation_id, trigger_source, status, steps_taken, error, started_at, finished_at, dry_run, hop_count
             FROM runs
             WHERE agent_id = ?1 AND status IN ('running', 'waiting_approval', 'waiting_input', 'waiting_auth')
             ORDER BY started_at DESC
             LIMIT 1",
        )?;
        let res = stmt.query_row(params![agent_id], row_to_run).optional()?;
        Ok(res)
    }

    pub fn has_run_for_agent_since(
        &self,
        agent_id: &str,
        since: DateTime<Utc>,
    ) -> Result<bool> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let count: i64 = conn.query_row(
            "SELECT COUNT(1)
             FROM runs
             WHERE agent_id = ?1 AND started_at >= ?2",
            params![agent_id, since.to_rfc3339()],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }

    /// Startup crash recovery: mark orphaned `running` runs and subagents as failed/interrupted
    /// so single-flight scheduler locks and UI badges do not get stuck after a daemon restart.
    pub fn recover_orphaned_runs(&self) -> Result<usize> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().expect("db mutex poisoned");
        let reason = "Daemon restarted while run was in progress";
        let recovered = conn.execute(
            "UPDATE runs
             SET status = 'failed',
                 error = COALESCE(error, ?1),
                 finished_at = COALESCE(finished_at, ?2)
             WHERE status = 'running'",
            params![reason, now],
        )?;
        let _ = conn.execute(
            "UPDATE subagent_runs
             SET status = 'failed',
                 error = COALESCE(error, ?1),
                 finished_at = COALESCE(finished_at, ?2)
             WHERE status = 'running'",
            params![reason, now],
        );
        Ok(recovered)
    }

    pub fn get_external_thread(
        &self,
        source: &str,
        external_id: &str,
    ) -> Result<Option<ExternalThreadRecord>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT id, source, external_id, thread_id, run_id, agent_id, title, metadata_json, created_at, updated_at
             FROM external_threads
             WHERE source = ?1 AND external_id = ?2",
        )?;
        let res = stmt
            .query_row(params![source, external_id], row_to_external_thread)
            .optional()?;
        Ok(res)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_external_thread(
        &self,
        source: &str,
        external_id: &str,
        thread_id: &str,
        run_id: Option<&str>,
        agent_id: &str,
        title: Option<&str>,
        metadata: &Value,
    ) -> Result<ExternalThreadRecord> {
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        let meta_json = serde_json::to_string(metadata).unwrap_or_else(|_| "{}".to_string());
        let id = Uuid::new_v4().to_string();
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute(
            "INSERT INTO external_threads (id, source, external_id, thread_id, run_id, agent_id, title, metadata_json, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)
             ON CONFLICT(source, external_id) DO UPDATE SET
               thread_id = excluded.thread_id,
               run_id = COALESCE(excluded.run_id, external_threads.run_id),
               agent_id = excluded.agent_id,
               title = COALESCE(excluded.title, external_threads.title),
               metadata_json = excluded.metadata_json,
               updated_at = excluded.updated_at",
            params![id, source, external_id, thread_id, run_id, agent_id, title, meta_json, now_str],
        )?;
        let mut stmt = conn.prepare(
            "SELECT id, source, external_id, thread_id, run_id, agent_id, title, metadata_json, created_at, updated_at
             FROM external_threads
             WHERE source = ?1 AND external_id = ?2",
        )?;
        let rec = stmt.query_row(params![source, external_id], row_to_external_thread)?;
        Ok(rec)
    }

    pub fn list_external_threads(&self, limit: usize) -> Result<Vec<ExternalThreadRecord>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT id, source, external_id, thread_id, run_id, agent_id, title, metadata_json, created_at, updated_at
             FROM external_threads
             ORDER BY updated_at DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], row_to_external_thread)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn list_approvals_for_run(&self, run_id: &str) -> Result<Vec<ApprovalRecord>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT id, run_id, thread_id, agent_id, tool_name, tool_args_json, reason, status, decision_note, created_at, decided_at
             FROM approvals
             WHERE run_id = ?1
             ORDER BY created_at ASC",
        )?;
        let rows = stmt.query_map(params![run_id], |row| {
            let args_str: String = row.get(5)?;
            let decided_str: Option<String> = row.get(10)?;
            Ok(ApprovalRecord {
                id: row.get(0)?,
                run_id: row.get(1)?,
                thread_id: row.get(2)?,
                agent_id: row.get(3)?,
                tool_name: row.get(4)?,
                tool_args: serde_json::from_str(&args_str).unwrap_or(Value::Null),
                reason: row.get(6)?,
                status: ApprovalStatus::from_db(&row.get::<_, String>(7)?),
                decision_note: row.get(8)?,
                created_at: parse_dt(&row.get::<_, String>(9)?),
                decided_at: decided_str.map(|s| parse_dt(&s)),
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn list_clarifications_for_run(&self, run_id: &str) -> Result<Vec<ClarificationRecord>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT id, run_id, thread_id, parent_thread_id, parent_run_id, correlation_id,
                    agent_id, agent_name, question, context, options_json, remember_key,
                    status, answer, remembered, created_at, answered_at
             FROM clarifications
             WHERE run_id = ?1
             ORDER BY created_at ASC",
        )?;
        let rows = stmt.query_map(params![run_id], row_to_clarification)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn list_events_for_run(&self, run_id: &str, limit: usize) -> Result<Vec<BusEvent>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT id, topic, kind, agent_id, thread_id, run_id, correlation_id, hop_count, causation_event_id, payload_json, created_at
             FROM events
             WHERE run_id = ?1
             ORDER BY created_at ASC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![run_id, limit as i64], |row| {
            let kind_str: String = row.get(2)?;
            let kind: EventKind = serde_json::from_str(&format!("\"{kind_str}\""))
                .unwrap_or(EventKind::CustomTopic);
            let payload_str: String = row.get(9)?;
            Ok(BusEvent {
                id: row.get(0)?,
                topic: row.get(1)?,
                kind,
                agent_id: row.get(3)?,
                thread_id: row.get(4)?,
                run_id: row.get(5)?,
                correlation: CorrelationContext {
                    correlation_id: row.get(6)?,
                    hop_count: row.get::<_, i64>(7)?.clamp(0, 255) as u8,
                    causation_event_id: row.get(8)?,
                },
                payload: serde_json::from_str(&payload_str).unwrap_or(Value::Null),
                created_at: parse_dt(&row.get::<_, String>(10)?),
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn cleanup_orphaned_events(&self) -> Result<usize> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let deleted = conn.execute(
            "DELETE FROM events
             WHERE thread_id IS NOT NULL
               AND thread_id != ''
               AND thread_id NOT IN (SELECT id FROM threads)",
            [],
        )?;
        Ok(deleted)
    }

    pub fn list_subagent_runs_for_run(&self, run_id: &str) -> Result<Vec<SubagentRunRecord>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT id, subagent_id, run_id, thread_id, parent_subagent_id, tool_call_id,
                    name, display_name, agent_type, execution_mode, model,
                    description, prompt, status, tool_calls_json, output_text, reasoning_text,
                    error, total_tool_calls, total_tokens, duration_ms, started_at, finished_at
             FROM subagent_runs
             WHERE run_id = ?1
             ORDER BY started_at ASC",
        )?;
        let rows = stmt.query_map(params![run_id], row_to_subagent_run)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        drop(stmt);
        attach_subagent_usage(&conn, &mut out)?;
        Ok(out)
    }

    pub fn insert_usage_record(&self, input: &UsageRecordInput) -> Result<()> {
        let id = Uuid::new_v4().to_string();
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute(
            "INSERT INTO usage_records (
                id, thread_id, run_id, agent_id, subagent_id, model, is_byok,
                interaction_type, initiator, input_tokens, output_tokens,
                cache_read_tokens, cache_write_tokens, reasoning_tokens,
                premium_cost, nano_aiu, ai_credits_status, duration_ms, api_call_id, created_at
             )
             VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7,
                ?8, ?9, ?10, ?11,
                ?12, ?13, ?14,
                ?15, ?16, ?17, ?18, ?19, ?20
             )",
            params![
                id,
                input.thread_id,
                input.run_id,
                input.agent_id,
                input.subagent_id,
                input.model,
                if input.is_byok { 1i64 } else { 0i64 },
                input.interaction_type,
                input.initiator,
                input.input_tokens as i64,
                input.output_tokens as i64,
                input.cache_read_tokens as i64,
                input.cache_write_tokens as i64,
                input.reasoning_tokens as i64,
                input.premium_cost,
                input.nano_aiu,
                input.ai_credits_status,
                input.duration_ms.map(|v| v as i64),
                input.api_call_id,
                now,
            ],
        )?;
        Ok(())
    }

    pub fn update_thread_context_usage(
        &self,
        thread_id: &str,
        snapshot: &ContextUsageSnapshot,
    ) -> Result<()> {
        let json_str = serde_json::to_string(snapshot)?;
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute(
            "UPDATE threads SET context_usage_json = ?1 WHERE id = ?2",
            params![json_str, thread_id],
        )?;
        Ok(())
    }

    pub fn get_thread_usage(&self, thread_id: &str) -> Result<ThreadUsageResponse> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let context: Option<ContextUsageSnapshot> = conn
            .query_row(
                "SELECT context_usage_json FROM threads WHERE id = ?1",
                params![thread_id],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten()
            .and_then(|s| serde_json::from_str(&s).ok());

        let summary = query_usage_summary(&conn, "WHERE thread_id = ?1", params![thread_id])?;
        Ok(ThreadUsageResponse {
            thread_id: thread_id.to_string(),
            summary,
            context,
        })
    }

    pub fn get_run_usage(&self, run_id: &str) -> Result<Option<UsageSummary>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let summary = query_usage_summary(&conn, "WHERE run_id = ?1", params![run_id])?;
        Ok((summary.calls > 0).then_some(summary))
    }

    pub fn get_subagent_usage(
        &self,
        run_id: &str,
        subagent_id: &str,
    ) -> Result<Option<UsageSummary>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let summary = query_usage_summary(
            &conn,
            "WHERE run_id = ?1 AND subagent_id = ?2",
            params![run_id, subagent_id],
        )?;
        Ok((summary.calls > 0).then_some(summary))
    }

    pub fn get_global_usage(
        &self,
        raw_range: &str,
        agent_names: &HashMap<String, String>,
    ) -> Result<GlobalUsageResponse> {
        let normalized_range = match raw_range.trim().to_ascii_lowercase().as_str() {
            "today" | "1d" | "day" => "today",
            "30d" | "month" => "30d",
            "all" | "all_time" => "all",
            _ => "7d",
        };

        let now_local = Local::now();
        let since_utc: Option<DateTime<Utc>> = match normalized_range {
            "today" => {
                let start_naive = now_local
                    .date_naive()
                    .and_hms_opt(0, 0, 0)
                    .expect("valid midnight");
                let start_local = Local
                    .from_local_datetime(&start_naive)
                    .earliest()
                    .unwrap_or(now_local);
                Some(start_local.with_timezone(&Utc))
            }
            "7d" => Some(Utc::now() - ChronoDuration::days(7)),
            "30d" => Some(Utc::now() - ChronoDuration::days(30)),
            _ => None,
        };

        let conn = self.conn.lock().expect("db mutex poisoned");
        let sql = if since_utc.is_some() {
            "SELECT u.thread_id,
                    COALESCE(CASE WHEN t.status = 'deleted' THEN t.title || ' (deleted)' ELSE t.title END, u.thread_id),
                    u.run_id, u.agent_id,
                    u.subagent_id, u.model, u.is_byok, u.input_tokens, u.output_tokens,
                    u.cache_read_tokens, u.cache_write_tokens, u.reasoning_tokens,
                    u.premium_cost, u.nano_aiu, u.ai_credits_status, u.created_at
             FROM usage_records u
             LEFT JOIN threads t ON t.id = u.thread_id
             WHERE u.created_at >= ?1
             ORDER BY u.created_at ASC"
        } else {
            "SELECT u.thread_id,
                    COALESCE(CASE WHEN t.status = 'deleted' THEN t.title || ' (deleted)' ELSE t.title END, u.thread_id),
                    u.run_id, u.agent_id,
                    u.subagent_id, u.model, u.is_byok, u.input_tokens, u.output_tokens,
                    u.cache_read_tokens, u.cache_write_tokens, u.reasoning_tokens,
                    u.premium_cost, u.nano_aiu, u.ai_credits_status, u.created_at
             FROM usage_records u
             LEFT JOIN threads t ON t.id = u.thread_id
             ORDER BY u.created_at ASC"
        };

        #[derive(Default)]
        struct AgentAcc {
            runs: HashSet<String>,
            calls: u64,
            input_tokens: u64,
            output_tokens: u64,
            cache_read_tokens: u64,
            reasoning_tokens: u64,
            premium_sum: f64,
            has_premium: bool,
            ai_credits_sum: f64,
            has_ai_credits: bool,
        }

        #[derive(Default)]
        struct DayAcc {
            calls: u64,
            input_tokens: u64,
            output_tokens: u64,
            cache_read_tokens: u64,
            premium_sum: f64,
            has_premium: bool,
            ai_credits_sum: f64,
            has_ai_credits: bool,
        }

        struct ThreadAcc {
            title: String,
            agent_id: String,
            calls: u64,
            total_tokens: u64,
            cache_read_tokens: u64,
            premium_sum: f64,
            has_premium: bool,
            ai_credits_sum: f64,
            has_ai_credits: bool,
            last_used_at: DateTime<Utc>,
        }

        let mut total_acc = UsageAccumulator::default();
        let mut distinct_runs: HashSet<String> = HashSet::new();
        let mut distinct_threads: HashSet<String> = HashSet::new();
        let mut by_agent_map: HashMap<String, AgentAcc> = HashMap::new();
        let mut by_day_map: BTreeMap<String, DayAcc> = BTreeMap::new();
        let mut by_thread_map: HashMap<String, ThreadAcc> = HashMap::new();

        // Pre-seed continuous daily buckets for 7d / 30d so charts always have clean axes
        if matches!(normalized_range, "7d" | "30d") {
            let days = if normalized_range == "7d" { 7 } else { 30 };
            for offset in (0..days).rev() {
                let d = (now_local - ChronoDuration::days(offset))
                    .format("%Y-%m-%d")
                    .to_string();
                by_day_map.entry(d).or_default();
            }
        } else if normalized_range == "today" {
            let d = now_local.format("%Y-%m-%d").to_string();
            by_day_map.entry(d).or_default();
        }

        let mut stmt = conn.prepare(sql)?;
        let since_str = since_utc.map(|dt| dt.to_rfc3339());
        let mut rows = if let Some(ref s) = since_str {
            stmt.query(params![s])?
        } else {
            stmt.query([])?
        };

        while let Some(row) = rows.next()? {
            let thread_id: String = row.get(0)?;
            let thread_title: String = row.get(1)?;
            let run_id: String = row.get(2)?;
            let agent_id: String = row.get(3)?;
            let subagent_id: Option<String> = row.get(4)?;
            let model: String = row.get(5)?;
            let is_byok = row.get::<_, i64>(6)? != 0;
            let input_tokens = row.get::<_, i64>(7)?.max(0) as u64;
            let output_tokens = row.get::<_, i64>(8)?.max(0) as u64;
            let cache_read_tokens = row.get::<_, i64>(9)?.max(0) as u64;
            let cache_write_tokens = row.get::<_, i64>(10)?.max(0) as u64;
            let reasoning_tokens = row.get::<_, i64>(11)?.max(0) as u64;
            let premium_cost: Option<f64> = row.get(12)?;
            let nano_aiu: Option<f64> = row.get(13)?;
            let ai_credits_status: Option<String> = row.get(14)?;
            let created_at = parse_dt(&row.get::<_, String>(15)?);

            let call_total = input_tokens.saturating_add(output_tokens);
            let clean_premium = premium_cost.filter(|v| v.is_finite() && *v >= 0.0);
            let status_unavail = matches!(ai_credits_status.as_deref(), Some("unavailable"));
            let call_credits = if status_unavail {
                None
            } else {
                nano_aiu
                    .filter(|v| v.is_finite() && *v >= 0.0)
                    .map(|n| n / NANO_AIU_PER_CREDIT)
            };

            total_acc.push(
                model,
                is_byok,
                subagent_id.as_deref(),
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_write_tokens,
                reasoning_tokens,
                premium_cost,
                nano_aiu,
                ai_credits_status.as_deref(),
            );

            distinct_runs.insert(run_id.clone());
            distinct_threads.insert(thread_id.clone());

            let ag = by_agent_map.entry(agent_id.clone()).or_default();
            ag.runs.insert(run_id);
            ag.calls = ag.calls.saturating_add(1);
            ag.input_tokens = ag.input_tokens.saturating_add(input_tokens);
            ag.output_tokens = ag.output_tokens.saturating_add(output_tokens);
            ag.cache_read_tokens = ag.cache_read_tokens.saturating_add(cache_read_tokens);
            ag.reasoning_tokens = ag.reasoning_tokens.saturating_add(reasoning_tokens);
            if let Some(p) = clean_premium {
                ag.premium_sum += p;
                ag.has_premium = true;
            }
            if let Some(c) = call_credits {
                ag.ai_credits_sum += c;
                ag.has_ai_credits = true;
            }

            let local_day = created_at
                .with_timezone(&Local)
                .format("%Y-%m-%d")
                .to_string();
            let day = by_day_map.entry(local_day).or_default();
            day.calls = day.calls.saturating_add(1);
            day.input_tokens = day.input_tokens.saturating_add(input_tokens);
            day.output_tokens = day.output_tokens.saturating_add(output_tokens);
            day.cache_read_tokens = day.cache_read_tokens.saturating_add(cache_read_tokens);
            if let Some(p) = clean_premium {
                day.premium_sum += p;
                day.has_premium = true;
            }
            if let Some(c) = call_credits {
                day.ai_credits_sum += c;
                day.has_ai_credits = true;
            }

            let th = by_thread_map.entry(thread_id).or_insert_with(|| ThreadAcc {
                title: thread_title.clone(),
                agent_id: agent_id.clone(),
                calls: 0,
                total_tokens: 0,
                cache_read_tokens: 0,
                premium_sum: 0.0,
                has_premium: false,
                ai_credits_sum: 0.0,
                has_ai_credits: false,
                last_used_at: created_at,
            });
            th.calls = th.calls.saturating_add(1);
            th.total_tokens = th.total_tokens.saturating_add(call_total);
            th.cache_read_tokens = th.cache_read_tokens.saturating_add(cache_read_tokens);
            if let Some(p) = clean_premium {
                th.premium_sum += p;
                th.has_premium = true;
            }
            if let Some(c) = call_credits {
                th.ai_credits_sum += c;
                th.has_ai_credits = true;
            }
            if created_at > th.last_used_at {
                th.last_used_at = created_at;
            }
        }

        let mut by_agent: Vec<AgentUsageBreakdown> = by_agent_map
            .into_iter()
            .map(|(agent_id, a)| {
                let agent_name = agent_names
                    .get(&agent_id)
                    .cloned()
                    .unwrap_or_else(|| agent_id.clone());
                AgentUsageBreakdown {
                    agent_id,
                    agent_name,
                    runs: a.runs.len() as u64,
                    calls: a.calls,
                    input_tokens: a.input_tokens,
                    output_tokens: a.output_tokens,
                    cache_read_tokens: a.cache_read_tokens,
                    reasoning_tokens: a.reasoning_tokens,
                    total_tokens: a.input_tokens.saturating_add(a.output_tokens),
                    premium_requests: a.has_premium.then_some(a.premium_sum),
                    ai_credits: a.has_ai_credits.then_some(a.ai_credits_sum),
                }
            })
            .collect();
        by_agent.sort_by(|a, b| {
            b.total_tokens
                .cmp(&a.total_tokens)
                .then_with(|| a.agent_id.cmp(&b.agent_id))
        });

        let by_day: Vec<DailyUsageBucket> = by_day_map
            .into_iter()
            .map(|(date, d)| DailyUsageBucket {
                date,
                calls: d.calls,
                input_tokens: d.input_tokens,
                output_tokens: d.output_tokens,
                cache_read_tokens: d.cache_read_tokens,
                total_tokens: d.input_tokens.saturating_add(d.output_tokens),
                premium_requests: d.has_premium.then_some(d.premium_sum),
                ai_credits: d.has_ai_credits.then_some(d.ai_credits_sum),
            })
            .collect();

        let mut top_threads: Vec<ThreadUsageRankItem> = by_thread_map
            .into_iter()
            .map(|(thread_id, t)| {
                let agent_name = agent_names
                    .get(&t.agent_id)
                    .cloned()
                    .unwrap_or_else(|| t.agent_id.clone());
                ThreadUsageRankItem {
                    thread_id,
                    title: t.title,
                    agent_id: t.agent_id,
                    agent_name,
                    calls: t.calls,
                    total_tokens: t.total_tokens,
                    cache_read_tokens: t.cache_read_tokens,
                    premium_requests: t.has_premium.then_some(t.premium_sum),
                    ai_credits: t.has_ai_credits.then_some(t.ai_credits_sum),
                    last_used_at: t.last_used_at,
                }
            })
            .collect();
        top_threads.sort_by(|a, b| {
            b.total_tokens
                .cmp(&a.total_tokens)
                .then_with(|| b.last_used_at.cmp(&a.last_used_at))
        });
        top_threads.truncate(15);

        Ok(GlobalUsageResponse {
            range: normalized_range.to_string(),
            summary: total_acc.finish(),
            runs: distinct_runs.len() as u64,
            active_threads: distinct_threads.len() as u64,
            by_agent,
            by_day,
            top_threads,
        })
    }

    pub fn upsert_secret_row(
        &self,
        name: &str,
        scope: &str,
        description: &str,
        nonce: &[u8],
        ciphertext: &[u8],
        masked_hint: &str,
    ) -> Result<EncryptedSecretRow> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute(
            "INSERT INTO secrets (name, scope, description, nonce, ciphertext, masked_hint, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(name) DO UPDATE SET
                scope = excluded.scope,
                description = excluded.description,
                nonce = excluded.nonce,
                ciphertext = excluded.ciphertext,
                masked_hint = excluded.masked_hint,
                updated_at = excluded.updated_at",
            params![name, scope, description, nonce, ciphertext, masked_hint, now, now],
        )?;
        let row = conn.query_row(
            "SELECT name, scope, description, nonce, ciphertext, masked_hint, created_at, updated_at
             FROM secrets WHERE name = ?1",
            params![name],
            |r| {
                Ok(EncryptedSecretRow {
                    name: r.get(0)?,
                    scope: r.get(1)?,
                    description: r.get(2)?,
                    nonce: r.get(3)?,
                    ciphertext: r.get(4)?,
                    masked_hint: r.get(5)?,
                    created_at: r.get(6)?,
                    updated_at: r.get(7)?,
                })
            },
        )?;
        Ok(row)
    }

    pub fn get_secret_row(&self, name: &str) -> Result<Option<EncryptedSecretRow>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT name, scope, description, nonce, ciphertext, masked_hint, created_at, updated_at
             FROM secrets WHERE name = ?1",
        )?;
        let row = stmt
            .query_row(params![name], |r| {
                Ok(EncryptedSecretRow {
                    name: r.get(0)?,
                    scope: r.get(1)?,
                    description: r.get(2)?,
                    nonce: r.get(3)?,
                    ciphertext: r.get(4)?,
                    masked_hint: r.get(5)?,
                    created_at: r.get(6)?,
                    updated_at: r.get(7)?,
                })
            })
            .optional()?;
        Ok(row)
    }

    pub fn list_secret_rows(&self) -> Result<Vec<EncryptedSecretRow>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT name, scope, description, nonce, ciphertext, masked_hint, created_at, updated_at
             FROM secrets ORDER BY name ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(EncryptedSecretRow {
                name: r.get(0)?,
                scope: r.get(1)?,
                description: r.get(2)?,
                nonce: r.get(3)?,
                ciphertext: r.get(4)?,
                masked_hint: r.get(5)?,
                created_at: r.get(6)?,
                updated_at: r.get(7)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn delete_secret_row(&self, name: &str) -> Result<bool> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let changed = conn.execute("DELETE FROM secrets WHERE name = ?1", params![name])?;
        Ok(changed > 0)
    }

    // -----------------------------------------------------------------------
    // Swarm CRUD
    // -----------------------------------------------------------------------

    pub fn create_swarm(
        &self,
        title: &str,
        goal: &str,
        coordinator_thread_id: Option<&str>,
        working_directory: Option<&str>,
    ) -> Result<SwarmRecord> {
        let now = Utc::now();
        let record = SwarmRecord {
            id: Uuid::new_v4().to_string(),
            title: title.trim().to_string(),
            goal: goal.trim().to_string(),
            status: "active".to_string(),
            coordinator_thread_id: coordinator_thread_id
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string()),
            working_directory: working_directory
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string()),
            workers: Vec::new(),
            message_count: 0,
            created_at: now,
            updated_at: now,
        };
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute(
            "INSERT INTO swarms (id, title, goal, status, coordinator_thread_id, working_directory, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                record.id,
                record.title,
                record.goal,
                record.status,
                record.coordinator_thread_id,
                record.working_directory,
                record.created_at.to_rfc3339(),
                record.updated_at.to_rfc3339(),
            ],
        )?;
        Ok(record)
    }

    pub fn list_swarms(&self) -> Result<Vec<SwarmRecord>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT id, title, goal, status, coordinator_thread_id, working_directory, created_at, updated_at
             FROM swarms
             ORDER BY updated_at DESC
             LIMIT 100",
        )?;
        let rows = stmt.query_map([], row_to_swarm)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        drop(stmt);
        for swarm in &mut out {
            swarm.workers = query_swarm_workers(&conn, &swarm.id)?;
            swarm.message_count = query_swarm_message_count(&conn, &swarm.id)?;
        }
        Ok(out)
    }

    pub fn get_swarm(&self, swarm_id: &str) -> Result<Option<SwarmRecord>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT id, title, goal, status, coordinator_thread_id, working_directory, created_at, updated_at
             FROM swarms WHERE id = ?1",
        )?;
        let maybe = stmt
            .query_row(params![swarm_id], row_to_swarm)
            .optional()?;
        drop(stmt);
        let Some(mut swarm) = maybe else {
            return Ok(None);
        };
        swarm.workers = query_swarm_workers(&conn, &swarm.id)?;
        swarm.message_count = query_swarm_message_count(&conn, &swarm.id)?;
        Ok(Some(swarm))
    }

    pub fn update_swarm_status(&self, swarm_id: &str, status: &str) -> Result<Option<SwarmRecord>> {
        let now = Utc::now().to_rfc3339();
        {
            let conn = self.conn.lock().expect("db mutex poisoned");
            let changed = conn.execute(
                "UPDATE swarms SET status = ?1, updated_at = ?2 WHERE id = ?3",
                params![status, now, swarm_id],
            )?;
            if changed == 0 {
                return Ok(None);
            }
        }
        self.get_swarm(swarm_id)
    }

    pub fn set_swarm_coordinator_thread(&self, swarm_id: &str, thread_id: &str) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute(
            "UPDATE swarms SET coordinator_thread_id = ?1, updated_at = ?2 WHERE id = ?3",
            params![thread_id, now, swarm_id],
        )?;
        Ok(())
    }

    pub fn get_swarm_coordinator_seen_seq(&self, swarm_id: &str) -> Result<i64> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let seq: Option<i64> = conn
            .query_row(
                "SELECT coordinator_last_seen_seq FROM swarms WHERE id = ?1",
                params![swarm_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(seq.unwrap_or(0))
    }

    pub fn set_swarm_coordinator_seen_seq(&self, swarm_id: &str, seq: i64) -> Result<()> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute(
            "UPDATE swarms SET coordinator_last_seen_seq = ?1 WHERE id = ?2",
            params![seq, swarm_id],
        )?;
        Ok(())
    }

    pub fn get_swarm_latest_seq(&self, swarm_id: &str) -> Result<i64> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let seq: i64 = conn.query_row(
            "SELECT COALESCE(MAX(seq), 0) FROM swarm_messages WHERE swarm_id = ?1",
            params![swarm_id],
            |row| row.get(0),
        )?;
        Ok(seq)
    }

    pub fn list_swarms_for_coordinator_thread(&self, thread_id: &str) -> Result<Vec<SwarmRecord>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT id, title, goal, status, coordinator_thread_id, working_directory, created_at, updated_at
             FROM swarms
             WHERE coordinator_thread_id = ?1
             ORDER BY updated_at DESC
             LIMIT 50",
        )?;
        let rows = stmt.query_map(params![thread_id], row_to_swarm)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        drop(stmt);
        for swarm in &mut out {
            swarm.workers = query_swarm_workers(&conn, &swarm.id)?;
            swarm.message_count = query_swarm_message_count(&conn, &swarm.id)?;
        }
        Ok(out)
    }

    pub fn has_active_run_for_thread(&self, thread_id: &str) -> Result<bool> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM runs
             WHERE thread_id = ?1
               AND status IN ('queued', 'running', 'waiting_approval', 'waiting_input', 'waiting_auth')",
            params![thread_id],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }

    pub fn delete_swarm(&self, swarm_id: &str) -> Result<Option<SwarmRecord>> {
        let existing = self.get_swarm(swarm_id)?;
        if existing.is_none() {
            return Ok(None);
        }
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute("DELETE FROM swarms WHERE id = ?1", params![swarm_id])?;
        Ok(existing)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn add_swarm_worker(
        &self,
        swarm_id: &str,
        roster_name: &str,
        agent_id: &str,
        role: &str,
        model: Option<&str>,
        workspace_mode: &str,
        worktree_path: Option<&str>,
        thread_id: &str,
    ) -> Result<SwarmWorkerRecord> {
        let now = Utc::now();
        let record = SwarmWorkerRecord {
            id: Uuid::new_v4().to_string(),
            swarm_id: swarm_id.to_string(),
            roster_name: roster_name.to_string(),
            agent_id: agent_id.to_string(),
            role: role.to_string(),
            model: model
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string()),
            workspace_mode: workspace_mode.to_string(),
            worktree_path: worktree_path
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string()),
            status: "waiting".to_string(),
            thread_id: thread_id.to_string(),
            active_run_id: None,
            last_seen_seq: 0,
            last_summary: None,
            created_at: now,
            updated_at: now,
        };
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute(
            "INSERT INTO swarm_workers (
                id, swarm_id, roster_name, agent_id, role, model, workspace_mode, worktree_path,
                status, thread_id, active_run_id, last_seen_seq, last_summary, created_at, updated_at
             )
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
            params![
                record.id,
                record.swarm_id,
                record.roster_name,
                record.agent_id,
                record.role,
                record.model,
                record.workspace_mode,
                record.worktree_path,
                record.status,
                record.thread_id,
                record.active_run_id,
                record.last_seen_seq,
                record.last_summary,
                record.created_at.to_rfc3339(),
                record.updated_at.to_rfc3339(),
            ],
        )?;
        conn.execute(
            "UPDATE swarms SET updated_at = ?1 WHERE id = ?2",
            params![now.to_rfc3339(), swarm_id],
        )?;
        Ok(record)
    }

    pub fn get_swarm_worker(&self, worker_id: &str) -> Result<Option<SwarmWorkerRecord>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT id, swarm_id, roster_name, agent_id, role, model, workspace_mode, worktree_path,
                    status, thread_id, active_run_id, last_seen_seq, last_summary, created_at, updated_at
             FROM swarm_workers WHERE id = ?1",
        )?;
        let res = stmt
            .query_row(params![worker_id], row_to_swarm_worker)
            .optional()?;
        Ok(res)
    }

    pub fn find_swarm_worker(
        &self,
        swarm_id: &str,
        worker_id_or_roster: &str,
    ) -> Result<Option<SwarmWorkerRecord>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT id, swarm_id, roster_name, agent_id, role, model, workspace_mode, worktree_path,
                    status, thread_id, active_run_id, last_seen_seq, last_summary, created_at, updated_at
             FROM swarm_workers
             WHERE swarm_id = ?1 AND (id = ?2 OR LOWER(roster_name) = LOWER(?2))
             LIMIT 1",
        )?;
        let res = stmt
            .query_row(params![swarm_id, worker_id_or_roster], row_to_swarm_worker)
            .optional()?;
        Ok(res)
    }

    pub fn list_swarm_workers(&self, swarm_id: &str) -> Result<Vec<SwarmWorkerRecord>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        query_swarm_workers(&conn, swarm_id)
    }

    pub fn update_swarm_worker_state(
        &self,
        worker_id: &str,
        status: Option<&str>,
        active_run_id: Option<Option<&str>>,
        last_seen_seq: Option<i64>,
        last_summary: Option<Option<&str>>,
    ) -> Result<Option<SwarmWorkerRecord>> {
        let Some(mut current) = self.get_swarm_worker(worker_id)? else {
            return Ok(None);
        };
        if let Some(s) = status {
            current.status = s.to_string();
        }
        if let Some(rid) = active_run_id {
            current.active_run_id = rid.map(|s| s.to_string());
        }
        if let Some(seq) = last_seen_seq {
            current.last_seen_seq = seq;
        }
        if let Some(sum) = last_summary {
            current.last_summary = sum
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string());
        }
        current.updated_at = Utc::now();
        {
            let conn = self.conn.lock().expect("db mutex poisoned");
            conn.execute(
                "UPDATE swarm_workers
                 SET status = ?1,
                     active_run_id = ?2,
                     last_seen_seq = ?3,
                     last_summary = ?4,
                     updated_at = ?5
                 WHERE id = ?6",
                params![
                    current.status,
                    current.active_run_id,
                    current.last_seen_seq,
                    current.last_summary,
                    current.updated_at.to_rfc3339(),
                    worker_id,
                ],
            )?;
            conn.execute(
                "UPDATE swarms SET updated_at = ?1 WHERE id = ?2",
                params![current.updated_at.to_rfc3339(), current.swarm_id],
            )?;
        }
        Ok(Some(current))
    }

    pub fn update_swarm_worker_model(
        &self,
        worker_id: &str,
        model: &str,
    ) -> Result<Option<SwarmWorkerRecord>> {
        let Some(mut current) = self.get_swarm_worker(worker_id)? else {
            return Ok(None);
        };
        let clean_model = model.trim().to_string();
        current.model = Some(clean_model.clone());
        current.updated_at = Utc::now();
        let now_str = current.updated_at.to_rfc3339();
        {
            let mut conn = self.conn.lock().expect("db mutex poisoned");
            let tx = conn.transaction()?;
            tx.execute(
                "UPDATE swarm_workers
                 SET model = ?1,
                     updated_at = ?2
                 WHERE id = ?3",
                params![clean_model, now_str, worker_id],
            )?;
            tx.execute(
                "UPDATE threads
                 SET model = ?1,
                     updated_at = ?2
                 WHERE id = ?3",
                params![clean_model, now_str, current.thread_id],
            )?;
            tx.execute(
                "UPDATE swarms SET updated_at = ?1 WHERE id = ?2",
                params![now_str, current.swarm_id],
            )?;
            tx.commit()?;
        }
        Ok(Some(current))
    }

    pub fn post_swarm_message(
        &self,
        swarm_id: &str,
        sender: &str,
        mentions: &[String],
        content: &str,
        kind: &str,
    ) -> Result<SwarmMessageRecord> {
        let now = Utc::now();
        let id = Uuid::new_v4().to_string();
        let mentions_json = serde_json::to_string(mentions)?;
        let mut conn = self.conn.lock().expect("db mutex poisoned");
        let tx = conn.transaction()?;
        let next_seq: i64 = tx.query_row(
            "SELECT COALESCE(MAX(seq), 0) + 1 FROM swarm_messages WHERE swarm_id = ?1",
            params![swarm_id],
            |row| row.get(0),
        )?;
        tx.execute(
            "INSERT INTO swarm_messages (id, swarm_id, seq, sender, mentions_json, content, kind, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                id,
                swarm_id,
                next_seq,
                sender,
                mentions_json,
                content,
                kind,
                now.to_rfc3339(),
            ],
        )?;
        tx.execute(
            "UPDATE swarms SET updated_at = ?1 WHERE id = ?2",
            params![now.to_rfc3339(), swarm_id],
        )?;
        tx.commit()?;
        Ok(SwarmMessageRecord {
            id,
            swarm_id: swarm_id.to_string(),
            seq: next_seq,
            sender: sender.to_string(),
            mentions: mentions.to_vec(),
            content: content.to_string(),
            kind: kind.to_string(),
            created_at: now,
        })
    }

    pub fn list_swarm_messages(
        &self,
        swarm_id: &str,
        since_seq: Option<i64>,
        limit: usize,
    ) -> Result<Vec<SwarmMessageRecord>> {
        let capped = limit.clamp(1, 500) as i64;
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut out = Vec::new();
        if let Some(since) = since_seq {
            let mut stmt = conn.prepare(
                "SELECT id, swarm_id, seq, sender, mentions_json, content, kind, created_at
                 FROM swarm_messages
                 WHERE swarm_id = ?1 AND seq > ?2
                 ORDER BY seq ASC
                 LIMIT ?3",
            )?;
            let rows = stmt.query_map(params![swarm_id, since, capped], row_to_swarm_message)?;
            for r in rows {
                out.push(r?);
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT id, swarm_id, seq, sender, mentions_json, content, kind, created_at
                 FROM swarm_messages
                 WHERE swarm_id = ?1
                 ORDER BY seq ASC
                 LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![swarm_id, capped], row_to_swarm_message)?;
            for r in rows {
                out.push(r?);
            }
        }
        Ok(out)
    }

    pub fn list_swarm_messages_by_sender_since(
        &self,
        swarm_id: &str,
        sender: &str,
        since_seq: i64,
    ) -> Result<Vec<SwarmMessageRecord>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT id, swarm_id, seq, sender, mentions_json, content, kind, created_at
             FROM swarm_messages
             WHERE swarm_id = ?1 AND seq > ?2 AND LOWER(sender) = LOWER(?3)
             ORDER BY seq ASC",
        )?;
        let rows = stmt.query_map(params![swarm_id, since_seq, sender], row_to_swarm_message)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    // -----------------------------------------------------------------------
    // Native Tasks & Smart Reminders
    // -----------------------------------------------------------------------

    pub fn create_task(&self, item: &CreateTaskItem) -> Result<TaskRecord> {
        let title = item.title.trim();
        if title.is_empty() {
            anyhow::bail!("task title cannot be empty");
        }
        let now = Utc::now();
        let priority = normalize_task_priority(item.priority.as_deref());
        let due_at = match item.due_at.as_deref().map(str::trim) {
            Some(s) if !s.is_empty() => Some(parse_task_timestamp(s)?),
            _ => None,
        };
        let remind_at = match item.remind_at.as_deref().map(str::trim) {
            Some(s) if !s.is_empty() => Some(parse_task_timestamp(s)?),
            _ => None,
        };
        let project = item
            .project
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let tags = normalize_task_tags(&item.tags);
        let notify_teams = item.notify_teams.unwrap_or(true);
        let source_thread_id = item
            .source_thread_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let record = TaskRecord {
            id: Uuid::new_v4().to_string(),
            title: title.to_string(),
            notes: item.notes.trim().to_string(),
            status: "todo".to_string(),
            priority,
            due_at,
            remind_at,
            reminded_at: None,
            project,
            tags,
            notify_teams,
            source_thread_id,
            created_at: now,
            updated_at: now,
            completed_at: None,
        };

        let tags_json = serde_json::to_string(&record.tags)?;
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute(
            "INSERT INTO tasks (
                id, title, notes, status, priority, due_at, remind_at, reminded_at,
                project, tags_json, notify_teams, source_thread_id, created_at, updated_at, completed_at
             )
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
            params![
                record.id,
                record.title,
                record.notes,
                record.status,
                record.priority,
                record.due_at.map(|d| d.to_rfc3339()),
                record.remind_at.map(|d| d.to_rfc3339()),
                record.reminded_at.map(|d| d.to_rfc3339()),
                record.project,
                tags_json,
                if record.notify_teams { 1 } else { 0 },
                record.source_thread_id,
                record.created_at.to_rfc3339(),
                record.updated_at.to_rfc3339(),
                record.completed_at.map(|d| d.to_rfc3339()),
            ],
        )?;
        Ok(record)
    }

    pub fn get_task(&self, id: &str) -> Result<Option<TaskRecord>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT id, title, notes, status, priority, due_at, remind_at, reminded_at,
                    project, tags_json, notify_teams, source_thread_id,
                    created_at, updated_at, completed_at
             FROM tasks
             WHERE id = ?1",
        )?;
        let res = stmt.query_row(params![id], row_to_task).optional()?;
        Ok(res)
    }

    fn load_all_tasks(&self) -> Result<Vec<TaskRecord>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT id, title, notes, status, priority, due_at, remind_at, reminded_at,
                    project, tags_json, notify_teams, source_thread_id,
                    created_at, updated_at, completed_at
             FROM tasks",
        )?;
        let rows = stmt.query_map([], row_to_task)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn find_task_by_id_or_title(&self, id_or_query: &str) -> Result<Option<TaskRecord>> {
        let needle = id_or_query.trim();
        if needle.is_empty() {
            return Ok(None);
        }
        if let Some(exact) = self.get_task(needle)? {
            return Ok(Some(exact));
        }

        let all = self.load_all_tasks()?;
        let lower = needle.to_ascii_lowercase();

        // Case-insensitive exact title match (prefer open tasks first)
        if let Some(found) = all
            .iter()
            .find(|t| is_open_task_status(&t.status) && t.title.to_ascii_lowercase() == lower)
        {
            return Ok(Some(found.clone()));
        }
        if let Some(found) = all
            .iter()
            .find(|t| t.title.to_ascii_lowercase() == lower)
        {
            return Ok(Some(found.clone()));
        }

        // Unique open substring match
        let open_matches: Vec<&TaskRecord> = all
            .iter()
            .filter(|t| {
                is_open_task_status(&t.status) && t.title.to_ascii_lowercase().contains(&lower)
            })
            .collect();
        if open_matches.len() == 1 {
            return Ok(Some(open_matches[0].clone()));
        }

        // Fallback: unique substring match across all tasks (e.g. reopening a done task)
        if open_matches.is_empty() {
            let all_matches: Vec<&TaskRecord> = all
                .iter()
                .filter(|t| t.title.to_ascii_lowercase().contains(&lower))
                .collect();
            if all_matches.len() == 1 {
                return Ok(Some(all_matches[0].clone()));
            }
        }

        Ok(None)
    }

    pub fn list_tasks(&self, filter: &TaskQueryFilter) -> Result<(Vec<TaskRecord>, TaskListSummary)> {
        let all = self.load_all_tasks()?;
        let now = Utc::now();
        let today_local = Local::now().date_naive();

        let mut summary = TaskListSummary::default();
        for task in &all {
            if task.status == "done" {
                summary.completed += 1;
            } else if is_open_task_status(&task.status) {
                summary.open += 1;
                match task.due_at {
                    None => summary.no_due_date += 1,
                    Some(due) => {
                        if due < now {
                            summary.overdue += 1;
                        }
                        if due.with_timezone(&Local).date_naive() == today_local {
                            summary.due_today += 1;
                        }
                    }
                }
            }
        }

        let status_filter = filter
            .status
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("open")
            .to_ascii_lowercase();
        let priority_filter = filter
            .priority
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|p| normalize_task_priority(Some(p)));
        let project_filter = filter
            .project
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase());
        let tag_filter = filter
            .tag
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase());
        let search_filter = filter
            .search
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase());

        let mut filtered: Vec<TaskRecord> = all
            .into_iter()
            .filter(|task| {
                let status_ok = match status_filter.as_str() {
                    "all" => true,
                    "open" => is_open_task_status(&task.status),
                    exact => {
                        let norm = normalize_task_status(Some(exact));
                        task.status == norm
                    }
                };
                if !status_ok {
                    return false;
                }
                if filter.overdue_only
                    && !(is_open_task_status(&task.status)
                        && task.due_at.is_some_and(|due| due < now))
                {
                    return false;
                }
                if filter.no_due_date && task.due_at.is_some() {
                    return false;
                }
                if let Some(before) = filter.due_before {
                    if !task.due_at.is_some_and(|due| due <= before) {
                        return false;
                    }
                }
                if let Some(after) = filter.due_after {
                    if !task.due_at.is_some_and(|due| due >= after) {
                        return false;
                    }
                }
                if let Some(ref prio) = priority_filter {
                    if &task.priority != prio {
                        return false;
                    }
                }
                if let Some(ref proj) = project_filter {
                    if !task
                        .project
                        .as_deref()
                        .is_some_and(|p| p.to_ascii_lowercase() == *proj)
                    {
                        return false;
                    }
                }
                if let Some(ref tag) = tag_filter {
                    if !task.tags.iter().any(|t| t.to_ascii_lowercase() == *tag) {
                        return false;
                    }
                }
                if let Some(ref q) = search_filter {
                    let hit = task.title.to_ascii_lowercase().contains(q)
                        || task.notes.to_ascii_lowercase().contains(q)
                        || task
                            .project
                            .as_deref()
                            .is_some_and(|p| p.to_ascii_lowercase().contains(q))
                        || task
                            .tags
                            .iter()
                            .any(|t| t.to_ascii_lowercase().contains(q));
                    if !hit {
                        return false;
                    }
                }
                true
            })
            .collect();

        filtered.sort_by(|a, b| {
            let due_cmp = match (a.due_at, b.due_at) {
                (Some(da), Some(db)) => da.cmp(&db),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => std::cmp::Ordering::Equal,
            };
            if due_cmp != std::cmp::Ordering::Equal {
                return due_cmp;
            }
            let prio_cmp = task_priority_rank(&a.priority).cmp(&task_priority_rank(&b.priority));
            if prio_cmp != std::cmp::Ordering::Equal {
                return prio_cmp;
            }
            b.created_at.cmp(&a.created_at)
        });

        if let Some(limit) = filter.limit {
            filtered.truncate(limit);
        }

        Ok((filtered, summary))
    }

    pub fn update_task(&self, id: &str, patch: &UpdateTaskRequest) -> Result<Option<TaskRecord>> {
        let Some(mut current) = self.get_task(id)? else {
            return Ok(None);
        };
        let now = Utc::now();

        if let Some(title) = patch.title.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            current.title = title.to_string();
        }
        if let Some(notes) = patch.notes.as_deref() {
            current.notes = notes.trim().to_string();
        }
        if let Some(priority) = patch.priority.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            current.priority = normalize_task_priority(Some(priority));
        }
        if let Some(project) = patch.project.as_deref() {
            let trimmed = project.trim();
            current.project = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            };
        }
        if let Some(tags) = patch.tags.as_ref() {
            current.tags = normalize_task_tags(tags);
        }
        if let Some(notify_teams) = patch.notify_teams {
            current.notify_teams = notify_teams;
        }
        if let Some(due_raw) = patch.due_at.as_deref() {
            let trimmed = due_raw.trim();
            if trimmed.is_empty() {
                current.due_at = None;
            } else {
                let parsed = parse_task_timestamp(trimmed)?;
                if current.due_at != Some(parsed) {
                    current.due_at = Some(parsed);
                    current.reminded_at = None;
                }
            }
        }
        if let Some(remind_raw) = patch.remind_at.as_deref() {
            let trimmed = remind_raw.trim();
            if trimmed.is_empty() {
                current.remind_at = None;
            } else {
                let parsed = parse_task_timestamp(trimmed)?;
                if current.remind_at != Some(parsed) {
                    current.remind_at = Some(parsed);
                    current.reminded_at = None;
                }
            }
        }
        if let Some(snooze_mins) = patch.snooze_minutes {
            if snooze_mins > 0 {
                current.remind_at = Some(now + ChronoDuration::minutes(snooze_mins));
                current.reminded_at = None;
            }
        }
        if let Some(status_raw) = patch.status.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let new_status = normalize_task_status(Some(status_raw));
            if matches!(new_status.as_str(), "done" | "canceled") {
                if current.completed_at.is_none() || current.status != new_status {
                    current.completed_at = Some(now);
                }
            } else {
                current.completed_at = None;
            }
            current.status = new_status;
        }

        current.updated_at = now;
        let tags_json = serde_json::to_string(&current.tags)?;

        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute(
            "UPDATE tasks
             SET title = ?1,
                 notes = ?2,
                 status = ?3,
                 priority = ?4,
                 due_at = ?5,
                 remind_at = ?6,
                 reminded_at = ?7,
                 project = ?8,
                 tags_json = ?9,
                 notify_teams = ?10,
                 updated_at = ?11,
                 completed_at = ?12
             WHERE id = ?13",
            params![
                current.title,
                current.notes,
                current.status,
                current.priority,
                current.due_at.map(|d| d.to_rfc3339()),
                current.remind_at.map(|d| d.to_rfc3339()),
                current.reminded_at.map(|d| d.to_rfc3339()),
                current.project,
                tags_json,
                if current.notify_teams { 1 } else { 0 },
                current.updated_at.to_rfc3339(),
                current.completed_at.map(|d| d.to_rfc3339()),
                id,
            ],
        )?;

        Ok(Some(current))
    }

    pub fn delete_task(&self, id: &str) -> Result<bool> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let changed = conn.execute("DELETE FROM tasks WHERE id = ?1", params![id])?;
        Ok(changed > 0)
    }

    pub fn list_due_task_reminders(&self, now: DateTime<Utc>) -> Result<Vec<TaskRecord>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT id, title, notes, status, priority, due_at, remind_at, reminded_at,
                    project, tags_json, notify_teams, source_thread_id,
                    created_at, updated_at, completed_at
             FROM tasks
             WHERE status NOT IN ('done', 'canceled')
               AND reminded_at IS NULL
               AND (remind_at IS NOT NULL OR due_at IS NOT NULL)",
        )?;
        let rows = stmt.query_map([], row_to_task)?;
        let mut due = Vec::new();
        for r in rows {
            let task = r?;
            let is_due = match (task.remind_at, task.due_at) {
                (Some(remind_at), _) => remind_at <= now,
                (None, Some(due_at)) => due_at <= now,
                (None, None) => false,
            };
            if is_due {
                due.push(task);
            }
        }
        due.sort_by_key(|t| t.remind_at.or(t.due_at));
        Ok(due)
    }

    pub fn mark_task_reminded(&self, id: &str, now: DateTime<Utc>) -> Result<()> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let ts = now.to_rfc3339();
        conn.execute(
            "UPDATE tasks SET reminded_at = ?1, updated_at = ?1 WHERE id = ?2",
            params![ts, id],
        )?;
        Ok(())
    }
}

fn apply_additive_migrations(conn: &Connection) -> Result<()> {
    let mut cols = HashSet::new();
    {
        let mut stmt = conn.prepare("PRAGMA table_info(threads)")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
        for r in rows {
            cols.insert(r?);
        }
    }

    let thread_columns: &[(&str, &str)] = &[
        ("harness", "ALTER TABLE threads ADD COLUMN harness TEXT NOT NULL DEFAULT 'copilot'"),
        ("harness_session_id", "ALTER TABLE threads ADD COLUMN harness_session_id TEXT"),
        ("working_directory", "ALTER TABLE threads ADD COLUMN working_directory TEXT"),
        ("permission_mode", "ALTER TABLE threads ADD COLUMN permission_mode TEXT NOT NULL DEFAULT 'manual'"),
        ("agent_mode", "ALTER TABLE threads ADD COLUMN agent_mode TEXT NOT NULL DEFAULT 'interactive'"),
        ("enabled_mcp_servers_json", "ALTER TABLE threads ADD COLUMN enabled_mcp_servers_json TEXT NOT NULL DEFAULT '[]'"),
        ("model", "ALTER TABLE threads ADD COLUMN model TEXT"),
        ("context_usage_json", "ALTER TABLE threads ADD COLUMN context_usage_json TEXT"),
    ];

    for (col_name, ddl) in thread_columns {
        if !cols.contains(*col_name) {
            conn.execute_batch(ddl)?;
        }
    }

    let mut run_cols = HashSet::new();
    {
        let mut stmt = conn.prepare("PRAGMA table_info(runs)")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
        for r in rows {
            run_cols.insert(r?);
        }
    }
    let run_columns: &[(&str, &str)] = &[
        ("dry_run", "ALTER TABLE runs ADD COLUMN dry_run INTEGER NOT NULL DEFAULT 0"),
        ("hop_count", "ALTER TABLE runs ADD COLUMN hop_count INTEGER NOT NULL DEFAULT 0"),
    ];
    for (col_name, ddl) in run_columns {
        if !run_cols.contains(*col_name) {
            conn.execute_batch(ddl)?;
        }
    }

    let mut msg_cols = HashSet::new();
    {
        let mut stmt = conn.prepare("PRAGMA table_info(messages)")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
        for r in rows {
            msg_cols.insert(r?);
        }
    }
    if !msg_cols.contains("reasoning_text") {
        conn.execute_batch("ALTER TABLE messages ADD COLUMN reasoning_text TEXT")?;
    }
    if !msg_cols.contains("attachments_json") {
        conn.execute_batch("ALTER TABLE messages ADD COLUMN attachments_json TEXT")?;
    }
    if !msg_cols.contains("agent_id") {
        conn.execute_batch("ALTER TABLE messages ADD COLUMN agent_id TEXT")?;
    }

    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS clarifications (
            id TEXT PRIMARY KEY,
            run_id TEXT NOT NULL,
            thread_id TEXT NOT NULL,
            parent_thread_id TEXT,
            parent_run_id TEXT,
            correlation_id TEXT NOT NULL,
            agent_id TEXT NOT NULL,
            agent_name TEXT NOT NULL,
            question TEXT NOT NULL,
            context TEXT,
            options_json TEXT NOT NULL DEFAULT '[]',
            remember_key TEXT,
            status TEXT NOT NULL DEFAULT 'pending',
            answer TEXT,
            remembered INTEGER NOT NULL DEFAULT 0,
            created_at TEXT NOT NULL,
            answered_at TEXT,
            FOREIGN KEY (run_id) REFERENCES runs(id) ON DELETE CASCADE,
            FOREIGN KEY (thread_id) REFERENCES threads(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_clarifications_status_created
            ON clarifications (status, created_at DESC);
        CREATE TABLE IF NOT EXISTS subagent_runs (
            id TEXT PRIMARY KEY,
            subagent_id TEXT NOT NULL,
            run_id TEXT NOT NULL,
            thread_id TEXT NOT NULL,
            parent_subagent_id TEXT,
            tool_call_id TEXT,
            name TEXT NOT NULL,
            display_name TEXT NOT NULL,
            agent_type TEXT,
            execution_mode TEXT,
            model TEXT,
            description TEXT,
            prompt TEXT,
            status TEXT NOT NULL DEFAULT 'running',
            tool_calls_json TEXT NOT NULL DEFAULT '[]',
            output_text TEXT,
            reasoning_text TEXT,
            error TEXT,
            total_tool_calls INTEGER NOT NULL DEFAULT 0,
            total_tokens INTEGER,
            duration_ms INTEGER,
            started_at TEXT NOT NULL,
            finished_at TEXT,
            FOREIGN KEY (run_id) REFERENCES runs(id) ON DELETE CASCADE,
            FOREIGN KEY (thread_id) REFERENCES threads(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_subagent_runs_thread_started
            ON subagent_runs (thread_id, started_at DESC);
        CREATE INDEX IF NOT EXISTS idx_subagent_runs_status_started
            ON subagent_runs (status, started_at DESC);
        CREATE TABLE IF NOT EXISTS external_threads (
            id TEXT PRIMARY KEY,
            source TEXT NOT NULL,
            external_id TEXT NOT NULL,
            thread_id TEXT NOT NULL,
            run_id TEXT,
            agent_id TEXT NOT NULL,
            title TEXT,
            metadata_json TEXT NOT NULL DEFAULT '{}',
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            UNIQUE(source, external_id),
            FOREIGN KEY (thread_id) REFERENCES threads(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_external_threads_thread
            ON external_threads (thread_id, updated_at DESC);
        CREATE TABLE IF NOT EXISTS usage_records (
            id TEXT PRIMARY KEY,
            thread_id TEXT NOT NULL,
            run_id TEXT NOT NULL,
            agent_id TEXT NOT NULL,
            subagent_id TEXT,
            model TEXT NOT NULL,
            is_byok INTEGER NOT NULL DEFAULT 0,
            interaction_type TEXT,
            initiator TEXT,
            input_tokens INTEGER NOT NULL DEFAULT 0,
            output_tokens INTEGER NOT NULL DEFAULT 0,
            cache_read_tokens INTEGER NOT NULL DEFAULT 0,
            cache_write_tokens INTEGER NOT NULL DEFAULT 0,
            reasoning_tokens INTEGER NOT NULL DEFAULT 0,
            premium_cost REAL,
            nano_aiu REAL,
            ai_credits_status TEXT,
            duration_ms INTEGER,
            api_call_id TEXT,
            created_at TEXT NOT NULL,
            FOREIGN KEY (thread_id) REFERENCES threads(id) ON DELETE CASCADE,
            FOREIGN KEY (run_id) REFERENCES runs(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_usage_records_thread
            ON usage_records (thread_id, created_at DESC);
        CREATE INDEX IF NOT EXISTS idx_usage_records_run
            ON usage_records (run_id, created_at DESC);
        CREATE INDEX IF NOT EXISTS idx_usage_records_subagent
            ON usage_records (run_id, subagent_id, created_at DESC);
        CREATE TABLE IF NOT EXISTS secrets (
            name TEXT PRIMARY KEY,
            scope TEXT NOT NULL DEFAULT 'custom',
            description TEXT NOT NULL DEFAULT '',
            nonce BLOB NOT NULL,
            ciphertext BLOB NOT NULL,
            masked_hint TEXT NOT NULL,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS swarms (
            id TEXT PRIMARY KEY,
            title TEXT NOT NULL,
            goal TEXT NOT NULL,
            status TEXT NOT NULL DEFAULT 'active',
            coordinator_thread_id TEXT,
            working_directory TEXT,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_swarms_updated
            ON swarms (updated_at DESC);
        CREATE TABLE IF NOT EXISTS swarm_workers (
            id TEXT PRIMARY KEY,
            swarm_id TEXT NOT NULL,
            roster_name TEXT NOT NULL,
            agent_id TEXT NOT NULL,
            role TEXT NOT NULL DEFAULT 'worker',
            model TEXT,
            workspace_mode TEXT NOT NULL DEFAULT 'inherit',
            worktree_path TEXT,
            status TEXT NOT NULL DEFAULT 'waiting',
            thread_id TEXT NOT NULL,
            active_run_id TEXT,
            last_seen_seq INTEGER NOT NULL DEFAULT 0,
            last_summary TEXT,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            UNIQUE(swarm_id, roster_name),
            FOREIGN KEY (swarm_id) REFERENCES swarms(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_swarm_workers_swarm
            ON swarm_workers (swarm_id, created_at ASC);
        CREATE TABLE IF NOT EXISTS swarm_messages (
            id TEXT PRIMARY KEY,
            swarm_id TEXT NOT NULL,
            seq INTEGER NOT NULL,
            sender TEXT NOT NULL,
            mentions_json TEXT NOT NULL DEFAULT '[]',
            content TEXT NOT NULL,
            kind TEXT NOT NULL DEFAULT 'update',
            created_at TEXT NOT NULL,
            UNIQUE(swarm_id, seq),
            FOREIGN KEY (swarm_id) REFERENCES swarms(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_swarm_messages_swarm_seq
            ON swarm_messages (swarm_id, seq ASC);
        CREATE INDEX IF NOT EXISTS idx_swarms_coordinator_thread
            ON swarms (coordinator_thread_id, updated_at DESC);
        CREATE TABLE IF NOT EXISTS tasks (
            id TEXT PRIMARY KEY,
            title TEXT NOT NULL,
            notes TEXT NOT NULL DEFAULT '',
            status TEXT NOT NULL DEFAULT 'todo',
            priority TEXT NOT NULL DEFAULT 'medium',
            due_at TEXT,
            remind_at TEXT,
            reminded_at TEXT,
            project TEXT,
            tags_json TEXT NOT NULL DEFAULT '[]',
            notify_teams INTEGER NOT NULL DEFAULT 1,
            source_thread_id TEXT,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            completed_at TEXT
        );
        CREATE INDEX IF NOT EXISTS idx_tasks_status_due ON tasks(status, due_at);
        CREATE INDEX IF NOT EXISTS idx_tasks_remind ON tasks(status, remind_at, reminded_at);",
    )?;

    ensure_column(
        conn,
        "swarms",
        "coordinator_last_seen_seq",
        "ALTER TABLE swarms ADD COLUMN coordinator_last_seen_seq INTEGER NOT NULL DEFAULT 0",
    )?;

    Ok(())
}

fn ensure_column(conn: &Connection, table: &str, col_name: &str, ddl: &str) -> Result<()> {
    let mut cols = HashSet::new();
    let pragma = format!("PRAGMA table_info({table})");
    let mut stmt = conn.prepare(&pragma)?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
    for r in rows {
        cols.insert(r?);
    }
    if !cols.contains(col_name) {
        conn.execute_batch(ddl)?;
    }
    Ok(())
}

fn row_to_run(row: &Row<'_>) -> rusqlite::Result<RunRecord> {
    let started_at = parse_dt(&row.get::<_, String>(8)?);
    let finished_str: Option<String> = row.get(9)?;
    let finished_at = finished_str.map(|s| parse_dt(&s));
    let duration_ms = finished_at.map(|fin| (fin - started_at).num_milliseconds().max(0) as u64);
    let dry_run_int: i64 = row.get(10).unwrap_or(0);
    let hop_count_int: i64 = row.get(11).unwrap_or(0);
    Ok(RunRecord {
        id: row.get(0)?,
        agent_id: row.get(1)?,
        thread_id: row.get(2)?,
        correlation_id: row.get(3)?,
        trigger_source: row.get(4)?,
        dry_run: dry_run_int != 0,
        hop_count: hop_count_int.clamp(0, 255) as u8,
        status: RunStatus::from_db(&row.get::<_, String>(5)?),
        steps_taken: row.get::<_, i64>(6)?.max(0) as usize,
        duration_ms,
        usage: None,
        error: row.get(7)?,
        started_at,
        finished_at,
    })
}

fn row_to_external_thread(row: &Row<'_>) -> rusqlite::Result<ExternalThreadRecord> {
    let meta_str: String = row.get(7)?;
    Ok(ExternalThreadRecord {
        id: row.get(0)?,
        source: row.get(1)?,
        external_id: row.get(2)?,
        thread_id: row.get(3)?,
        run_id: row.get(4)?,
        agent_id: row.get(5)?,
        title: row.get(6)?,
        metadata: serde_json::from_str(&meta_str).unwrap_or(Value::Object(Default::default())),
        created_at: parse_dt(&row.get::<_, String>(8)?),
        updated_at: parse_dt(&row.get::<_, String>(9)?),
    })
}

fn normalize_permission_mode(raw: Option<&str>) -> String {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("allow-all") | Some("allow_all") | Some("autopilot") | Some("auto") => {
            "allow-all".to_string()
        }
        Some("assisted") => "assisted".to_string(),
        _ => "manual".to_string(),
    }
}

fn normalize_agent_mode(raw: Option<&str>) -> String {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("plan") => "plan".to_string(),
        Some("autopilot") => "autopilot".to_string(),
        _ => "interactive".to_string(),
    }
}

fn row_to_thread(row: &Row<'_>) -> rusqlite::Result<ThreadRecord> {
    let mcp_json: String = row.get(9)?;
    let enabled_mcp_servers: Vec<String> =
        serde_json::from_str(&mcp_json).unwrap_or_default();
    let harness: String = row.get(4)?;
    let permission_mode: String = row.get(7)?;
    let agent_mode: String = row.get(8)?;
    Ok(ThreadRecord {
        id: row.get(0)?,
        agent_id: row.get(1)?,
        title: row.get(2)?,
        status: row.get(3)?,
        harness: if harness.trim().is_empty() {
            "copilot".to_string()
        } else {
            harness
        },
        harness_session_id: row.get(5)?,
        working_directory: row.get(6)?,
        permission_mode: normalize_permission_mode(Some(&permission_mode)),
        agent_mode: normalize_agent_mode(Some(&agent_mode)),
        enabled_mcp_servers,
        model: row.get(10)?,
        created_at: parse_dt(&row.get::<_, String>(11)?),
        updated_at: parse_dt(&row.get::<_, String>(12)?),
    })
}

fn row_to_clarification(row: &Row<'_>) -> rusqlite::Result<ClarificationRecord> {
    let options_json: String = row.get(10)?;
    let options: Vec<String> = serde_json::from_str(&options_json).unwrap_or_default();
    let remembered_int: i64 = row.get(14)?;
    let answered_str: Option<String> = row.get(16)?;
    Ok(ClarificationRecord {
        id: row.get(0)?,
        run_id: row.get(1)?,
        thread_id: row.get(2)?,
        parent_thread_id: row.get(3)?,
        parent_run_id: row.get(4)?,
        correlation_id: row.get(5)?,
        agent_id: row.get(6)?,
        agent_name: row.get(7)?,
        question: row.get(8)?,
        context: row.get(9)?,
        options,
        remember_key: row.get(11)?,
        status: row.get(12)?,
        answer: row.get(13)?,
        remembered: remembered_int != 0,
        created_at: parse_dt(&row.get::<_, String>(15)?),
        answered_at: answered_str.map(|s| parse_dt(&s)),
    })
}

fn row_to_subagent_run(row: &Row<'_>) -> rusqlite::Result<SubagentRunRecord> {
    let tool_calls_json: String = row.get(14)?;
    let tool_calls: Vec<SubagentToolCallRecord> =
        serde_json::from_str(&tool_calls_json).unwrap_or_default();
    let total_tool_calls: i64 = row.get(18)?;
    let total_tokens: Option<i64> = row.get(19)?;
    let duration_ms: Option<i64> = row.get(20)?;
    let finished_str: Option<String> = row.get(22)?;
    Ok(SubagentRunRecord {
        id: row.get(0)?,
        subagent_id: row.get(1)?,
        run_id: row.get(2)?,
        thread_id: row.get(3)?,
        parent_subagent_id: row.get(4)?,
        tool_call_id: row.get(5)?,
        name: row.get(6)?,
        display_name: row.get(7)?,
        agent_type: row.get(8)?,
        execution_mode: row.get(9)?,
        model: row.get(10)?,
        description: row.get(11)?,
        prompt: row.get(12)?,
        status: row.get(13)?,
        tool_calls,
        output_text: row.get(15)?,
        reasoning_text: row.get(16)?,
        error: row.get(17)?,
        total_tool_calls: total_tool_calls.max(0) as usize,
        total_tokens: total_tokens.map(|v| v.max(0) as u64),
        usage: None,
        duration_ms: duration_ms.map(|v| v.max(0) as u64),
        started_at: parse_dt(&row.get::<_, String>(21)?),
        finished_at: finished_str.map(|s| parse_dt(&s)),
    })
}

fn row_to_swarm(row: &Row<'_>) -> rusqlite::Result<SwarmRecord> {
    Ok(SwarmRecord {
        id: row.get(0)?,
        title: row.get(1)?,
        goal: row.get(2)?,
        status: row.get(3)?,
        coordinator_thread_id: row.get(4)?,
        working_directory: row.get(5)?,
        workers: Vec::new(),
        message_count: 0,
        created_at: parse_dt(&row.get::<_, String>(6)?),
        updated_at: parse_dt(&row.get::<_, String>(7)?),
    })
}

fn row_to_swarm_worker(row: &Row<'_>) -> rusqlite::Result<SwarmWorkerRecord> {
    Ok(SwarmWorkerRecord {
        id: row.get(0)?,
        swarm_id: row.get(1)?,
        roster_name: row.get(2)?,
        agent_id: row.get(3)?,
        role: row.get(4)?,
        model: row.get(5)?,
        workspace_mode: row.get(6)?,
        worktree_path: row.get(7)?,
        status: row.get(8)?,
        thread_id: row.get(9)?,
        active_run_id: row.get(10)?,
        last_seen_seq: row.get(11)?,
        last_summary: row.get(12)?,
        created_at: parse_dt(&row.get::<_, String>(13)?),
        updated_at: parse_dt(&row.get::<_, String>(14)?),
    })
}

fn row_to_swarm_message(row: &Row<'_>) -> rusqlite::Result<SwarmMessageRecord> {
    let mentions_json: String = row.get(4)?;
    let mentions: Vec<String> = serde_json::from_str(&mentions_json).unwrap_or_default();
    Ok(SwarmMessageRecord {
        id: row.get(0)?,
        swarm_id: row.get(1)?,
        seq: row.get(2)?,
        sender: row.get(3)?,
        mentions,
        content: row.get(5)?,
        kind: row.get(6)?,
        created_at: parse_dt(&row.get::<_, String>(7)?),
    })
}

fn query_swarm_workers(conn: &Connection, swarm_id: &str) -> Result<Vec<SwarmWorkerRecord>> {
    let mut stmt = conn.prepare(
        "SELECT id, swarm_id, roster_name, agent_id, role, model, workspace_mode, worktree_path,
                status, thread_id, active_run_id, last_seen_seq, last_summary, created_at, updated_at
         FROM swarm_workers
         WHERE swarm_id = ?1
         ORDER BY created_at ASC",
    )?;
    let rows = stmt.query_map(params![swarm_id], row_to_swarm_worker)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

fn query_swarm_message_count(conn: &Connection, swarm_id: &str) -> Result<usize> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM swarm_messages WHERE swarm_id = ?1",
        params![swarm_id],
        |row| row.get(0),
    )?;
    Ok(count.max(0) as usize)
}

const NANO_AIU_PER_CREDIT: f64 = 1_000_000_000.0;

#[derive(Default)]
struct ModelAcc {
    is_byok: bool,
    calls: u64,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_write_tokens: u64,
    reasoning_tokens: u64,
    premium_sum: f64,
    has_premium: bool,
    ai_credits_sum: f64,
    has_ai_credits: bool,
}

#[derive(Default)]
struct UsageAccumulator {
    calls: u64,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_write_tokens: u64,
    reasoning_tokens: u64,
    subagent_tokens: u64,
    subagent_calls: u64,
    premium_sum: f64,
    has_premium: bool,
    ai_credits_sum: f64,
    ai_credits_reported_calls: u64,
    ai_credits_missing_calls: u64,
    has_byok: bool,
    has_copilot: bool,
    models: HashMap<(String, bool), ModelAcc>,
}

impl UsageAccumulator {
    #[allow(clippy::too_many_arguments)]
    fn push(
        &mut self,
        model: String,
        is_byok: bool,
        subagent_id: Option<&str>,
        input_tokens: u64,
        output_tokens: u64,
        cache_read_tokens: u64,
        cache_write_tokens: u64,
        reasoning_tokens: u64,
        premium_cost: Option<f64>,
        nano_aiu: Option<f64>,
        ai_credits_status: Option<&str>,
    ) {
        self.calls = self.calls.saturating_add(1);
        self.input_tokens = self.input_tokens.saturating_add(input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(output_tokens);
        self.cache_read_tokens = self.cache_read_tokens.saturating_add(cache_read_tokens);
        self.cache_write_tokens = self.cache_write_tokens.saturating_add(cache_write_tokens);
        self.reasoning_tokens = self.reasoning_tokens.saturating_add(reasoning_tokens);
        let call_total = input_tokens.saturating_add(output_tokens);
        if subagent_id.is_some_and(|s| !s.trim().is_empty()) {
            self.subagent_calls = self.subagent_calls.saturating_add(1);
            self.subagent_tokens = self.subagent_tokens.saturating_add(call_total);
        }
        if is_byok {
            self.has_byok = true;
        } else {
            self.has_copilot = true;
        }

        let clean_premium = premium_cost.filter(|v| v.is_finite() && *v >= 0.0);
        if let Some(p) = clean_premium {
            self.premium_sum += p;
            self.has_premium = true;
        }

        let credits_for_call = nano_aiu
            .filter(|v| v.is_finite() && *v >= 0.0)
            .map(|n| n / NANO_AIU_PER_CREDIT);
        let status_unavailable = matches!(ai_credits_status, Some("unavailable"));
        if let Some(c) = credits_for_call {
            if !status_unavailable {
                self.ai_credits_sum += c;
                self.ai_credits_reported_calls += 1;
            } else {
                self.ai_credits_missing_calls += 1;
            }
        } else if !is_byok {
            self.ai_credits_missing_calls += 1;
        }

        let entry = self
            .models
            .entry((model, is_byok))
            .or_insert_with(|| ModelAcc {
                is_byok,
                ..Default::default()
            });
        entry.calls = entry.calls.saturating_add(1);
        entry.input_tokens = entry.input_tokens.saturating_add(input_tokens);
        entry.output_tokens = entry.output_tokens.saturating_add(output_tokens);
        entry.cache_read_tokens = entry.cache_read_tokens.saturating_add(cache_read_tokens);
        entry.cache_write_tokens = entry.cache_write_tokens.saturating_add(cache_write_tokens);
        entry.reasoning_tokens = entry.reasoning_tokens.saturating_add(reasoning_tokens);
        if let Some(p) = clean_premium {
            entry.premium_sum += p;
            entry.has_premium = true;
        }
        if let Some(c) = credits_for_call {
            if !status_unavailable {
                entry.ai_credits_sum += c;
                entry.has_ai_credits = true;
            }
        }
    }

    fn finish(self) -> UsageSummary {
        let mut by_model: Vec<ModelUsageBreakdown> = self
            .models
            .into_iter()
            .map(|((model, _), m)| ModelUsageBreakdown {
                model,
                is_byok: m.is_byok,
                calls: m.calls,
                input_tokens: m.input_tokens,
                output_tokens: m.output_tokens,
                cache_read_tokens: m.cache_read_tokens,
                cache_write_tokens: m.cache_write_tokens,
                reasoning_tokens: m.reasoning_tokens,
                total_tokens: m.input_tokens.saturating_add(m.output_tokens),
                premium_requests: m.has_premium.then_some(m.premium_sum),
                ai_credits: m.has_ai_credits.then_some(m.ai_credits_sum),
            })
            .collect();
        by_model.sort_by(|a, b| {
            b.total_tokens
                .cmp(&a.total_tokens)
                .then_with(|| a.model.cmp(&b.model))
        });

        let (ai_credits, ai_credits_status) = if self.ai_credits_reported_calls > 0 {
            let status = if self.ai_credits_missing_calls == 0 && !self.has_byok {
                "complete"
            } else {
                "partial"
            };
            (Some(self.ai_credits_sum), Some(status.to_string()))
        } else if self.calls > 0 {
            (None, Some("unavailable".to_string()))
        } else {
            (None, None)
        };

        UsageSummary {
            calls: self.calls,
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
            cache_read_tokens: self.cache_read_tokens,
            cache_write_tokens: self.cache_write_tokens,
            reasoning_tokens: self.reasoning_tokens,
            total_tokens: self.input_tokens.saturating_add(self.output_tokens),
            subagent_tokens: self.subagent_tokens,
            subagent_calls: self.subagent_calls,
            premium_requests: self.has_premium.then_some(self.premium_sum),
            ai_credits,
            ai_credits_status,
            has_byok: self.has_byok,
            has_copilot: self.has_copilot,
            by_model,
        }
    }
}

fn query_usage_summary<P: rusqlite::Params>(
    conn: &Connection,
    where_clause: &str,
    query_params: P,
) -> Result<UsageSummary> {
    let sql = format!(
        "SELECT model, is_byok, subagent_id, input_tokens, output_tokens,
                cache_read_tokens, cache_write_tokens, reasoning_tokens,
                premium_cost, nano_aiu, ai_credits_status
         FROM usage_records
         {where_clause}"
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(query_params)?;
    let mut acc = UsageAccumulator::default();
    while let Some(row) = rows.next()? {
        let model: String = row.get(0)?;
        let is_byok: i64 = row.get(1)?;
        let subagent_id: Option<String> = row.get(2)?;
        let input_tokens: i64 = row.get(3)?;
        let output_tokens: i64 = row.get(4)?;
        let cache_read_tokens: i64 = row.get(5)?;
        let cache_write_tokens: i64 = row.get(6)?;
        let reasoning_tokens: i64 = row.get(7)?;
        let premium_cost: Option<f64> = row.get(8)?;
        let nano_aiu: Option<f64> = row.get(9)?;
        let ai_credits_status: Option<String> = row.get(10)?;
        acc.push(
            model,
            is_byok != 0,
            subagent_id.as_deref(),
            input_tokens.max(0) as u64,
            output_tokens.max(0) as u64,
            cache_read_tokens.max(0) as u64,
            cache_write_tokens.max(0) as u64,
            reasoning_tokens.max(0) as u64,
            premium_cost,
            nano_aiu,
            ai_credits_status.as_deref(),
        );
    }
    Ok(acc.finish())
}

fn attach_run_usage(conn: &Connection, runs: &mut [RunRecord]) -> Result<()> {
    if runs.is_empty() {
        return Ok(());
    }
    let placeholders = vec!["?"; runs.len()].join(", ");
    let sql = format!(
        "SELECT run_id, model, is_byok, subagent_id, input_tokens, output_tokens,
                cache_read_tokens, cache_write_tokens, reasoning_tokens,
                premium_cost, nano_aiu, ai_credits_status
         FROM usage_records
         WHERE run_id IN ({placeholders})"
    );
    let mut stmt = conn.prepare(&sql)?;
    let id_params: Vec<&dyn rusqlite::ToSql> =
        runs.iter().map(|r| &r.id as &dyn rusqlite::ToSql).collect();
    let mut rows = stmt.query(id_params.as_slice())?;
    let mut acc_by_run: HashMap<String, UsageAccumulator> = HashMap::new();
    while let Some(row) = rows.next()? {
        let run_id: String = row.get(0)?;
        let model: String = row.get(1)?;
        let is_byok: i64 = row.get(2)?;
        let subagent_id: Option<String> = row.get(3)?;
        let input_tokens: i64 = row.get(4)?;
        let output_tokens: i64 = row.get(5)?;
        let cache_read_tokens: i64 = row.get(6)?;
        let cache_write_tokens: i64 = row.get(7)?;
        let reasoning_tokens: i64 = row.get(8)?;
        let premium_cost: Option<f64> = row.get(9)?;
        let nano_aiu: Option<f64> = row.get(10)?;
        let ai_credits_status: Option<String> = row.get(11)?;
        acc_by_run.entry(run_id).or_default().push(
            model,
            is_byok != 0,
            subagent_id.as_deref(),
            input_tokens.max(0) as u64,
            output_tokens.max(0) as u64,
            cache_read_tokens.max(0) as u64,
            cache_write_tokens.max(0) as u64,
            reasoning_tokens.max(0) as u64,
            premium_cost,
            nano_aiu,
            ai_credits_status.as_deref(),
        );
    }
    for run in runs {
        if let Some(acc) = acc_by_run.remove(&run.id) {
            let summary = acc.finish();
            if summary.calls > 0 {
                run.usage = Some(summary);
            }
        }
    }
    Ok(())
}

fn attach_subagent_usage(conn: &Connection, subagents: &mut [SubagentRunRecord]) -> Result<()> {
    if subagents.is_empty() {
        return Ok(());
    }
    let unique_run_ids: Vec<String> = subagents
        .iter()
        .map(|s| s.run_id.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let placeholders = vec!["?"; unique_run_ids.len()].join(", ");
    let sql = format!(
        "SELECT run_id, subagent_id, model, is_byok, input_tokens, output_tokens,
                cache_read_tokens, cache_write_tokens, reasoning_tokens,
                premium_cost, nano_aiu, ai_credits_status
         FROM usage_records
         WHERE subagent_id IS NOT NULL AND run_id IN ({placeholders})"
    );
    let mut stmt = conn.prepare(&sql)?;
    let id_params: Vec<&dyn rusqlite::ToSql> = unique_run_ids
        .iter()
        .map(|id| id as &dyn rusqlite::ToSql)
        .collect();
    let mut rows = stmt.query(id_params.as_slice())?;
    let mut acc_by_key: HashMap<(String, String), UsageAccumulator> = HashMap::new();
    while let Some(row) = rows.next()? {
        let run_id: String = row.get(0)?;
        let Some(subagent_id) = row.get::<_, Option<String>>(1)? else {
            continue;
        };
        let model: String = row.get(2)?;
        let is_byok: i64 = row.get(3)?;
        let input_tokens: i64 = row.get(4)?;
        let output_tokens: i64 = row.get(5)?;
        let cache_read_tokens: i64 = row.get(6)?;
        let cache_write_tokens: i64 = row.get(7)?;
        let reasoning_tokens: i64 = row.get(8)?;
        let premium_cost: Option<f64> = row.get(9)?;
        let nano_aiu: Option<f64> = row.get(10)?;
        let ai_credits_status: Option<String> = row.get(11)?;
        acc_by_key
            .entry((run_id, subagent_id.clone()))
            .or_default()
            .push(
                model,
                is_byok != 0,
                Some(subagent_id.as_str()),
                input_tokens.max(0) as u64,
                output_tokens.max(0) as u64,
                cache_read_tokens.max(0) as u64,
                cache_write_tokens.max(0) as u64,
                reasoning_tokens.max(0) as u64,
                premium_cost,
                nano_aiu,
                ai_credits_status.as_deref(),
            );
    }
    for sub in subagents {
        let key = (sub.run_id.clone(), sub.subagent_id.clone());
        let acc = acc_by_key.remove(&key).or_else(|| {
            sub.tool_call_id
                .as_ref()
                .and_then(|tcid| acc_by_key.remove(&(sub.run_id.clone(), tcid.clone())))
        });
        if let Some(acc) = acc {
            let summary = acc.finish();
            if summary.calls > 0 {
                if sub.total_tokens.is_none() || sub.total_tokens == Some(0) {
                    sub.total_tokens = Some(summary.total_tokens);
                }
                sub.usage = Some(summary);
            }
        }
    }
    Ok(())
}

fn parse_dt(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s)
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now())
}


pub fn is_generic_thread_title(title: &str) -> bool {
    let lower = title.trim().to_lowercase();
    lower.is_empty()
        || matches!(
            lower.as_str(),
            "jarvis" | "jarvis session" | "new thread" | "new chat" | "new session"
        )
}

pub fn derive_thread_title_from_prompt(prompt: &str) -> String {
    // Take first non-empty line outside fenced code blocks
    let mut first_line = String::new();
    let mut in_fence = false;
    for raw_line in prompt.lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence || trimmed.is_empty() {
            continue;
        }
        first_line = trimmed.to_string();
        break;
    }

    if first_line.is_empty() {
        return "New thread".to_string();
    }

    // Strip leading markdown heading / bullet / quote markers
    let mut s = first_line
        .trim_start_matches(|c: char| matches!(c, '#' | '>' | '-' | '*' | '"' | '\'' | '`'))
        .trim()
        .to_string();

    // Collapse internal whitespace
    s = s.split_whitespace().collect::<Vec<_>>().join(" ");

    // Strip common conversational filler prefixes (iteratively up to 2 passes)
    let prefixes = [
        "hey jarvis,",
        "hey jarvis ",
        "hi jarvis,",
        "hi jarvis ",
        "hello jarvis,",
        "hello jarvis ",
        "jarvis,",
        "jarvis ",
        "please ",
        "pls ",
        "can you ",
        "could you ",
        "would you ",
        "will you ",
        "help me ",
        "i want you to ",
        "i need you to ",
        "i want to ",
        "i need to ",
    ];
    for _ in 0..2 {
        let lower = s.to_lowercase();
        let mut stripped = false;
        for prefix in prefixes {
            if lower.starts_with(prefix) && s.len() > prefix.len() + 3 {
                s = s[prefix.len()..].trim_start().to_string();
                stripped = true;
                break;
            }
        }
        if !stripped {
            break;
        }
    }

    // Cut cleanly at sentence boundary if there's a long multi-sentence prompt
    if let Some(pos) = s.find(". ").filter(|&p| p >= 12 && p <= 56) {
        s.truncate(pos);
    }

    // Trim trailing punctuation
    s = s
        .trim_end_matches(|c: char| matches!(c, '.' | '?' | '!' | ':' | ';' | ','))
        .trim()
        .to_string();

    if s.is_empty() {
        return "New thread".to_string();
    }

    // Capitalize first letter cleanly
    let mut chars = s.chars();
    let capitalized = match chars.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
        None => String::new(),
    };

    // Cap to ~52 chars on a word boundary
    const MAX_LEN: usize = 52;
    if capitalized.chars().count() <= MAX_LEN {
        return capitalized;
    }

    let mut cut = String::new();
    for word in capitalized.split_whitespace() {
        let next_len = if cut.is_empty() {
            word.chars().count()
        } else {
            cut.chars().count() + 1 + word.chars().count()
        };
        if next_len > MAX_LEN - 1 {
            break;
        }
        if !cut.is_empty() {
            cut.push(' ');
        }
        cut.push_str(word);
    }
    if cut.is_empty() {
        cut = capitalized.chars().take(MAX_LEN - 1).collect();
    }
    format!("{cut}…")
}

pub fn sanitize_llm_thread_title(raw: &str) -> Option<String> {
    let line = raw
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())?;
    let cleaned = line
        .trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | '*' | '#' | '-' | ' '))
        .trim_end_matches(|c: char| matches!(c, '.' | '?' | '!' | ':'))
        .trim();
    let normalized = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let count = normalized.chars().count();
    if count < 3 || count > 64 || is_generic_thread_title(&normalized) {
        return None;
    }
    Some(normalized)
}

fn row_to_task(row: &Row<'_>) -> rusqlite::Result<TaskRecord> {
    let due_str: Option<String> = row.get(5)?;
    let remind_str: Option<String> = row.get(6)?;
    let reminded_str: Option<String> = row.get(7)?;
    let tags_json: String = row.get(9)?;
    let tags: Vec<String> = serde_json::from_str(&tags_json).unwrap_or_default();
    let notify_teams_int: i64 = row.get(10)?;
    let created_at = parse_dt(&row.get::<_, String>(12)?);
    let updated_at = parse_dt(&row.get::<_, String>(13)?);
    let completed_str: Option<String> = row.get(14)?;

    Ok(TaskRecord {
        id: row.get(0)?,
        title: row.get(1)?,
        notes: row.get(2)?,
        status: row.get(3)?,
        priority: row.get(4)?,
        due_at: due_str.as_deref().map(parse_dt),
        remind_at: remind_str.as_deref().map(parse_dt),
        reminded_at: reminded_str.as_deref().map(parse_dt),
        project: row.get(8)?,
        tags,
        notify_teams: notify_teams_int != 0,
        source_thread_id: row.get(11)?,
        created_at,
        updated_at,
        completed_at: completed_str.as_deref().map(parse_dt),
    })
}

pub fn parse_task_timestamp(raw: &str) -> Result<DateTime<Utc>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        anyhow::bail!("timestamp cannot be empty");
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Ok(dt.with_timezone(&Utc));
    }
    if let Ok(date) = NaiveDate::parse_from_str(trimmed, "%Y-%m-%d") {
        let naive = date
            .and_hms_opt(9, 0, 0)
            .ok_or_else(|| anyhow::anyhow!("invalid date `{trimmed}`"))?;
        let local_dt = Local
            .from_local_datetime(&naive)
            .earliest()
            .or_else(|| Local.from_local_datetime(&naive).latest())
            .ok_or_else(|| anyhow::anyhow!("could not resolve local time for `{trimmed}`"))?;
        return Ok(local_dt.with_timezone(&Utc));
    }
    for fmt in &[
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%d %H:%M",
    ] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(trimmed, fmt) {
            if let Some(local_dt) = Local
                .from_local_datetime(&naive)
                .earliest()
                .or_else(|| Local.from_local_datetime(&naive).latest())
            {
                return Ok(local_dt.with_timezone(&Utc));
            }
        }
    }
    anyhow::bail!(
        "invalid timestamp `{trimmed}` (expected RFC3339 like 2026-12-22T15:00:00+05:30 or YYYY-MM-DD)"
    )
}

fn normalize_task_status(raw: Option<&str>) -> String {
    match raw
        .map(str::trim)
        .unwrap_or("todo")
        .to_ascii_lowercase()
        .as_str()
    {
        "in_progress" | "in-progress" | "in progress" | "doing" => "in_progress".to_string(),
        "waiting" | "blocked" | "on_hold" => "waiting".to_string(),
        "done" | "completed" | "complete" => "done".to_string(),
        "canceled" | "cancelled" => "canceled".to_string(),
        _ => "todo".to_string(),
    }
}

fn normalize_task_priority(raw: Option<&str>) -> String {
    match raw
        .map(str::trim)
        .unwrap_or("medium")
        .to_ascii_lowercase()
        .as_str()
    {
        "urgent" | "critical" | "p0" => "urgent".to_string(),
        "high" | "p1" => "high".to_string(),
        "low" | "p3" => "low".to_string(),
        _ => "medium".to_string(),
    }
}

fn normalize_task_tags(tags: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for tag in tags {
        let trimmed = tag.trim();
        if trimmed.is_empty() {
            continue;
        }
        let key = trimmed.to_ascii_lowercase();
        if seen.insert(key) {
            out.push(trimmed.to_string());
        }
    }
    out
}

fn is_open_task_status(status: &str) -> bool {
    !matches!(status, "done" | "canceled")
}

fn task_priority_rank(priority: &str) -> u8 {
    match priority {
        "urgent" => 0,
        "high" => 1,
        "medium" => 2,
        "low" => 3,
        _ => 4,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jarvis_core::agent::load_agents_from_dir;
    use jarvis_core::JarvisConfig;
    use serde_json::json;
    use std::path::PathBuf;

    fn temp_db_path(label: &str) -> PathBuf {
        let mut p = std::env::temp_dir();
        p.push(format!("jarvis-test-{label}-{}.db", Uuid::new_v4()));
        p
    }

    #[test]
    fn external_threads_and_crash_recovery_round_trip() {
        let path = temp_db_path("inbox-recovery");
        let db = Database::open(&path).expect("open temp db");

        let thread = db
            .create_thread("jira-autoprep", "[jira] PROJ-101")
            .expect("create thread");
        let run = db
            .create_run("jira-autoprep", &thread.id, "corr-1", "inbox:jira")
            .expect("create run");

        // Single-flight lock sees active running run
        let blocker = db
            .has_active_or_blocked_run_for_agent("jira-autoprep")
            .expect("check blocker");
        assert_eq!(blocker.as_ref().map(|r| r.id.as_str()), Some(run.id.as_str()));

        // External thread upsert + lookup
        let ext = db
            .upsert_external_thread(
                "jira",
                "PROJ-101",
                &thread.id,
                Some(&run.id),
                "jira-autoprep",
                Some("[jira] PROJ-101"),
                &json!({ "priority": "High" }),
            )
            .expect("upsert external thread");
        assert_eq!(ext.external_id, "PROJ-101");

        let fetched = db
            .get_external_thread("jira", "PROJ-101")
            .expect("get external thread")
            .expect("record exists");
        assert_eq!(fetched.thread_id, thread.id);
        assert_eq!(fetched.run_id.as_deref(), Some(run.id.as_str()));

        // Startup crash recovery marks running run as failed and clears single-flight lock
        let recovered = db.recover_orphaned_runs().expect("recover runs");
        assert_eq!(recovered, 1);
        let after = db.get_run(&run.id).expect("get run").expect("run exists");
        assert_eq!(after.status, RunStatus::Failed);
        assert!(db
            .has_active_or_blocked_run_for_agent("jira-autoprep")
            .expect("recheck blocker")
            .is_none());

        drop(db);
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(format!("{}-wal", path.display()));
        let _ = fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn all_shipped_agents_and_example_config_parse_cleanly() {
        let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(|p| p.parent())
            .expect("workspace root");

        let agents =
            load_agents_from_dir(&workspace_root.join("agents")).expect("load agents directory");
        let ids: Vec<&str> = agents.iter().map(|a| a.meta.id.as_str()).collect();
        assert!(ids.contains(&"jarvis"), "missing jarvis agent");
        assert!(ids.contains(&"prod-file-monitor"), "missing prod-file-monitor agent");
        assert!(ids.contains(&"vuln-triage"), "missing vuln-triage agent");
        assert!(ids.contains(&"jira-autoprep"), "missing jira-autoprep agent");

        let cfg = JarvisConfig::load(&workspace_root.join("jarvis.toml.example"))
            .expect("parse jarvis.toml.example");
        assert!(cfg.notifications.enabled);
        assert!(cfg.scheduler.single_flight_per_agent);
        assert!(cfg.security.redact_secrets_in_logs);
    }

    #[test]
    fn usage_records_and_context_usage_roundtrip_copilot_and_byok() {
        let path = std::env::temp_dir().join(format!("jarvis-usage-test-{}.db", Uuid::new_v4()));
        let db = Database::open(&path).expect("open db");

        let thread = db.create_thread("jarvis", "Usage Test").expect("create thread");
        let run = db
            .create_run("jarvis", &thread.id, "corr-usage-1", "manual")
            .expect("create run");

        // 1. Native Copilot main-agent call with AI credits + premium cost
        db.insert_usage_record(&UsageRecordInput {
            thread_id: thread.id.clone(),
            run_id: run.id.clone(),
            agent_id: "jarvis".to_string(),
            subagent_id: None,
            model: "claude-sonnet-4".to_string(),
            is_byok: false,
            interaction_type: Some("conversation-agent".to_string()),
            initiator: None,
            input_tokens: 4000,
            output_tokens: 1000,
            cache_read_tokens: 2000,
            cache_write_tokens: 500,
            reasoning_tokens: 300,
            premium_cost: Some(1.0),
            nano_aiu: Some(250_000_000.0), // 0.25 AI credits
            ai_credits_status: Some("complete".to_string()),
            duration_ms: Some(1400),
            api_call_id: Some("call-1".to_string()),
        })
        .expect("insert copilot usage");

        // 2. Subagent call on BYOK (no AI credits reported -> should mark summary partial, never fake 0)
        db.upsert_subagent_run(&SubagentRunRecord {
            id: format!("{}::sub-1", run.id),
            subagent_id: "sub-1".to_string(),
            run_id: run.id.clone(),
            thread_id: thread.id.clone(),
            parent_subagent_id: None,
            tool_call_id: Some("tc-sub-1".to_string()),
            name: "explorer".to_string(),
            display_name: "Explorer".to_string(),
            agent_type: Some("explore".to_string()),
            execution_mode: Some("sync".to_string()),
            model: Some("gemini-4-hydrogen".to_string()),
            description: Some("Scan files".to_string()),
            prompt: None,
            status: "completed".to_string(),
            tool_calls: Vec::new(),
            output_text: None,
            reasoning_text: None,
            error: None,
            total_tool_calls: 2,
            total_tokens: None,
            usage: None,
            duration_ms: Some(900),
            started_at: Utc::now(),
            finished_at: Some(Utc::now()),
        })
        .expect("upsert subagent");

        db.insert_usage_record(&UsageRecordInput {
            thread_id: thread.id.clone(),
            run_id: run.id.clone(),
            agent_id: "jarvis".to_string(),
            subagent_id: Some("sub-1".to_string()),
            model: "gemini-4-hydrogen".to_string(),
            is_byok: true,
            interaction_type: Some("conversation-subagent".to_string()),
            initiator: Some("sub-agent".to_string()),
            input_tokens: 2500,
            output_tokens: 500,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 150,
            premium_cost: None,
            nano_aiu: None,
            ai_credits_status: Some("unavailable".to_string()),
            duration_ms: Some(800),
            api_call_id: Some("call-2".to_string()),
        })
        .expect("insert byok subagent usage");

        // 3. Persist context window snapshot
        db.update_thread_context_usage(
            &thread.id,
            &ContextUsageSnapshot {
                current_tokens: 18_500,
                token_limit: 128_000,
                messages_length: 6,
                system_tokens: 1_500.into(),
                conversation_tokens: 15_800.into(),
                tool_definitions_tokens: 1_200.into(),
                updated_at: Some(Utc::now()),
            },
        )
        .expect("update context usage");

        // Verify thread usage rollup
        let tu = db.get_thread_usage(&thread.id).expect("get thread usage");
        assert_eq!(tu.summary.calls, 2);
        assert_eq!(tu.summary.input_tokens, 6500);
        assert_eq!(tu.summary.output_tokens, 1500);
        assert_eq!(tu.summary.total_tokens, 8000);
        assert_eq!(tu.summary.cache_read_tokens, 2000);
        assert_eq!(tu.summary.reasoning_tokens, 450);
        assert_eq!(tu.summary.subagent_calls, 1);
        assert_eq!(tu.summary.subagent_tokens, 3000);
        assert!(tu.summary.has_copilot);
        assert!(tu.summary.has_byok);
        assert!((tu.summary.ai_credits.unwrap() - 0.25).abs() < 1e-6);
        assert_eq!(tu.summary.ai_credits_status.as_deref(), Some("partial"));
        assert!((tu.summary.premium_requests.unwrap() - 1.0).abs() < 1e-6);
        assert_eq!(tu.summary.by_model.len(), 2);
        let ctx = tu.context.expect("context snapshot persisted");
        assert_eq!(ctx.current_tokens, 18_500);
        assert_eq!(ctx.token_limit, 128_000);

        // Verify run & subagent usage hydration
        let fetched_run = db.get_run(&run.id).expect("get run").expect("run exists");
        assert_eq!(fetched_run.usage.as_ref().map(|u| u.total_tokens), Some(8000));

        let subs = db.list_subagent_runs(Some(&thread.id), 10).expect("list subagents");
        assert_eq!(subs.len(), 1);
        assert_eq!(subs[0].total_tokens, Some(3000));
        let sub_u = subs[0].usage.as_ref().expect("subagent usage attached");
        assert!(sub_u.has_byok);
        assert!(!sub_u.has_copilot);
        assert!(sub_u.ai_credits.is_none());
        assert_eq!(sub_u.ai_credits_status.as_deref(), Some("unavailable"));

        // Verify BYOK-only thread never reports fake 0 credits
        let byok_thread = db.create_thread("jarvis", "BYOK Only").expect("create byok thread");
        let byok_run = db
            .create_run("jarvis", &byok_thread.id, "corr-byok-1", "manual")
            .expect("create byok run");
        db.insert_usage_record(&UsageRecordInput {
            thread_id: byok_thread.id.clone(),
            run_id: byok_run.id.clone(),
            agent_id: "jarvis".to_string(),
            subagent_id: None,
            model: "gemini-4-hydrogen".to_string(),
            is_byok: true,
            interaction_type: None,
            initiator: None,
            input_tokens: 1200,
            output_tokens: 300,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            premium_cost: None,
            nano_aiu: None,
            ai_credits_status: Some("unavailable".to_string()),
            duration_ms: Some(500),
            api_call_id: None,
        })
        .expect("insert byok usage");
        let byok_tu = db.get_thread_usage(&byok_thread.id).expect("get byok usage");
        assert!(byok_tu.summary.ai_credits.is_none());
        assert!(byok_tu.summary.premium_requests.is_none());
        assert_eq!(byok_tu.summary.ai_credits_status.as_deref(), Some("unavailable"));

        // Verify global usage rollup across both threads
        let mut names = HashMap::new();
        names.insert("jarvis".to_string(), "Jarvis".to_string());
        let global = db.get_global_usage("7d", &names).expect("get global usage");
        assert_eq!(global.range, "7d");
        assert_eq!(global.summary.calls, 3);
        assert_eq!(global.summary.total_tokens, 9500);
        assert_eq!(global.runs, 2);
        assert_eq!(global.active_threads, 2);
        assert_eq!(global.by_agent.len(), 1);
        assert_eq!(global.by_agent[0].agent_name, "Jarvis");
        assert_eq!(global.by_agent[0].runs, 2);
        assert_eq!(global.top_threads.len(), 2);
        assert_eq!(global.top_threads[0].thread_id, thread.id);
        assert_eq!(global.by_day.len(), 7);

        drop(db);
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(format!("{}-wal", path.display()));
        let _ = fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn message_reasoning_persists_across_reload() {
        let path = temp_db_path("msg-reasoning");
        let db = Database::open(&path).expect("open db");
        let thread = db.create_thread("jarvis", "Reasoning Test").expect("thread");

        let saved = db
            .append_message_with_reasoning(
                &thread.id,
                "assistant",
                "Here is the complete answer.",
                Some("Step 1: check config.\nStep 2: verify endpoints.".to_string()),
                None,
                None,
            )
            .expect("append assistant message with reasoning");
        assert_eq!(
            saved.reasoning_text.as_deref(),
            Some("Step 1: check config.\nStep 2: verify endpoints.")
        );

        let plain = db
            .append_message(&thread.id, "assistant", "Follow-up without reasoning.", None, None)
            .expect("append plain message");
        assert!(plain.reasoning_text.is_none());

        let reloaded = db.list_messages(&thread.id, 20).expect("list messages");
        assert_eq!(reloaded.len(), 2);
        assert_eq!(
            reloaded[0].reasoning_text.as_deref(),
            Some("Step 1: check config.\nStep 2: verify endpoints.")
        );
        assert_eq!(reloaded[0].content, "Here is the complete answer.");
        assert!(reloaded[1].reasoning_text.is_none());

        drop(db);
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(format!("{}-wal", path.display()));
        let _ = fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn message_attachments_persist_and_hydrate_backwards_compatibly() {
        let path = temp_db_path("msg-attachments");
        let db = Database::open(&path).expect("open db");
        let thread = db
            .create_thread("jarvis", "Attachments Test")
            .expect("thread");

        // Legacy message with no attachments (NULL attachments_json)
        let plain = db
            .append_message(&thread.id, "user", "Plain message", None, None)
            .expect("append plain");
        assert!(plain.attachments.is_empty());

        // Message with structured attachments
        let att = AttachmentRecord {
            id: "att-123".to_string(),
            kind: "file".to_string(),
            name: "quarterly-report.pdf".to_string(),
            mime_type: "application/pdf".to_string(),
            size_bytes: 4096,
            path: Some("D:/Github/Jarvis/data/attachments/t/att-123-quarterly-report.pdf".to_string()),
            url: Some(format!("/api/attachments/{}/att-123", thread.id)),
            data_url: None,
            preview_text: Some("Q4 revenue summary".to_string()),
            line_count: Some(120),
            source: Some("upload".to_string()),
        };
        let saved = db
            .append_message_full(
                &thread.id,
                "user",
                "Please summarize this report.",
                None,
                None,
                None,
                vec![att.clone()],
            )
            .expect("append message with attachment");
        assert_eq!(saved.attachments.len(), 1);
        assert_eq!(saved.attachments[0], att);

        let reloaded = db.list_messages(&thread.id, 20).expect("list messages");
        assert_eq!(reloaded.len(), 2);
        assert!(reloaded[0].attachments.is_empty());
        assert_eq!(reloaded[1].attachments.len(), 1);
        assert_eq!(reloaded[1].attachments[0], att);

        drop(db);
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(format!("{}-wal", path.display()));
        let _ = fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn message_agent_id_persists_and_hydrates() {
        let path = temp_db_path("msg-agent-id");
        let db = Database::open(&path).expect("open db");
        let thread = db.create_thread("jarvis", "Shared Thread").expect("thread");

        let user_msg = db
            .append_message(&thread.id, "user", "@github-reviewer check PR #42", None, None)
            .expect("append user msg");
        assert!(user_msg.agent_id.is_none());

        let assistant_msg = db
            .append_message_with_agent(
                &thread.id,
                "assistant",
                "PR #42 looks solid.",
                Some("github-reviewer".to_string()),
                Some("Checked diff.".to_string()),
                None,
                None,
            )
            .expect("append specialist msg");
        assert_eq!(assistant_msg.agent_id.as_deref(), Some("github-reviewer"));

        let reloaded = db.list_messages(&thread.id, 20).expect("list messages");
        assert_eq!(reloaded.len(), 2);
        assert!(reloaded[0].agent_id.is_none());
        assert_eq!(reloaded[1].agent_id.as_deref(), Some("github-reviewer"));
        assert_eq!(reloaded[1].reasoning_text.as_deref(), Some("Checked diff."));

        drop(db);
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(format!("{}-wal", path.display()));
        let _ = fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn swarm_db_crud_and_atomic_seq_increments() {
        let path = temp_db_path("swarm-crud");
        let db = Database::open(&path).expect("open db");
        let coord_thread = db.create_thread("jarvis", "Coord").expect("coord thread");
        let worker_thread = db.create_thread("jarvis", "Worker 1").expect("worker thread");

        let swarm = db
            .create_swarm(
                "Build Feature X",
                "Implement backend and frontend in parallel",
                Some(&coord_thread.id),
                Some("D:/repo"),
            )
            .expect("create swarm");
        assert_eq!(swarm.status, "active");
        assert_eq!(swarm.coordinator_thread_id.as_deref(), Some(coord_thread.id.as_str()));

        let worker = db
            .add_swarm_worker(
                &swarm.id,
                "backend",
                "jarvis",
                "Backend Engineer",
                Some("gpt-5"),
                "inherit",
                None,
                &worker_thread.id,
            )
            .expect("add worker");
        assert_eq!(worker.roster_name, "backend");
        assert_eq!(worker.status, "waiting");
        assert_eq!(worker.last_seen_seq, 0);

        let updated_worker = db
            .update_swarm_worker_state(
                &worker.id,
                Some("working"),
                Some(Some("run-123")),
                Some(2),
                Some(Some("Implementing API")),
            )
            .expect("update worker")
            .expect("worker exists");
        assert_eq!(updated_worker.status, "working");
        assert_eq!(updated_worker.active_run_id.as_deref(), Some("run-123"));
        assert_eq!(updated_worker.last_seen_seq, 2);
        assert_eq!(updated_worker.last_summary.as_deref(), Some("Implementing API"));

        let m1 = db
            .post_swarm_message(&swarm.id, "user", &[], "Goal: ship Feature X", "brief")
            .expect("post m1");
        let m2 = db
            .post_swarm_message(
                &swarm.id,
                "coordinator",
                &["backend".to_string()],
                "@backend build REST endpoints",
                "brief",
            )
            .expect("post m2");
        let m3 = db
            .post_swarm_message(
                &swarm.id,
                "backend",
                &["coordinator".to_string()],
                "@coordinator [done] REST endpoints landed",
                "done",
            )
            .expect("post m3");
        assert_eq!(m1.seq, 1);
        assert_eq!(m2.seq, 2);
        assert_eq!(m3.seq, 3);
        assert_eq!(m2.mentions, vec!["backend".to_string()]);

        let since_1 = db
            .list_swarm_messages(&swarm.id, Some(1), 50)
            .expect("list since 1");
        assert_eq!(since_1.len(), 2);
        assert_eq!(since_1[0].seq, 2);
        assert_eq!(since_1[1].seq, 3);

        let fetched = db.get_swarm(&swarm.id).expect("get swarm").expect("exists");
        assert_eq!(fetched.workers.len(), 1);
        assert_eq!(fetched.message_count, 3);

        let paused = db
            .update_swarm_status(&swarm.id, "paused")
            .expect("pause swarm")
            .expect("exists");
        assert_eq!(paused.status, "paused");

        let all = db.list_swarms().expect("list swarms");
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].message_count, 3);

        let deleted = db.delete_swarm(&swarm.id).expect("delete swarm");
        assert!(deleted.is_some());
        assert!(db.get_swarm(&swarm.id).expect("get deleted").is_none());
        assert!(db.list_swarm_workers(&swarm.id).expect("list workers").is_empty());
        assert!(db.list_swarm_messages(&swarm.id, None, 50).expect("list msgs").is_empty());

        drop(db);
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(format!("{}-wal", path.display()));
        let _ = fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn swarm_coordinator_seen_seq_thread_lookup_and_active_run_checks() {
        let path = temp_db_path("swarm-coord-helpers");
        let db = Database::open(&path).expect("open db");
        let coord_thread = db.create_thread("jarvis", "Main Thread").expect("coord thread");
        let other_thread = db.create_thread("jarvis", "Other Thread").expect("other thread");

        let s1 = db
            .create_swarm("Swarm 1", "Goal 1", Some(&coord_thread.id), None)
            .expect("create s1");
        let s2 = db
            .create_swarm("Swarm 2", "Goal 2", Some(&coord_thread.id), None)
            .expect("create s2");
        let _s_other = db
            .create_swarm("Other Swarm", "Other Goal", Some(&other_thread.id), None)
            .expect("create s_other");

        // Default seen seq is 0 and persists across updates
        assert_eq!(db.get_swarm_coordinator_seen_seq(&s1.id).unwrap(), 0);
        db.set_swarm_coordinator_seen_seq(&s1.id, 4).unwrap();
        assert_eq!(db.get_swarm_coordinator_seen_seq(&s1.id).unwrap(), 4);

        // Posting a message advances latest seq and bumps s1.updated_at above s2
        let m1 = db
            .post_swarm_message(&s1.id, "user", &[], "Goal 1", "brief")
            .unwrap();
        assert_eq!(db.get_swarm_latest_seq(&s1.id).unwrap(), m1.seq);
        assert_eq!(db.get_swarm_latest_seq(&s2.id).unwrap(), 0);

        // list_swarms_for_coordinator_thread returns only swarms linked to coord_thread ordered by updated_at DESC
        let linked = db
            .list_swarms_for_coordinator_thread(&coord_thread.id)
            .expect("list linked swarms");
        assert_eq!(linked.len(), 2);
        assert_eq!(linked[0].id, s1.id);
        assert_eq!(linked[1].id, s2.id);

        let other_linked = db
            .list_swarms_for_coordinator_thread(&other_thread.id)
            .expect("list other linked");
        assert_eq!(other_linked.len(), 1);

        // has_active_run_for_thread reflects active vs terminal run statuses
        assert!(!db.has_active_run_for_thread(&coord_thread.id).unwrap());
        let run = db
            .create_run("jarvis", &coord_thread.id, "corr-1", "user_reply")
            .expect("create run");
        assert!(db.has_active_run_for_thread(&coord_thread.id).unwrap());
        db.update_run(&run.id, RunStatus::WaitingApproval, 1, None)
            .unwrap();
        assert!(db.has_active_run_for_thread(&coord_thread.id).unwrap());
        db.update_run(&run.id, RunStatus::Completed, 2, None)
            .unwrap();
        assert!(!db.has_active_run_for_thread(&coord_thread.id).unwrap());

        drop(db);
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(format!("{}-wal", path.display()));
        let _ = fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn update_swarm_worker_model_updates_worker_and_thread_model() {
        let path = temp_db_path("swarm-worker-model");
        let db = Database::open(&path).expect("open db");
        let worker_thread = db
            .create_thread("jarvis", "[Swarm] Model Switch · @backend")
            .expect("worker thread");
        let swarm = db
            .create_swarm("Model Switch", "Switch model live", None, None)
            .expect("create swarm");
        let worker = db
            .add_swarm_worker(
                &swarm.id,
                "backend",
                "jarvis",
                "Backend",
                Some("gpt-4.1"),
                "inherit",
                None,
                &worker_thread.id,
            )
            .expect("add worker");

        let updated = db
            .update_swarm_worker_model(&worker.id, "claude-sonnet-4.5")
            .expect("update worker model")
            .expect("worker exists");
        assert_eq!(updated.model.as_deref(), Some("claude-sonnet-4.5"));

        let reloaded_worker = db
            .get_swarm_worker(&worker.id)
            .expect("get worker")
            .expect("worker exists");
        assert_eq!(reloaded_worker.model.as_deref(), Some("claude-sonnet-4.5"));

        let reloaded_thread = db
            .get_thread(&worker_thread.id)
            .expect("get thread")
            .expect("thread exists");
        assert_eq!(reloaded_thread.model.as_deref(), Some("claude-sonnet-4.5"));

        assert!(db
            .update_swarm_worker_model("nonexistent-worker", "gpt-5")
            .expect("update missing")
            .is_none());

        drop(db);
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(format!("{}-wal", path.display()));
        let _ = fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn soft_delete_thread_hides_thread_and_preserves_global_usage() {
        let path = temp_db_path("soft-delete-usage");
        let db = Database::open(&path).expect("open db");

        let active_thread = db
            .create_thread("jarvis", "Keep Me")
            .expect("create active thread");
        let deleted_thread = db
            .create_thread("jarvis", "Delete Me")
            .expect("create deleted thread");
        db.set_thread_harness_session_id(&deleted_thread.id, Some("sess-123"))
            .expect("set session");

        let run_active = db
            .create_run("jarvis", &active_thread.id, "corr-a", "user_reply")
            .expect("create active run");
        let run_deleted = db
            .create_run("jarvis", &deleted_thread.id, "corr-d", "user_reply")
            .expect("create deleted run");

        db.insert_usage_record(&UsageRecordInput {
            thread_id: active_thread.id.clone(),
            run_id: run_active.id.clone(),
            agent_id: "jarvis".to_string(),
            subagent_id: None,
            model: "gpt-5".to_string(),
            is_byok: false,
            interaction_type: None,
            initiator: Some("user".to_string()),
            input_tokens: 1_000,
            output_tokens: 500,
            cache_read_tokens: 200,
            cache_write_tokens: 0,
            reasoning_tokens: 100,
            premium_cost: Some(1.0),
            nano_aiu: Some(500_000_000.0),
            ai_credits_status: Some("ok".to_string()),
            duration_ms: Some(400),
            api_call_id: None,
        })
        .expect("insert active usage");

        db.insert_usage_record(&UsageRecordInput {
            thread_id: deleted_thread.id.clone(),
            run_id: run_deleted.id.clone(),
            agent_id: "jarvis".to_string(),
            subagent_id: None,
            model: "claude-sonnet-4.5".to_string(),
            is_byok: false,
            interaction_type: None,
            initiator: Some("user".to_string()),
            input_tokens: 4_000,
            output_tokens: 2_000,
            cache_read_tokens: 800,
            cache_write_tokens: 0,
            reasoning_tokens: 300,
            premium_cost: Some(2.5),
            nano_aiu: Some(1_500_000_000.0),
            ai_credits_status: Some("ok".to_string()),
            duration_ms: Some(900),
            api_call_id: None,
        })
        .expect("insert deleted usage");

        // Soft-delete returns the pre-delete record (including harness_session_id for cleanup)
        let removed = db
            .delete_thread(&deleted_thread.id)
            .expect("soft delete")
            .expect("thread existed");
        assert_eq!(removed.id, deleted_thread.id);
        assert_eq!(removed.harness_session_id.as_deref(), Some("sess-123"));

        // Second delete is a clean no-op
        assert!(db.delete_thread(&deleted_thread.id).unwrap().is_none());

        // Hidden from get_thread and list_threads
        assert!(db.get_thread(&deleted_thread.id).unwrap().is_none());
        let listed = db.list_threads().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, active_thread.id);

        // Still inspectable via get_thread_any_status with status='deleted' and cleared session
        let raw = db
            .get_thread_any_status(&deleted_thread.id)
            .unwrap()
            .expect("row preserved");
        assert_eq!(raw.status, "deleted");
        assert!(raw.harness_session_id.is_none());

        // Default thread lookup never resurrects a soft-deleted thread
        let _ = db.delete_thread(&active_thread.id).unwrap();
        let fresh_default = db
            .get_or_create_default_thread("jarvis", "New thread")
            .expect("create new default thread");
        assert_ne!(fresh_default.id, active_thread.id);
        assert_ne!(fresh_default.id, deleted_thread.id);

        // Global usage preserves 100% of tokens, premium requests, AI credits, and top_threads
        let mut names = HashMap::new();
        names.insert("jarvis".to_string(), "Jarvis".to_string());
        let usage = db.get_global_usage("all", &names).expect("global usage");
        assert_eq!(usage.summary.calls, 2);
        assert_eq!(usage.summary.input_tokens, 5_000);
        assert_eq!(usage.summary.output_tokens, 2_500);
        assert_eq!(usage.summary.total_tokens, 7_500);
        assert_eq!(usage.summary.cache_read_tokens, 1_000);
        assert_eq!(usage.summary.reasoning_tokens, 400);
        assert_eq!(usage.summary.premium_requests, Some(3.5));
        assert!((usage.summary.ai_credits.unwrap() - 2.0).abs() < 1e-6);
        assert_eq!(usage.top_threads.len(), 2);
        assert_eq!(usage.top_threads[0].thread_id, deleted_thread.id);
        assert_eq!(usage.top_threads[0].title, "Delete Me (deleted)");
        assert_eq!(usage.top_threads[0].total_tokens, 6_000);

        drop(db);
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(format!("{}-wal", path.display()));
        let _ = fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn tasks_crud_filtering_summary_and_reminders() {
        let path = temp_db_path("tasks-engine");
        let db = Database::open(&path).expect("open temp db");

        let past_due = (Utc::now() - ChronoDuration::hours(2)).to_rfc3339();
        let future_due = (Utc::now() + ChronoDuration::hours(6)).to_rfc3339();
        let today_date_only = Local::now().format("%Y-%m-%d").to_string();

        // Bulk creation: RFC3339 overdue, YYYY-MM-DD date-only, future due, and no due date
        let t_overdue = db
            .create_task(&CreateTaskItem {
                title: "Submit quarterly report".to_string(),
                notes: "Send to finance".to_string(),
                priority: Some("urgent".to_string()),
                due_at: Some(past_due),
                remind_at: None,
                project: Some("Finance".to_string()),
                tags: vec!["q4".to_string(), "finance".to_string()],
                notify_teams: Some(true),
                source_thread_id: Some("thread-1".to_string()),
            })
            .expect("create overdue task");
        assert_eq!(t_overdue.status, "todo");
        assert_eq!(t_overdue.priority, "urgent");
        assert!(t_overdue.due_at.is_some());

        let t_date_only = db
            .create_task(&CreateTaskItem {
                title: "Review PR #42".to_string(),
                notes: String::new(),
                priority: Some("high".to_string()),
                due_at: Some(today_date_only),
                remind_at: Some(future_due),
                project: Some("Jarvis".to_string()),
                tags: vec!["code-review".to_string()],
                notify_teams: Some(false),
                source_thread_id: None,
            })
            .expect("create date-only task");
        assert!(t_date_only.due_at.is_some());
        assert!(!t_date_only.notify_teams);

        let t_no_due = db
            .create_task(&CreateTaskItem {
                title: "Clean up backlog".to_string(),
                notes: "Triage old tickets".to_string(),
                priority: Some("low".to_string()),
                due_at: None,
                remind_at: None,
                project: Some("Jarvis".to_string()),
                tags: vec![],
                notify_teams: None,
                source_thread_id: None,
            })
            .expect("create no-due task");
        assert!(t_no_due.due_at.is_none());
        assert!(t_no_due.notify_teams);

        // Filtering & summary
        let (open_tasks, summary) = db
            .list_tasks(&TaskQueryFilter::default())
            .expect("list open tasks");
        assert_eq!(open_tasks.len(), 3);
        assert_eq!(summary.open, 3);
        assert_eq!(summary.no_due_date, 1);
        assert!(summary.overdue >= 1);
        assert_eq!(summary.completed, 0);
        // Overdue / earliest due_at comes first, no-due-date last
        assert_eq!(open_tasks[2].id, t_no_due.id);

        let (overdue_list, _) = db
            .list_tasks(&TaskQueryFilter {
                overdue_only: true,
                ..Default::default()
            })
            .expect("list overdue");
        assert!(overdue_list.iter().any(|t| t.id == t_overdue.id));
        assert!(!overdue_list.iter().any(|t| t.id == t_no_due.id));

        let (no_due_list, _) = db
            .list_tasks(&TaskQueryFilter {
                no_due_date: true,
                ..Default::default()
            })
            .expect("list no due date");
        assert_eq!(no_due_list.len(), 1);
        assert_eq!(no_due_list[0].id, t_no_due.id);

        let (proj_list, _) = db
            .list_tasks(&TaskQueryFilter {
                project: Some("jarvis".to_string()),
                ..Default::default()
            })
            .expect("list by project");
        assert_eq!(proj_list.len(), 2);

        let (search_list, _) = db
            .list_tasks(&TaskQueryFilter {
                search: Some("quarterly".to_string()),
                ..Default::default()
            })
            .expect("list by search");
        assert_eq!(search_list.len(), 1);
        assert_eq!(search_list[0].id, t_overdue.id);

        // Lookup by ID, exact title, and unique substring
        assert_eq!(
            db.find_task_by_id_or_title(&t_overdue.id)
                .unwrap()
                .unwrap()
                .id,
            t_overdue.id
        );
        assert_eq!(
            db.find_task_by_id_or_title("review pr #42")
                .unwrap()
                .unwrap()
                .id,
            t_date_only.id
        );
        assert_eq!(
            db.find_task_by_id_or_title("backlog")
                .unwrap()
                .unwrap()
                .id,
            t_no_due.id
        );

        // Due reminders: t_overdue has due_at <= now and no remind_at, so it's due!
        // t_date_only has remind_at in the future, so NOT due yet!
        let now = Utc::now();
        let due_reminders = db.list_due_task_reminders(now).expect("due reminders");
        assert_eq!(due_reminders.len(), 1);
        assert_eq!(due_reminders[0].id, t_overdue.id);

        // Mark reminded -> no longer returned
        db.mark_task_reminded(&t_overdue.id, now)
            .expect("mark reminded");
        assert!(db.list_due_task_reminders(now).unwrap().is_empty());

        // Snooze resets reminded_at and sets remind_at in the future
        let snoozed = db
            .update_task(
                &t_overdue.id,
                &UpdateTaskRequest {
                    snooze_minutes: Some(30),
                    ..Default::default()
                },
            )
            .expect("snooze")
            .expect("exists");
        assert!(snoozed.reminded_at.is_none());
        assert!(snoozed.remind_at.unwrap() > now);
        assert!(db.list_due_task_reminders(now).unwrap().is_empty());
        assert_eq!(
            db.list_due_task_reminders(now + ChronoDuration::minutes(31))
                .unwrap()
                .len(),
            1
        );

        // Marking done sets completed_at and excludes task from reminders
        let done_task = db
            .update_task(
                &t_overdue.id,
                &UpdateTaskRequest {
                    status: Some("done".to_string()),
                    ..Default::default()
                },
            )
            .expect("mark done")
            .expect("exists");
        assert_eq!(done_task.status, "done");
        assert!(done_task.completed_at.is_some());
        assert!(db
            .list_due_task_reminders(now + ChronoDuration::hours(2))
            .unwrap()
            .is_empty());

        let (_, updated_summary) = db
            .list_tasks(&TaskQueryFilter::default())
            .expect("summary after done");
        assert_eq!(updated_summary.open, 2);
        assert_eq!(updated_summary.completed, 1);

        // Reopening clears completed_at
        let reopened = db
            .update_task(
                &t_overdue.id,
                &UpdateTaskRequest {
                    status: Some("todo".to_string()),
                    ..Default::default()
                },
            )
            .expect("reopen")
            .expect("exists");
        assert!(reopened.completed_at.is_none());

        // Delete
        assert!(db.delete_task(&t_no_due.id).expect("delete"));
        assert!(!db.delete_task(&t_no_due.id).expect("delete twice"));

        drop(db);
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(format!("{}-wal", path.display()));
        let _ = fs::remove_file(format!("{}-shm", path.display()));
    }
}
