use super::*;
use rusqlite::{params, OptionalExtension, Row};

pub const MAIN_STREAM_THREAD_ID: &str = "jarvis-main-stream";
pub const MAIN_STREAM_THREAD_TITLE: &str = "Jarvis · Main Stream";

pub fn is_main_stream_thread_id(thread_id: &str) -> bool {
    thread_id == MAIN_STREAM_THREAD_ID
}

impl Database {
    #[cfg(test)]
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
        let record = build_new_thread_record(
            agent_id,
            title,
            opts,
            default_workdir,
            default_mcp_servers,
        );
        let mcp_json = serde_json::to_string(&record.enabled_mcp_servers)?;
        self.with_writer(|conn| {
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
        })
    }

    #[cfg(test)]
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
        self.with_writer(|conn| {
            let existing = {
                let mut stmt = conn.prepare(
                    "SELECT id, agent_id, title, status, harness, harness_session_id,
                            working_directory, permission_mode, agent_mode, enabled_mcp_servers_json, model,
                            created_at, updated_at, mission_id
                     FROM threads
                     WHERE agent_id = ?1 AND status != 'deleted'
                     ORDER BY updated_at DESC
                     LIMIT 1",
                )?;
                stmt.query_row(params![agent_id], row_to_thread)
                    .optional()?
            };
            if let Some(thread) = existing {
                return Ok(thread);
            }

            let record = build_new_thread_record(
                agent_id,
                default_title,
                CreateThreadOptions::default(),
                default_workdir,
                default_mcp_servers,
            );
            let mcp_json = serde_json::to_string(&record.enabled_mcp_servers)?;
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
        })
    }

    /// Idempotently find or create the single canonical Jarvis Main Stream thread.
    /// Uses a deterministic thread ID (`jarvis-main-stream`) so it is never duplicated,
    /// never hidden by internal autopilot filtering, and survives restarts cleanly.
    pub fn get_or_create_main_stream_thread(
        &self,
        default_workdir: Option<&str>,
        default_mcp_servers: &[String],
    ) -> Result<ThreadRecord> {
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        let working_directory = default_workdir
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .or_else(|| {
                std::env::current_dir()
                    .ok()
                    .map(|p| p.to_string_lossy().to_string())
            });
        let mcp_json = serde_json::to_string(default_mcp_servers)?;

        self.with_writer(|conn| {
            let existing = {
                let mut stmt = conn.prepare(
                    "SELECT id, agent_id, title, status, harness, harness_session_id,
                            working_directory, permission_mode, agent_mode, enabled_mcp_servers_json, model,
                            created_at, updated_at, mission_id
                     FROM threads
                     WHERE id = ?1",
                )?;
                stmt.query_row(params![MAIN_STREAM_THREAD_ID], row_to_thread)
                    .optional()?
            };

            if let Some(mut thread) = existing {
                let needs_revive = thread.status == "deleted";
                let needs_mode_fix = thread.agent_mode == "autopilot";
                if needs_revive || needs_mode_fix {
                    if needs_revive {
                        thread.status = "active".to_string();
                    }
                    if needs_mode_fix {
                        thread.agent_mode = "interactive".to_string();
                    }
                    thread.updated_at = now;
                    conn.execute(
                        "UPDATE threads
                         SET status = ?1, agent_mode = ?2, updated_at = ?3
                         WHERE id = ?4",
                        params![
                            thread.status,
                            thread.agent_mode,
                            now_str,
                            MAIN_STREAM_THREAD_ID,
                        ],
                    )?;
                }
                return Ok(thread);
            }

            conn.execute(
                "INSERT OR IGNORE INTO threads (
                    id, agent_id, title, status, harness, harness_session_id,
                    working_directory, permission_mode, agent_mode, enabled_mcp_servers_json, model,
                    created_at, updated_at
                 )
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                params![
                    MAIN_STREAM_THREAD_ID,
                    "jarvis",
                    MAIN_STREAM_THREAD_TITLE,
                    "active",
                    "copilot",
                    Option::<String>::None,
                    working_directory,
                    "manual",
                    "interactive",
                    mcp_json,
                    Option::<String>::None,
                    now_str,
                    now_str,
                ],
            )?;

            let mut stmt = conn.prepare(
                "SELECT id, agent_id, title, status, harness, harness_session_id,
                        working_directory, permission_mode, agent_mode, enabled_mcp_servers_json, model,
                        created_at, updated_at, mission_id
                 FROM threads
                 WHERE id = ?1",
            )?;
            let record = stmt.query_row(params![MAIN_STREAM_THREAD_ID], row_to_thread)?;
            Ok(record)
        })
    }

    /// Fetch a visible (non-deleted) thread. Soft-deleted threads return `None`.
    pub fn get_thread(&self, thread_id: &str) -> Result<Option<ThreadRecord>> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, agent_id, title, status, harness, harness_session_id,
                        working_directory, permission_mode, agent_mode, enabled_mcp_servers_json, model,
                        created_at, updated_at, mission_id
                 FROM threads WHERE id = ?1 AND status != 'deleted'",
            )?;
            let res = stmt
                .query_row(params![thread_id], row_to_thread)
                .optional()?;
            Ok(res)
        })
    }

    /// Fetch a thread regardless of status (including soft-deleted threads), for audit/usage.
    #[cfg(test)]
    pub fn get_thread_any_status(&self, thread_id: &str) -> Result<Option<ThreadRecord>> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, agent_id, title, status, harness, harness_session_id,
                        working_directory, permission_mode, agent_mode, enabled_mcp_servers_json, model,
                        created_at, updated_at, mission_id
                 FROM threads WHERE id = ?1",
            )?;
            let res = stmt
                .query_row(params![thread_id], row_to_thread)
                .optional()?;
            Ok(res)
        })
    }

    pub fn list_threads(&self) -> Result<Vec<ThreadRecord>> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, agent_id, title, status, harness, harness_session_id,
                        working_directory, permission_mode, agent_mode, enabled_mcp_servers_json, model,
                        created_at, updated_at, mission_id
                 FROM threads
                 WHERE status != 'deleted'
                 ORDER BY CASE WHEN id = ?1 THEN 0 ELSE 1 END, updated_at DESC
                 LIMIT 100",
            )?;
            let rows = stmt.query_map(params![MAIN_STREAM_THREAD_ID], row_to_thread)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })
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

        self.with_writer(|conn| {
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
            Ok(())
        })?;

        Ok(Some(current))
    }

    /// Soft-delete a thread: it disappears from all thread listings/lookups, but the row (and
    /// therefore its `usage_records`, runs, and messages) is preserved so usage/billing history
    /// never disappears. Returns the thread as it was before deletion (including its harness
    /// session id so callers can tear the session down).
    pub fn delete_thread(&self, thread_id: &str) -> Result<Option<ThreadRecord>> {
        if is_main_stream_thread_id(thread_id) {
            anyhow::bail!("The Jarvis Main Stream thread is permanent and cannot be deleted.");
        }
        let now = Utc::now().to_rfc3339();
        self.with_writer(|conn| {
            let tx = conn.transaction()?;
            let existing = {
                let mut stmt = tx.prepare(
                    "SELECT id, agent_id, title, status, harness, harness_session_id,
                            working_directory, permission_mode, agent_mode, enabled_mcp_servers_json, model,
                            created_at, updated_at, mission_id
                     FROM threads WHERE id = ?1 AND status != 'deleted'",
                )?;
                stmt.query_row(params![thread_id], row_to_thread)
                    .optional()?
            };
            let Some(record) = existing else {
                return Ok(None);
            };
            tx.execute("DELETE FROM events WHERE thread_id = ?1", params![thread_id])?;
            let changed = tx.execute(
                "UPDATE threads
                 SET status = 'deleted', harness_session_id = NULL, updated_at = ?1
                 WHERE id = ?2 AND status != 'deleted'",
                params![now, thread_id],
            )?;
            tx.commit()?;
            if changed == 0 {
                return Ok(None);
            }
            Ok(Some(record))
        })
    }

    /// Thread id -> display title for every thread (all statuses). Soft-deleted threads are
    /// suffixed with ` (deleted)` so historical traces/usage stay readable.
    pub fn list_thread_titles_map(&self) -> Result<std::collections::HashMap<String, String>> {
        self.with_reader(|conn| {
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
        })
    }

    pub fn get_latest_user_prompt_for_thread(&self, thread_id: &str) -> Result<Option<String>> {
        self.with_reader(|conn| {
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
        })
    }

    pub fn update_thread_title_preserve_time(
        &self,
        thread_id: &str,
        title: &str,
    ) -> Result<bool> {
        if is_main_stream_thread_id(thread_id) {
            return Ok(false);
        }
        let clean = title.trim();
        if clean.is_empty() {
            return Ok(false);
        }
        self.with_writer(|conn| {
            let changed = conn.execute(
                "UPDATE threads SET title = ?1 WHERE id = ?2",
                params![clean, thread_id],
            )?;
            Ok(changed > 0)
        })
    }

    /// Backfill existing threads that still have generic placeholder titles ("Jarvis", "New thread")
    /// using a clean derived title from their first user message, without altering timestamps.
    pub fn backfill_generic_thread_titles(&self) -> Result<usize> {
        let candidates: Vec<(String, String)> = self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, title FROM threads
                 WHERE id != ?1
                   AND LOWER(TRIM(title)) IN ('jarvis', 'jarvis session', 'new thread', 'new chat', 'new session')",
            )?;
            let rows = stmt.query_map(params![MAIN_STREAM_THREAD_ID], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })?;

        let mut updated = 0usize;
        for (thread_id, _) in candidates {
            let first_user_msg: Option<String> = self.with_reader(|conn| {
                let msg = conn
                    .query_row(
                        "SELECT content FROM messages
                         WHERE thread_id = ?1 AND role = 'user'
                         ORDER BY created_at ASC
                         LIMIT 1",
                        params![&thread_id],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()?;
                Ok(msg)
            })?;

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
        self.with_writer(|conn| {
            conn.execute(
                "UPDATE threads SET harness_session_id = ?1, updated_at = ?2 WHERE id = ?3 AND status != 'deleted'",
                params![session_id, now, thread_id],
            )?;
            Ok(())
        })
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

        self.with_writer(|conn| {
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
        })
    }

    pub fn list_messages(&self, thread_id: &str, limit: usize) -> Result<Vec<MessageRecord>> {
        self.with_reader(|conn| {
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
        })
    }

    pub fn count_messages_by_thread(&self) -> Result<std::collections::HashMap<String, usize>> {
        self.with_reader(|conn| {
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
        })
    }

    pub fn get_external_thread(
        &self,
        source: &str,
        external_id: &str,
    ) -> Result<Option<ExternalThreadRecord>> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, source, external_id, thread_id, run_id, agent_id, title, metadata_json, created_at, updated_at
                 FROM external_threads
                 WHERE source = ?1 AND external_id = ?2",
            )?;
            let res = stmt
                .query_row(params![source, external_id], row_to_external_thread)
                .optional()?;
            Ok(res)
        })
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
        self.with_writer(|conn| {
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
        })
    }

    pub fn list_external_threads(&self, limit: usize) -> Result<Vec<ExternalThreadRecord>> {
        self.with_reader(|conn| {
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
        })
    }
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
        mission_id: row.get(13).unwrap_or(None),
        created_at: parse_dt(&row.get::<_, String>(11)?),
        updated_at: parse_dt(&row.get::<_, String>(12)?),
    })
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

    // Strip leading markdown heading / bullet / quote / stray punctuation markers
    let mut s = first_line
        .trim_start_matches(|c: char| !c.is_alphanumeric() && c != '@' && c != '/')
        .trim()
        .to_string();

    // Collapse internal whitespace
    s = s.split_whitespace().collect::<Vec<_>>().join(" ");

    // Strip common conversational filler prefixes (iteratively up to 3 passes)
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
        "give me a quick ",
        "give me a ",
        "give me ",
        "show me ",
        "tell me ",
        "launch a quick ",
        "launch a ",
        "create a quick ",
        "create a ",
        "add a personal ",
        "add a ",
    ];
    for _ in 0..3 {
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

fn build_new_thread_record(
    agent_id: &str,
    title: &str,
    opts: CreateThreadOptions,
    default_workdir: Option<&str>,
    default_mcp_servers: &[String],
) -> ThreadRecord {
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

    ThreadRecord {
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
        mission_id: None,
        created_at: now,
        updated_at: now,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::Barrier;
    use std::thread;

    fn temp_threads_db(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!("jarvis-threads-test-{label}-{}.db", Uuid::new_v4()))
    }

    fn cleanup_db(path: &Path) {
        let _ = fs::remove_file(path);
        let _ = fs::remove_file(format!("{}-wal", path.display()));
        let _ = fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn concurrent_get_or_create_default_thread_creates_exactly_one_thread() {
        let path = temp_threads_db("concurrent-default");
        let db = Arc::new(Database::open(&path).expect("open db"));

        let workers = 8usize;
        let barrier = Arc::new(Barrier::new(workers));
        let mut handles = Vec::with_capacity(workers);

        for _ in 0..workers {
            let db_c = Arc::clone(&db);
            let bar = Arc::clone(&barrier);
            handles.push(thread::spawn(move || {
                bar.wait();
                db_c.get_or_create_default_thread_with_defaults(
                    "jarvis",
                    "Default Thread",
                    Some("/tmp"),
                    &[],
                )
                .expect("get_or_create_default_thread succeeds")
                .id
            }));
        }

        let ids: HashSet<String> = handles
            .into_iter()
            .map(|h| h.join().expect("worker joined"))
            .collect();
        assert_eq!(
            ids.len(),
            1,
            "concurrent get_or_create_default_thread_with_defaults must create exactly 1 thread, got {:?}",
            ids
        );
        let listed = db.list_threads().expect("list threads");
        assert_eq!(listed.len(), 1);

        drop(db);
        cleanup_db(&path);
    }

    #[test]
    fn set_thread_harness_session_id_is_noop_on_deleted_thread() {
        let path = temp_threads_db("deleted-session-guard");
        let db = Database::open(&path).expect("open db");

        let thread = db
            .create_thread("jarvis", "Ephemeral Thread")
            .expect("create thread");
        db.set_thread_harness_session_id(&thread.id, Some("sess-initial"))
            .expect("set initial session id");
        assert_eq!(
            db.get_thread(&thread.id)
                .expect("get thread")
                .expect("thread exists")
                .harness_session_id
                .as_deref(),
            Some("sess-initial")
        );

        let deleted = db
            .delete_thread(&thread.id)
            .expect("delete thread")
            .expect("returned deleted thread");
        assert_eq!(deleted.harness_session_id.as_deref(), Some("sess-initial"));
        assert!(db.get_thread(&thread.id).expect("get deleted").is_none());

        // Attempting to attach a session ID after soft-delete must be a no-op
        db.set_thread_harness_session_id(&thread.id, Some("sess-resurrected"))
            .expect("set_thread_harness_session_id succeeds as no-op");

        let audit_row = db
            .get_thread_any_status(&thread.id)
            .expect("get_thread_any_status")
            .expect("soft-deleted row preserved");
        assert_eq!(audit_row.status, "deleted");
        assert_eq!(
            audit_row.harness_session_id, None,
            "deleted thread must never receive a new harness_session_id"
        );

        drop(db);
        cleanup_db(&path);
    }
}

