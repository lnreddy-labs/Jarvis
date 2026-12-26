use super::*;
use rusqlite::{params, Connection, OptionalExtension};

impl Database {
    pub fn insert_usage_record(&self, input: &UsageRecordInput) -> Result<()> {
        let id = Uuid::new_v4().to_string();
        let now = Utc::now().to_rfc3339();
        self.with_writer(|conn| {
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
        })
    }

    pub fn update_thread_context_usage(
        &self,
        thread_id: &str,
        snapshot: &ContextUsageSnapshot,
    ) -> Result<()> {
        let json_str = serde_json::to_string(snapshot)?;
        self.with_writer(|conn| {
            conn.execute(
                "UPDATE threads SET context_usage_json = ?1 WHERE id = ?2",
                params![json_str, thread_id],
            )?;
            Ok(())
        })
    }

    pub fn get_thread_usage(&self, thread_id: &str) -> Result<ThreadUsageResponse> {
        self.with_reader(|conn| {
            let context: Option<ContextUsageSnapshot> = conn
                .query_row(
                    "SELECT context_usage_json FROM threads WHERE id = ?1",
                    params![thread_id],
                    |row| row.get::<_, Option<String>>(0),
                )
                .optional()?
                .flatten()
                .and_then(|s| serde_json::from_str(&s).ok());

            let summary = query_usage_summary(conn, "WHERE thread_id = ?1", params![thread_id])?;
            Ok(ThreadUsageResponse {
                thread_id: thread_id.to_string(),
                summary,
                context,
            })
        })
    }

    pub fn get_run_usage(&self, run_id: &str) -> Result<Option<UsageSummary>> {
        self.with_reader(|conn| {
            let summary = query_usage_summary(conn, "WHERE run_id = ?1", params![run_id])?;
            Ok((summary.calls > 0).then_some(summary))
        })
    }

    pub fn get_subagent_usage(
        &self,
        run_id: &str,
        subagent_id: &str,
    ) -> Result<Option<UsageSummary>> {
        self.with_reader(|conn| {
            let summary = query_usage_summary(
                conn,
                "WHERE run_id = ?1 AND subagent_id = ?2",
                params![run_id, subagent_id],
            )?;
            Ok((summary.calls > 0).then_some(summary))
        })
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
                    .unwrap_or_else(|| now_local.naive_local());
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

        self.with_reader(|conn| {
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

            let by_mission = query_mission_usage_breakdown(conn, since_str.as_deref())?;

            Ok(GlobalUsageResponse {
                range: normalized_range.to_string(),
                summary: total_acc.finish(),
                runs: distinct_runs.len() as u64,
                active_threads: distinct_threads.len() as u64,
                by_agent,
                by_day,
                top_threads,
                by_mission,
            })
        })
    }
}

