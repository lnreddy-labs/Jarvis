use super::*;
use rusqlite::{params, OptionalExtension, Row};

impl Database {
    // -----------------------------------------------------------------------
    // Native Tasks & Smart Reminders
    // -----------------------------------------------------------------------

    pub fn create_task(&self, item: &CreateTaskItem) -> Result<TaskRecord> {
        let title = item.title.trim();
        if title.is_empty() {
            anyhow::bail!("task title cannot be empty");
        }
        let now = Utc::now();
        let priority = normalize_task_priority(item.priority.as_deref());
        let due_at = match item.due_at.as_deref().map(str::trim) {
            Some(s) if !s.is_empty() => Some(parse_task_timestamp(s)?),
            _ => None,
        };
        let remind_at = match item.remind_at.as_deref().map(str::trim) {
            Some(s) if !s.is_empty() => Some(parse_task_timestamp(s)?),
            _ => None,
        };
        let project = item
            .project
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let tags = normalize_task_tags(&item.tags);
        let notify_teams = item.notify_teams.unwrap_or(true);
        let source_thread_id = item
            .source_thread_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let mission_id = item
            .mission_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let record = TaskRecord {
            id: Uuid::new_v4().to_string(),
            title: title.to_string(),
            notes: item.notes.trim().to_string(),
            status: "todo".to_string(),
            priority,
            due_at,
            remind_at,
            reminded_at: None,
            project,
            tags,
            notify_teams,
            source_thread_id,
            mission_id,
            created_at: now,
            updated_at: now,
            completed_at: None,
        };

        let tags_json = serde_json::to_string(&record.tags)?;
        self.with_writer(|conn| {
            conn.execute(
                "INSERT INTO tasks (
                    id, title, notes, status, priority, due_at, remind_at, reminded_at,
                    project, tags_json, notify_teams, source_thread_id, mission_id, created_at, updated_at, completed_at
                 )
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
                params![
                    record.id,
                    record.title,
                    record.notes,
                    record.status,
                    record.priority,
                    record.due_at.map(|d| d.to_rfc3339()),
                    record.remind_at.map(|d| d.to_rfc3339()),
                    record.reminded_at.map(|d| d.to_rfc3339()),
                    record.project,
                    tags_json,
                    if record.notify_teams { 1 } else { 0 },
                    record.source_thread_id,
                    record.mission_id,
                    record.created_at.to_rfc3339(),
                    record.updated_at.to_rfc3339(),
                    record.completed_at.map(|d| d.to_rfc3339()),
                ],
            )?;
            Ok(record)
        })
    }

    pub fn get_task(&self, id: &str) -> Result<Option<TaskRecord>> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, title, notes, status, priority, due_at, remind_at, reminded_at,
                        project, tags_json, notify_teams, source_thread_id,
                        created_at, updated_at, completed_at, mission_id
                 FROM tasks
                 WHERE id = ?1",
            )?;
            let res = stmt.query_row(params![id], row_to_task).optional()?;
            Ok(res)
        })
    }

    fn load_all_tasks(&self) -> Result<Vec<TaskRecord>> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, title, notes, status, priority, due_at, remind_at, reminded_at,
                        project, tags_json, notify_teams, source_thread_id,
                        created_at, updated_at, completed_at, mission_id
                 FROM tasks",
            )?;
            let rows = stmt.query_map([], row_to_task)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })
    }

    pub fn list_tasks_for_mission(&self, mission_id: &str) -> Result<Vec<TaskRecord>> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, title, notes, status, priority, due_at, remind_at, reminded_at,
                        project, tags_json, notify_teams, source_thread_id,
                        created_at, updated_at, completed_at, mission_id
                 FROM tasks
                 WHERE mission_id = ?1
                 ORDER BY created_at DESC",
            )?;
            let rows = stmt.query_map(params![mission_id], row_to_task)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })
    }

    pub fn find_task_by_id_or_title(&self, id_or_query: &str) -> Result<Option<TaskRecord>> {
        let needle = id_or_query.trim();
        if needle.is_empty() {
            return Ok(None);
        }
        if let Some(exact) = self.get_task(needle)? {
            return Ok(Some(exact));
        }

        let all = self.load_all_tasks()?;
        let lower = needle.to_ascii_lowercase();

        // Case-insensitive exact title match (prefer open tasks first)
        if let Some(found) = all
            .iter()
            .find(|t| is_open_task_status(&t.status) && t.title.to_ascii_lowercase() == lower)
        {
            return Ok(Some(found.clone()));
        }
        if let Some(found) = all
            .iter()
            .find(|t| t.title.to_ascii_lowercase() == lower)
        {
            return Ok(Some(found.clone()));
        }

        // Unique open substring match
        let open_matches: Vec<&TaskRecord> = all
            .iter()
            .filter(|t| {
                is_open_task_status(&t.status) && t.title.to_ascii_lowercase().contains(&lower)
            })
            .collect();
        if open_matches.len() == 1 {
            return Ok(Some(open_matches[0].clone()));
        }

        // Fallback: unique substring match across all tasks (e.g. reopening a done task)
        if open_matches.is_empty() {
            let all_matches: Vec<&TaskRecord> = all
                .iter()
                .filter(|t| t.title.to_ascii_lowercase().contains(&lower))
                .collect();
            if all_matches.len() == 1 {
                return Ok(Some(all_matches[0].clone()));
            }
        }

        Ok(None)
    }

    pub fn list_tasks(&self, filter: &TaskQueryFilter) -> Result<(Vec<TaskRecord>, TaskListSummary)> {
        let all = self.load_all_tasks()?;
        let now = Utc::now();
        let today_local = Local::now().date_naive();

        let mut summary = TaskListSummary::default();
        for task in &all {
            if task.status == "done" {
                summary.completed += 1;
            } else if is_open_task_status(&task.status) {
                summary.open += 1;
                match task.due_at {
                    None => summary.no_due_date += 1,
                    Some(due) => {
                        if due < now {
                            summary.overdue += 1;
                        }
                        if due.with_timezone(&Local).date_naive() == today_local {
                            summary.due_today += 1;
                        }
                    }
                }
            }
        }

        let status_filter = filter
            .status
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("open")
            .to_ascii_lowercase();
        let priority_filter = filter
            .priority
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|p| normalize_task_priority(Some(p)));
        let project_filter = filter
            .project
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase());
        let tag_filter = filter
            .tag
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase());
        let search_filter = filter
            .search
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase());

        let mut filtered: Vec<TaskRecord> = all
            .into_iter()
            .filter(|task| {
                let status_ok = match status_filter.as_str() {
                    "all" => true,
                    "open" => is_open_task_status(&task.status),
                    exact => {
                        let norm = normalize_task_status(Some(exact));
                        task.status == norm
                    }
                };
                if !status_ok {
                    return false;
                }
                if filter.overdue_only
                    && !(is_open_task_status(&task.status)
                        && task.due_at.is_some_and(|due| due < now))
                {
                    return false;
                }
                if filter.no_due_date && task.due_at.is_some() {
                    return false;
                }
                if let Some(before) = filter.due_before {
                    if !task.due_at.is_some_and(|due| due <= before) {
                        return false;
                    }
                }
                if let Some(after) = filter.due_after {
                    if !task.due_at.is_some_and(|due| due >= after) {
                        return false;
                    }
                }
                if let Some(ref prio) = priority_filter {
                    if &task.priority != prio {
                        return false;
                    }
                }
                if let Some(ref proj) = project_filter {
                    if !task
                        .project
                        .as_deref()
                        .is_some_and(|p| p.to_ascii_lowercase() == *proj)
                    {
                        return false;
                    }
                }
                if let Some(ref tag) = tag_filter {
                    if !task.tags.iter().any(|t| t.to_ascii_lowercase() == *tag) {
                        return false;
                    }
                }
                if let Some(ref q) = search_filter {
                    let hit = task.title.to_ascii_lowercase().contains(q)
                        || task.notes.to_ascii_lowercase().contains(q)
                        || task
                            .project
                            .as_deref()
                            .is_some_and(|p| p.to_ascii_lowercase().contains(q))
                        || task
                            .tags
                            .iter()
                            .any(|t| t.to_ascii_lowercase().contains(q));
                    if !hit {
                        return false;
                    }
                }
                true
            })
            .collect();

        filtered.sort_by(|a, b| {
            let due_cmp = match (a.due_at, b.due_at) {
                (Some(da), Some(db)) => da.cmp(&db),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => std::cmp::Ordering::Equal,
            };
            if due_cmp != std::cmp::Ordering::Equal {
                return due_cmp;
            }
            let prio_cmp = task_priority_rank(&a.priority).cmp(&task_priority_rank(&b.priority));
            if prio_cmp != std::cmp::Ordering::Equal {
                return prio_cmp;
            }
            b.created_at.cmp(&a.created_at)
        });

        if let Some(limit) = filter.limit {
            filtered.truncate(limit);
        }

        Ok((filtered, summary))
    }

    pub fn update_task(&self, id: &str, patch: &UpdateTaskRequest) -> Result<Option<TaskRecord>> {
        let Some(mut current) = self.get_task(id)? else {
            return Ok(None);
        };
        let now = Utc::now();

        if let Some(title) = patch.title.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            current.title = title.to_string();
        }
        if let Some(notes) = patch.notes.as_deref() {
            current.notes = notes.trim().to_string();
        }
        if let Some(priority) = patch.priority.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            current.priority = normalize_task_priority(Some(priority));
        }
        if let Some(project) = patch.project.as_deref() {
            let trimmed = project.trim();
            current.project = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            };
        }
        if let Some(tags) = patch.tags.as_ref() {
            current.tags = normalize_task_tags(tags);
        }
        if let Some(notify_teams) = patch.notify_teams {
            current.notify_teams = notify_teams;
        }
        if let Some(mid_raw) = patch.mission_id.as_deref() {
            let trimmed = mid_raw.trim();
            current.mission_id = (!trimmed.is_empty()).then(|| trimmed.to_string());
        }
        if let Some(due_raw) = patch.due_at.as_deref() {
            let trimmed = due_raw.trim();
            if trimmed.is_empty() {
                current.due_at = None;
            } else {
                let parsed = parse_task_timestamp(trimmed)?;
                if current.due_at != Some(parsed) {
                    current.due_at = Some(parsed);
                    current.reminded_at = None;
                }
            }
        }
        if let Some(remind_raw) = patch.remind_at.as_deref() {
            let trimmed = remind_raw.trim();
            if trimmed.is_empty() {
                current.remind_at = None;
            } else {
                let parsed = parse_task_timestamp(trimmed)?;
                if current.remind_at != Some(parsed) {
                    current.remind_at = Some(parsed);
                    current.reminded_at = None;
                }
            }
        }
        if let Some(snooze_mins) = patch.snooze_minutes {
            if snooze_mins > 0 {
                current.remind_at = Some(now + ChronoDuration::minutes(snooze_mins));
                current.reminded_at = None;
            }
        }
        if let Some(status_raw) = patch.status.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let new_status = normalize_task_status(Some(status_raw));
            if matches!(new_status.as_str(), "done" | "canceled") {
                if current.completed_at.is_none() || current.status != new_status {
                    current.completed_at = Some(now);
                }
            } else {
                current.completed_at = None;
            }
            current.status = new_status;
        }

        current.updated_at = now;
        let tags_json = serde_json::to_string(&current.tags)?;

        self.with_writer(|conn| {
            conn.execute(
                "UPDATE tasks
                 SET title = ?1,
                     notes = ?2,
                     status = ?3,
                     priority = ?4,
                     due_at = ?5,
                     remind_at = ?6,
                     reminded_at = ?7,
                     project = ?8,
                     tags_json = ?9,
                     notify_teams = ?10,
                     updated_at = ?11,
                     completed_at = ?12,
                     mission_id = ?13
                 WHERE id = ?14",
                params![
                    current.title,
                    current.notes,
                    current.status,
                    current.priority,
                    current.due_at.map(|d| d.to_rfc3339()),
                    current.remind_at.map(|d| d.to_rfc3339()),
                    current.reminded_at.map(|d| d.to_rfc3339()),
                    current.project,
                    tags_json,
                    if current.notify_teams { 1 } else { 0 },
                    current.updated_at.to_rfc3339(),
                    current.completed_at.map(|d| d.to_rfc3339()),
                    current.mission_id,
                    id,
                ],
            )?;
            Ok(())
        })?;

        Ok(Some(current))
    }

    pub fn delete_task(&self, id: &str) -> Result<bool> {
        self.with_writer(|conn| {
            let changed = conn.execute("DELETE FROM tasks WHERE id = ?1", params![id])?;
            Ok(changed > 0)
        })
    }

    pub fn list_due_task_reminders(&self, now: DateTime<Utc>) -> Result<Vec<TaskRecord>> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, title, notes, status, priority, due_at, remind_at, reminded_at,
                        project, tags_json, notify_teams, source_thread_id,
                        created_at, updated_at, completed_at, mission_id
                 FROM tasks
                 WHERE status NOT IN ('done', 'canceled')
                   AND reminded_at IS NULL
                   AND (remind_at IS NOT NULL OR due_at IS NOT NULL)",
            )?;
            let rows = stmt.query_map([], row_to_task)?;
            let mut due = Vec::new();
            for r in rows {
                let task = r?;
                let is_due = match (task.remind_at, task.due_at) {
                    (Some(remind_at), _) => remind_at <= now,
                    (None, Some(due_at)) => due_at <= now,
                    (None, None) => false,
                };
                if is_due {
                    due.push(task);
                }
            }
            due.sort_by_key(|t| t.remind_at.or(t.due_at));
            Ok(due)
        })
    }

    pub fn mark_task_reminded(&self, id: &str, now: DateTime<Utc>) -> Result<()> {
        let ts = now.to_rfc3339();
        self.with_writer(|conn| {
            conn.execute(
                "UPDATE tasks SET reminded_at = ?1, updated_at = ?1 WHERE id = ?2",
                params![ts, id],
            )?;
            Ok(())
        })
    }
}

