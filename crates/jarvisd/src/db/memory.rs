use super::*;
use rusqlite::params;

impl Database {
    pub fn list_memories(&self, scope: &str) -> Result<Vec<(String, String)>> {
        let prefixed = if scope.starts_with("agent:") {
            scope.to_string()
        } else {
            format!("agent:{scope}")
        };
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT key, value FROM memories WHERE scope IN (?1, ?2, 'global', 'workspace') ORDER BY updated_at DESC LIMIT 30",
            )?;
            let rows =
                stmt.query_map(params![scope, prefixed], |row| Ok((row.get(0)?, row.get(1)?)))?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })
    }

    #[allow(dead_code)]
    pub fn list_memories_for_scopes(
        &self,
        scopes: &[String],
        limit: usize,
    ) -> Result<Vec<(String, String, String)>> {
        if scopes.is_empty() {
            return Ok(Vec::new());
        }
        let placeholders = vec!["?"; scopes.len()].join(", ");
        let sql = format!(
            "SELECT scope, key, value FROM memories WHERE scope IN ({placeholders}) ORDER BY updated_at DESC LIMIT ?"
        );
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(&sql)?;
            let limit_i64 = limit.clamp(1, 200) as i64;
            let mut dyn_params: Vec<&dyn rusqlite::ToSql> =
                scopes.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
            dyn_params.push(&limit_i64);
            let rows = stmt.query_map(dyn_params.as_slice(), |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })
    }

    pub fn list_all_memories(&self, limit: usize) -> Result<Vec<MemoryRecord>> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, scope, key, value, updated_at
                 FROM memories
                 ORDER BY updated_at DESC
                 LIMIT ?1",
            )?;
            let rows = stmt.query_map(params![limit as i64], |row| {
                let updated_at = parse_dt(&row.get::<_, String>(4)?);
                Ok(MemoryRecord {
                    id: row.get(0)?,
                    scope: row.get(1)?,
                    key: row.get(2)?,
                    value: row.get(3)?,
                    embedding_model: None,
                    created_at: updated_at,
                    updated_at,
                })
            })?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })
    }

    pub fn upsert_memory_record(
        &self,
        scope: &str,
        key: &str,
        value: &str,
    ) -> Result<MemoryRecord> {
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        let new_id = Uuid::new_v4().to_string();
        self.with_writer(|conn| {
            conn.execute(
                "INSERT INTO memories (id, scope, key, value, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(scope, key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                params![new_id, scope, key, value, now_str],
            )?;
            let mut stmt = conn.prepare(
                "SELECT id, scope, key, value, updated_at
                 FROM memories
                 WHERE scope = ?1 AND key = ?2",
            )?;
            let record = stmt.query_row(params![scope, key], |row| {
                let updated_at = parse_dt(&row.get::<_, String>(4)?);
                Ok(MemoryRecord {
                    id: row.get(0)?,
                    scope: row.get(1)?,
                    key: row.get(2)?,
                    value: row.get(3)?,
                    embedding_model: None,
                    created_at: updated_at,
                    updated_at,
                })
            })?;
            Ok(record)
        })
    }

    pub fn delete_memory(&self, id: &str) -> Result<bool> {
        self.with_writer(|conn| {
            let affected = conn.execute("DELETE FROM memories WHERE id = ?1", params![id])?;
            Ok(affected > 0)
        })
    }

    pub fn delete_memory_by_key(&self, scope: &str, key: &str) -> Result<bool> {
        self.with_writer(|conn| {
            let affected = conn.execute(
                "DELETE FROM memories WHERE scope = ?1 AND key = ?2",
                params![scope, key],
            )?;
            Ok(affected > 0)
        })
    }

    pub fn search_memories(
        &self,
        query: &str,
        scope: Option<&str>,
        limit: usize,
    ) -> Result<Vec<MemoryRecord>> {
        let q_lower = query.trim().to_ascii_lowercase();
        let all = self.with_reader(|conn| {
            let mut out = Vec::new();
            if let Some(sc) = scope.filter(|s| !s.trim().is_empty()) {
                let mut stmt = conn.prepare(
                    "SELECT id, scope, key, value, updated_at
                     FROM memories
                     WHERE scope = ?1 OR scope IN ('global', 'workspace')
                     ORDER BY updated_at DESC
                     LIMIT 500",
                )?;
                let rows = stmt.query_map(params![sc], |row| {
                    let updated_at = parse_dt(&row.get::<_, String>(4)?);
                    Ok(MemoryRecord {
                        id: row.get(0)?,
                        scope: row.get(1)?,
                        key: row.get(2)?,
                        value: row.get(3)?,
                        embedding_model: None,
                        created_at: updated_at,
                        updated_at,
                    })
                })?;
                for r in rows {
                    out.push(r?);
                }
            } else {
                let mut stmt = conn.prepare(
                    "SELECT id, scope, key, value, updated_at
                     FROM memories
                     ORDER BY updated_at DESC
                     LIMIT 500",
                )?;
                let rows = stmt.query_map([], |row| {
                    let updated_at = parse_dt(&row.get::<_, String>(4)?);
                    Ok(MemoryRecord {
                        id: row.get(0)?,
                        scope: row.get(1)?,
                        key: row.get(2)?,
                        value: row.get(3)?,
                        embedding_model: None,
                        created_at: updated_at,
                        updated_at,
                    })
                })?;
                for r in rows {
                    out.push(r?);
                }
            }
            Ok(out)
        })?;

        if q_lower.is_empty() {
            return Ok(all.into_iter().take(limit).collect());
        }

        let terms: Vec<String> = q_lower
            .split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_' && c != '.')
            .filter(|t| t.len() >= 2)
            .map(|t| t.to_string())
            .collect();
        let effective_terms = if terms.is_empty() {
            vec![q_lower.clone()]
        } else {
            terms
        };

        let mut scored: Vec<(f32, MemoryRecord)> = Vec::new();
        for rec in all {
            let key_lower = rec.key.to_ascii_lowercase();
            let val_lower = rec.value.to_ascii_lowercase();
            let scope_lower = rec.scope.to_ascii_lowercase();
            let mut score = 0.0f32;
            if key_lower.contains(&q_lower) {
                score += 6.0;
            }
            if val_lower.contains(&q_lower) {
                score += 4.0;
            }
            for term in &effective_terms {
                if key_lower.contains(term) {
                    score += 3.0;
                }
                if val_lower.contains(term) {
                    score += 1.5;
                }
                if scope_lower == *term {
                    score += 1.0;
                }
            }
            if score > 0.0 {
                scored.push((score, rec));
            }
        }

        scored.sort_by(|a, b| {
            b.0.partial_cmp(&a.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.1.updated_at.cmp(&a.1.updated_at))
        });
        Ok(scored.into_iter().take(limit).map(|(_, r)| r).collect())
    }

    pub fn count_memories(&self) -> Result<usize> {
        self.with_reader(|conn| {
            let count: i64 =
                conn.query_row("SELECT COUNT(*) FROM memories", [], |row| row.get(0))?;
            Ok(count.max(0) as usize)
        })
    }
}