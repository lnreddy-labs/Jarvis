use super::*;
use rusqlite::params;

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
                "SELECT COALESCE(MAX(seq), 0) + 1 FROM events",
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