fn query_mission_usage_breakdown(
    conn: &Connection,
    since_str: Option<&str>,
) -> Result<Vec<MissionUsageBreakdown>> {
    struct MissionAcc {
        title: String,
        mode: MissionMode,
        status: MissionStatus,
        owner_agent_id: String,
        elapsed_active_ms: u64,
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
        last_used_at: DateTime<Utc>,
    }

    let sql = if since_str.is_some() {
        "SELECT m.id, m.title, m.mode, m.status, m.owner_agent_id, m.elapsed_active_ms,
                u.run_id, u.input_tokens, u.output_tokens, u.cache_read_tokens, u.reasoning_tokens,
                u.premium_cost, u.nano_aiu, u.ai_credits_status, u.created_at
         FROM usage_records u
         INNER JOIN runs r ON r.id = u.run_id
         INNER JOIN missions m ON m.id = r.mission_id
         WHERE u.created_at >= ?1
         ORDER BY u.created_at ASC"
    } else {
        "SELECT m.id, m.title, m.mode, m.status, m.owner_agent_id, m.elapsed_active_ms,
                u.run_id, u.input_tokens, u.output_tokens, u.cache_read_tokens, u.reasoning_tokens,
                u.premium_cost, u.nano_aiu, u.ai_credits_status, u.created_at
         FROM usage_records u
         INNER JOIN runs r ON r.id = u.run_id
         INNER JOIN missions m ON m.id = r.mission_id
         ORDER BY u.created_at ASC"
    };

    let mut stmt = conn.prepare(sql)?;
    let mut rows = if let Some(s) = since_str {
        stmt.query(params![s])?
    } else {
        stmt.query([])?
    };

    let mut map: HashMap<String, MissionAcc> = HashMap::new();
    while let Some(row) = rows.next()? {
        let mission_id: String = row.get(0)?;
        let title: String = row.get(1)?;
        let mode = MissionMode::from_db(&row.get::<_, String>(2)?);
        let status = MissionStatus::from_db(&row.get::<_, String>(3)?);
        let owner_agent_id: String = row.get(4)?;
        let elapsed_active_ms = row.get::<_, i64>(5)?.max(0) as u64;
        let run_id: String = row.get(6)?;
        let input_tokens = row.get::<_, i64>(7)?.max(0) as u64;
        let output_tokens = row.get::<_, i64>(8)?.max(0) as u64;
        let cache_read_tokens = row.get::<_, i64>(9)?.max(0) as u64;
        let reasoning_tokens = row.get::<_, i64>(10)?.max(0) as u64;
        let premium_cost: Option<f64> = row.get(11)?;
        let nano_aiu: Option<f64> = row.get(12)?;
        let ai_credits_status: Option<String> = row.get(13)?;
        let created_at = parse_dt(&row.get::<_, String>(14)?);

        let acc = map.entry(mission_id).or_insert_with(|| MissionAcc {
            title,
            mode,
            status,
            owner_agent_id,
            elapsed_active_ms,
            runs: HashSet::new(),
            calls: 0,
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: 0,
            reasoning_tokens: 0,
            premium_sum: 0.0,
            has_premium: false,
            ai_credits_sum: 0.0,
            has_ai_credits: false,
            last_used_at: created_at,
        });
        acc.runs.insert(run_id);
        acc.calls = acc.calls.saturating_add(1);
        acc.input_tokens = acc.input_tokens.saturating_add(input_tokens);
        acc.output_tokens = acc.output_tokens.saturating_add(output_tokens);
        acc.cache_read_tokens = acc.cache_read_tokens.saturating_add(cache_read_tokens);
        acc.reasoning_tokens = acc.reasoning_tokens.saturating_add(reasoning_tokens);
        if let Some(p) = premium_cost.filter(|v| v.is_finite() && *v >= 0.0) {
            acc.premium_sum += p;
            acc.has_premium = true;
        }
        if !matches!(ai_credits_status.as_deref(), Some("unavailable")) {
            if let Some(n) = nano_aiu.filter(|v| v.is_finite() && *v >= 0.0) {
                acc.ai_credits_sum += n / NANO_AIU_PER_CREDIT;
                acc.has_ai_credits = true;
            }
        }
        if created_at > acc.last_used_at {
            acc.last_used_at = created_at;
        }
    }
    drop(rows);
    drop(stmt);

    let mut out = Vec::with_capacity(map.len());
    for (mission_id, a) in map {
        let tool_calls: i64 = conn
            .query_row(
                "SELECT COALESCE(MAX(step_tools), 0) FROM (
                    SELECT COALESCE(SUM(tool_calls_count), 0) AS step_tools FROM mission_steps WHERE mission_id = ?1
                    UNION ALL
                    SELECT COALESCE(SUM(steps_taken), 0) AS step_tools FROM runs WHERE mission_id = ?1
                )",
                params![mission_id],
                |r| r.get(0),
            )
            .unwrap_or(0);
        let event_paused_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM mission_events
                 WHERE mission_id = ?1
                   AND (kind IN ('budget_paused', 'mission_budget_paused') OR to_status = 'paused_budget')",
                params![mission_id],
                |r| r.get(0),
            )
            .unwrap_or(0);
        let budget_paused_count = if a.status == MissionStatus::PausedBudget {
            event_paused_count.max(1)
        } else {
            event_paused_count.max(0)
        } as u32;
        out.push(MissionUsageBreakdown {
            mission_id,
            title: a.title,
            mode: a.mode,
            status: a.status,
            owner_agent_id: a.owner_agent_id,
            runs: a.runs.len() as u64,
            calls: a.calls,
            input_tokens: a.input_tokens,
            output_tokens: a.output_tokens,
            cache_read_tokens: a.cache_read_tokens,
            reasoning_tokens: a.reasoning_tokens,
            total_tokens: a.input_tokens.saturating_add(a.output_tokens),
            tool_calls: tool_calls.max(0) as u32,
            elapsed_active_ms: a.elapsed_active_ms,
            premium_requests: a.has_premium.then_some(a.premium_sum),
            ai_credits: a.has_ai_credits.then_some(a.ai_credits_sum),
            budget_paused_count,
            last_used_at: a.last_used_at,
        });
    }
    out.sort_by(|a, b| {
        b.total_tokens
            .cmp(&a.total_tokens)
            .then_with(|| b.last_used_at.cmp(&a.last_used_at))
    });
    Ok(out)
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

pub(super) fn attach_run_usage(conn: &Connection, runs: &mut [RunRecord]) -> Result<()> {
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

pub(super) fn attach_subagent_usage(conn: &Connection, subagents: &mut [SubagentRunRecord]) -> Result<()> {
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
