use super::*;
use rusqlite::{params, OptionalExtension};

fn row_to_bus_event(row: &rusqlite::Row<'_>) -> rusqlite::Result<BusEvent> {
    let kind_str: String = row.get(2)?;
    let kind: EventKind =
        serde_json::from_str(&format!("\"{kind_str}\"")).unwrap_or(EventKind::CustomTopic);
    let payload_str: String = row.get(10)?;
    Ok(BusEvent {
        id: row.get(0)?,
        seq: row.get(12)?,
        topic: row.get(1)?,
        kind,
        agent_id: row.get(3)?,
        thread_id: row.get(4)?,
        run_id: row.get(5)?,
        mission_id: row.get(6)?,
        correlation: CorrelationContext {
            correlation_id: row.get(7)?,
            hop_count: row.get::<_, i64>(8)?.clamp(0, 255) as u8,
            causation_event_id: row.get(9)?,
        },
        payload: serde_json::from_str(&payload_str).unwrap_or(Value::Null),
        created_at: parse_dt(&row.get::<_, String>(11)?),
    })
}

impl Database {
    /// Atomically allocates the next monotonic `events.seq` inside the serialized writer lock,
    /// inserts the event row, populates `event.seq = Some(seq)`, and invokes `after_commit`
    /// while still holding the writer lock so in-memory broadcast order strictly equals SQLite
    /// commit `seq` order.
    pub fn insert_event_with_hook<F>(&self, event: &mut BusEvent, after_commit: F) -> Result<i64>
    where
        F: FnOnce(&BusEvent),
    {
        let kind_str = serde_json::to_string(&event.kind)?;
        let kind_trimmed = kind_str.trim_matches('"');
        let payload_json = serde_json::to_string(&event.payload)?;
        let created_at = event.created_at.to_rfc3339();
        self.with_writer(|conn| {
            let next_seq: i64 = conn.query_row(
                "SELECT MAX(
                    COALESCE((SELECT MAX(seq) FROM events), 0),
                    COALESCE((SELECT MAX(last_seq) FROM event_consumer_cursors), 0)
                 ) + 1",
                [],
                |row| row.get(0),
            )?;
            conn.execute(
                "INSERT INTO events (id, topic, kind, agent_id, thread_id, run_id, mission_id, correlation_id, hop_count, causation_event_id, payload_json, created_at, seq)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                params![
                    event.id,
                    event.topic,
                    kind_trimmed,
                    event.agent_id,
                    event.thread_id,
                    event.run_id,
                    event.mission_id,
                    event.correlation.correlation_id,
                    event.correlation.hop_count as i64,
                    event.correlation.causation_event_id,
                    payload_json,
                    created_at,
                    next_seq,
                ],
            )?;
            event.seq = Some(next_seq);
            after_commit(&*event);
            Ok(next_seq)
        })
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn insert_event(&self, event: &BusEvent) -> Result<i64> {
        let mut copy = event.clone();
        self.insert_event_with_hook(&mut copy, |_| {})
    }

    pub fn latest_event_seq(&self) -> Result<i64> {
        self.with_reader(|conn| {
            let seq: i64 = conn.query_row(
                "SELECT COALESCE(MAX(seq), 0) FROM events",
                [],
                |row| row.get(0),
            )?;
            Ok(seq)
        })
    }

    pub fn get_event_consumer_cursor(&self, consumer_id: &str) -> Result<Option<i64>> {
        self.with_reader(|conn| {
            let seq = conn
                .query_row(
                    "SELECT last_seq FROM event_consumer_cursors WHERE consumer_id = ?1",
                    params![consumer_id],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(seq)
        })
    }

    pub fn upsert_event_consumer_cursor(&self, consumer_id: &str, last_seq: i64) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        self.with_writer(|conn| {
            conn.execute(
                "INSERT INTO event_consumer_cursors (consumer_id, last_seq, updated_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(consumer_id) DO UPDATE SET
                     last_seq = MAX(event_consumer_cursors.last_seq, excluded.last_seq),
                     updated_at = excluded.updated_at",
                params![consumer_id, last_seq, now],
            )?;
            Ok(())
        })
    }

    #[allow(dead_code)]
    pub fn min_event_consumer_cursor(&self) -> Result<Option<i64>> {
        self.with_reader(|conn| {
            let min_seq: Option<i64> = conn.query_row(
                "SELECT MIN(last_seq) FROM event_consumer_cursors",
                [],
                |row| row.get(0),
            )?;
            Ok(min_seq)
        })
    }

    pub fn list_events_after_seq(&self, after_seq: i64, limit: usize) -> Result<Vec<BusEvent>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, topic, kind, agent_id, thread_id, run_id, mission_id, correlation_id, hop_count, causation_event_id, payload_json, created_at, seq
                 FROM events
                 WHERE seq > ?1
                 ORDER BY seq ASC
                 LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![after_seq, limit as i64], row_to_bus_event)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })
    }

    #[allow(dead_code)]
    pub fn list_events_by_correlation(
        &self,
        correlation_id: &str,
        limit: usize,
    ) -> Result<Vec<BusEvent>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, topic, kind, agent_id, thread_id, run_id, mission_id, correlation_id, hop_count, causation_event_id, payload_json, created_at, seq
                 FROM events
                 WHERE correlation_id = ?1
                 ORDER BY COALESCE(seq, rowid) ASC
                 LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![correlation_id, limit as i64], row_to_bus_event)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })
    }

    pub fn list_events(&self, limit: usize) -> Result<Vec<BusEvent>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, topic, kind, agent_id, thread_id, run_id, mission_id, correlation_id, hop_count, causation_event_id, payload_json, created_at, seq
                 FROM events
                 ORDER BY COALESCE(seq, rowid) DESC
                 LIMIT ?1",
            )?;
            let rows = stmt.query_map(params![limit as i64], row_to_bus_event)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })
    }

    pub fn list_events_for_run(&self, run_id: &str, limit: usize) -> Result<Vec<BusEvent>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, topic, kind, agent_id, thread_id, run_id, mission_id, correlation_id, hop_count, causation_event_id, payload_json, created_at, seq
                 FROM events
                 WHERE run_id = ?1
                 ORDER BY COALESCE(seq, rowid) ASC
                 LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![run_id, limit as i64], row_to_bus_event)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })
    }

    /// Prunes events older than `retention_days` or exceeding the newest `max_rows` rows,
    /// while NEVER deleting any row with `seq > min(event_consumer_cursors.last_seq)` when
    /// active consumer cursors exist.
    #[allow(dead_code)]
    pub fn prune_old_events(&self, retention_days: u64, max_rows: usize) -> Result<usize> {
        let cutoff_days = retention_days.min(36_500) as i64;
        let cutoff_ts = (Utc::now() - ChronoDuration::days(cutoff_days)).to_rfc3339();
        self.with_writer(|conn| {
            let min_cursor: Option<i64> = conn.query_row(
                "SELECT MIN(last_seq) FROM event_consumer_cursors",
                [],
                |row| row.get(0),
            )?;

            let age_deleted = if let Some(mc) = min_cursor {
                conn.execute(
                    "DELETE FROM events
                     WHERE created_at < ?1
                       AND COALESCE(seq, rowid) <= ?2",
                    params![cutoff_ts, mc],
                )?
            } else {
                conn.execute(
                    "DELETE FROM events
                     WHERE created_at < ?1",
                    params![cutoff_ts],
                )?
            };

            let cap_deleted = if max_rows > 0 {
                if let Some(mc) = min_cursor {
                    conn.execute(
                        "DELETE FROM events
                         WHERE rowid NOT IN (
                             SELECT rowid
                             FROM events
                             ORDER BY COALESCE(seq, rowid) DESC
                             LIMIT ?1
                         )
                           AND COALESCE(seq, rowid) <= ?2",
                        params![max_rows as i64, mc],
                    )?
                } else {
                    conn.execute(
                        "DELETE FROM events
                         WHERE rowid NOT IN (
                             SELECT rowid
                             FROM events
                             ORDER BY COALESCE(seq, rowid) DESC
                             LIMIT ?1
                         )",
                        params![max_rows as i64],
                    )?
                }
            } else {
                0
            };

            Ok(age_deleted + cap_deleted)
        })
    }

    pub fn cleanup_orphaned_events(&self) -> Result<usize> {
        self.with_writer(|conn| {
            let deleted = conn.execute(
                "DELETE FROM events
                 WHERE thread_id IS NOT NULL
                   AND thread_id != ''
                   AND thread_id NOT IN (SELECT id FROM threads)",
                [],
            )?;
            Ok(deleted)
        })
    }
}