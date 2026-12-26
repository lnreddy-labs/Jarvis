use super::*;
use rusqlite::{params, OptionalExtension, Row};

impl Database {
    pub fn create_standing_rule(
        &self,
        req: &CreateStandingRuleRequest,
    ) -> Result<StandingRuleRecord> {
        let tool_pattern = req.tool_pattern.trim();
        if tool_pattern.is_empty() {
            anyhow::bail!("standing rule `tool_pattern` cannot be empty");
        }
        let now = Utc::now();
        let id = Uuid::new_v4().to_string();
        let expires_at = req.expires_at.or_else(|| {
            req.ttl_hours
                .filter(|h| *h > 0)
                .map(|h| now + ChronoDuration::hours(h as i64))
        });
        let category_str = req
            .category
            .map(|c| serde_json::to_value(c).ok().and_then(|v| v.as_str().map(str::to_string)))
            .flatten();
        let max_risk_str = risk_to_str(req.max_risk);

        self.with_writer(|conn| {
            conn.execute(
                "INSERT INTO standing_rules (
                    id, agent_id, tool_pattern, category, resource_pattern, max_risk,
                    enabled, note, created_at, expires_at, match_count
                 )
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 0)",
                params![
                    id,
                    req.agent_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty()),
                    tool_pattern,
                    category_str,
                    req.resource_pattern
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty()),
                    max_risk_str,
                    if req.enabled { 1i64 } else { 0i64 },
                    req.note
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty()),
                    now.to_rfc3339(),
                    expires_at.map(|d| d.to_rfc3339()),
                ],
            )?;
            Ok(())
        })?;

        self.get_standing_rule(&id)?
            .ok_or_else(|| anyhow::anyhow!("created standing rule `{id}` disappeared"))
    }

    pub fn get_standing_rule(&self, id: &str) -> Result<Option<StandingRuleRecord>> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, agent_id, tool_pattern, category, resource_pattern, max_risk,
                        enabled, note, created_at, expires_at, last_matched_at, match_count
                 FROM standing_rules
                 WHERE id = ?1",
            )?;
            let res = stmt
                .query_row(params![id], row_to_standing_rule)
                .optional()?;
            Ok(res)
        })
    }

    pub fn list_standing_rules(
        &self,
        agent_id: Option<&str>,
        only_active: bool,
    ) -> Result<Vec<StandingRuleRecord>> {
        let now = Utc::now();
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, agent_id, tool_pattern, category, resource_pattern, max_risk,
                        enabled, note, created_at, expires_at, last_matched_at, match_count
                 FROM standing_rules
                 ORDER BY created_at DESC",
            )?;
            let rows = stmt.query_map([], row_to_standing_rule)?;
            let mut out = Vec::new();
            for r in rows {
                let rule = r?;
                if only_active {
                    if !rule.enabled {
                        continue;
                    }
                    if rule.expires_at.is_some_and(|exp| exp <= now) {
                        continue;
                    }
                }
                if let Some(target_agent) = agent_id.map(str::trim).filter(|s| !s.is_empty()) {
                    if let Some(ref rule_agent) = rule.agent_id {
                        if !rule_agent.eq_ignore_ascii_case(target_agent) {
                            continue;
                        }
                    }
                }
                out.push(rule);
            }
            Ok(out)
        })
    }

    pub fn update_standing_rule(
        &self,
        id: &str,
        req: &UpdateStandingRuleRequest,
    ) -> Result<Option<StandingRuleRecord>> {
        let Some(mut cur) = self.get_standing_rule(id)? else {
            return Ok(None);
        };
        if let Some(ref pat) = req.tool_pattern {
            let trimmed = pat.trim();
            if !trimmed.is_empty() {
                cur.tool_pattern = trimmed.to_string();
            }
        }
        if req.category.is_some() {
            cur.category = req.category;
        }
        if let Some(ref res_pat) = req.resource_pattern {
            let trimmed = res_pat.trim();
            cur.resource_pattern = (!trimmed.is_empty()).then(|| trimmed.to_string());
        }
        if let Some(risk) = req.max_risk {
            cur.max_risk = risk;
        }
        if let Some(en) = req.enabled {
            cur.enabled = en;
        }
        if let Some(ref note) = req.note {
            let trimmed = note.trim();
            cur.note = (!trimmed.is_empty()).then(|| trimmed.to_string());
        }
        if req.expires_at.is_some() {
            cur.expires_at = req.expires_at;
        }

        let category_str = cur
            .category
            .and_then(|c| serde_json::to_value(c).ok().and_then(|v| v.as_str().map(str::to_string)));
        self.with_writer(|conn| {
            conn.execute(
                "UPDATE standing_rules
                 SET tool_pattern = ?1,
                     category = ?2,
                     resource_pattern = ?3,
                     max_risk = ?4,
                     enabled = ?5,
                     note = ?6,
                     expires_at = ?7
                 WHERE id = ?8",
                params![
                    cur.tool_pattern,
                    category_str,
                    cur.resource_pattern,
                    risk_to_str(cur.max_risk),
                    if cur.enabled { 1i64 } else { 0i64 },
                    cur.note,
                    cur.expires_at.map(|d| d.to_rfc3339()),
                    id,
                ],
            )?;
            Ok(())
        })?;
        self.get_standing_rule(id)
    }

    pub fn delete_standing_rule(&self, id: &str) -> Result<bool> {
        self.with_writer(|conn| {
            let affected = conn.execute("DELETE FROM standing_rules WHERE id = ?1", params![id])?;
            Ok(affected > 0)
        })
    }

    pub fn record_standing_rule_match(&self, id: &str) -> Result<()> {
        let now_str = Utc::now().to_rfc3339();
        self.with_writer(|conn| {
            conn.execute(
                "UPDATE standing_rules
                 SET match_count = match_count + 1,
                     last_matched_at = ?1
                 WHERE id = ?2",
                params![now_str, id],
            )?;
            Ok(())
        })
    }
}

