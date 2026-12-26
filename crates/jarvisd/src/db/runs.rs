use super::*;
use rusqlite::{params, OptionalExtension, Row};
use super::usage::{attach_run_usage, attach_subagent_usage};

#[derive(Debug, Clone, Default)]
pub struct AgentRunMetrics {
    pub agent_id: String,
    pub total_runs: usize,
    pub completed: usize,
    pub failed: usize,
    pub total_steps: usize,
}

#[derive(Debug, Clone, Default)]
pub struct RunMetricsSummary {
    pub total_runs: usize,
    pub completed: usize,
    pub failed: usize,
    pub waiting_approval: usize,
    pub dry_runs: usize,
    pub avg_duration_ms: u64,
    pub per_agent: Vec<AgentRunMetrics>,
}

impl Database {
    #[cfg(test)]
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
            mission_id: None,
            mission_step_id: None,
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
        let mut record = record;
        self.with_writer(|conn| {
            let inherited_mission_id: Option<String> = conn
                .query_row(
                    "SELECT mission_id FROM threads WHERE id = ?1",
                    params![thread_id],
                    |row| row.get(0),
                )
                .optional()?
                .flatten();
            record.mission_id = inherited_mission_id;
            conn.execute(
                "INSERT INTO runs (id, agent_id, thread_id, mission_id, mission_step_id, correlation_id, trigger_source, dry_run, hop_count, status, steps_taken, started_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 0, ?11)",
                params![
                    record.id,
                    record.agent_id,
                    record.thread_id,
                    record.mission_id,
                    record.mission_step_id,
                    record.correlation_id,
                    record.trigger_source,
                    if record.dry_run { 1i64 } else { 0i64 },
                    record.hop_count as i64,
                    record.status.as_str(),
                    record.started_at.to_rfc3339(),
                ],
            )?;
            Ok(record)
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_run_for_mission(
        &self,
        agent_id: &str,
        thread_id: &str,
        mission_id: Option<&str>,
        mission_step_id: Option<&str>,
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
            mission_id: mission_id.map(str::to_string),
            mission_step_id: mission_step_id.map(str::to_string),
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
        self.with_writer(|conn| {
            conn.execute(
                "INSERT INTO runs (id, agent_id, thread_id, mission_id, mission_step_id, correlation_id, trigger_source, dry_run, hop_count, status, steps_taken, started_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 0, ?11)",
                params![
                    record.id,
                    record.agent_id,
                    record.thread_id,
                    record.mission_id,
                    record.mission_step_id,
                    record.correlation_id,
                    record.trigger_source,
                    if record.dry_run { 1i64 } else { 0i64 },
                    record.hop_count as i64,
                    record.status.as_str(),
                    record.started_at.to_rfc3339(),
                ],
            )?;
            Ok(record)
        })
    }

    pub fn list_runs_for_mission(&self, mission_id: &str) -> Result<Vec<RunRecord>> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, agent_id, thread_id, correlation_id, trigger_source, status, steps_taken, error, started_at, finished_at, dry_run, hop_count, mission_id, mission_step_id
                 FROM runs
                 WHERE mission_id = ?1
                 ORDER BY started_at DESC",
            )?;
            let rows = stmt.query_map(params![mission_id], row_to_run)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            drop(stmt);
            attach_run_usage(conn, &mut out)?;
            Ok(out)
        })
    }

    pub fn latest_run_at_by_agent(&self) -> Result<HashMap<String, DateTime<Utc>>> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT agent_id, MAX(started_at) FROM runs GROUP BY agent_id",
            )?;
            let rows = stmt.query_map([], |row| {
                let aid: String = row.get(0)?;
                let ts: Option<String> = row.get(1)?;
                Ok((aid, ts.as_deref().map(parse_dt)))
            })?;
            let mut map = HashMap::new();
            for r in rows {
                let (aid, dt) = r?;
                if let Some(ts) = dt {
                    map.insert(aid, ts);
                }
            }
            Ok(map)
        })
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
        self.with_writer(|conn| {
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
        })
    }

    pub fn list_runs(&self, limit: usize) -> Result<Vec<RunRecord>> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, agent_id, thread_id, correlation_id, trigger_source, status, steps_taken, error, started_at, finished_at, dry_run, hop_count, mission_id, mission_step_id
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
            attach_run_usage(conn, &mut out)?;
            Ok(out)
        })
    }

    pub fn upsert_subagent_run(&self, record: &SubagentRunRecord) -> Result<()> {
        let tool_calls_json = serde_json::to_string(&record.tool_calls)?;
        self.with_writer(|conn| {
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
        })
    }

    pub fn list_subagent_runs(
        &self,
        thread_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<SubagentRunRecord>> {
        let capped = limit.clamp(1, 500) as i64;
        self.with_reader(|conn| {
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
            attach_subagent_usage(conn, &mut out)?;
            Ok(out)
        })
    }

    pub fn get_subagent_run(&self, id: &str) -> Result<Option<SubagentRunRecord>> {
        self.with_reader(|conn| {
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
                attach_subagent_usage(conn, std::slice::from_mut(item))?;
            }
            Ok(rec)
        })
    }

    pub fn finalize_running_subagents_for_run(
        &self,
        run_id: &str,
        final_status: &str,
        error: Option<&str>,
    ) -> Result<Vec<SubagentRunRecord>> {
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        self.with_writer(|conn| {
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
        })
    }

    pub fn get_run(&self, run_id: &str) -> Result<Option<RunRecord>> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, agent_id, thread_id, correlation_id, trigger_source, status, steps_taken, error, started_at, finished_at, dry_run, hop_count, mission_id, mission_step_id
                 FROM runs
                 WHERE id = ?1",
            )?;
            let mut res = stmt.query_row(params![run_id], row_to_run).optional()?;
            drop(stmt);
            if let Some(ref mut run) = res {
                attach_run_usage(conn, std::slice::from_mut(run))?;
            }
            Ok(res)
        })
    }

    pub fn has_active_or_blocked_run_for_agent(&self, agent_id: &str) -> Result<Option<RunRecord>> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, agent_id, thread_id, correlation_id, trigger_source, status, steps_taken, error, started_at, finished_at, dry_run, hop_count, mission_id, mission_step_id
                 FROM runs
                 WHERE agent_id = ?1 AND status IN ('running', 'waiting_approval', 'waiting_input', 'waiting_auth')
                 ORDER BY started_at DESC
                 LIMIT 1",
            )?;
            let res = stmt.query_row(params![agent_id], row_to_run).optional()?;
            Ok(res)
        })
    }

    pub fn has_run_for_agent_since(
        &self,
        agent_id: &str,
        since: DateTime<Utc>,
    ) -> Result<bool> {
        self.with_reader(|conn| {
            let count: i64 = conn.query_row(
                "SELECT COUNT(1)
                 FROM runs
                 WHERE agent_id = ?1
                   AND started_at >= ?2
                   AND dry_run = 0
                   AND trigger_source = 'once'",
                params![agent_id, since.to_rfc3339()],
                |row| row.get(0),
            )?;
            Ok(count > 0)
        })
    }

    pub fn list_runs_by_correlation(
        &self,
        correlation_id: &str,
        limit: usize,
    ) -> Result<Vec<RunRecord>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, agent_id, thread_id, correlation_id, trigger_source, status, steps_taken, error, started_at, finished_at, dry_run, hop_count, mission_id, mission_step_id
                 FROM runs
                 WHERE correlation_id = ?1
                   AND thread_id NOT IN (SELECT id FROM threads WHERE status = 'deleted')
                 ORDER BY started_at ASC
                 LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![correlation_id, limit as i64], row_to_run)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            drop(stmt);
            attach_run_usage(conn, &mut out)?;
            Ok(out)
        })
    }

    /// Aggregates run metrics across ALL non-deleted-thread runs using SQL grouping (no row limit).
    pub fn get_run_metrics_summary(&self) -> Result<RunMetricsSummary> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT
                    agent_id,
                    COUNT(*),
                    COALESCE(SUM(CASE WHEN status = 'completed' THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN status = 'failed' THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN status = 'waiting_approval' THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN dry_run != 0 THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN steps_taken > 0 THEN steps_taken ELSE 0 END), 0)
                 FROM runs
                 WHERE thread_id NOT IN (SELECT id FROM threads WHERE status = 'deleted')
                 GROUP BY agent_id",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?.max(0) as usize,
                    row.get::<_, i64>(2)?.max(0) as usize,
                    row.get::<_, i64>(3)?.max(0) as usize,
                    row.get::<_, i64>(4)?.max(0) as usize,
                    row.get::<_, i64>(5)?.max(0) as usize,
                    row.get::<_, i64>(6)?.max(0) as usize,
                ))
            })?;

            let mut summary = RunMetricsSummary::default();
            for r in rows {
                let (agent_id, total, completed, failed, waiting_approval, dry_runs, total_steps) =
                    r?;
                summary.total_runs = summary.total_runs.saturating_add(total);
                summary.completed = summary.completed.saturating_add(completed);
                summary.failed = summary.failed.saturating_add(failed);
                summary.waiting_approval =
                    summary.waiting_approval.saturating_add(waiting_approval);
                summary.dry_runs = summary.dry_runs.saturating_add(dry_runs);
                summary.per_agent.push(AgentRunMetrics {
                    agent_id,
                    total_runs: total,
                    completed,
                    failed,
                    total_steps,
                });
            }
            drop(stmt);

            let avg_ms: Option<f64> = conn.query_row(
                "SELECT AVG(MAX(0.0, (julianday(finished_at) - julianday(started_at)) * 86400000.0))
                 FROM runs
                 WHERE thread_id NOT IN (SELECT id FROM threads WHERE status = 'deleted')
                   AND finished_at IS NOT NULL
                   AND julianday(finished_at) IS NOT NULL
                   AND julianday(started_at) IS NOT NULL",
                [],
                |row| row.get(0),
            )?;
            summary.avg_duration_ms = avg_ms.map(|v| v.max(0.0).round() as u64).unwrap_or(0);

            Ok(summary)
        })
    }

    /// Startup crash recovery: mark orphaned `running` runs and subagents as failed/interrupted
    /// so single-flight scheduler locks and UI badges do not get stuck after a daemon restart.
    #[cfg(test)]
    pub fn recover_orphaned_runs(&self) -> Result<usize> {
        let now = Utc::now().to_rfc3339();
        let reason = "Daemon restarted while run was in progress";
        self.with_writer(|conn| {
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
        })
    }

    pub fn list_subagent_runs_for_run(&self, run_id: &str) -> Result<Vec<SubagentRunRecord>> {
        self.with_reader(|conn| {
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
            attach_subagent_usage(conn, &mut out)?;
            Ok(out)
        })
    }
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
        mission_id: row.get(12).unwrap_or(None),
        mission_step_id: row.get(13).unwrap_or(None),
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
