use super::*;
use rusqlite::{params, Connection, OptionalExtension, Row};

impl Database {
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
            mission_id: None,
            working_directory: working_directory
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string()),
            workers: Vec::new(),
            message_count: 0,
            created_at: now,
            updated_at: now,
        };
        self.with_writer(|conn| {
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
        })
    }

    pub fn list_swarms(&self) -> Result<Vec<SwarmRecord>> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, title, goal, status, coordinator_thread_id, working_directory, created_at, updated_at, mission_id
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
                swarm.workers = query_swarm_workers(conn, &swarm.id)?;
                swarm.message_count = query_swarm_message_count(conn, &swarm.id)?;
            }
            Ok(out)
        })
    }

    pub fn list_active_swarms(&self) -> Result<Vec<SwarmRecord>> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, title, goal, status, coordinator_thread_id, working_directory, created_at, updated_at, mission_id
                 FROM swarms
                 WHERE status = 'active'
                 ORDER BY updated_at DESC",
            )?;
            let rows = stmt.query_map([], row_to_swarm)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            drop(stmt);
            for swarm in &mut out {
                swarm.workers = query_swarm_workers(conn, &swarm.id)?;
                swarm.message_count = query_swarm_message_count(conn, &swarm.id)?;
            }
            Ok(out)
        })
    }

    pub fn recover_all_orphaned_swarm_workers(&self) -> Result<usize> {
        let now = Utc::now().to_rfc3339();
        self.with_writer(|conn| {
            let changed = conn.execute(
                "UPDATE swarm_workers
                 SET status = 'error',
                     active_run_id = NULL,
                     last_summary = 'Interrupted by daemon restart — click Retry or mention @' || roster_name || ' to resume.',
                     updated_at = ?1
                 WHERE status IN ('working', 'blocked')",
                params![now],
            )?;
            Ok(changed)
        })
    }

    pub fn get_swarm(&self, swarm_id: &str) -> Result<Option<SwarmRecord>> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, title, goal, status, coordinator_thread_id, working_directory, created_at, updated_at, mission_id
                 FROM swarms WHERE id = ?1",
            )?;
            let maybe = stmt
                .query_row(params![swarm_id], row_to_swarm)
                .optional()?;
            drop(stmt);
            let Some(mut swarm) = maybe else {
                return Ok(None);
            };
            swarm.workers = query_swarm_workers(conn, &swarm.id)?;
            swarm.message_count = query_swarm_message_count(conn, &swarm.id)?;
            Ok(Some(swarm))
        })
    }

    pub fn update_swarm_status(&self, swarm_id: &str, status: &str) -> Result<Option<SwarmRecord>> {
        let now = Utc::now().to_rfc3339();
        let changed = self.with_writer(|conn| {
            let changed = conn.execute(
                "UPDATE swarms SET status = ?1, updated_at = ?2 WHERE id = ?3",
                params![status, now, swarm_id],
            )?;
            Ok(changed)
        })?;
        if changed == 0 {
            return Ok(None);
        }
        self.get_swarm(swarm_id)
    }

    pub fn get_swarm_coordinator_seen_seq(&self, swarm_id: &str) -> Result<i64> {
        self.with_reader(|conn| {
            let seq: Option<i64> = conn
                .query_row(
                    "SELECT coordinator_last_seen_seq FROM swarms WHERE id = ?1",
                    params![swarm_id],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(seq.unwrap_or(0))
        })
    }

    pub fn set_swarm_coordinator_seen_seq(&self, swarm_id: &str, seq: i64) -> Result<()> {
        self.with_writer(|conn| {
            conn.execute(
                "UPDATE swarms SET coordinator_last_seen_seq = ?1 WHERE id = ?2",
                params![seq, swarm_id],
            )?;
            Ok(())
        })
    }

    pub fn get_swarm_latest_seq(&self, swarm_id: &str) -> Result<i64> {
        self.with_reader(|conn| {
            let seq: i64 = conn.query_row(
                "SELECT COALESCE(MAX(seq), 0) FROM swarm_messages WHERE swarm_id = ?1",
                params![swarm_id],
                |row| row.get(0),
            )?;
            Ok(seq)
        })
    }

    pub fn list_swarms_for_coordinator_thread(&self, thread_id: &str) -> Result<Vec<SwarmRecord>> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, title, goal, status, coordinator_thread_id, working_directory, created_at, updated_at, mission_id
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
                swarm.workers = query_swarm_workers(conn, &swarm.id)?;
                swarm.message_count = query_swarm_message_count(conn, &swarm.id)?;
            }
            Ok(out)
        })
    }

    pub fn has_active_run_for_thread(&self, thread_id: &str) -> Result<bool> {
        self.with_reader(|conn| {
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM runs
                 WHERE thread_id = ?1
                   AND status IN ('queued', 'running', 'waiting_approval', 'waiting_input', 'waiting_auth')",
                params![thread_id],
                |row| row.get(0),
            )?;
            Ok(count > 0)
        })
    }

    pub fn delete_swarm(&self, swarm_id: &str) -> Result<Option<SwarmRecord>> {
        let existing = self.get_swarm(swarm_id)?;
        if existing.is_none() {
            return Ok(None);
        }
        self.with_writer(|conn| {
            conn.execute("DELETE FROM swarms WHERE id = ?1", params![swarm_id])?;
            Ok(())
        })?;
        Ok(existing)
    }

    #[cfg(test)]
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
        self.add_swarm_worker_with_archetype(
            swarm_id,
            roster_name,
            agent_id,
            None,
            role,
            model,
            workspace_mode,
            worktree_path,
            thread_id,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn add_swarm_worker_with_archetype(
        &self,
        swarm_id: &str,
        roster_name: &str,
        agent_id: &str,
        archetype: Option<ArchetypeId>,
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
            archetype,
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
            base_commit_sha: None,
            status: "waiting".to_string(),
            thread_id: thread_id.to_string(),
            active_run_id: None,
            last_seen_seq: 0,
            last_summary: None,
            created_at: now,
            updated_at: now,
        };
        self.with_writer(|conn| {
            conn.execute(
                "INSERT INTO swarm_workers (
                    id, swarm_id, roster_name, agent_id, archetype, role, model, workspace_mode, worktree_path,
                    base_commit_sha, status, thread_id, active_run_id, last_seen_seq, last_summary, created_at, updated_at
                 )
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
                params![
                    record.id,
                    record.swarm_id,
                    record.roster_name,
                    record.agent_id,
                    record.archetype.map(|a| a.as_str().to_string()),
                    record.role,
                    record.model,
                    record.workspace_mode,
                    record.worktree_path,
                    record.base_commit_sha,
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
        })
    }

    pub fn get_swarm_worker(&self, worker_id: &str) -> Result<Option<SwarmWorkerRecord>> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, swarm_id, roster_name, agent_id, role, model, workspace_mode, worktree_path,
                        status, thread_id, active_run_id, last_seen_seq, last_summary, created_at, updated_at, archetype, base_commit_sha
                 FROM swarm_workers WHERE id = ?1",
            )?;
            let res = stmt
                .query_row(params![worker_id], row_to_swarm_worker)
                .optional()?;
            Ok(res)
        })
    }

    pub fn find_swarm_worker(
        &self,
        swarm_id: &str,
        worker_id_or_roster: &str,
    ) -> Result<Option<SwarmWorkerRecord>> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, swarm_id, roster_name, agent_id, role, model, workspace_mode, worktree_path,
                        status, thread_id, active_run_id, last_seen_seq, last_summary, created_at, updated_at, archetype, base_commit_sha
                 FROM swarm_workers
                 WHERE swarm_id = ?1 AND (id = ?2 OR LOWER(roster_name) = LOWER(?2))
                 LIMIT 1",
            )?;
            let res = stmt
                .query_row(params![swarm_id, worker_id_or_roster], row_to_swarm_worker)
                .optional()?;
            Ok(res)
        })
    }

    pub fn find_swarm_worker_by_thread_id(
        &self,
        thread_id: &str,
    ) -> Result<Option<(SwarmRecord, SwarmWorkerRecord)>> {
        let worker = self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, swarm_id, roster_name, agent_id, role, model, workspace_mode, worktree_path,
                        status, thread_id, active_run_id, last_seen_seq, last_summary, created_at, updated_at, archetype, base_commit_sha
                 FROM swarm_workers
                 WHERE thread_id = ?1
                 LIMIT 1",
            )?;
            let res = stmt
                .query_row(params![thread_id], row_to_swarm_worker)
                .optional()?;
            Ok(res)
        })?;
        let Some(worker) = worker else {
            return Ok(None);
        };
        let Some(swarm) = self.get_swarm(&worker.swarm_id)? else {
            return Ok(None);
        };
        Ok(Some((swarm, worker)))
    }

    pub fn list_swarm_workers(&self, swarm_id: &str) -> Result<Vec<SwarmWorkerRecord>> {
        self.with_reader(|conn| query_swarm_workers(conn, swarm_id))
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
        self.with_writer(|conn| {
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
            Ok(())
        })?;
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
        self.with_writer(|conn| {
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
            Ok(())
        })?;
        Ok(Some(current))
    }

    pub fn update_swarm_worker_worktree(
        &self,
        worker_id: &str,
        worktree_path: Option<&str>,
        thread_working_directory: Option<&str>,
    ) -> Result<Option<SwarmWorkerRecord>> {
        let Some(mut current) = self.get_swarm_worker(worker_id)? else {
            return Ok(None);
        };
        let clean_wt = worktree_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let clean_wd = thread_working_directory
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        current.worktree_path = clean_wt.clone();
        if clean_wt.is_none() {
            current.base_commit_sha = None;
        }
        current.updated_at = Utc::now();
        let now_str = current.updated_at.to_rfc3339();
        self.with_writer(|conn| {
            let tx = conn.transaction()?;
            tx.execute(
                "UPDATE swarm_workers
                 SET worktree_path = ?1,
                     base_commit_sha = ?2,
                     updated_at = ?3
                 WHERE id = ?4",
                params![clean_wt, current.base_commit_sha, now_str, worker_id],
            )?;
            if let Some(ref wd) = clean_wd {
                tx.execute(
                    "UPDATE threads
                     SET working_directory = ?1,
                         updated_at = ?2
                     WHERE id = ?3",
                    params![wd, now_str, current.thread_id],
                )?;
            }
            tx.execute(
                "UPDATE swarms SET updated_at = ?1 WHERE id = ?2",
                params![now_str, current.swarm_id],
            )?;
            tx.commit()?;
            Ok(())
        })?;
        Ok(Some(current))
    }

    pub fn set_swarm_worker_base_commit_sha(
        &self,
        worker_id: &str,
        sha: Option<&str>,
    ) -> Result<()> {
        let clean_sha = sha
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let now_str = Utc::now().to_rfc3339();
        self.with_writer(|conn| {
            let tx = conn.transaction()?;
            tx.execute(
                "UPDATE swarm_workers
                 SET base_commit_sha = ?1,
                     updated_at = ?2
                 WHERE id = ?3",
                params![clean_sha, now_str, worker_id],
            )?;
            tx.execute(
                "UPDATE swarms
                 SET updated_at = ?1
                 WHERE id = (SELECT swarm_id FROM swarm_workers WHERE id = ?2)",
                params![now_str, worker_id],
            )?;
            tx.commit()?;
            Ok(())
        })
    }

    pub fn delete_swarm_worker(&self, worker_id: &str) -> Result<Option<SwarmWorkerRecord>> {
        let Some(existing) = self.get_swarm_worker(worker_id)? else {
            return Ok(None);
        };
        let now_str = Utc::now().to_rfc3339();
        self.with_writer(|conn| {
            let tx = conn.transaction()?;
            tx.execute("DELETE FROM swarm_workers WHERE id = ?1", params![worker_id])?;
            tx.execute(
                "UPDATE swarms SET updated_at = ?1 WHERE id = ?2",
                params![now_str, existing.swarm_id],
            )?;
            tx.commit()?;
            Ok(())
        })?;
        Ok(Some(existing))
    }

    pub fn latest_thread_activity_at(&self, thread_id: &str) -> Result<Option<DateTime<Utc>>> {
        self.with_reader(|conn| {
            let msg_ts: Option<String> = conn
                .query_row(
                    "SELECT MAX(created_at) FROM messages WHERE thread_id = ?1",
                    params![thread_id],
                    |row| row.get(0),
                )
                .optional()?
                .flatten();
            let run_started_ts: Option<String> = conn
                .query_row(
                    "SELECT MAX(started_at) FROM runs WHERE thread_id = ?1",
                    params![thread_id],
                    |row| row.get(0),
                )
                .optional()?
                .flatten();
            let run_finished_ts: Option<String> = conn
                .query_row(
                    "SELECT MAX(finished_at) FROM runs WHERE thread_id = ?1 AND finished_at IS NOT NULL",
                    params![thread_id],
                    |row| row.get(0),
                )
                .optional()?
                .flatten();

            let latest = [msg_ts, run_started_ts, run_finished_ts]
                .into_iter()
                .flatten()
                .filter_map(|s| {
                    DateTime::parse_from_rfc3339(&s)
                        .ok()
                        .map(|dt| dt.with_timezone(&Utc))
                })
                .max();
            Ok(latest)
        })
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
        let next_seq = self.with_writer(|conn| {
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
            Ok(next_seq)
        })?;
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
        self.with_reader(|conn| {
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
        })
    }

    pub fn list_latest_swarm_messages(
        &self,
        swarm_id: &str,
        before_seq: Option<i64>,
        limit: usize,
    ) -> Result<Vec<SwarmMessageRecord>> {
        let capped = limit.clamp(1, 500) as i64;
        self.with_reader(|conn| {
            let mut out = Vec::new();
            if let Some(before) = before_seq {
                let mut stmt = conn.prepare(
                    "SELECT id, swarm_id, seq, sender, mentions_json, content, kind, created_at
                     FROM swarm_messages
                     WHERE swarm_id = ?1 AND seq < ?2
                     ORDER BY seq DESC
                     LIMIT ?3",
                )?;
                let rows =
                    stmt.query_map(params![swarm_id, before, capped], row_to_swarm_message)?;
                for r in rows {
                    out.push(r?);
                }
            } else {
                let mut stmt = conn.prepare(
                    "SELECT id, swarm_id, seq, sender, mentions_json, content, kind, created_at
                     FROM swarm_messages
                     WHERE swarm_id = ?1
                     ORDER BY seq DESC
                     LIMIT ?2",
                )?;
                let rows = stmt.query_map(params![swarm_id, capped], row_to_swarm_message)?;
                for r in rows {
                    out.push(r?);
                }
            }
            out.reverse();
            Ok(out)
        })
    }

    pub fn list_swarm_messages_by_sender_since(
        &self,
        swarm_id: &str,
        sender: &str,
        since_seq: i64,
    ) -> Result<Vec<SwarmMessageRecord>> {
        self.with_reader(|conn| {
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
        })
    }
}

