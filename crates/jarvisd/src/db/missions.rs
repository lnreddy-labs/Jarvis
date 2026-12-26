use super::*;
use rusqlite::{params, Connection, OptionalExtension, Row};

#[derive(Debug, Clone, Default)]
pub struct MissionListFilter {
    pub status: Option<MissionStatus>,
    pub mode: Option<MissionMode>,
    pub owner_agent_id: Option<String>,
    pub source: Option<MissionSource>,
    pub include_terminal: bool,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Default)]
pub struct DeliverableListFilter {
    pub mission_id: Option<String>,
    pub kind: Option<DeliverableKind>,
    pub status: Option<DeliverableStatus>,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IdempotencyRecord {
    pub key: String,
    pub scope: String,
    pub resource_type: String,
    pub resource_id: String,
    pub request_hash: Option<String>,
    pub response_json: Option<String>,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default)]
pub struct MissionRecoveryReport {
    pub recovered_runs: usize,
    pub expired_approvals: usize,
    pub dismissed_clarifications: usize,
    pub recovered_missions: Vec<MissionRecord>,
}

#[derive(Debug, Clone)]
pub struct NewMissionParams {
    pub title: String,
    pub goal: String,
    pub mode: MissionMode,
    pub status: MissionStatus,
    pub source: MissionSource,
    pub source_ref: Option<String>,
    pub idempotency_key: Option<String>,
    pub owner_agent_id: String,
    pub coordinator_thread_id: Option<String>,
    pub swarm_id: Option<String>,
    pub working_directory: Option<String>,
    pub model: Option<String>,
    pub autonomy_tier: AutonomyTier,
    pub priority: String,
    pub budget: MissionBudget,
    pub correlation_id: String,
    pub metadata: Value,
}

#[derive(Debug, Clone)]
pub struct NewMissionStepParams {
    pub mission_id: String,
    pub step_index: i64,
    pub step_kind: MissionStepKind,
    pub title: String,
    pub agent_id: String,
    pub archetype: Option<ArchetypeId>,
    pub roster_name: Option<String>,
    pub status: MissionStepStatus,
    pub thread_id: Option<String>,
    pub run_id: Option<String>,
    pub swarm_worker_id: Option<String>,
    pub model: Option<String>,
}

