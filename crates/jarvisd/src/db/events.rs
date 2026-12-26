use super::*;
use rusqlite::params;

impl Database {
    pub fn insert_event(&self, event: &BusEvent) -> Result<()> {
        let kind_str = serde_json::to_string(&event.kind)?;
        let kind_trimmed = kind_str.trim_matches('"');
        let payload_json = serde_json::to_string(&event.payload)?;
        let created_at = event.created_at.to_rfc3339();
        self.with_writer(|conn| {
            conn.execute(
                "INSERT INTO events (id, topic, kind, agent_id, thread_id, run_id, mission_id, correlation_id, hop_count, causation_event_id, payload_json, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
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
                ],
            )?;
            Ok(())
        })
    }

    pub fn list_events(&self, limit: usize) -> Result<Vec<BusEvent>> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, topic, kind, agent_id, thread_id, run_id, mission_id, correlation_id, hop_count, causation_event_id, payload_json, created_at
                 FROM events
                 ORDER BY created_at DESC
                 LIMIT ?1",
            )?;
            let rows = stmt.query_map(params![limit as i64], |row| {
                let kind_str: String = row.get(2)?;
                let kind: EventKind = serde_json::from_str(&format!("\"{kind_str}\""))
                    .unwrap_or(EventKind::CustomTopic);
                let payload_str: String = row.get(10)?;
                Ok(BusEvent {
                    id: row.get(0)?,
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
            })?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })
    }

    pub fn list_events_for_run(&self, run_id: &str, limit: usize) -> Result<Vec<BusEvent>> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, topic, kind, agent_id, thread_id, run_id, mission_id, correlation_id, hop_count, causation_event_id, payload_json, created_at
                 FROM events
                 WHERE run_id = ?1
                 ORDER BY created_at ASC
                 LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![run_id, limit as i64], |row| {
                let kind_str: String = row.get(2)?;
                let kind: EventKind = serde_json::from_str(&format!("\"{kind_str}\""))
                    .unwrap_or(EventKind::CustomTopic);
                let payload_str: String = row.get(10)?;
                Ok(BusEvent {
                    id: row.get(0)?,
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
            })?;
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