use super::standing_rules::{category_from_db, category_to_str, risk_from_db, risk_to_str};
use super::*;
use rusqlite::{params, OptionalExtension, Row};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalRelayTokenRecord {
    pub token_hash: String,
    pub approval_id: String,
    pub action: String,
    pub channel: String,
    pub expires_at: DateTime<Utc>,
    pub consumed_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default)]
pub struct ApprovalMetricsSummary {
    pub approved: usize,
    pub decided: usize,
}

const APPROVAL_SELECT: &str =
    "SELECT a.id, a.run_id, a.thread_id, r.mission_id, a.agent_id, a.tool_name, a.tool_args_json,
            a.reason, a.status, a.risk, a.category, a.decision_note, a.created_at, a.decided_at
     FROM approvals a
     LEFT JOIN runs r ON r.id = a.run_id";

const CLARIFICATION_SELECT: &str =
    "SELECT c.id, c.run_id, c.thread_id, r.mission_id, c.parent_thread_id, c.parent_run_id,
            c.correlation_id, c.agent_id, c.agent_name, c.question, c.context, c.options_json,
            c.remember_key, c.status, c.answer, c.remembered, c.created_at, c.answered_at
     FROM clarifications c
     LEFT JOIN runs r ON r.id = c.run_id";

impl Database {
    #[cfg(test)]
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
        self.create_approval_full(
            id, run_id, thread_id, agent_id, tool_name, tool_args, reason, None, None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_approval_full(
        &self,
        id: &str,
        run_id: &str,
        thread_id: &str,
        agent_id: &str,
        tool_name: &str,
        tool_args: Value,
        reason: &str,
        risk: Option<RiskLevel>,
        category: Option<ActionCategory>,
    ) -> Result<ApprovalRecord> {
        let now = Utc::now();
        let risk_str = risk.map(risk_to_str);
        let category_str = category.map(category_to_str);
        let tool_args_json = serde_json::to_string(&tool_args)?;
        let mission_id: Option<String> = self.with_writer(|conn| {
            let mid: Option<String> = conn
                .query_row(
                    "SELECT mission_id FROM runs WHERE id = ?1",
                    params![run_id],
                    |row| row.get(0),
                )
                .optional()?
                .flatten();
            conn.execute(
                "INSERT INTO approvals (id, run_id, thread_id, agent_id, tool_name, tool_args_json, reason, status, risk, category, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending', ?8, ?9, ?10)",
                params![
                    id,
                    run_id,
                    thread_id,
                    agent_id,
                    tool_name,
                    tool_args_json,
                    reason,
                    risk_str,
                    category_str,
                    now.to_rfc3339(),
                ],
            )?;
            Ok(mid)
        })?;

        Ok(ApprovalRecord {
            id: id.to_string(),
            run_id: run_id.to_string(),
            thread_id: thread_id.to_string(),
            mission_id,
            agent_id: agent_id.to_string(),
            tool_name: tool_name.to_string(),
            tool_args,
            reason: reason.to_string(),
            status: ApprovalStatus::Pending,
            risk,
            category,
            decision_note: None,
            created_at: now,
            decided_at: None,
        })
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
        let updated = self.with_writer(|conn| {
            let updated = conn.execute(
                "UPDATE approvals
                 SET status = ?1, decision_note = ?2, decided_at = ?3
                 WHERE id = ?4 AND status = 'pending'",
                params![status.as_str(), note, now.to_rfc3339(), approval_id],
            )?;
            Ok(updated)
        })?;
        if updated == 0 {
            return Ok(None);
        }
        self.get_approval(approval_id)
    }

    pub fn get_approval(&self, approval_id: &str) -> Result<Option<ApprovalRecord>> {
        self.with_reader(|conn| {
            let sql = format!("{APPROVAL_SELECT} WHERE a.id = ?1");
            let mut stmt = conn.prepare(&sql)?;
            let res = stmt
                .query_row(params![approval_id], row_to_approval)
                .optional()?;
            Ok(res)
        })
    }

    pub fn list_approvals(&self, only_pending: bool) -> Result<Vec<ApprovalRecord>> {
        self.with_reader(|conn| {
            let sql = if only_pending {
                format!(
                    "{APPROVAL_SELECT} WHERE a.status = 'pending' ORDER BY a.created_at DESC LIMIT 100"
                )
            } else {
                format!("{APPROVAL_SELECT} ORDER BY a.created_at DESC LIMIT 100")
            };
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([], row_to_approval)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })
    }

    pub fn list_approvals_for_mission(
        &self,
        mission_id: &str,
        only_pending: bool,
    ) -> Result<Vec<ApprovalRecord>> {
        self.with_reader(|conn| {
            let sql = if only_pending {
                format!(
                    "{APPROVAL_SELECT} WHERE r.mission_id = ?1 AND a.status = 'pending' ORDER BY a.created_at DESC"
                )
            } else {
                format!("{APPROVAL_SELECT} WHERE r.mission_id = ?1 ORDER BY a.created_at DESC")
            };
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params![mission_id], row_to_approval)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })
    }