impl Database {
    pub fn create_mission(&self, input: NewMissionParams) -> Result<MissionRecord> {
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        let id = Uuid::new_v4().to_string();
        let budget_json = serde_json::to_string(&input.budget)?;
        let usage = MissionUsageSnapshot::default();
        let usage_json = serde_json::to_string(&usage)?;
        let metadata_json =
            serde_json::to_string(&input.metadata).unwrap_or_else(|_| "{}".to_string());
        let started_at = matches!(input.status, MissionStatus::Running).then_some(now_str.clone());
        let resumed_at = started_at.clone();

        self.with_writer(|conn| {
            conn.execute(
                "INSERT INTO missions (
                    id, title, goal, mode, status, source, source_ref, idempotency_key,
                    owner_agent_id, coordinator_thread_id, swarm_id, working_directory, model,
                    autonomy_tier, priority, budget_json, usage_json, elapsed_active_ms,
                    resumed_at, correlation_id, metadata_json, created_at, updated_at, started_at
                 )
                 VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
                    ?9, ?10, ?11, ?12, ?13,
                    ?14, ?15, ?16, ?17, 0,
                    ?18, ?19, ?20, ?21, ?21, ?22
                 )",
                params![
                    id,
                    input.title.trim(),
                    input.goal.trim(),
                    input.mode.as_str(),
                    input.status.as_str(),
                    input.source.as_str(),
                    input.source_ref,
                    input.idempotency_key,
                    input.owner_agent_id,
                    input.coordinator_thread_id,
                    input.swarm_id,
                    input.working_directory,
                    input.model,
                    input.autonomy_tier.as_str(),
                    input.priority,
                    budget_json,
                    usage_json,
                    resumed_at,
                    input.correlation_id,
                    metadata_json,
                    now_str,
                    started_at,
                ],
            )?;

            if let Some(ref tid) = input.coordinator_thread_id {
                let _ = conn.execute(
                    "UPDATE threads SET mission_id = ?1 WHERE id = ?2",
                    params![id, tid],
                );
            }
            if let Some(ref sid) = input.swarm_id {
                let _ = conn.execute(
                    "UPDATE swarms SET mission_id = ?1 WHERE id = ?2",
                    params![id, sid],
                );
            }
            Ok(())
        })?;

        self.get_mission(&id)?
            .ok_or_else(|| anyhow::anyhow!("created mission `{id}` disappeared"))
    }

    pub fn get_mission(&self, mission_id: &str) -> Result<Option<MissionRecord>> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(MISSION_SELECT_BY_ID)?;
            let maybe = stmt
                .query_row(params![mission_id], row_to_mission)
                .optional()?;
            drop(stmt);
            let Some(mut rec) = maybe else {
                return Ok(None);
            };
            hydrate_mission_counts(conn, &mut rec)?;
            Ok(Some(rec))
        })
    }

    pub fn find_mission_by_idempotency_key(
        &self,
        idempotency_key: &str,
    ) -> Result<Option<MissionRecord>> {
        let id: Option<String> = self.with_reader(|conn| {
            let id = conn
                .query_row(
                    "SELECT id FROM missions WHERE idempotency_key = ?1",
                    params![idempotency_key],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(id)
        })?;
        match id {
            Some(mid) => self.get_mission(&mid),
            None => Ok(None),
        }
    }

    #[cfg(test)]
    pub fn get_mission_by_swarm_id(&self, swarm_id: &str) -> Result<Option<MissionRecord>> {
        let id: Option<String> = self.with_reader(|conn| {
            let id = conn
                .query_row(
                    "SELECT id FROM missions WHERE swarm_id = ?1",
                    params![swarm_id],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(id)
        })?;
        match id {
            Some(mid) => self.get_mission(&mid),
            None => Ok(None),
        }
    }

    pub fn list_missions(&self, filter: &MissionListFilter) -> Result<Vec<MissionRecord>> {
        self.with_reader(|conn| {
            let mut sql = String::from(MISSION_SELECT_BASE);
            let mut conditions: Vec<String> = Vec::new();
            let mut bind_values: Vec<rusqlite::types::Value> = Vec::new();

            if let Some(st) = filter.status {
                bind_values.push(rusqlite::types::Value::Text(st.as_str().to_string()));
                conditions.push(format!("status = ?{}", bind_values.len()));
            } else if !filter.include_terminal {
                conditions.push("status NOT IN ('completed', 'failed', 'canceled')".to_string());
            }

            if let Some(mode) = filter.mode {
                bind_values.push(rusqlite::types::Value::Text(mode.as_str().to_string()));
                conditions.push(format!("mode = ?{}", bind_values.len()));
            }

            if let Some(ref owner) = filter.owner_agent_id {
                let trimmed = owner.trim();
                bind_values.push(rusqlite::types::Value::Text(trimmed.to_string()));
                conditions.push(format!("LOWER(owner_agent_id) = LOWER(?{})", bind_values.len()));
            }

            if let Some(src) = filter.source {
                bind_values.push(rusqlite::types::Value::Text(src.as_str().to_string()));
                conditions.push(format!("source = ?{}", bind_values.len()));
            }

            if !conditions.is_empty() {
                sql.push_str(" WHERE ");
                sql.push_str(&conditions.join(" AND "));
            }

            let sql_limit = filter.limit.map(|l| l.clamp(1, 500)).unwrap_or(500) as i64;
            bind_values.push(rusqlite::types::Value::Integer(sql_limit));
            sql.push_str(
                " ORDER BY CASE
                    WHEN status IN ('queued', 'running', 'waiting_approval', 'waiting_input') THEN 0
                    WHEN status IN ('paused_budget', 'interrupted') THEN 1
                    ELSE 2
                  END ASC, updated_at DESC LIMIT ?",
            );
            sql.push_str(&bind_values.len().to_string());

            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(bind_values.iter()), row_to_mission)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            drop(stmt);

            for rec in &mut out {
                hydrate_mission_counts(conn, rec)?;
            }

            Ok(out)
        })
    }

    pub fn list_active_missions(&self, limit: usize) -> Result<Vec<MissionRecord>> {
        self.list_missions(&MissionListFilter {
            include_terminal: false,
            limit: Some(limit),
            ..Default::default()
        })
    }

    pub fn count_active_missions_by_agent(&self) -> Result<HashMap<String, usize>> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT owner_agent_id, COUNT(*)
                 FROM missions
                 WHERE status NOT IN ('completed', 'failed', 'canceled')
                 GROUP BY owner_agent_id",
            )?;
            let rows = stmt.query_map([], |row| {
                let agent_id: String = row.get(0)?;
                let count: i64 = row.get(1)?;
                Ok((agent_id, count.max(0) as usize))
            })?;
            let mut map = HashMap::new();
            for r in rows {
                let (k, v) = r?;
                map.insert(k, v);
            }
            Ok(map)
        })
    }

    pub fn update_mission_fields(
        &self,
        mission_id: &str,
        title: Option<&str>,
        priority: Option<&str>,
        working_directory: Option<&str>,
        model: Option<&str>,
        autonomy_tier: Option<AutonomyTier>,
        budget: Option<&MissionBudget>,
        summary: Option<&str>,
        coordinator_thread_id: Option<&str>,
        swarm_id: Option<&str>,
    ) -> Result<Option<MissionRecord>> {
        let Some(mut cur) = self.get_mission(mission_id)? else {
            return Ok(None);
        };
        if let Some(t) = title.map(str::trim).filter(|s| !s.is_empty()) {
            cur.title = t.to_string();
        }
        if let Some(p) = priority.map(str::trim).filter(|s| !s.is_empty()) {
            cur.priority = p.to_string();
        }
        if let Some(wd) = working_directory {
            let trimmed = wd.trim();
            cur.working_directory = (!trimmed.is_empty()).then(|| trimmed.to_string());
        }
        if let Some(m) = model {
            let trimmed = m.trim();
            cur.model = (!trimmed.is_empty()).then(|| trimmed.to_string());
        }
        if let Some(tier) = autonomy_tier {
            cur.autonomy_tier = tier;
        }
        if let Some(b) = budget {
            cur.budget = b.clone();
        }
        if let Some(s) = summary {
            let trimmed = s.trim();
            cur.summary = (!trimmed.is_empty()).then(|| trimmed.to_string());
        }
        if let Some(tid) = coordinator_thread_id {
            let trimmed = tid.trim();
            cur.coordinator_thread_id = (!trimmed.is_empty()).then(|| trimmed.to_string());
        }
        if let Some(sid) = swarm_id {
            let trimmed = sid.trim();
            cur.swarm_id = (!trimmed.is_empty()).then(|| trimmed.to_string());
        }

        let now_str = Utc::now().to_rfc3339();
        let budget_json = serde_json::to_string(&cur.budget)?;
        self.with_writer(|conn| {
            conn.execute(
                "UPDATE missions
                 SET title = ?1,
                     priority = ?2,
                     working_directory = ?3,
                     model = ?4,
                     autonomy_tier = ?5,
                     budget_json = ?6,
                     summary = ?7,
                     coordinator_thread_id = ?8,
                     swarm_id = ?9,
                     updated_at = ?10
                 WHERE id = ?11",
                params![
                    cur.title,
                    cur.priority,
                    cur.working_directory,
                    cur.model,
                    cur.autonomy_tier.as_str(),
                    budget_json,
                    cur.summary,
                    cur.coordinator_thread_id,
                    cur.swarm_id,
                    now_str,
                    mission_id,
                ],
            )?;
            Ok(())
        })?;
        self.get_mission(mission_id)
    }

    /// Authoritative, atomic state machine transition validating `MissionStatus::can_transition_to`,
    /// checkpointing `elapsed_active_ms` whenever leaving `Running`, and optionally updating
    /// `pause_reason`, `budget_breach`, `summary`, and `error`.
    #[allow(clippy::too_many_arguments)]
    pub fn transition_mission_status(
        &self,
        mission_id: &str,
        next_status: MissionStatus,
        pause_reason: Option<Option<&str>>,
        budget_breach: Option<Option<&BudgetBreachInfo>>,
        summary: Option<&str>,
        error: Option<&str>,
    ) -> Result<(MissionStatus, MissionRecord)> {
        let now = Utc::now();
        let now_str = now.to_rfc3339();

        let prev_status = self.with_writer(|conn| {
            let row: Option<(String, i64, Option<String>, Option<String>)> = conn
                .query_row(
                    "SELECT status, elapsed_active_ms, resumed_at, started_at
                     FROM missions WHERE id = ?1",
                    params![mission_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;

            let Some((status_str, mut elapsed_ms, resumed_at_str, started_at_str)) = row else {
                anyhow::bail!("mission `{mission_id}` not found");
            };

            let current = MissionStatus::from_db(&status_str);
            if !current.can_transition_to(next_status) {
                anyhow::bail!(
                    "invalid mission status transition: `{}` -> `{}` for mission `{mission_id}`",
                    current.as_str(),
                    next_status.as_str()
                );
            }

            // Checkpoint active elapsed wall-clock when leaving Running
            if current == MissionStatus::Running {
                if let Some(ref r_str) = resumed_at_str {
                    let delta = (now - parse_dt(r_str)).num_milliseconds().max(0);
                    elapsed_ms = elapsed_ms.saturating_add(delta);
                }
            }

            let new_resumed_at: Option<String> = if next_status == MissionStatus::Running {
                Some(now_str.clone())
            } else {
                None
            };
            let new_started_at: Option<String> =
                if started_at_str.is_none() && next_status == MissionStatus::Running {
                    Some(now_str.clone())
                } else {
                    started_at_str
                };
            let new_finished_at: Option<String> = if next_status.is_terminal() {
                Some(now_str.clone())
            } else {
                None
            };

            // Prepare optional updates
            let (set_pause, pause_val): (bool, Option<String>) = match pause_reason {
                Some(Some(s)) => (true, Some(s.to_string())),
                Some(None) => (true, None),
                None => (false, None),
            };
            let (set_breach, breach_val): (bool, Option<String>) = match budget_breach {
                Some(Some(b)) => (true, Some(serde_json::to_string(b)?)),
                Some(None) => (true, None),
                None => (false, None),
            };

            let changed = conn.execute(
                "UPDATE missions
                 SET status = ?1,
                     elapsed_active_ms = ?2,
                     resumed_at = ?3,
                     started_at = ?4,
                     finished_at = COALESCE(?5, finished_at),
                     pause_reason = CASE WHEN ?6 THEN ?7 ELSE pause_reason END,
                     budget_breach_json = CASE WHEN ?8 THEN ?9 ELSE budget_breach_json END,
                     summary = COALESCE(?10, summary),
                     error = COALESCE(?11, error),
                     updated_at = ?12
                 WHERE id = ?13 AND status = ?14",
                params![
                    next_status.as_str(),
                    elapsed_ms,
                    new_resumed_at,
                    new_started_at,
                    new_finished_at,
                    if set_pause { 1i64 } else { 0i64 },
                    pause_val,
                    if set_breach { 1i64 } else { 0i64 },
                    breach_val,
                    summary,
                    error,
                    now_str,
                    mission_id,
                    current.as_str(),
                ],
            )?;
            if changed == 0 {
                anyhow::bail!("concurrent status change detected for mission `{mission_id}`");
            }
            Ok(current)
        })?;

        let updated = self
            .get_mission(mission_id)?
            .ok_or_else(|| anyhow::anyhow!("mission `{mission_id}` disappeared after update"))?;
        Ok((prev_status, updated))
    }

    pub fn update_mission_usage_snapshot(
        &self,
        mission_id: &str,
        usage: &MissionUsageSnapshot,
    ) -> Result<()> {
        let usage_json = serde_json::to_string(usage)?;
        let now_str = Utc::now().to_rfc3339();
        self.with_writer(|conn| {
            conn.execute(
                "UPDATE missions
                 SET usage_json = ?1,
                     elapsed_active_ms = ?2,
                     resumed_at = CASE WHEN status = 'running' THEN ?3 ELSE resumed_at END,
                     updated_at = ?3
                 WHERE id = ?4",
                params![usage_json, usage.elapsed_active_ms as i64, now_str, mission_id],
            )?;
            Ok(())
        })
    }

    /// Recomputes authoritative `MissionUsageSnapshot` directly from `usage_records`, `runs`,
    /// `mission_steps`, and `missions.elapsed_active_ms`, persisting the materialized JSON snapshot.
    pub fn recompute_mission_usage(&self, mission_id: &str) -> Result<MissionUsageSnapshot> {
        let now = Utc::now();
        self.with_writer(|conn| {
            let (elapsed_base, resumed_at_str, status_str): (i64, Option<String>, String) = conn
                .query_row(
                    "SELECT elapsed_active_ms, resumed_at, status FROM missions WHERE id = ?1",
                    params![mission_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?
                .unwrap_or((0, None, "queued".to_string()));

            let mut elapsed_active_ms = elapsed_base.max(0) as u64;
            if status_str == "running" {
                if let Some(ref r_str) = resumed_at_str {
                    let delta = (now - parse_dt(r_str)).num_milliseconds().max(0) as u64;
                    elapsed_active_ms = elapsed_active_ms.saturating_add(delta);
                }
            }

            let mut snap = MissionUsageSnapshot {
                elapsed_active_ms,
                ..Default::default()
            };

            let mut stmt = conn.prepare(
                "SELECT u.input_tokens, u.output_tokens, u.cache_read_tokens, u.reasoning_tokens,
                        u.premium_cost, u.nano_aiu, u.ai_credits_status
                 FROM usage_records u
                 INNER JOIN runs r ON r.id = u.run_id
                 WHERE r.mission_id = ?1",
            )?;
            let mut rows = stmt.query(params![mission_id])?;
            let mut premium_sum = 0.0f64;
            let mut has_premium = false;
            let mut credits_sum = 0.0f64;
            let mut has_credits = false;

            while let Some(row) = rows.next()? {
                snap.calls = snap.calls.saturating_add(1);
                let inp = row.get::<_, i64>(0)?.max(0) as u64;
                let outp = row.get::<_, i64>(1)?.max(0) as u64;
                let cache_r = row.get::<_, i64>(2)?.max(0) as u64;
                let reason = row.get::<_, i64>(3)?.max(0) as u64;
                let prem: Option<f64> = row.get(4)?;
                let nano: Option<f64> = row.get(5)?;
                let status: Option<String> = row.get(6)?;

                snap.input_tokens = snap.input_tokens.saturating_add(inp);
                snap.output_tokens = snap.output_tokens.saturating_add(outp);
                snap.cache_read_tokens = snap.cache_read_tokens.saturating_add(cache_r);
                snap.reasoning_tokens = snap.reasoning_tokens.saturating_add(reason);

                if let Some(p) = prem.filter(|v| v.is_finite() && *v >= 0.0) {
                    premium_sum += p;
                    has_premium = true;
                }
                if !matches!(status.as_deref(), Some("unavailable")) {
                    if let Some(n) = nano.filter(|v| v.is_finite() && *v >= 0.0) {
                        credits_sum += n / 1_000_000_000.0;
                        has_credits = true;
                    }
                }
            }
            drop(rows);
            drop(stmt);

            snap.total_tokens = snap.input_tokens.saturating_add(snap.output_tokens);
            snap.premium_requests = has_premium.then_some(premium_sum);
            snap.ai_credits = has_credits.then_some(credits_sum);

            let step_tools: i64 = conn.query_row(
                "SELECT COALESCE(SUM(tool_calls_count), 0) FROM mission_steps WHERE mission_id = ?1",
                params![mission_id],
                |r| r.get(0),
            )?;
            let run_steps: i64 = conn.query_row(
                "SELECT COALESCE(SUM(steps_taken), 0) FROM runs WHERE mission_id = ?1",
                params![mission_id],
                |r| r.get(0),
            )?;
            snap.tool_calls = step_tools.max(run_steps).max(0) as u32;

            let active_workers: i64 = conn.query_row(
                "SELECT COUNT(*) FROM mission_steps WHERE mission_id = ?1 AND step_kind = 'worker' AND status = 'running'",
                params![mission_id],
                |r| r.get(0),
            )?;
            let total_workers: i64 = conn.query_row(
                "SELECT COUNT(*) FROM mission_steps WHERE mission_id = ?1 AND step_kind = 'worker'",
                params![mission_id],
                |r| r.get(0),
            )?;
            snap.active_workers = active_workers.max(0) as u32;
            snap.total_workers_spawned = total_workers.max(0) as u32;

            let usage_json = serde_json::to_string(&snap)?;
            let _ = conn.execute(
                "UPDATE missions SET usage_json = ?1 WHERE id = ?2",
                params![usage_json, mission_id],
            );

            Ok(snap)
        })
    }

    pub fn delete_mission(&self, mission_id: &str) -> Result<bool> {
        self.with_writer(|conn| {
            let affected =
                conn.execute("DELETE FROM missions WHERE id = ?1", params![mission_id])?;
            Ok(affected > 0)
        })
    }

    // -----------------------------------------------------------------------
    // Mission Steps
    // -----------------------------------------------------------------------

    pub fn create_mission_step(&self, input: NewMissionStepParams) -> Result<MissionStepRecord> {
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        let id = Uuid::new_v4().to_string();
        let started_at =
            matches!(input.status, MissionStepStatus::Running).then_some(now_str.clone());
        self.with_writer(|conn| {
            let next_index = if input.step_index > 0 {
                input.step_index
            } else {
                conn.query_row(
                    "SELECT COALESCE(MAX(step_index), 0) + 1 FROM mission_steps WHERE mission_id = ?1",
                    params![input.mission_id],
                    |r| r.get::<_, i64>(0),
                )?
            };
            conn.execute(
                "INSERT INTO mission_steps (
                    id, mission_id, step_index, step_kind, title, agent_id, archetype,
                    roster_name, status, thread_id, run_id, swarm_worker_id, model,
                    tool_calls_count, started_at, created_at, updated_at
                 )
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 0, ?14, ?15, ?15)",
                params![
                    id,
                    input.mission_id,
                    next_index,
                    input.step_kind.as_str(),
                    input.title,
                    input.agent_id,
                    input.archetype.map(|a| a.as_str().to_string()),
                    input.roster_name,
                    input.status.as_str(),
                    input.thread_id,
                    input.run_id,
                    input.swarm_worker_id,
                    input.model,
                    started_at,
                    now_str,
                ],
            )?;
            Ok(())
        })?;
        self.get_mission_step(&id)?
            .ok_or_else(|| anyhow::anyhow!("created mission_step `{id}` disappeared"))
    }

    pub fn get_mission_step(&self, step_id: &str) -> Result<Option<MissionStepRecord>> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(MISSION_STEP_SELECT_BY_ID)?;
            let res = stmt
                .query_row(params![step_id], row_to_mission_step)
                .optional()?;
            Ok(res)
        })
    }

    pub fn list_mission_steps(&self, mission_id: &str) -> Result<Vec<MissionStepRecord>> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, mission_id, step_index, step_kind, title, agent_id, archetype,
                        roster_name, status, thread_id, run_id, swarm_worker_id, model,
                        tool_calls_count, summary, error, started_at, finished_at, created_at, updated_at
                 FROM mission_steps
                 WHERE mission_id = ?1
                 ORDER BY step_index ASC, created_at ASC",
            )?;
            let rows = stmt.query_map(params![mission_id], row_to_mission_step)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_mission_step(
        &self,
        step_id: &str,
        status: Option<MissionStepStatus>,
        run_id: Option<&str>,
        tool_calls_delta: u32,
        summary: Option<&str>,
        error: Option<&str>,
    ) -> Result<Option<MissionStepRecord>> {
        let Some(current) = self.get_mission_step(step_id)? else {
            return Ok(None);
        };
        let next_status = status.unwrap_or(current.status);
        let now_str = Utc::now().to_rfc3339();
        let started_at = if current.started_at.is_none() && next_status == MissionStepStatus::Running
        {
            Some(now_str.clone())
        } else {
            current.started_at.map(|d| d.to_rfc3339())
        };
        let finished_at = if matches!(
            next_status,
            MissionStepStatus::Completed | MissionStepStatus::Failed | MissionStepStatus::Canceled
        ) {
            Some(now_str.clone())
        } else {
            current.finished_at.map(|d| d.to_rfc3339())
        };

        self.with_writer(|conn| {
            conn.execute(
                "UPDATE mission_steps
                 SET status = ?1,
                     run_id = COALESCE(?2, run_id),
                     tool_calls_count = tool_calls_count + ?3,
                     summary = COALESCE(?4, summary),
                     error = COALESCE(?5, error),
                     started_at = ?6,
                     finished_at = ?7,
                     updated_at = ?8
                 WHERE id = ?9",
                params![
                    next_status.as_str(),
                    run_id,
                    tool_calls_delta as i64,
                    summary,
                    error,
                    started_at,
                    finished_at,
                    now_str,
                    step_id,
                ],
            )?;
            Ok(())
        })?;
        self.get_mission_step(step_id)
    }

    // -----------------------------------------------------------------------
    // Mission Deliverables
    // -----------------------------------------------------------------------

    pub fn create_mission_deliverable(
        &self,
        mission_id: &str,
        req: &CreateMissionDeliverableRequest,
    ) -> Result<MissionDeliverable> {
        let title = req.title.trim();
        if title.is_empty() {
            anyhow::bail!("deliverable title cannot be empty");
        }
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        let id = Uuid::new_v4().to_string();
        let status = req.status.unwrap_or_default();
        let size_bytes = req.content.as_ref().map(|c| c.len() as u64);
        let metadata_json =
            serde_json::to_string(&req.metadata).unwrap_or_else(|_| "{}".to_string());

        self.with_writer(|conn| {
            conn.execute(
                "INSERT INTO mission_deliverables (
                    id, mission_id, step_id, run_id, thread_id, agent_id, kind, title,
                    summary, content, file_path, uri, mime_type, size_bytes, status,
                    metadata_json, created_at, updated_at
                 )
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?17)",
                params![
                    id,
                    mission_id,
                    req.step_id,
                    req.run_id,
                    req.thread_id,
                    req.agent_id,
                    req.kind.as_str(),
                    title,
                    req.summary,
                    req.content,
                    req.file_path,
                    req.uri,
                    req.mime_type,
                    size_bytes.map(|s| s as i64),
                    status.as_str(),
                    metadata_json,
                    now_str,
                ],
            )?;
            let _ = conn.execute(
                "UPDATE missions SET updated_at = ?1 WHERE id = ?2",
                params![now_str, mission_id],
            );
            Ok(())
        })?;

        self.get_mission_deliverable(&id)?
            .ok_or_else(|| anyhow::anyhow!("created deliverable `{id}` disappeared"))
    }

    pub fn get_mission_deliverable(&self, id: &str) -> Result<Option<MissionDeliverable>> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(DELIVERABLE_SELECT_BY_ID)?;
            let res = stmt
                .query_row(params![id], row_to_deliverable)
                .optional()?;
            Ok(res)
        })
    }

    pub fn list_mission_deliverables(
        &self,
        filter: &DeliverableListFilter,
    ) -> Result<Vec<MissionDeliverable>> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, mission_id, step_id, run_id, thread_id, agent_id, kind, title,
                        summary, content, file_path, uri, mime_type, size_bytes, checksum_sha256,
                        status, metadata_json, created_at, updated_at
                 FROM mission_deliverables
                 ORDER BY created_at DESC",
            )?;
            let rows = stmt.query_map([], row_to_deliverable)?;
            let mut out = Vec::new();
            for r in rows {
                let item = r?;
                if let Some(ref mid) = filter.mission_id {
                    if item.mission_id != *mid {
                        continue;
                    }
                }
                if let Some(k) = filter.kind {
                    if item.kind != k {
                        continue;
                    }
                }
                if let Some(st) = filter.status {
                    if item.status != st {
                        continue;
                    }
                }
                out.push(item);
                if let Some(limit) = filter.limit {
                    if out.len() >= limit {
                        break;
                    }
                }
            }
            Ok(out)
        })
    }

    pub fn list_recent_deliverables(&self, limit: usize) -> Result<Vec<MissionDeliverable>> {
        self.list_mission_deliverables(&DeliverableListFilter {
            limit: Some(limit),
            ..Default::default()
        })
    }

    pub fn update_mission_deliverable(
        &self,
        deliverable_id: &str,
        req: &UpdateMissionDeliverableRequest,
    ) -> Result<Option<MissionDeliverable>> {
        let Some(mut cur) = self.get_mission_deliverable(deliverable_id)? else {
            return Ok(None);
        };
        if let Some(ref t) = req.title {
            let trimmed = t.trim();
            if !trimmed.is_empty() {
                cur.title = trimmed.to_string();
            }
        }
        if let Some(ref s) = req.summary {
            cur.summary = Some(s.clone());
        }
        if let Some(ref c) = req.content {
            cur.size_bytes = Some(c.len() as u64);
            cur.content = Some(c.clone());
        }
        if let Some(st) = req.status {
            cur.status = st;
        }
        let now_str = Utc::now().to_rfc3339();
        self.with_writer(|conn| {
            conn.execute(
                "UPDATE mission_deliverables
                 SET title = ?1, summary = ?2, content = ?3, size_bytes = ?4, status = ?5, updated_at = ?6
                 WHERE id = ?7",
                params![
                    cur.title,
                    cur.summary,
                    cur.content,
                    cur.size_bytes.map(|s| s as i64),
                    cur.status.as_str(),
                    now_str,
                    deliverable_id,
                ],
            )?;
            Ok(())
        })?;
        self.get_mission_deliverable(deliverable_id)
    }

    pub fn delete_mission_deliverable(&self, deliverable_id: &str) -> Result<bool> {
        self.with_writer(|conn| {
            let affected = conn.execute(
                "DELETE FROM mission_deliverables WHERE id = ?1",
                params![deliverable_id],
            )?;
            Ok(affected > 0)
        })
    }

    // -----------------------------------------------------------------------
    // Mission Events
    // -----------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub fn append_mission_event(
        &self,
        mission_id: &str,
        kind: &str,
        actor: &str,
        from_status: Option<MissionStatus>,
        to_status: Option<MissionStatus>,
        run_id: Option<&str>,
        step_id: Option<&str>,
        summary: &str,
        payload: Value,
    ) -> Result<MissionEventRecord> {
        let now = Utc::now();
        let id = Uuid::new_v4().to_string();
        let payload_json = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_string());
        let next_seq = self.with_writer(|conn| {
            let tx = conn.transaction()?;
            let next_seq: i64 = tx.query_row(
                "SELECT COALESCE(MAX(seq), 0) + 1 FROM mission_events WHERE mission_id = ?1",
                params![mission_id],
                |r| r.get(0),
            )?;
            tx.execute(
                "INSERT INTO mission_events (
                    id, mission_id, seq, kind, actor, from_status, to_status,
                    run_id, step_id, summary, payload_json, created_at
                 )
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    id,
                    mission_id,
                    next_seq,
                    kind,
                    actor,
                    from_status.map(|s| s.as_str().to_string()),
                    to_status.map(|s| s.as_str().to_string()),
                    run_id,
                    step_id,
                    summary,
                    payload_json,
                    now.to_rfc3339(),
                ],
            )?;
            tx.commit()?;
            Ok(next_seq)
        })?;
        Ok(MissionEventRecord {
            id,
            mission_id: mission_id.to_string(),
            seq: next_seq,
            kind: kind.to_string(),
            actor: actor.to_string(),
            from_status,
            to_status,
            run_id: run_id.map(str::to_string),
            step_id: step_id.map(str::to_string),
            summary: summary.to_string(),
            payload,
            created_at: now,
        })
    }

    pub fn list_mission_events(
        &self,
        mission_id: &str,
        since_seq: Option<i64>,
        limit: usize,
    ) -> Result<Vec<MissionEventRecord>> {
        let capped = limit.clamp(1, 500) as i64;
        self.with_reader(|conn| {
            let mut out = Vec::new();
            if let Some(since) = since_seq {
                let mut stmt = conn.prepare(
                    "SELECT id, mission_id, seq, kind, actor, from_status, to_status,
                            run_id, step_id, summary, payload_json, created_at
                     FROM mission_events
                     WHERE mission_id = ?1 AND seq > ?2
                     ORDER BY seq ASC
                     LIMIT ?3",
                )?;
                let rows =
                    stmt.query_map(params![mission_id, since, capped], row_to_mission_event)?;
                for r in rows {
                    out.push(r?);
                }
            } else {
                let mut stmt = conn.prepare(
                    "SELECT id, mission_id, seq, kind, actor, from_status, to_status,
                            run_id, step_id, summary, payload_json, created_at
                     FROM mission_events
                     WHERE mission_id = ?1
                     ORDER BY seq ASC
                     LIMIT ?2",
                )?;
                let rows = stmt.query_map(params![mission_id, capped], row_to_mission_event)?;
                for r in rows {
                    out.push(r?);
                }
            }
            Ok(out)
        })
    }

    // -----------------------------------------------------------------------
    // Idempotency Records
    // -----------------------------------------------------------------------

    pub fn get_idempotency_record(&self, key: &str) -> Result<Option<IdempotencyRecord>> {
        let now_str = Utc::now().to_rfc3339();
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT key, scope, resource_type, resource_id, request_hash, response_json, created_at, expires_at
                 FROM idempotency_records
                 WHERE key = ?1 AND expires_at > ?2",
            )?;
            let res = stmt
                .query_row(params![key, now_str], |row| {
                    Ok(IdempotencyRecord {
                        key: row.get(0)?,
                        scope: row.get(1)?,
                        resource_type: row.get(2)?,
                        resource_id: row.get(3)?,
                        request_hash: row.get(4)?,
                        response_json: row.get(5)?,
                        created_at: parse_dt(&row.get::<_, String>(6)?),
                        expires_at: parse_dt(&row.get::<_, String>(7)?),
                    })
                })
                .optional()?;
            Ok(res)
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_idempotency_record(
        &self,
        key: &str,
        scope: &str,
        resource_type: &str,
        resource_id: &str,
        request_hash: Option<&str>,
        response_json: Option<&str>,
        ttl_secs: u64,
    ) -> Result<()> {
        let now = Utc::now();
        let expires = now + ChronoDuration::seconds(ttl_secs.max(60) as i64);
        self.with_writer(|conn| {
            conn.execute(
                "INSERT INTO idempotency_records (
                    key, scope, resource_type, resource_id, request_hash, response_json, created_at, expires_at
                 )
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(key) DO UPDATE SET
                    scope = excluded.scope,
                    resource_type = excluded.resource_type,
                    resource_id = excluded.resource_id,
                    request_hash = COALESCE(excluded.request_hash, idempotency_records.request_hash),
                    response_json = COALESCE(excluded.response_json, idempotency_records.response_json),
                    expires_at = excluded.expires_at",
                params![
                    key,
                    scope,
                    resource_type,
                    resource_id,
                    request_hash,
                    response_json,
                    now.to_rfc3339(),
                    expires.to_rfc3339(),
                ],
            )?;
            Ok(())
        })
    }

    /// Atomically deletes any expired record for `key` and inserts a fresh claim in a single
    /// writer transaction, returning `Ok(true)` if this caller claimed the key or `Ok(false)` if
    /// an unexpired record already exists.
    pub fn try_claim_idempotency_key(
        &self,
        key: &str,
        scope: &str,
        resource_type: &str,
        resource_id: &str,
        ttl_secs: u64,
    ) -> Result<bool> {
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        let expires = now + ChronoDuration::seconds(ttl_secs.max(60) as i64);
        let expires_str = expires.to_rfc3339();
        self.with_writer(|conn| {
            let tx = conn.transaction()?;
            tx.execute(
                "DELETE FROM idempotency_records WHERE key = ?1 AND expires_at <= ?2",
                params![key, now_str],
            )?;
            let changed = tx.execute(
                "INSERT OR IGNORE INTO idempotency_records (
                    key, scope, resource_type, resource_id, request_hash, response_json, created_at, expires_at
                 )
                 VALUES (?1, ?2, ?3, ?4, NULL, NULL, ?5, ?6)",
                params![key, scope, resource_type, resource_id, now_str, expires_str],
            )?;
            tx.commit()?;
            Ok(changed == 1)
        })
    }

    pub fn prune_expired_idempotency_records(&self) -> Result<usize> {
        let now_str = Utc::now().to_rfc3339();
        self.with_writer(|conn| {
            let deleted = conn.execute(
                "DELETE FROM idempotency_records WHERE expires_at <= ?1",
                params![now_str],
            )?;
            Ok(deleted)
        })
    }

    // -----------------------------------------------------------------------
    // Phase 2 Deterministic Boot Recovery Sweep (`01-mission-schema.md` §4.4)
    // -----------------------------------------------------------------------

    pub fn recover_interrupted_execution_state(&self) -> Result<MissionRecoveryReport> {
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        let mut report = MissionRecoveryReport::default();

        let swept_mission_ids: Vec<String> = self.with_writer(|conn| {
            let tx = conn.transaction()?;

            report.recovered_runs = tx.execute(
                "UPDATE runs
                 SET status = 'interrupted',
                     error = COALESCE(error, 'Daemon restarted while run was in progress'),
                     finished_at = COALESCE(finished_at, ?1)
                 WHERE status IN ('running', 'waiting_approval', 'waiting_input', 'waiting_auth')",
                params![now_str],
            )?;

            tx.execute(
                "UPDATE subagent_runs
                 SET status = 'interrupted',
                     error = COALESCE(error, 'Daemon restarted while subagent was in progress'),
                     finished_at = COALESCE(finished_at, ?1)
                 WHERE status = 'running'",
                params![now_str],
            )?;

            report.expired_approvals = tx.execute(
                "UPDATE approvals
                 SET status = 'expired',
                     decision_note = 'Daemon restarted before decision was received',
                     decided_at = ?1
                 WHERE status = 'pending'",
                params![now_str],
            )?;

            report.dismissed_clarifications = tx.execute(
                "UPDATE clarifications
                 SET status = 'dismissed',
                     answer = 'Daemon restarted before input was received',
                     answered_at = ?1
                 WHERE status = 'pending'",
                params![now_str],
            )?;

            // Sweep orphaned missions in running / waiting_approval / waiting_input -> interrupted
            type OrphanedMissionRow = (
                String,
                String,
                i64,
                Option<String>,
                Option<String>,
                String,
                String,
            );
            let orphaned: Vec<OrphanedMissionRow> = {
                let mut stmt = tx.prepare(
                    "SELECT id, status, elapsed_active_ms, resumed_at, swarm_id, updated_at, usage_json
                     FROM missions
                     WHERE status IN ('running', 'waiting_approval', 'waiting_input')",
                )?;
                let rows = stmt.query_map([], |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                    ))
                })?;
                let mut out = Vec::new();
                for r in rows {
                    out.push(r?);
                }
                out
            };

            let mut ids = Vec::with_capacity(orphaned.len());
            for (
                mid,
                prev_status,
                mut elapsed_ms,
                resumed_at_str,
                swarm_id,
                updated_at_str,
                usage_json_str,
            ) in orphaned
            {
                if prev_status == "running" {
                    if let Some(ref r_str) = resumed_at_str {
                        let last_active_at = parse_dt(&updated_at_str).min(now);
                        let delta = (last_active_at - parse_dt(r_str))
                            .num_milliseconds()
                            .max(0);
                        elapsed_ms = elapsed_ms.saturating_add(delta);
                    }
                }
                let mut usage: MissionUsageSnapshot =
                    serde_json::from_str(&usage_json_str).unwrap_or_default();
                usage.elapsed_active_ms =
                    usage.elapsed_active_ms.max(elapsed_ms.max(0) as u64);
                let updated_usage_json =
                    serde_json::to_string(&usage).unwrap_or(usage_json_str);
                let pause_reason = format!("Daemon restarted while mission was {prev_status}");
                tx.execute(
                    "UPDATE missions
                     SET status = 'interrupted',
                         elapsed_active_ms = ?1,
                         usage_json = ?2,
                         resumed_at = NULL,
                         pause_reason = ?3,
                         updated_at = ?4
                     WHERE id = ?5",
                    params![elapsed_ms, updated_usage_json, pause_reason, now_str, mid],
                )?;

                tx.execute(
                    "UPDATE mission_steps
                     SET status = 'interrupted', updated_at = ?1
                     WHERE mission_id = ?2
                       AND status IN ('running', 'waiting_approval', 'waiting_input')",
                    params![now_str, mid],
                )?;

                if let Some(ref sid) = swarm_id {
                    tx.execute(
                        "UPDATE swarms SET status = 'paused', updated_at = ?1 WHERE id = ?2 AND status = 'active'",
                        params![now_str, sid],
                    )?;
                    tx.execute(
                        "UPDATE swarm_workers
                         SET status = 'stopped',
                             active_run_id = NULL,
                             last_summary = 'Interrupted by daemon restart — resume mission to continue',
                             updated_at = ?1
                         WHERE swarm_id = ?2 AND status IN ('working', 'blocked')",
                        params![now_str, sid],
                    )?;
                }

                let next_seq: i64 = tx.query_row(
                    "SELECT COALESCE(MAX(seq), 0) + 1 FROM mission_events WHERE mission_id = ?1",
                    params![mid],
                    |r| r.get(0),
                )?;
                tx.execute(
                    "INSERT INTO mission_events (
                        id, mission_id, seq, kind, actor, from_status, to_status, summary, payload_json, created_at
                     )
                     VALUES (?1, ?2, ?3, 'recovered_interrupted', 'system', ?4, 'interrupted', ?5, '{}', ?6)",
                    params![
                        Uuid::new_v4().to_string(),
                        mid,
                        next_seq,
                        prev_status,
                        pause_reason,
                        now_str,
                    ],
                )?;

                ids.push(mid);
            }

            tx.commit()?;
            Ok(ids)
        })?;

        for mid in swept_mission_ids {
            if let Ok(Some(m)) = self.get_mission(&mid) {
                report.recovered_missions.push(m);
            }
        }

        Ok(report)
    }
}