fn row_to_task(row: &Row<'_>) -> rusqlite::Result<TaskRecord> {
    let due_str: Option<String> = row.get(5)?;
    let remind_str: Option<String> = row.get(6)?;
    let reminded_str: Option<String> = row.get(7)?;
    let tags_json: String = row.get(9)?;
    let tags: Vec<String> = serde_json::from_str(&tags_json).unwrap_or_default();
    let notify_teams_int: i64 = row.get(10)?;
    let created_at = parse_dt(&row.get::<_, String>(12)?);
    let updated_at = parse_dt(&row.get::<_, String>(13)?);
    let completed_str: Option<String> = row.get(14)?;

    Ok(TaskRecord {
        id: row.get(0)?,
        title: row.get(1)?,
        notes: row.get(2)?,
        status: row.get(3)?,
        priority: row.get(4)?,
        due_at: due_str.as_deref().map(parse_dt),
        remind_at: remind_str.as_deref().map(parse_dt),
        reminded_at: reminded_str.as_deref().map(parse_dt),
        project: row.get(8)?,
        tags,
        notify_teams: notify_teams_int != 0,
        source_thread_id: row.get(11)?,
        mission_id: row.get(15).unwrap_or(None),
        created_at,
        updated_at,
        completed_at: completed_str.as_deref().map(parse_dt),
    })
}

