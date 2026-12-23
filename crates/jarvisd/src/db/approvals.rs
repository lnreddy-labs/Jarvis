use super::standing_rules::{category_from_db, category_to_str, risk_from_db, risk_to_str};
use super::*;
use rusqlite::{params, OptionalExtension, Row};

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
        let mission_id: Option<String> = {
            let conn = self.conn.lock().expect("db mutex poisoned");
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
                    serde_json::to_string(&tool_args)?,
                    reason,
                    risk_str,
                    category_str,
                    now.to_rfc3339(),
                ],
            )?;
            mid
        };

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
        let sql = format!("{APPROVAL_SELECT} WHERE a.id = ?1");
        let mut stmt = conn.prepare(&sql)?;
        let res = stmt
            .query_row(params![approval_id], row_to_approval)
            .optional()?;
        Ok(res)
    }

    pub fn list_approvals(&self, only_pending: bool) -> Result<Vec<ApprovalRecord>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let sql = if only_pending {
            format!("{APPROVAL_SELECT} WHERE a.status = 'pending' ORDER BY a.created_at DESC LIMIT 100")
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
    }

    pub fn list_approvals_for_mission(
        &self,
        mission_id: &str,
        only_pending: bool,
    ) -> Result<Vec<ApprovalRecord>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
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

    pub fn create_clarification(
        &self,
        mut record: ClarificationRecord,
    ) -> Result<ClarificationRecord> {
        let options_json = serde_json::to_string(&record.options)?;
        let conn = self.conn.lock().expect("db mutex poisoned");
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
    }

    pub fn get_clarification(&self, id: &str) -> Result<Option<ClarificationRecord>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let sql = format!("{CLARIFICATION_SELECT} WHERE c.id = ?1");
        let mut stmt = conn.prepare(&sql)?;
        let res = stmt
            .query_row(params![id], row_to_clarification)
            .optional()?;
        Ok(res)
    }

    pub fn list_clarifications(&self, pending_only: bool) -> Result<Vec<ClarificationRecord>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let sql = if pending_only {
            format!(
                "{CLARIFICATION_SELECT} WHERE c.status = 'pending' ORDER BY c.created_at DESC LIMIT 100"
            )
        } else {
            format!("{CLARIFICATION_SELECT} ORDER BY c.created_at DESC LIMIT 100")
        };
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], row_to_clarification)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn list_clarifications_for_mission(
        &self,
        mission_id: &str,
        pending_only: bool,
    ) -> Result<Vec<ClarificationRecord>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let sql = if pending_only {
            format!(
                "{CLARIFICATION_SELECT} WHERE r.mission_id = ?1 AND c.status = 'pending' ORDER BY c.created_at DESC"
            )
        } else {
            format!("{CLARIFICATION_SELECT} WHERE r.mission_id = ?1 ORDER BY c.created_at DESC")
        };
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![mission_id], row_to_clarification)?;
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

    pub fn list_approvals_for_run(&self, run_id: &str) -> Result<Vec<ApprovalRecord>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let sql = format!("{APPROVAL_SELECT} WHERE a.run_id = ?1 ORDER BY a.created_at ASC");
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![run_id], row_to_approval)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn list_clarifications_for_run(&self, run_id: &str) -> Result<Vec<ClarificationRecord>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let sql = format!("{CLARIFICATION_SELECT} WHERE c.run_id = ?1 ORDER BY c.created_at ASC");
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![run_id], row_to_clarification)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }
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