const MISSION_SELECT_BY_ID: &str = "SELECT id, title, goal, mode, status, source, source_ref, idempotency_key,
     owner_agent_id, coordinator_thread_id, swarm_id, working_directory, model,
     autonomy_tier, priority, budget_json, usage_json, elapsed_active_ms,
     resumed_at, pause_reason, budget_breach_json, summary, error, correlation_id,
     metadata_json, created_at, updated_at, started_at, finished_at
     FROM missions WHERE id = ?1";

const MISSION_SELECT_BASE: &str = "SELECT id, title, goal, mode, status, source, source_ref, idempotency_key,
     owner_agent_id, coordinator_thread_id, swarm_id, working_directory, model,
     autonomy_tier, priority, budget_json, usage_json, elapsed_active_ms,
     resumed_at, pause_reason, budget_breach_json, summary, error, correlation_id,
     metadata_json, created_at, updated_at, started_at, finished_at
     FROM missions";

const MISSION_STEP_SELECT_BY_ID: &str =
    "SELECT id, mission_id, step_index, step_kind, title, agent_id, archetype,
            roster_name, status, thread_id, run_id, swarm_worker_id, model,
            tool_calls_count, summary, error, started_at, finished_at, created_at, updated_at
     FROM mission_steps WHERE id = ?1";