pub fn parse_task_timestamp(raw: &str) -> Result<DateTime<Utc>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        anyhow::bail!("timestamp cannot be empty");
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Ok(dt.with_timezone(&Utc));
    }
    if let Ok(date) = NaiveDate::parse_from_str(trimmed, "%Y-%m-%d") {
        let naive = date
            .and_hms_opt(9, 0, 0)
            .ok_or_else(|| anyhow::anyhow!("invalid date `{trimmed}`"))?;
        let local_dt = Local
            .from_local_datetime(&naive)
            .earliest()
            .or_else(|| Local.from_local_datetime(&naive).latest())
            .ok_or_else(|| anyhow::anyhow!("could not resolve local time for `{trimmed}`"))?;
        return Ok(local_dt.with_timezone(&Utc));
    }
    for fmt in &[
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%d %H:%M",
    ] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(trimmed, fmt) {
            if let Some(local_dt) = Local
                .from_local_datetime(&naive)
                .earliest()
                .or_else(|| Local.from_local_datetime(&naive).latest())
            {
                return Ok(local_dt.with_timezone(&Utc));
            }
        }
    }
    anyhow::bail!(
        "invalid timestamp `{trimmed}` (expected RFC3339 like 2026-12-22T15:00:00+05:30 or YYYY-MM-DD)"
    )
}

