use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use jarvis_core::{
    ApprovalRecord, ApprovalStatus, BusEvent, ClarificationRecord, CorrelationContext, EventKind,
    ExternalThreadRecord, MessageRecord, RunRecord, RunStatus, SubagentRunRecord,
    SubagentToolCallRecord, ThreadRecord, UpdateThreadRequest,
};
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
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
                 WHERE agent_id = ?1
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

    pub fn get_thread(&self, thread_id: &str) -> Result<Option<ThreadRecord>> {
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

    pub fn delete_thread(&self, thread_id: &str) -> Result<Option<ThreadRecord>> {
        let existing = self.get_thread(thread_id)?;
        if existing.is_none() {
            return Ok(None);
        }
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute("DELETE FROM events WHERE thread_id = ?1", params![thread_id])?;
        conn.execute("DELETE FROM threads WHERE id = ?1", params![thread_id])?;
        Ok(existing)
    }

    pub fn list_thread_titles_map(&self) -> Result<std::collections::HashMap<String, String>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = conn.prepare("SELECT id, title FROM threads")?;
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
        let now = Utc::now();
        let record = MessageRecord {
            id: Uuid::new_v4().to_string(),
            thread_id: thread_id.to_string(),
            role: role.to_string(),
            content: content.to_string(),
            tool_name,
            tool_args,
            created_at: now,
        };
        let tool_args_json = record
            .tool_args
            .as_ref()
            .map(|v| serde_json::to_string(v).unwrap_or_default());

        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute(
            "INSERT INTO messages (id, thread_id, role, content, tool_name, tool_args_json, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                record.id,
                record.thread_id,
                record.role,
                record.content,
                record.tool_name,
                tool_args_json,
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
            "SELECT id, thread_id, role, content, tool_name, tool_args_json, created_at
             FROM messages
             WHERE thread_id = ?1
             ORDER BY created_at ASC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![thread_id, limit as i64], |row| {
            let tool_args_str: Option<String> = row.get(5)?;
            let tool_args = tool_args_str.and_then(|s| serde_json::from_str(&s).ok());
            Ok(MessageRecord {
                id: row.get(0)?,
                thread_id: row.get(1)?,
                role: row.get(2)?,
                content: row.get(3)?,
                tool_name: row.get(4)?,
                tool_args,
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
             ORDER BY started_at DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], row_to_run)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn create_approval(
        &self,
        run_id: &str,
        thread_id: &str,
        agent_id: &str,
        tool_name: &str,
        tool_args: Value,
        reason: &str,
    ) -> Result<ApprovalRecord> {
        let id = Uuid::new_v4().to_string();
        self.create_approval_with_id(&id, run_id, thread_id, agent_id, tool_name, tool_args, reason)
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

    pub fn upsert_memory(&self, scope: &str, key: &str, value: &str) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute(
            "INSERT INTO memories (id, scope, key, value, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(scope, key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            params![Uuid::new_v4().to_string(), scope, key, value, now],
        )?;
        Ok(())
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
        }
        Ok(out)
    }

    pub fn get_subagent_run(&self, id: &str) -> Result<Option<SubagentRunRecord>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.query_row(
            "SELECT id, subagent_id, run_id, thread_id, parent_subagent_id, tool_call_id,
                    name, display_name, agent_type, execution_mode, model,
                    description, prompt, status, tool_calls_json, output_text, reasoning_text,
                    error, total_tool_calls, total_tokens, duration_ms, started_at, finished_at
             FROM subagent_runs
             WHERE id = ?1",
            params![id],
            row_to_subagent_run,
        )
        .optional()
        .map_err(Into::into)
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
        let res = stmt.query_row(params![run_id], row_to_run).optional()?;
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
        Ok(out)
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
            ON external_threads (thread_id, updated_at DESC);",
    )?;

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
        duration_ms: duration_ms.map(|v| v.max(0) as u64),
        started_at: parse_dt(&row.get::<_, String>(21)?),
        finished_at: finished_str.map(|s| parse_dt(&s)),
    })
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
}