const DELIVERABLE_SELECT_BY_ID: &str =
    "SELECT id, mission_id, step_id, run_id, thread_id, agent_id, kind, title,
            summary, content, file_path, uri, mime_type, size_bytes, checksum_sha256,
            status, metadata_json, created_at, updated_at
     FROM mission_deliverables WHERE id = ?1";

fn row_to_mission(row: &Row<'_>) -> rusqlite::Result<MissionRecord> {
    let budget_json: String = row.get(15)?;
    let usage_json: String = row.get(16)?;
    let elapsed_active_ms: i64 = row.get(17)?;
    let resumed_str: Option<String> = row.get(18)?;
    let breach_json: Option<String> = row.get(20)?;
    let meta_json: String = row.get(24)?;
    let started_str: Option<String> = row.get(27)?;
    let finished_str: Option<String> = row.get(28)?;

    let budget: MissionBudget = serde_json::from_str(&budget_json).unwrap_or_default();
    let mut usage: MissionUsageSnapshot = serde_json::from_str(&usage_json).unwrap_or_default();
    usage.elapsed_active_ms = usage
        .elapsed_active_ms
        .max(elapsed_active_ms.max(0) as u64);

    Ok(MissionRecord {
        id: row.get(0)?,
        title: row.get(1)?,
        goal: row.get(2)?,
        mode: MissionMode::from_db(&row.get::<_, String>(3)?),
        status: MissionStatus::from_db(&row.get::<_, String>(4)?),
        source: MissionSource::from_db(&row.get::<_, String>(5)?),
        source_ref: row.get(6)?,
        idempotency_key: row.get(7)?,
        owner_agent_id: row.get(8)?,
        coordinator_thread_id: row.get(9)?,
        swarm_id: row.get(10)?,
        working_directory: row.get(11)?,
        model: row.get(12)?,
        autonomy_tier: AutonomyTier::from_db(&row.get::<_, String>(13)?),
        priority: row.get(14)?,
        budget,
        usage,
        resumed_at: resumed_str.as_deref().map(parse_dt),
        pause_reason: row.get(19)?,
        budget_breach: breach_json
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok()),
        summary: row.get(21)?,
        error: row.get(22)?,
        correlation_id: row.get(23)?,
        metadata: serde_json::from_str(&meta_json).unwrap_or(Value::Object(Default::default())),
        step_count: 0,
        completed_step_count: 0,
        deliverable_count: 0,
        pending_approval_count: 0,
        pending_clarification_count: 0,
        created_at: parse_dt(&row.get::<_, String>(25)?),
        updated_at: parse_dt(&row.get::<_, String>(26)?),
        started_at: started_str.as_deref().map(parse_dt),
        finished_at: finished_str.as_deref().map(parse_dt),
    })
}