    pub fn count_pending_approvals(&self) -> Result<usize> {
        self.with_reader(|conn| {
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM approvals WHERE status = 'pending'",
                [],
                |row| row.get(0),
            )?;
            Ok(count.max(0) as usize)
        })
    }

    /// Aggregates approval status counts across ALL rows in `approvals` without pagination limits.
    pub fn get_approval_metrics_summary(&self) -> Result<ApprovalMetricsSummary> {
        self.with_reader(|conn| {
            conn.query_row(
                "SELECT
                    COALESCE(SUM(CASE WHEN status = 'approved' THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN status = 'rejected' THEN 1 ELSE 0 END), 0)
                 FROM approvals",
                [],
                |row| {
                    let approved = row.get::<_, i64>(0)?.max(0) as usize;
                    let rejected = row.get::<_, i64>(1)?.max(0) as usize;
                    Ok(ApprovalMetricsSummary {
                        approved,
                        decided: approved.saturating_add(rejected),
                    })
                },
            )
            .map_err(Into::into)
        })
    }

    pub fn create_clarification(
        &self,
        mut record: ClarificationRecord,
    ) -> Result<ClarificationRecord> {
        let options_json = serde_json::to_string(&record.options)?;
        self.with_writer(|conn| {
            if record.mission_id.is_none() {
                record.mission_id = conn
                    .query_row(
                        "SELECT mission_id FROM runs WHERE id = ?1",
                        params![record.run_id],
                        |row| row.get(0),
                    )
                    .optional()?
                    .flatten();
            }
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
        })
    }

    pub fn get_clarification(&self, id: &str) -> Result<Option<ClarificationRecord>> {
        self.with_reader(|conn| {
            let sql = format!("{CLARIFICATION_SELECT} WHERE c.id = ?1");
            let mut stmt = conn.prepare(&sql)?;
            let mut res = stmt
                .query_row(params![id], row_to_clarification)
                .optional()?;
            if let Some(ref mut rec) = res {
                if rec.mission_id.is_none() {
                    rec.mission_id = query_clarification_meta_mission(conn, &rec.id)?;
                }
            }
            Ok(res)
        })
    }

    pub fn list_clarifications(&self, pending_only: bool) -> Result<Vec<ClarificationRecord>> {
        self.with_reader(|conn| {
            let sql = if pending_only {
                format!(
                    "{CLARIFICATION_SELECT} WHERE c.status = 'pending' ORDER BY c.created_at DESC LIMIT 100"
                )
            } else {
                format!("{CLARIFICATION_SELECT} ORDER BY c.created_at DESC LIMIT 100")
            };
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([], row_to_clarification)?;
            let meta_missions = query_clarification_meta_missions(conn)?;
            let mut out = Vec::new();
            for r in rows {
                let mut rec = r?;
                if rec.mission_id.is_none() {
                    if let Some(mid) = meta_missions.get(&rec.id) {
                        rec.mission_id = Some(mid.clone());
                    }
                }
                out.push(rec);
            }
            Ok(out)
        })
    }

    pub fn list_clarifications_for_mission(
        &self,
        mission_id: &str,
        pending_only: bool,
    ) -> Result<Vec<ClarificationRecord>> {
        self.with_reader(|conn| {
            let has_meta = clarification_meta_table_exists(conn)?;
            let sql = match (has_meta, pending_only) {
                (true, true) => format!(
                    "{CLARIFICATION_SELECT}
                     LEFT JOIN clarification_meta cm ON cm.clarification_id = c.id
                     WHERE COALESCE(r.mission_id, cm.mission_id) = ?1 AND c.status = 'pending'
                     ORDER BY c.created_at DESC"
                ),
                (true, false) => format!(
                    "{CLARIFICATION_SELECT}
                     LEFT JOIN clarification_meta cm ON cm.clarification_id = c.id
                     WHERE COALESCE(r.mission_id, cm.mission_id) = ?1
                     ORDER BY c.created_at DESC"
                ),
                (false, true) => format!(
                    "{CLARIFICATION_SELECT}
                     WHERE r.mission_id = ?1 AND c.status = 'pending'
                     ORDER BY c.created_at DESC"
                ),
                (false, false) => format!(
                    "{CLARIFICATION_SELECT}
                     WHERE r.mission_id = ?1
                     ORDER BY c.created_at DESC"
                ),
            };
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params![mission_id], row_to_clarification)?;
            let mut out = Vec::new();
            for r in rows {
                let mut rec = r?;
                if rec.mission_id.is_none() {
                    rec.mission_id = Some(mission_id.to_string());
                }
                out.push(rec);
            }
            Ok(out)
        })
    }

    pub fn set_clarification_meta(
        &self,
        clarification_id: &str,
        recommended_index: Option<usize>,
        mission_id: Option<&str>,
    ) -> Result<()> {
        let rec_idx_i64 = recommended_index.map(|i| i as i64);
        let clean_mid = mission_id.map(str::trim).filter(|s| !s.is_empty());
        self.with_writer(|conn| {
            ensure_clarification_meta_table(conn)?;
            conn.execute(
                "INSERT INTO clarification_meta (clarification_id, recommended_index, mission_id)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(clarification_id) DO UPDATE SET
                    recommended_index = COALESCE(excluded.recommended_index, clarification_meta.recommended_index),
                    mission_id = COALESCE(excluded.mission_id, clarification_meta.mission_id)",
                params![clarification_id, rec_idx_i64, clean_mid],
            )?;
            Ok(())
        })
    }

    pub fn get_clarification_recommended_index(
        &self,
        clarification_id: &str,
    ) -> Result<Option<usize>> {
        self.with_reader(|conn| {
            if !clarification_meta_table_exists(conn)? {
                return Ok(None);
            }
            let val: Option<Option<i64>> = conn
                .query_row(
                    "SELECT recommended_index FROM clarification_meta WHERE clarification_id = ?1",
                    params![clarification_id],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(val.flatten().and_then(|v| usize::try_from(v).ok()))
        })
    }

    pub fn list_clarification_recommended_indices(&self) -> Result<HashMap<String, usize>> {
        self.with_reader(|conn| {
            if !clarification_meta_table_exists(conn)? {
                return Ok(HashMap::new());
            }
            let mut stmt = conn.prepare(
                "SELECT clarification_id, recommended_index
                 FROM clarification_meta
                 WHERE recommended_index IS NOT NULL",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })?;
            let mut out = HashMap::new();
            for r in rows {
                let (id, idx) = r?;
                if let Ok(u) = usize::try_from(idx) {
                    out.insert(id, u);
                }
            }
            Ok(out)
        })
    }

    pub fn find_clarifications_by_prefix(
        &self,
        id_prefix: &str,
        pending_only: bool,
    ) -> Result<Vec<ClarificationRecord>> {
        let trimmed = id_prefix.trim();
        if trimmed.is_empty() {
            return Ok(Vec::new());
        }
        let lower = trimmed.to_ascii_lowercase();
        let all = self.list_clarifications(pending_only)?;
        if let Some(exact) = all
            .iter()
            .find(|c| c.id.eq_ignore_ascii_case(&lower))
            .cloned()
        {
            return Ok(vec![exact]);
        }
        Ok(all
            .into_iter()
            .filter(|c| c.id.to_ascii_lowercase().starts_with(&lower))
            .collect())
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
        let updated = self.with_writer(|conn| {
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
            Ok(updated)
        })?;
        if updated == 0 {
            return Ok(None);
        }
        self.get_clarification(id)
    }

    pub fn list_approvals_for_run(&self, run_id: &str) -> Result<Vec<ApprovalRecord>> {
        self.with_reader(|conn| {
            let sql = format!("{APPROVAL_SELECT} WHERE a.run_id = ?1 ORDER BY a.created_at ASC");
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params![run_id], row_to_approval)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })
    }

    pub fn list_clarifications_for_run(&self, run_id: &str) -> Result<Vec<ClarificationRecord>> {
        self.with_reader(|conn| {
            let sql =
                format!("{CLARIFICATION_SELECT} WHERE c.run_id = ?1 ORDER BY c.created_at ASC");
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params![run_id], row_to_clarification)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })
    }

    /// Expires all pending approvals and dismisses all pending clarifications for `run_id`
    /// when the run finishes in a failed or canceled terminal state, preventing stale DB gates
    /// from resurrecting dead runs via durable restart wakeup.
    pub fn expire_pending_gates_for_run(
        &self,
        run_id: &str,
        reason: &str,
    ) -> Result<(usize, usize)> {
        let now = Utc::now().to_rfc3339();
        self.with_writer(|conn| {
            let expired_approvals = conn.execute(
                "UPDATE approvals
                 SET status = 'expired', decision_note = ?1, decided_at = ?2
                 WHERE run_id = ?3 AND status = 'pending'",
                params![reason, now, run_id],
            )?;
            let dismissed_clarifications = conn.execute(
                "UPDATE clarifications
                 SET status = 'dismissed', answered_at = ?1
                 WHERE run_id = ?2 AND status = 'pending'",
                params![now, run_id],
            )?;
            Ok((expired_approvals, dismissed_clarifications))
        })
    }

    // -----------------------------------------------------------------------
    // Phase 3B: Single-use Approval Relay Tokens
    // -----------------------------------------------------------------------

    pub fn insert_relay_token(
        &self,
        token_hash: &str,
        approval_id: &str,
        action: &str,
        channel: &str,
        expires_at: DateTime<Utc>,
    ) -> Result<ApprovalRelayTokenRecord> {
        let now = Utc::now();
        self.with_writer(|conn| {
            conn.execute(
                "INSERT INTO approval_relay_tokens (token_hash, approval_id, action, channel, expires_at, consumed_at, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6)",
                params![
                    token_hash,
                    approval_id,
                    action,
                    channel,
                    expires_at.to_rfc3339(),
                    now.to_rfc3339(),
                ],
            )?;
            Ok(())
        })?;
        Ok(ApprovalRelayTokenRecord {
            token_hash: token_hash.to_string(),
            approval_id: approval_id.to_string(),
            action: action.to_string(),
            channel: channel.to_string(),
            expires_at,
            consumed_at: None,
            created_at: now,
        })
    }

    pub fn get_relay_token(&self, token_hash: &str) -> Result<Option<ApprovalRelayTokenRecord>> {
        self.with_reader(|conn| {
            let row = conn
                .query_row(
                    "SELECT token_hash, approval_id, action, channel, expires_at, consumed_at, created_at
                     FROM approval_relay_tokens
                     WHERE token_hash = ?1",
                    params![token_hash],
                    row_to_relay_token,
                )
                .optional()?;
            Ok(row)
        })
    }

    /// Atomically marks an unconsumed, non-expired relay token as consumed.
    /// Returns `Ok(Some(record))` on the single winning consumption, or `Ok(None)` if the token
    /// does not exist, was already consumed, or has expired.
    pub fn consume_relay_token(&self, token_hash: &str) -> Result<Option<ApprovalRelayTokenRecord>> {
        let now = Utc::now();
        self.with_writer(|conn| {
            let existing = conn
                .query_row(
                    "SELECT token_hash, approval_id, action, channel, expires_at, consumed_at, created_at
                     FROM approval_relay_tokens
                     WHERE token_hash = ?1",
                    params![token_hash],
                    row_to_relay_token,
                )
                .optional()?;

            let Some(mut rec) = existing else {
                return Ok(None);
            };
            if rec.consumed_at.is_some() || rec.expires_at <= now {
                return Ok(None);
            }

            let updated = conn.execute(
                "UPDATE approval_relay_tokens
                 SET consumed_at = ?1
                 WHERE token_hash = ?2 AND consumed_at IS NULL",
                params![now.to_rfc3339(), token_hash],
            )?;
            if updated == 0 {
                return Ok(None);
            }

            rec.consumed_at = Some(now);
            Ok(Some(rec))
        })
    }

    /// Marks any remaining unconsumed relay tokens for `approval_id` as consumed once the
    /// approval has been decided so sibling Approve/Reject links cannot be replayed.
    pub fn revoke_relay_tokens_for_approval(&self, approval_id: &str) -> Result<usize> {
        let now = Utc::now();
        self.with_writer(|conn| {
            let updated = conn.execute(
                "UPDATE approval_relay_tokens
                 SET consumed_at = ?1
                 WHERE approval_id = ?2 AND consumed_at IS NULL",
                params![now.to_rfc3339(), approval_id],
            )?;
            Ok(updated)
        })
    }
}