fn normalize_task_status(raw: Option<&str>) -> String {
    match raw
        .map(str::trim)
        .unwrap_or("todo")
        .to_ascii_lowercase()
        .as_str()
    {
        "in_progress" | "in-progress" | "in progress" | "doing" => "in_progress".to_string(),
        "waiting" | "blocked" | "on_hold" => "waiting".to_string(),
        "done" | "completed" | "complete" => "done".to_string(),
        "canceled" | "cancelled" => "canceled".to_string(),
        _ => "todo".to_string(),
    }
}

fn normalize_task_priority(raw: Option<&str>) -> String {
    match raw
        .map(str::trim)
        .unwrap_or("medium")
        .to_ascii_lowercase()
        .as_str()
    {
        "urgent" | "critical" | "p0" => "urgent".to_string(),
        "high" | "p1" => "high".to_string(),
        "low" | "p3" => "low".to_string(),
        _ => "medium".to_string(),
    }
}

fn normalize_task_tags(tags: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for tag in tags {
        let trimmed = tag.trim();
        if trimmed.is_empty() {
            continue;
        }
        let key = trimmed.to_ascii_lowercase();
        if seen.insert(key) {
            out.push(trimmed.to_string());
        }
    }
    out
}

fn is_open_task_status(status: &str) -> bool {
    !matches!(status, "done" | "canceled")
}

fn task_priority_rank(priority: &str) -> u8 {
    match priority {
        "urgent" => 0,
        "high" => 1,
        "medium" => 2,
        "low" => 3,
        _ => 4,
    }
}