fn row_to_swarm(row: &Row<'_>) -> rusqlite::Result<SwarmRecord> {
    Ok(SwarmRecord {
        id: row.get(0)?,
        title: row.get(1)?,
        goal: row.get(2)?,
        status: row.get(3)?,
        coordinator_thread_id: row.get(4)?,
        mission_id: row.get(8).unwrap_or(None),
        working_directory: row.get(5)?,
        workers: Vec::new(),
        message_count: 0,
        created_at: parse_dt(&row.get::<_, String>(6)?),
        updated_at: parse_dt(&row.get::<_, String>(7)?),
    })
}

fn row_to_swarm_worker(row: &Row<'_>) -> rusqlite::Result<SwarmWorkerRecord> {
    let arch_str: Option<String> = row.get(15).unwrap_or(None);
    let base_commit_sha: Option<String> = row.get(16).unwrap_or(None);
    Ok(SwarmWorkerRecord {
        id: row.get(0)?,
        swarm_id: row.get(1)?,
        roster_name: row.get(2)?,
        agent_id: row.get(3)?,
        archetype: arch_str.as_deref().and_then(ArchetypeId::from_db),
        role: row.get(4)?,
        model: row.get(5)?,
        workspace_mode: row.get(6)?,
        worktree_path: row.get(7)?,
        base_commit_sha,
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
                status, thread_id, active_run_id, last_seen_seq, last_summary, created_at, updated_at, archetype, base_commit_sha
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