fn row_to_relay_token(row: &Row<'_>) -> rusqlite::Result<ApprovalRelayTokenRecord> {
    let consumed_str: Option<String> = row.get(5)?;
    Ok(ApprovalRelayTokenRecord {
        token_hash: row.get(0)?,
        approval_id: row.get(1)?,
        action: row.get(2)?,
        channel: row.get(3)?,
        expires_at: parse_dt(&row.get::<_, String>(4)?),
        consumed_at: consumed_str.map(|s| parse_dt(&s)),
        created_at: parse_dt(&row.get::<_, String>(6)?),
    })
}

fn row_to_approval(row: &Row<'_>) -> rusqlite::Result<ApprovalRecord> {
    let args_str: String = row.get(6)?;
    let risk_str: Option<String> = row.get(9)?;
    let cat_str: Option<String> = row.get(10)?;
    let decided_str: Option<String> = row.get(13)?;
    Ok(ApprovalRecord {
        id: row.get(0)?,
        run_id: row.get(1)?,
        thread_id: row.get(2)?,
        mission_id: row.get(3)?,
        agent_id: row.get(4)?,
        tool_name: row.get(5)?,
        tool_args: serde_json::from_str(&args_str).unwrap_or(Value::Null),
        reason: row.get(7)?,
        status: ApprovalStatus::from_db(&row.get::<_, String>(8)?),
        risk: risk_str.as_deref().map(risk_from_db),
        category: cat_str.as_deref().and_then(category_from_db),
        decision_note: row.get(11)?,
        created_at: parse_dt(&row.get::<_, String>(12)?),
        decided_at: decided_str.map(|s| parse_dt(&s)),
    })
}