fn hydrate_mission_counts(conn: &Connection, mission: &mut MissionRecord) -> Result<()> {
    let (step_count, completed_step_count): (i64, i64) = conn.query_row(
        "SELECT COUNT(*), COALESCE(SUM(CASE WHEN status = 'completed' THEN 1 ELSE 0 END), 0)
         FROM mission_steps WHERE mission_id = ?1",
        params![mission.id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let deliverable_count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM mission_deliverables WHERE mission_id = ?1",
        params![mission.id],
        |r| r.get(0),
    )?;
    let pending_approval_count: i64 = conn.query_row(
        "SELECT COUNT(*)
         FROM approvals a
         INNER JOIN runs r ON r.id = a.run_id
         WHERE r.mission_id = ?1 AND a.status = 'pending'",
        params![mission.id],
        |r| r.get(0),
    )?;
    let pending_clarification_count: i64 = conn.query_row(
        "SELECT COUNT(*)
         FROM clarifications c
         INNER JOIN runs r ON r.id = c.run_id
         WHERE r.mission_id = ?1 AND c.status = 'pending'",
        params![mission.id],
        |r| r.get(0),
    )?;
    mission.step_count = step_count.max(0) as usize;
    mission.completed_step_count = completed_step_count.max(0) as usize;
    mission.deliverable_count = deliverable_count.max(0) as usize;
    mission.pending_approval_count = pending_approval_count.max(0) as usize;
    mission.pending_clarification_count = pending_clarification_count.max(0) as usize;
    Ok(())
}

fn row_to_mission_step(row: &Row<'_>) -> rusqlite::Result<MissionStepRecord> {
    let arch_str: Option<String> = row.get(6)?;
    let started_str: Option<String> = row.get(16)?;
    let finished_str: Option<String> = row.get(17)?;
    Ok(MissionStepRecord {
        id: row.get(0)?,
        mission_id: row.get(1)?,
        step_index: row.get(2)?,
        step_kind: MissionStepKind::from_db(&row.get::<_, String>(3)?),
        title: row.get(4)?,
        agent_id: row.get(5)?,
        archetype: arch_str.as_deref().and_then(ArchetypeId::from_db),
        roster_name: row.get(7)?,
        status: MissionStepStatus::from_db(&row.get::<_, String>(8)?),
        thread_id: row.get(9)?,
        run_id: row.get(10)?,
        swarm_worker_id: row.get(11)?,
        model: row.get(12)?,
        tool_calls_count: row.get::<_, i64>(13)?.max(0) as u32,
        summary: row.get(14)?,
        error: row.get(15)?,
        started_at: started_str.as_deref().map(parse_dt),
        finished_at: finished_str.as_deref().map(parse_dt),
        created_at: parse_dt(&row.get::<_, String>(18)?),
        updated_at: parse_dt(&row.get::<_, String>(19)?),
    })
}

fn row_to_deliverable(row: &Row<'_>) -> rusqlite::Result<MissionDeliverable> {
    let size_opt: Option<i64> = row.get(13)?;
    let meta_json: String = row.get(16)?;
    Ok(MissionDeliverable {
        id: row.get(0)?,
        mission_id: row.get(1)?,
        step_id: row.get(2)?,
        run_id: row.get(3)?,
        thread_id: row.get(4)?,
        agent_id: row.get(5)?,
        kind: DeliverableKind::from_db(&row.get::<_, String>(6)?),
        title: row.get(7)?,
        summary: row.get(8)?,
        content: row.get(9)?,
        file_path: row.get(10)?,
        uri: row.get(11)?,
        mime_type: row.get(12)?,
        size_bytes: size_opt.map(|s| s.max(0) as u64),
        checksum_sha256: row.get(14)?,
        status: DeliverableStatus::from_db(&row.get::<_, String>(15)?),
        metadata: serde_json::from_str(&meta_json).unwrap_or(Value::Object(Default::default())),
        created_at: parse_dt(&row.get::<_, String>(17)?),
        updated_at: parse_dt(&row.get::<_, String>(18)?),
    })
}

fn row_to_mission_event(row: &Row<'_>) -> rusqlite::Result<MissionEventRecord> {
    let from_str: Option<String> = row.get(5)?;
    let to_str: Option<String> = row.get(6)?;
    let payload_json: String = row.get(10)?;
    Ok(MissionEventRecord {
        id: row.get(0)?,
        mission_id: row.get(1)?,
        seq: row.get(2)?,
        kind: row.get(3)?,
        actor: row.get(4)?,
        from_status: from_str.as_deref().map(MissionStatus::from_db),
        to_status: to_str.as_deref().map(MissionStatus::from_db),
        run_id: row.get(7)?,
        step_id: row.get(8)?,
        summary: row.get(9)?,
        payload: serde_json::from_str(&payload_json).unwrap_or(Value::Object(Default::default())),
        created_at: parse_dt(&row.get::<_, String>(11)?),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn test_db() -> (Database, std::path::PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("jarvis-db-missions-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Database::open(&dir.join("jarvis.db")).unwrap();
        (db, dir)
    }

    fn sample_mission_params(
        title: &str,
        status: MissionStatus,
        owner_agent_id: &str,
        source: MissionSource,
    ) -> NewMissionParams {
        NewMissionParams {
            title: title.to_string(),
            goal: format!("Goal for {title}"),
            mode: MissionMode::Single,
            status,
            source,
            source_ref: None,
            idempotency_key: None,
            owner_agent_id: owner_agent_id.to_string(),
            coordinator_thread_id: None,
            swarm_id: None,
            working_directory: None,
            model: None,
            autonomy_tier: AutonomyTier::Execute,
            priority: "normal".to_string(),
            budget: MissionBudget::default(),
            correlation_id: Uuid::new_v4().to_string(),
            metadata: json!({}),
        }
    }

    #[test]
    fn f3_9_list_missions_sql_where_finds_active_mission_behind_510_completed_missions() {
        let (db, dir) = test_db();

        // Create 1 older active automation mission
        let active = db
            .create_mission(sample_mission_params(
                "Older Active Automation",
                MissionStatus::Running,
                "agent-alpha",
                MissionSource::Automation,
            ))
            .unwrap();
        let old_ts = (Utc::now() - ChronoDuration::hours(24)).to_rfc3339();
        db.with_writer(|conn| {
            conn.execute(
                "UPDATE missions SET created_at = ?1, updated_at = ?1 WHERE id = ?2",
                params![old_ts, active.id],
            )?;
            Ok(())
        })
        .unwrap();

        // Insert 510 newer completed missions directly inside one transaction for speed
        let now_str = Utc::now().to_rfc3339();
        let budget_json = serde_json::to_string(&MissionBudget::default()).unwrap();
        let usage_json = serde_json::to_string(&MissionUsageSnapshot::default()).unwrap();
        db.with_writer(|conn| {
            let tx = conn.transaction()?;
            for i in 0..510 {
                tx.execute(
                    "INSERT INTO missions (
                        id, title, goal, mode, status, source, owner_agent_id,
                        autonomy_tier, priority, budget_json, usage_json, elapsed_active_ms,
                        correlation_id, metadata_json, created_at, updated_at
                     )
                     VALUES (?1, ?2, ?3, 'single', 'completed', 'chat', 'jarvis',
                             'execute', 'normal', ?4, ?5, 0, ?6, '{}', ?7, ?7)",
                    params![
                        Uuid::new_v4().to_string(),
                        format!("Completed {i}"),
                        format!("Completed goal {i}"),
                        budget_json,
                        usage_json,
                        Uuid::new_v4().to_string(),
                        now_str,
                    ],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
        .unwrap();

        let active_list = db
            .list_missions(&MissionListFilter {
                include_terminal: false,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(active_list.len(), 1);
        assert_eq!(active_list[0].id, active.id);

        // Owner & source filters pushed into SQL also find it cleanly
        let filtered = db
            .list_missions(&MissionListFilter {
                owner_agent_id: Some("AGENT-ALPHA".to_string()),
                source: Some(MissionSource::Automation),
                include_terminal: false,
                limit: Some(10),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].id, active.id);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn f3_5_try_claim_idempotency_key_is_atomic_and_reclaims_expired_rows() {
        let (db, dir) = test_db();
        let key = "sched:cron:jarvis:2026-12-26T10:00:00Z";

        assert!(db
            .try_claim_idempotency_key(key, "scheduler_trigger", "trigger_slot", "jarvis", 300)
            .unwrap());
        assert!(!db
            .try_claim_idempotency_key(key, "scheduler_trigger", "trigger_slot", "jarvis", 300)
            .unwrap());

        // Expire the existing row and verify atomic cleanup + re-claim succeeds
        let expired_ts = (Utc::now() - ChronoDuration::seconds(5)).to_rfc3339();
        db.with_writer(|conn| {
            conn.execute(
                "UPDATE idempotency_records SET expires_at = ?1 WHERE key = ?2",
                params![expired_ts, key],
            )?;
            Ok(())
        })
        .unwrap();

        assert!(db
            .try_claim_idempotency_key(key, "scheduler_trigger", "trigger_slot", "jarvis", 300)
            .unwrap());
        assert!(!db
            .try_claim_idempotency_key(key, "scheduler_trigger", "trigger_slot", "jarvis", 300)
            .unwrap());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn f4_5_update_mission_usage_snapshot_advances_resumed_at_no_double_count() {
        let (db, dir) = test_db();
        let mission = db
            .create_mission(sample_mission_params(
                "Active Timing Mission",
                MissionStatus::Running,
                "jarvis",
                MissionSource::Chat,
            ))
            .unwrap();

        // Backdate resumed_at by 30 seconds
        let resumed_30s_ago = (Utc::now() - ChronoDuration::seconds(30)).to_rfc3339();
        db.with_writer(|conn| {
            conn.execute(
                "UPDATE missions SET elapsed_active_ms = 0, resumed_at = ?1 WHERE id = ?2",
                params![resumed_30s_ago, mission.id],
            )?;
            Ok(())
        })
        .unwrap();

        let first = db.recompute_mission_usage(&mission.id).unwrap();
        assert!(
            first.elapsed_active_ms >= 29_000 && first.elapsed_active_ms < 35_000,
            "expected ~30s elapsed, got {}ms",
            first.elapsed_active_ms
        );

        // Persist snapshot -> must advance resumed_at so subsequent recompute doesn't double-count
        db.update_mission_usage_snapshot(&mission.id, &first)
            .unwrap();

        let second = db.recompute_mission_usage(&mission.id).unwrap();
        assert!(
            second.elapsed_active_ms >= first.elapsed_active_ms
                && second.elapsed_active_ms < first.elapsed_active_ms + 5_000,
            "recompute after update_mission_usage_snapshot double-counted: first={}ms, second={}ms",
            first.elapsed_active_ms,
            second.elapsed_active_ms
        );

        // Transitioning Running -> Completed immediately afterwards must also NOT double-count
        let (_, completed) = db
            .transition_mission_status(
                &mission.id,
                MissionStatus::Completed,
                Some(None),
                None,
                Some("done"),
                None,
            )
            .unwrap();
        assert!(
            completed.usage.elapsed_active_ms >= first.elapsed_active_ms
                && completed.usage.elapsed_active_ms < first.elapsed_active_ms + 5_000,
            "transition_mission_status double-counted: first={}ms, final={}ms",
            first.elapsed_active_ms,
            completed.usage.elapsed_active_ms
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn f4_5_and_f1_3_boot_recovery_excludes_crash_downtime_syncs_usage_and_expires_orphan_gates() {
        let (db, dir) = test_db();
        let now = Utc::now();

        // 1. Mission that ran for 15s (after 5s already checkpointed), then daemon crashed for 2h.
        let mission = db
            .create_mission(sample_mission_params(
                "Crashed Running Mission",
                MissionStatus::Running,
                "jarvis",
                MissionSource::Chat,
            ))
            .unwrap();
        let resumed_at = (now - ChronoDuration::hours(2) - ChronoDuration::seconds(15)).to_rfc3339();
        let updated_at = (now - ChronoDuration::hours(2)).to_rfc3339();
        let stale_usage_json = serde_json::to_string(&MissionUsageSnapshot {
            elapsed_active_ms: 1_000,
            ..Default::default()
        })
        .unwrap();
        db.with_writer(|conn| {
            conn.execute(
                "UPDATE missions
                 SET elapsed_active_ms = 5000,
                     resumed_at = ?1,
                     updated_at = ?2,
                     usage_json = ?3
                 WHERE id = ?4",
                params![resumed_at, updated_at, stale_usage_json, mission.id],
            )?;
            Ok(())
        })
        .unwrap();

        // 2. Pending approval & pending clarification attached to a FAILED run (not interrupted!)
        let thread = db.create_thread("jarvis", "Gate Test Thread").unwrap();
        let run = db
            .create_run("jarvis", &thread.id, &Uuid::new_v4().to_string(), "chat")
            .unwrap();
        db.with_writer(|conn| {
            conn.execute(
                "UPDATE runs SET status = 'failed' WHERE id = ?1",
                params![run.id],
            )?;
            Ok(())
        })
        .unwrap();

        let approval_id = Uuid::new_v4().to_string();
        db.create_approval_full(
            &approval_id,
            &run.id,
            &thread.id,
            "jarvis",
            "shell",
            json!({ "cmd": "ls" }),
            "test pending approval on failed run",
            None,
            None,
        )
        .unwrap();

        let clar_id = Uuid::new_v4().to_string();
        db.create_clarification(ClarificationRecord {
            id: clar_id.clone(),
            run_id: run.id.clone(),
            thread_id: thread.id.clone(),
            mission_id: None,
            parent_thread_id: None,
            parent_run_id: None,
            correlation_id: run.correlation_id.clone(),
            agent_id: "jarvis".to_string(),
            agent_name: "Jarvis".to_string(),
            question: "Proceed?".to_string(),
            context: None,
            options: vec!["Yes".to_string(), "No".to_string()],
            remember_key: None,
            status: "pending".to_string(),
            answer: None,
            remembered: false,
            created_at: now,
            answered_at: None,
        })
        .unwrap();

        let report = db.recover_interrupted_execution_state().unwrap();
        assert_eq!(report.expired_approvals, 1);
        assert_eq!(report.dismissed_clarifications, 1);

        let recovered_approval = db.get_approval(&approval_id).unwrap().unwrap();
        assert_eq!(recovered_approval.status, ApprovalStatus::Expired);
        let recovered_clar = db.get_clarification(&clar_id).unwrap().unwrap();
        assert_eq!(recovered_clar.status, "dismissed");

        let recovered_mission = db.get_mission(&mission.id).unwrap().unwrap();
        assert_eq!(recovered_mission.status, MissionStatus::Interrupted);
        // Must be 5_000 + 15_000 = 20_000ms (NOT ~7,220,000ms from 2h downtime!)
        assert_eq!(recovered_mission.usage.elapsed_active_ms, 20_000);

        // Verify raw usage_json in SQLite was also updated alongside elapsed_active_ms
        let (col_elapsed, raw_usage_json): (i64, String) = db
            .with_reader(|conn| {
                let row = conn.query_row(
                    "SELECT elapsed_active_ms, usage_json FROM missions WHERE id = ?1",
                    params![mission.id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                Ok(row)
            })
            .unwrap();
        assert_eq!(col_elapsed, 20_000);
        let parsed_usage: MissionUsageSnapshot = serde_json::from_str(&raw_usage_json).unwrap();
        assert_eq!(parsed_usage.elapsed_active_ms, 20_000);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