pub(crate) fn risk_to_str(risk: RiskLevel) -> &'static str {
    match risk {
        RiskLevel::Low => "low",
        RiskLevel::Medium => "medium",
        RiskLevel::High => "high",
        RiskLevel::Critical => "critical",
    }
}

pub(crate) fn risk_from_db(s: &str) -> RiskLevel {
    match s.trim().to_ascii_lowercase().as_str() {
        "low" => RiskLevel::Low,
        "high" => RiskLevel::High,
        "critical" => RiskLevel::Critical,
        _ => RiskLevel::Medium,
    }
}

pub(crate) fn category_from_db(s: &str) -> Option<ActionCategory> {
    serde_json::from_str::<ActionCategory>(&format!("\"{}\"", s.trim().to_ascii_lowercase())).ok()
}

pub(crate) fn category_to_str(c: ActionCategory) -> String {
    serde_json::to_value(c)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| "read".to_string())
}

fn row_to_standing_rule(row: &Row<'_>) -> rusqlite::Result<StandingRuleRecord> {
    let cat_str: Option<String> = row.get(3)?;
    let risk_str: String = row.get(5)?;
    let enabled_int: i64 = row.get(6)?;
    let expires_str: Option<String> = row.get(9)?;
    let matched_str: Option<String> = row.get(10)?;
    let match_count: i64 = row.get(11)?;
    Ok(StandingRuleRecord {
        id: row.get(0)?,
        agent_id: row.get(1)?,
        tool_pattern: row.get(2)?,
        category: cat_str.as_deref().and_then(category_from_db),
        resource_pattern: row.get(4)?,
        max_risk: risk_from_db(&risk_str),
        enabled: enabled_int != 0,
        note: row.get(7)?,
        created_at: parse_dt(&row.get::<_, String>(8)?),
        expires_at: expires_str.as_deref().map(parse_dt),
        last_matched_at: matched_str.as_deref().map(parse_dt),
        match_count: match_count.max(0) as u64,
    })
}
