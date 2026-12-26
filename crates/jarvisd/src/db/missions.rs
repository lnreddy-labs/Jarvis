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
    #[allow(dead_code)]
    pub recovered_subagents: usize,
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

    #[allow(dead_code)]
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
            let mut stmt = conn.prepare(MISSION_SELECT_ALL)?;
            let rows = stmt.query_map([], row_to_mission)?;
            let mut out = Vec::new();
            for r in rows {
                let rec = r?;
                if let Some(st) = filter.status {
                    if rec.status != st {
                        continue;
                    }
                } else if !filter.include_terminal && rec.status.is_terminal() {
                    continue;
                }
                if let Some(mode) = filter.mode {
                    if rec.mode != mode {
                        continue;
                    }
                }
                if let Some(ref owner) = filter.owner_agent_id {
                    if !rec.owner_agent_id.eq_ignore_ascii_case(owner.trim()) {
                        continue;
                    }
                }
                if let Some(src) = filter.source {
                    if rec.source != src {
                        continue;
                    }
                }
                out.push(rec);
            }
            drop(stmt);

            // Sort active/paused missions first, then by updated_at DESC
            out.sort_by(|a, b| {
                let rank = |s: MissionStatus| -> u8 {
                    if s.is_active() {
                        0
                    } else if s.is_paused() {
                        1
                    } else {
                        2
                    }
                };
                rank(a.status)
                    .cmp(&rank(b.status))
                    .then_with(|| b.updated_at.cmp(&a.updated_at))
            });

            if let Some(limit) = filter.limit {
                out.truncate(limit.clamp(1, 500));
            }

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

    #[allow(dead_code)]
    pub fn checkpoint_mission_active_ms(&self, mission_id: &str) -> Result<u64> {
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        self.with_writer(|conn| {
            let row: Option<(String, i64, Option<String>)> = conn
                .query_row(
                    "SELECT status, elapsed_active_ms, resumed_at FROM missions WHERE id = ?1",
                    params![mission_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let Some((status_str, elapsed_ms, resumed_at_str)) = row else {
                return Ok(0);
            };
            if status_str != "running" {
                return Ok(elapsed_ms.max(0) as u64);
            }
            let delta = resumed_at_str
                .as_deref()
                .map(|s| (now - parse_dt(s)).num_milliseconds().max(0))
                .unwrap_or(0);
            let next_elapsed = elapsed_ms.saturating_add(delta);
            conn.execute(
                "UPDATE missions SET elapsed_active_ms = ?1, resumed_at = ?2, updated_at = ?2 WHERE id = ?3 AND status = 'running'",
                params![next_elapsed, now_str, mission_id],
            )?;
            Ok(next_elapsed.max(0) as u64)
        })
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
                "UPDATE missions SET usage_json = ?1, elapsed_active_ms = ?2, updated_at = ?3 WHERE id = ?4",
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

            report.recovered_subagents = tx.execute(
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
                 WHERE status = 'pending'
                   AND run_id IN (SELECT id FROM runs WHERE status = 'interrupted')",
                params![now_str],
            )?;

            report.dismissed_clarifications = tx.execute(
                "UPDATE clarifications
                 SET status = 'dismissed',
                     answer = 'Daemon restarted before input was received',
                     answered_at = ?1
                 WHERE status = 'pending'
                   AND run_id IN (SELECT id FROM runs WHERE status = 'interrupted')",
                params![now_str],
            )?;

            // Sweep orphaned missions in running / waiting_approval / waiting_input -> interrupted
            let orphaned: Vec<(String, String, i64, Option<String>, Option<String>)> = {
                let mut stmt = tx.prepare(
                    "SELECT id, status, elapsed_active_ms, resumed_at, swarm_id
                     FROM missions
                     WHERE status IN ('running', 'waiting_approval', 'waiting_input')",
                )?;
                let rows = stmt.query_map([], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                })?;
                let mut out = Vec::new();
                for r in rows {
                    out.push(r?);
                }
                out
            };

            let mut ids = Vec::with_capacity(orphaned.len());
            for (mid, prev_status, mut elapsed_ms, resumed_at_str, swarm_id) in orphaned {
                if prev_status == "running" {
                    if let Some(ref r_str) = resumed_at_str {
                        let delta = (now - parse_dt(r_str)).num_milliseconds().max(0);
                        elapsed_ms = elapsed_ms.saturating_add(delta);
                    }
                }
                let pause_reason = format!("Daemon restarted while mission was {prev_status}");
                tx.execute(
                    "UPDATE missions
                     SET status = 'interrupted',
                         elapsed_active_ms = ?1,
                         resumed_at = NULL,
                         pause_reason = ?2,
                         updated_at = ?3
                     WHERE id = ?4",
                    params![elapsed_ms, pause_reason, now_str, mid],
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

const MISSION_SELECT_COLS: &str =
    "id, title, goal, mode, status, source, source_ref, idempotency_key,
     owner_agent_id, coordinator_thread_id, swarm_id, working_directory, model,
     autonomy_tier, priority, budget_json, usage_json, elapsed_active_ms,
     resumed_at, pause_reason, budget_breach_json, summary, error, correlation_id,
     metadata_json, created_at, updated_at, started_at, finished_at";

const MISSION_SELECT_BY_ID: &str = "SELECT id, title, goal, mode, status, source, source_ref, idempotency_key,
     owner_agent_id, coordinator_thread_id, swarm_id, working_directory, model,
     autonomy_tier, priority, budget_json, usage_json, elapsed_active_ms,
     resumed_at, pause_reason, budget_breach_json, summary, error, correlation_id,
     metadata_json, created_at, updated_at, started_at, finished_at
     FROM missions WHERE id = ?1";

const MISSION_SELECT_ALL: &str = "SELECT id, title, goal, mode, status, source, source_ref, idempotency_key,
     owner_agent_id, coordinator_thread_id, swarm_id, working_directory, model,
     autonomy_tier, priority, budget_json, usage_json, elapsed_active_ms,
     resumed_at, pause_reason, budget_breach_json, summary, error, correlation_id,
     metadata_json, created_at, updated_at, started_at, finished_at
     FROM missions ORDER BY updated_at DESC LIMIT 500";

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

#[allow(dead_code)]
fn _keep_cols_const() -> &'static str {
    MISSION_SELECT_COLS
}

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
    if usage.elapsed_active_ms == 0 && elapsed_active_ms > 0 {
        usage.elapsed_active_ms = elapsed_active_ms as u64;
    }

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