fn row_to_clarification(row: &Row<'_>) -> rusqlite::Result<ClarificationRecord> {
    let options_json: String = row.get(11)?;
    let options: Vec<String> = serde_json::from_str(&options_json).unwrap_or_default();
    let remembered_int: i64 = row.get(15)?;
    let answered_str: Option<String> = row.get(17)?;
    Ok(ClarificationRecord {
        id: row.get(0)?,
        run_id: row.get(1)?,
        thread_id: row.get(2)?,
        mission_id: row.get(3)?,
        parent_thread_id: row.get(4)?,
        parent_run_id: row.get(5)?,
        correlation_id: row.get(6)?,
        agent_id: row.get(7)?,
        agent_name: row.get(8)?,
        question: row.get(9)?,
        context: row.get(10)?,
        options,
        remember_key: row.get(12)?,
        status: row.get(13)?,
        answer: row.get(14)?,
        remembered: remembered_int != 0,
        created_at: parse_dt(&row.get::<_, String>(16)?),
        answered_at: answered_str.map(|s| parse_dt(&s)),
    })
}

fn ensure_clarification_meta_table(conn: &rusqlite::Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS clarification_meta (
            clarification_id TEXT PRIMARY KEY,
            recommended_index INTEGER,
            mission_id TEXT,
            FOREIGN KEY (clarification_id) REFERENCES clarifications(id) ON DELETE CASCADE
        );",
    )?;
    Ok(())
}

fn clarification_meta_table_exists(conn: &rusqlite::Connection) -> Result<bool> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(1) FROM sqlite_master WHERE type = 'table' AND name = 'clarification_meta'",
        [],
        |row| row.get(0),
    )?;
    Ok(count > 0)
}

fn query_clarification_meta_mission(
    conn: &rusqlite::Connection,
    clarification_id: &str,
) -> Result<Option<String>> {
    if !clarification_meta_table_exists(conn)? {
        return Ok(None);
    }
    let val: Option<Option<String>> = conn
        .query_row(
            "SELECT mission_id FROM clarification_meta WHERE clarification_id = ?1",
            params![clarification_id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(val.flatten())
}

fn query_clarification_meta_missions(
    conn: &rusqlite::Connection,
) -> Result<HashMap<String, String>> {
    if !clarification_meta_table_exists(conn)? {
        return Ok(HashMap::new());
    }
    let mut stmt = conn.prepare(
        "SELECT clarification_id, mission_id
         FROM clarification_meta
         WHERE mission_id IS NOT NULL",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    let mut out = HashMap::new();
    for r in rows {
        let (id, mid) = r?;
        out.insert(id, mid);
    }
    Ok(out)
}
