use super::*;
use jarvis_core::{
    ContextZone, ContinuityEdge, ContinuityEntity, ContinuityInjectionRecord, ContinuityMemory,
    ContinuityQuery, ContinuitySignalRecord, ContinuitySnapshot, InjectionProfile, MemoryCategory,
    MemoryStatus, MemoryVisibility, UpdateContinuityMemoryRequest, UpsertContinuityMemory,
};
use rusqlite::types::Value as SqlValue;
use rusqlite::{params, params_from_iter, OptionalExtension, Row};

const CONTINUITY_MEMORY_COLUMNS: &str = "id, category, subtype, zone, scope, visibility, title, content, tags_json, structured_json, status, superseded_by_id, pinned, confidence, salience, evidence_count, access_count, observed_at, valid_from, valid_to, due_at, last_accessed_at, source_kind, source_thread_id, source_run_id, source_mission_id, wiki_path, created_at, updated_at";

const CONTINUITY_MEMORY_COLUMNS_ALIASED: &str = "m.id, m.category, m.subtype, m.zone, m.scope, m.visibility, m.title, m.content, m.tags_json, m.structured_json, m.status, m.superseded_by_id, m.pinned, m.confidence, m.salience, m.evidence_count, m.access_count, m.observed_at, m.valid_from, m.valid_to, m.due_at, m.last_accessed_at, m.source_kind, m.source_thread_id, m.source_run_id, m.source_mission_id, m.wiki_path, m.created_at, m.updated_at";

const CONTINUITY_ENTITY_COLUMNS: &str =
    "id, slug, kind, name, aliases_json, zone, scope, summary, last_seen_at, updated_at";

const CONTINUITY_EDGE_COLUMNS: &str =
    "id, from_kind, from_id, relation, to_kind, to_id, weight, created_at";

const CONTINUITY_SNAPSHOT_COLUMNS: &str =
    "snapshot_key, zone, scope, content_md, token_estimate, source_cursor_ts, stale, updated_at";

const CONTINUITY_INJECTION_COLUMNS: &str =
    "id, run_id, thread_id, agent_id, profile, memory_ids_json, snapshot_keys_json, token_estimate, latency_ms, created_at";

impl Database {
    // -----------------------------------------------------------------------
    // Continuity Memories
    // -----------------------------------------------------------------------

    pub fn insert_continuity_memory(
        &self,
        req: &UpsertContinuityMemory,
    ) -> Result<ContinuityMemory> {
        let title = req.title.trim();
        if title.is_empty() {
            anyhow::bail!("continuity memory title cannot be empty");
        }
        let content = req.content.trim();
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        let id = Uuid::new_v4().to_string();

        let scope = {
            let trimmed = req.scope.trim();
            if trimmed.is_empty() {
                "global".to_string()
            } else {
                trimmed.to_string()
            }
        };
        let subtype = req.subtype.trim().to_string();
        let visibility = req.visibility.unwrap_or(MemoryVisibility::Orchestrator);
        let tags = normalize_string_list(&req.tags);
        let tags_json = serde_json::to_string(&tags)?;
        let tags_text = tags.join(" ");
        let structured = req
            .structured
            .clone()
            .unwrap_or_else(|| serde_json::json!({}));
        let structured_json = serde_json::to_string(&structured)?;
        let pinned = req.pinned.unwrap_or(false);
        let confidence = req.confidence.unwrap_or(0.8).clamp(0.0, 1.0);
        let salience = req.salience.unwrap_or(0.6).clamp(0.0, 1.0);
        let source_kind = req
            .source_kind
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("manual")
            .to_string();
        let source_thread_id = clean_opt_str(req.source_thread_id.as_deref());
        let source_run_id = clean_opt_str(req.source_run_id.as_deref());
        let source_mission_id = clean_opt_str(req.source_mission_id.as_deref());
        let wiki_path = clean_opt_str(req.wiki_path.as_deref());

        let record = ContinuityMemory {
            id: id.clone(),
            category: req.category,
            subtype,
            zone: req.zone,
            scope,
            visibility,
            title: title.to_string(),
            content: content.to_string(),
            tags,
            structured,
            status: MemoryStatus::Active,
            superseded_by_id: None,
            pinned,
            confidence,
            salience,
            evidence_count: 1,
            access_count: 0,
            observed_at: now,
            valid_from: now,
            valid_to: None,
            due_at: req.due_at,
            last_accessed_at: None,
            source_kind,
            source_thread_id,
            source_run_id,
            source_mission_id,
            wiki_path,
            created_at: now,
            updated_at: now,
        };

        self.with_writer(|conn| {
            conn.execute(
                "INSERT INTO continuity_memories (
                    id, category, subtype, zone, scope, visibility, title, content,
                    tags_json, tags_text, structured_json, status, superseded_by_id,
                    pinned, confidence, salience, evidence_count, access_count,
                    observed_at, valid_from, valid_to, due_at, last_accessed_at,
                    source_kind, source_thread_id, source_run_id, source_mission_id,
                    wiki_path, created_at, updated_at
                 )
                 VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
                    ?9, ?10, ?11, ?12, ?13,
                    ?14, ?15, ?16, ?17, ?18,
                    ?19, ?20, ?21, ?22, ?23,
                    ?24, ?25, ?26, ?27,
                    ?28, ?29, ?30
                 )",
                params![
                    record.id,
                    record.category.as_str(),
                    record.subtype,
                    record.zone.as_str(),
                    record.scope,
                    record.visibility.as_str(),
                    record.title,
                    record.content,
                    tags_json,
                    tags_text,
                    structured_json,
                    record.status.as_str(),
                    record.superseded_by_id,
                    if record.pinned { 1i64 } else { 0i64 },
                    record.confidence as f64,
                    record.salience as f64,
                    record.evidence_count as i64,
                    record.access_count as i64,
                    now_str,
                    now_str,
                    Option::<String>::None,
                    record.due_at.map(|d| d.to_rfc3339()),
                    Option::<String>::None,
                    record.source_kind,
                    record.source_thread_id,
                    record.source_run_id,
                    record.source_mission_id,
                    record.wiki_path,
                    now_str,
                    now_str,
                ],
            )?;

            if let Some(old_id) = clean_opt_str(req.supersedes_id.as_deref()) {
                conn.execute(
                    "UPDATE continuity_memories
                     SET status = 'superseded', superseded_by_id = ?1, valid_to = ?2, updated_at = ?2
                     WHERE id = ?3",
                    params![record.id, now_str, old_id],
                )?;
            }

            Ok(record)
        })
    }

    pub fn get_continuity_memory(&self, id: &str) -> Result<Option<ContinuityMemory>> {
        self.with_reader(|conn| {
            let sql =
                format!("SELECT {CONTINUITY_MEMORY_COLUMNS} FROM continuity_memories WHERE id = ?1");
            let mut stmt = conn.prepare(&sql)?;
            let res = stmt
                .query_row(params![id], row_to_continuity_memory)
                .optional()?;
            Ok(res)
        })
    }

    pub fn update_continuity_memory(
        &self,
        id: &str,
        req: &UpdateContinuityMemoryRequest,
    ) -> Result<Option<ContinuityMemory>> {
        self.with_writer(|conn| {
            let select_sql =
                format!("SELECT {CONTINUITY_MEMORY_COLUMNS} FROM continuity_memories WHERE id = ?1");
            let existing = conn
                .prepare(&select_sql)?
                .query_row(params![id], row_to_continuity_memory)
                .optional()?;
            let Some(mut rec) = existing else {
                return Ok(None);
            };

            let now = Utc::now();
            if let Some(ref title) = req.title {
                let trimmed = title.trim();
                if !trimmed.is_empty() {
                    rec.title = trimmed.to_string();
                }
            }
            if let Some(ref content) = req.content {
                rec.content = content.trim().to_string();
            }
            if let Some(category) = req.category {
                rec.category = category;
            }
            if let Some(ref subtype) = req.subtype {
                rec.subtype = subtype.trim().to_string();
            }
            if let Some(zone) = req.zone {
                rec.zone = zone;
            }
            if let Some(ref scope) = req.scope {
                let trimmed = scope.trim();
                if !trimmed.is_empty() {
                    rec.scope = trimmed.to_string();
                }
            }
            if let Some(visibility) = req.visibility {
                rec.visibility = visibility;
            }
            if let Some(ref tags) = req.tags {
                rec.tags = normalize_string_list(tags);
            }
            if let Some(status) = req.status {
                rec.status = status;
                match status {
                    MemoryStatus::Active | MemoryStatus::Contested => {
                        rec.valid_to = None;
                    }
                    MemoryStatus::Superseded | MemoryStatus::Resolved | MemoryStatus::Archived => {
                        if rec.valid_to.is_none() {
                            rec.valid_to = Some(now);
                        }
                    }
                }
            }
            if let Some(pinned) = req.pinned {
                rec.pinned = pinned;
            }
            if let Some(salience) = req.salience {
                rec.salience = salience.clamp(0.0, 1.0);
            }
            if let Some(due_at) = req.due_at {
                rec.due_at = due_at;
            }
            if let Some(ref wiki_path) = req.wiki_path {
                rec.wiki_path = clean_opt_str(Some(wiki_path.as_str()));
            }
            rec.updated_at = now;

            let tags_json = serde_json::to_string(&rec.tags)?;
            let tags_text = rec.tags.join(" ");
            conn.execute(
                "UPDATE continuity_memories
                 SET category = ?1, subtype = ?2, zone = ?3, scope = ?4, visibility = ?5,
                     title = ?6, content = ?7, tags_json = ?8, tags_text = ?9, status = ?10,
                     pinned = ?11, salience = ?12, valid_to = ?13, due_at = ?14,
                     wiki_path = ?15, updated_at = ?16
                 WHERE id = ?17",
                params![
                    rec.category.as_str(),
                    rec.subtype,
                    rec.zone.as_str(),
                    rec.scope,
                    rec.visibility.as_str(),
                    rec.title,
                    rec.content,
                    tags_json,
                    tags_text,
                    rec.status.as_str(),
                    if rec.pinned { 1i64 } else { 0i64 },
                    rec.salience as f64,
                    rec.valid_to.map(|d| d.to_rfc3339()),
                    rec.due_at.map(|d| d.to_rfc3339()),
                    rec.wiki_path,
                    rec.updated_at.to_rfc3339(),
                    rec.id,
                ],
            )?;

            Ok(Some(rec))
        })
    }

    pub fn reinforce_continuity_memory(
        &self,
        id: &str,
        new_content: Option<&str>,
        extra_tags: &[String],
        salience_delta: f32,
    ) -> Result<Option<ContinuityMemory>> {
        self.with_writer(|conn| {
            let select_sql =
                format!("SELECT {CONTINUITY_MEMORY_COLUMNS} FROM continuity_memories WHERE id = ?1");
            let existing = conn
                .prepare(&select_sql)?
                .query_row(params![id], row_to_continuity_memory)
                .optional()?;
            let Some(mut rec) = existing else {
                return Ok(None);
            };

            let now = Utc::now();
            if let Some(content) = new_content.map(str::trim).filter(|s| !s.is_empty()) {
                rec.content = content.to_string();
            }
            if !extra_tags.is_empty() {
                let mut merged = rec.tags.clone();
                merged.extend(extra_tags.iter().cloned());
                rec.tags = normalize_string_list(&merged);
            }
            rec.evidence_count = rec.evidence_count.saturating_add(1);
            rec.salience = (rec.salience + salience_delta).clamp(0.0, 1.0);
            rec.observed_at = now;
            rec.updated_at = now;

            let tags_json = serde_json::to_string(&rec.tags)?;
            let tags_text = rec.tags.join(" ");
            conn.execute(
                "UPDATE continuity_memories
                 SET content = ?1, tags_json = ?2, tags_text = ?3, evidence_count = ?4,
                     salience = ?5, observed_at = ?6, updated_at = ?7
                 WHERE id = ?8",
                params![
                    rec.content,
                    tags_json,
                    tags_text,
                    rec.evidence_count as i64,
                    rec.salience as f64,
                    now.to_rfc3339(),
                    now.to_rfc3339(),
                    rec.id,
                ],
            )?;

            Ok(Some(rec))
        })
    }

    pub fn supersede_continuity_memory(&self, old_id: &str, new_id: &str) -> Result<bool> {
        let now_str = Utc::now().to_rfc3339();
        self.with_writer(|conn| {
            let affected = conn.execute(
                "UPDATE continuity_memories
                 SET status = 'superseded', superseded_by_id = ?1, valid_to = ?2, updated_at = ?2
                 WHERE id = ?3",
                params![new_id, now_str, old_id],
            )?;
            Ok(affected > 0)
        })
    }

    pub fn delete_continuity_memory(&self, id: &str) -> Result<bool> {
        self.with_writer(|conn| {
            conn.execute(
                "DELETE FROM continuity_edges
                 WHERE (from_kind = 'memory' AND from_id = ?1)
                    OR (to_kind = 'memory' AND to_id = ?1)",
                params![id],
            )?;
            let affected =
                conn.execute("DELETE FROM continuity_memories WHERE id = ?1", params![id])?;
            Ok(affected > 0)
        })
    }

    pub fn touch_continuity_memories(&self, ids: &[String]) -> Result<usize> {
        if ids.is_empty() {
            return Ok(0);
        }
        let now_str = Utc::now().to_rfc3339();
        let placeholders = vec!["?"; ids.len()].join(", ");
        let sql = format!(
            "UPDATE continuity_memories
             SET access_count = access_count + 1, last_accessed_at = ?
             WHERE id IN ({placeholders})"
        );
        let mut values: Vec<SqlValue> = Vec::with_capacity(ids.len() + 1);
        values.push(SqlValue::Text(now_str));
        for id in ids {
            values.push(SqlValue::Text(id.clone()));
        }
        self.with_writer(|conn| {
            let affected = conn.execute(&sql, params_from_iter(values.iter()))?;
            Ok(affected)
        })
    }

    pub fn list_continuity_memories(
        &self,
        query: &ContinuityQuery,
    ) -> Result<Vec<ContinuityMemory>> {
        let mut clauses: Vec<String> = Vec::new();
        let mut values: Vec<SqlValue> = Vec::new();

        if let Some(q) = query.query.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let pattern = format!("%{}%", q.to_ascii_lowercase());
            clauses.push(
                "(LOWER(title) LIKE ? OR LOWER(content) LIKE ? OR LOWER(tags_text) LIKE ? OR LOWER(scope) LIKE ?)"
                    .to_string(),
            );
            for _ in 0..4 {
                values.push(SqlValue::Text(pattern.clone()));
            }
        }

        if !query.categories.is_empty() {
            let ph = vec!["?"; query.categories.len()].join(", ");
            clauses.push(format!("category IN ({ph})"));
            for c in &query.categories {
                values.push(SqlValue::Text(c.as_str().to_string()));
            }
        }

        if !query.zones.is_empty() {
            let ph = vec!["?"; query.zones.len()].join(", ");
            clauses.push(format!("zone IN ({ph})"));
            for z in &query.zones {
                values.push(SqlValue::Text(z.as_str().to_string()));
            }
        }

        if !query.scopes.is_empty() {
            let ph = vec!["?"; query.scopes.len()].join(", ");
            clauses.push(format!("scope IN ({ph})"));
            for s in &query.scopes {
                values.push(SqlValue::Text(s.clone()));
            }
        }

        if !query.statuses.is_empty() {
            let ph = vec!["?"; query.statuses.len()].join(", ");
            clauses.push(format!("status IN ({ph})"));
            for st in &query.statuses {
                values.push(SqlValue::Text(st.as_str().to_string()));
            }
        }

        if !query.visibilities.is_empty() {
            let ph = vec!["?"; query.visibilities.len()].join(", ");
            clauses.push(format!("visibility IN ({ph})"));
            for v in &query.visibilities {
                values.push(SqlValue::Text(v.as_str().to_string()));
            }
        }

        let where_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", clauses.join(" AND "))
        };
        let limit = if query.limit == 0 {
            50
        } else {
            query.limit.clamp(1, 500)
        } as i64;
        values.push(SqlValue::Integer(limit));

        let sql = format!(
            "SELECT {CONTINUITY_MEMORY_COLUMNS}
             FROM continuity_memories
             {where_sql}
             ORDER BY pinned DESC, salience DESC, updated_at DESC
             LIMIT ?"
        );

        self.with_reader(|conn| {
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params_from_iter(values.iter()), row_to_continuity_memory)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })
    }

    pub fn fts_search_continuity_memories(
        &self,
        query_text: &str,
        zones: &[ContextZone],
        limit: usize,
    ) -> Result<Vec<(ContinuityMemory, f32)>> {
        self.fts_search_continuity_memories_with_statuses(
            query_text,
            zones,
            &[MemoryStatus::Active],
            limit,
        )
    }

    pub fn fts_search_continuity_memories_with_statuses(
        &self,
        query_text: &str,
        zones: &[ContextZone],
        statuses: &[MemoryStatus],
        limit: usize,
    ) -> Result<Vec<(ContinuityMemory, f32)>> {
        let limit_clamped = limit.clamp(1, 200) as i64;
        let fts_query = sanitize_fts5_query(query_text);
        self.with_reader(|conn| {
            if !fts_query.is_empty() {
                let mut sql = format!(
                    "SELECT {CONTINUITY_MEMORY_COLUMNS_ALIASED},
                            bm25(continuity_memories_fts, 4.0, 2.0, 2.5, 1.0) AS rank
                     FROM continuity_memories_fts
                     JOIN continuity_memories m ON m.rowid = continuity_memories_fts.rowid
                     WHERE continuity_memories_fts MATCH ?"
                );
                let mut values: Vec<SqlValue> = vec![SqlValue::Text(fts_query)];
                if !statuses.is_empty() {
                    let ph = vec!["?"; statuses.len()].join(", ");
                    sql.push_str(&format!(" AND m.status IN ({ph})"));
                    for st in statuses {
                        values.push(SqlValue::Text(st.as_str().to_string()));
                    }
                }
                if !zones.is_empty() {
                    let ph = vec!["?"; zones.len()].join(", ");
                    sql.push_str(&format!(" AND m.zone IN ({ph})"));
                    for z in zones {
                        values.push(SqlValue::Text(z.as_str().to_string()));
                    }
                }
                sql.push_str(" ORDER BY rank ASC, m.pinned DESC, m.salience DESC LIMIT ?");
                values.push(SqlValue::Integer(limit_clamped));

                if let Ok(mut stmt) = conn.prepare(&sql) {
                    if let Ok(rows) = stmt.query_map(params_from_iter(values.iter()), |row| {
                        let mem = row_to_continuity_memory(row)?;
                        let bm25_rank: f64 = row.get(29)?;
                        // SQLite FTS5 bm25() returns negative scores (more negative = stronger match).
                        let raw = (-bm25_rank).max(0.0);
                        let normalized = (raw / (raw + 5.0)) as f32;
                        Ok((mem, normalized))
                    }) {
                        let mut out = Vec::new();
                        let mut ok = true;
                        for r in rows {
                            match r {
                                Ok(pair) => out.push(pair),
                                Err(_) => {
                                    ok = false;
                                    break;
                                }
                            }
                        }
                        if ok && !out.is_empty() {
                            return Ok(out);
                        }
                    }
                }
            }

            // Graceful LIKE fallback (used when sanitized FTS query is empty, FTS5 is unavailable, or no FTS hits)
            like_search_continuity_memories_conn(conn, query_text, zones, statuses, limit_clamped)
        })
    }

    /// Looks up `(scope, key)` for a legacy `memories` row by primary key `id`.
    pub fn get_legacy_memory_scope_key(&self, id: &str) -> Result<Option<(String, String)>> {
        self.with_reader(|conn| {
            let res = conn
                .query_row(
                    "SELECT scope, key FROM memories WHERE id = ?1",
                    params![id],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )
                .optional()?;
            Ok(res)
        })
    }

    /// Finds active Continuity memory IDs matching a legacy memory `key` by exact title
    /// or `memory_key:<key>` tag (case-insensitive), optionally scoped to `scope`.
    pub fn find_active_continuity_memory_ids_for_key(
        &self,
        scope: Option<&str>,
        key: &str,
    ) -> Result<Vec<String>> {
        let key_trimmed = key.trim();
        if key_trimmed.is_empty() {
            return Ok(Vec::new());
        }
        let key_lower = key_trimmed.to_ascii_lowercase();
        let tag_needle = format!("memory_key:{key_lower}");
        let tag_like = format!("%{tag_needle}%");
        let scope_lower = scope
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);

        self.with_reader(|conn| {
            let mut sql = String::from(
                "SELECT id, title, tags_json
                 FROM continuity_memories
                 WHERE status = 'active'
                   AND (LOWER(title) = ? OR LOWER(tags_text) LIKE ?)",
            );
            let mut values: Vec<SqlValue> = vec![
                SqlValue::Text(key_lower.clone()),
                SqlValue::Text(tag_like),
            ];
            if let Some(ref sc) = scope_lower {
                sql.push_str(" AND LOWER(scope) = ?");
                values.push(SqlValue::Text(sc.clone()));
            }
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params_from_iter(values.iter()), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?;
            let mut out = Vec::new();
            for r in rows {
                let (id, title, tags_json) = r?;
                let title_match = title.trim().eq_ignore_ascii_case(key_trimmed);
                let tags: Vec<String> = serde_json::from_str(&tags_json).unwrap_or_default();
                let tag_match = tags.iter().any(|t| t.eq_ignore_ascii_case(&tag_needle));
                if title_match || tag_match {
                    out.push(id);
                }
            }
            Ok(out)
        })
    }

    pub fn find_similar_active_memory(
        &self,
        category: MemoryCategory,
        zone: ContextZone,
        scope: &str,
        title: &str,
    ) -> Result<Option<ContinuityMemory>> {
        let target_title = title.trim().to_ascii_lowercase();
        if target_title.is_empty() {
            return Ok(None);
        }
        let scope_clean = {
            let s = scope.trim();
            if s.is_empty() {
                "global"
            } else {
                s
            }
        };

        self.with_reader(|conn| {
            let sql = format!(
                "SELECT {CONTINUITY_MEMORY_COLUMNS}
                 FROM continuity_memories
                 WHERE category = ?1 AND zone = ?2 AND scope = ?3 AND status = 'active'
                 ORDER BY updated_at DESC
                 LIMIT 200"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(
                params![category.as_str(), zone.as_str(), scope_clean],
                row_to_continuity_memory,
            )?;

            let target_tokens = normalized_word_set(&target_title);
            let mut best: Option<(f32, ContinuityMemory)> = None;

            for r in rows {
                let mem = r?;
                let cand_lower = mem.title.trim().to_ascii_lowercase();
                if cand_lower == target_title {
                    return Ok(Some(mem));
                }
                if !target_tokens.is_empty() {
                    let cand_tokens = normalized_word_set(&cand_lower);
                    let sim = jaccard_similarity(&target_tokens, &cand_tokens);
                    if sim >= 0.75 {
                        let replace = best
                            .as_ref()
                            .map(|(best_sim, _)| sim > *best_sim)
                            .unwrap_or(true);
                        if replace {
                            best = Some((sim, mem));
                        }
                    }
                }
            }

            Ok(best.map(|(_, m)| m))
        })
    }

    // -----------------------------------------------------------------------
    // Continuity Entities & Edges
    // -----------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_continuity_entity(
        &self,
        slug: &str,
        kind: &str,
        name: &str,
        aliases: &[String],
        zone: ContextZone,
        scope: &str,
        summary: &str,
    ) -> Result<ContinuityEntity> {
        let norm_slug = normalize_slug(if slug.trim().is_empty() { name } else { slug });
        if norm_slug.is_empty() {
            anyhow::bail!("continuity entity slug/name cannot be empty");
        }
        let clean_name = {
            let n = name.trim();
            if n.is_empty() {
                norm_slug.clone()
            } else {
                n.to_string()
            }
        };
        let clean_kind = {
            let k = kind.trim().to_ascii_lowercase();
            if k.is_empty() {
                "topic".to_string()
            } else {
                k
            }
        };
        let clean_scope = {
            let s = scope.trim();
            if s.is_empty() {
                "global".to_string()
            } else {
                s.to_string()
            }
        };
        let clean_summary = summary.trim().to_string();
        let now = Utc::now();
        let now_str = now.to_rfc3339();

        self.with_writer(|conn| {
            let select_sql = format!(
                "SELECT {CONTINUITY_ENTITY_COLUMNS}
                 FROM continuity_entities
                 WHERE zone = ?1 AND slug = ?2"
            );
            let existing = conn
                .prepare(&select_sql)?
                .query_row(params![zone.as_str(), norm_slug], row_to_continuity_entity)
                .optional()?;

            if let Some(mut ent) = existing {
                let mut merged_aliases = ent.aliases.clone();
                merged_aliases.extend(aliases.iter().cloned());
                ent.aliases = normalize_string_list(&merged_aliases);
                if !name.trim().is_empty() {
                    ent.name = clean_name;
                }
                if !kind.trim().is_empty() {
                    ent.kind = clean_kind;
                }
                if !clean_summary.is_empty() {
                    ent.summary = clean_summary;
                }
                ent.scope = clean_scope;
                ent.last_seen_at = now;
                ent.updated_at = now;

                let aliases_json = serde_json::to_string(&ent.aliases)?;
                conn.execute(
                    "UPDATE continuity_entities
                     SET kind = ?1, name = ?2, aliases_json = ?3, scope = ?4,
                         summary = ?5, last_seen_at = ?6, updated_at = ?7
                     WHERE id = ?8",
                    params![
                        ent.kind,
                        ent.name,
                        aliases_json,
                        ent.scope,
                        ent.summary,
                        now_str,
                        now_str,
                        ent.id,
                    ],
                )?;
                return Ok(ent);
            }

            let clean_aliases = normalize_string_list(aliases);
            let aliases_json = serde_json::to_string(&clean_aliases)?;
            let ent = ContinuityEntity {
                id: Uuid::new_v4().to_string(),
                slug: norm_slug,
                kind: clean_kind,
                name: clean_name,
                aliases: clean_aliases,
                zone,
                scope: clean_scope,
                summary: clean_summary,
                last_seen_at: now,
                updated_at: now,
            };

            conn.execute(
                "INSERT INTO continuity_entities (
                    id, slug, kind, name, aliases_json, zone, scope, summary, last_seen_at, updated_at
                 )
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    ent.id,
                    ent.slug,
                    ent.kind,
                    ent.name,
                    aliases_json,
                    ent.zone.as_str(),
                    ent.scope,
                    ent.summary,
                    now_str,
                    now_str,
                ],
            )?;

            Ok(ent)
        })
    }

    pub fn list_continuity_entities(
        &self,
        zone: Option<ContextZone>,
        limit: usize,
    ) -> Result<Vec<ContinuityEntity>> {
        let limit_i64 = limit.clamp(1, 500) as i64;
        self.with_reader(|conn| {
            let mut out = Vec::new();
            if let Some(z) = zone {
                let sql = format!(
                    "SELECT {CONTINUITY_ENTITY_COLUMNS}
                     FROM continuity_entities
                     WHERE zone = ?1
                     ORDER BY last_seen_at DESC
                     LIMIT ?2"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows =
                    stmt.query_map(params![z.as_str(), limit_i64], row_to_continuity_entity)?;
                for r in rows {
                    out.push(r?);
                }
            } else {
                let sql = format!(
                    "SELECT {CONTINUITY_ENTITY_COLUMNS}
                     FROM continuity_entities
                     ORDER BY last_seen_at DESC
                     LIMIT ?1"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map(params![limit_i64], row_to_continuity_entity)?;
                for r in rows {
                    out.push(r?);
                }
            }
            Ok(out)
        })
    }

    pub fn find_entities_matching_text(
        &self,
        text: &str,
        zones: &[ContextZone],
        limit: usize,
    ) -> Result<Vec<ContinuityEntity>> {
        let hay = text.trim().to_ascii_lowercase();
        if hay.is_empty() {
            return Ok(Vec::new());
        }

        let candidates = self.with_reader(|conn| {
            let mut sql = format!("SELECT {CONTINUITY_ENTITY_COLUMNS} FROM continuity_entities");
            let mut values: Vec<SqlValue> = Vec::new();
            if !zones.is_empty() {
                let ph = vec!["?"; zones.len()].join(", ");
                sql.push_str(&format!(" WHERE zone IN ({ph})"));
                for z in zones {
                    values.push(SqlValue::Text(z.as_str().to_string()));
                }
            }
            sql.push_str(" ORDER BY last_seen_at DESC LIMIT 500");
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params_from_iter(values.iter()), row_to_continuity_entity)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })?;

        let mut matched: Vec<(usize, ContinuityEntity)> = Vec::new();
        for ent in candidates {
            let mut best_len = 0usize;
            for term in std::iter::once(ent.name.as_str())
                .chain(std::iter::once(ent.slug.as_str()))
                .chain(ent.aliases.iter().map(String::as_str))
            {
                let needle = term.trim().to_ascii_lowercase();
                if needle.len() < 2 {
                    continue;
                }
                if contains_term(&hay, &needle) {
                    best_len = best_len.max(needle.len());
                }
            }
            if best_len > 0 {
                matched.push((best_len, ent));
            }
        }

        matched.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.last_seen_at.cmp(&a.1.last_seen_at))
        });

        Ok(matched
            .into_iter()
            .take(limit.clamp(1, 100))
            .map(|(_, e)| e)
            .collect())
    }

    pub fn add_continuity_edge(
        &self,
        from_kind: &str,
        from_id: &str,
        relation: &str,
        to_kind: &str,
        to_id: &str,
        weight: f32,
    ) -> Result<ContinuityEdge> {
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        let new_id = Uuid::new_v4().to_string();
        let clamped_weight = weight.clamp(0.0, 10.0);

        self.with_writer(|conn| {
            conn.execute(
                "INSERT INTO continuity_edges (
                    id, from_kind, from_id, relation, to_kind, to_id, weight, created_at
                 )
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(from_kind, from_id, relation, to_kind, to_id) DO UPDATE
                 SET weight = MAX(continuity_edges.weight, excluded.weight)",
                params![
                    new_id,
                    from_kind.trim(),
                    from_id.trim(),
                    relation.trim(),
                    to_kind.trim(),
                    to_id.trim(),
                    clamped_weight as f64,
                    now_str,
                ],
            )?;

            let select_sql = format!(
                "SELECT {CONTINUITY_EDGE_COLUMNS}
                 FROM continuity_edges
                 WHERE from_kind = ?1 AND from_id = ?2 AND relation = ?3 AND to_kind = ?4 AND to_id = ?5"
            );
            let edge = conn.prepare(&select_sql)?.query_row(
                params![
                    from_kind.trim(),
                    from_id.trim(),
                    relation.trim(),
                    to_kind.trim(),
                    to_id.trim(),
                ],
                row_to_continuity_edge,
            )?;
            Ok(edge)
        })
    }

    pub fn find_memory_ids_linked_to_entities(
        &self,
        entity_ids: &[String],
    ) -> Result<HashMap<String, Vec<String>>> {
        let mut links: HashMap<String, Vec<String>> = HashMap::new();
        if entity_ids.is_empty() {
            return Ok(links);
        }

        let ph = vec!["?"; entity_ids.len()].join(", ");
        let sql = format!(
            "SELECT from_id AS memory_id, to_id AS entity_id
             FROM continuity_edges
             WHERE from_kind = 'memory' AND to_kind = 'entity' AND to_id IN ({ph})
             UNION
             SELECT to_id AS memory_id, from_id AS entity_id
             FROM continuity_edges
             WHERE from_kind = 'entity' AND to_kind = 'memory' AND from_id IN ({ph})"
        );

        let mut values: Vec<SqlValue> = Vec::with_capacity(entity_ids.len() * 2);
        for eid in entity_ids {
            values.push(SqlValue::Text(eid.clone()));
        }
        for eid in entity_ids {
            values.push(SqlValue::Text(eid.clone()));
        }

        self.with_reader(|conn| {
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params_from_iter(values.iter()), |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            for r in rows {
                let (mem_id, ent_id) = r?;
                let entry = links.entry(mem_id).or_default();
                if !entry.contains(&ent_id) {
                    entry.push(ent_id);
                }
            }
            Ok(links)
        })
    }

    // -----------------------------------------------------------------------
    // Continuity Snapshots
    // -----------------------------------------------------------------------

    pub fn upsert_continuity_snapshot(
        &self,
        snapshot_key: &str,
        zone: ContextZone,
        scope: &str,
        content_md: &str,
        token_estimate: usize,
        source_cursor_ts: Option<DateTime<Utc>>,
    ) -> Result<ContinuitySnapshot> {
        let key = snapshot_key.trim();
        if key.is_empty() {
            anyhow::bail!("continuity snapshot_key cannot be empty");
        }
        let clean_scope = {
            let s = scope.trim();
            if s.is_empty() {
                "global".to_string()
            } else {
                s.to_string()
            }
        };
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        let cursor_str = source_cursor_ts.map(|d| d.to_rfc3339());

        self.with_writer(|conn| {
            conn.execute(
                "INSERT INTO continuity_snapshots (
                    snapshot_key, zone, scope, content_md, token_estimate,
                    source_cursor_ts, stale, updated_at
                 )
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7)
                 ON CONFLICT(snapshot_key) DO UPDATE SET
                    zone = excluded.zone,
                    scope = excluded.scope,
                    content_md = excluded.content_md,
                    token_estimate = excluded.token_estimate,
                    source_cursor_ts = excluded.source_cursor_ts,
                    stale = 0,
                    updated_at = excluded.updated_at",
                params![
                    key,
                    zone.as_str(),
                    clean_scope,
                    content_md,
                    token_estimate as i64,
                    cursor_str,
                    now_str,
                ],
            )?;
            Ok(())
        })?;

        Ok(ContinuitySnapshot {
            snapshot_key: key.to_string(),
            zone,
            scope: clean_scope,
            content_md: content_md.to_string(),
            token_estimate,
            source_cursor_ts,
            stale: false,
            updated_at: now,
        })
    }

    pub fn get_continuity_snapshot(&self, snapshot_key: &str) -> Result<Option<ContinuitySnapshot>> {
        self.with_reader(|conn| {
            let sql = format!(
                "SELECT {CONTINUITY_SNAPSHOT_COLUMNS}
                 FROM continuity_snapshots
                 WHERE snapshot_key = ?1"
            );
            let res = conn
                .prepare(&sql)?
                .query_row(params![snapshot_key], row_to_continuity_snapshot)
                .optional()?;
            Ok(res)
        })
    }

    pub fn list_continuity_snapshots(
        &self,
        zone: Option<ContextZone>,
    ) -> Result<Vec<ContinuitySnapshot>> {
        self.with_reader(|conn| {
            let mut out = Vec::new();
            if let Some(z) = zone {
                let sql = format!(
                    "SELECT {CONTINUITY_SNAPSHOT_COLUMNS}
                     FROM continuity_snapshots
                     WHERE zone = ?1
                     ORDER BY updated_at DESC"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map(params![z.as_str()], row_to_continuity_snapshot)?;
                for r in rows {
                    out.push(r?);
                }
            } else {
                let sql = format!(
                    "SELECT {CONTINUITY_SNAPSHOT_COLUMNS}
                     FROM continuity_snapshots
                     ORDER BY updated_at DESC"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map([], row_to_continuity_snapshot)?;
                for r in rows {
                    out.push(r?);
                }
            }
            Ok(out)
        })
    }

    pub fn mark_snapshots_stale(
        &self,
        zone: Option<ContextZone>,
        scope: Option<&str>,
    ) -> Result<usize> {
        let mut clauses: Vec<String> = Vec::new();
        let mut values: Vec<SqlValue> = Vec::new();
        if let Some(z) = zone {
            clauses.push("zone = ?".to_string());
            values.push(SqlValue::Text(z.as_str().to_string()));
        }
        if let Some(sc) = scope.map(str::trim).filter(|s| !s.is_empty()) {
            clauses.push("scope = ?".to_string());
            values.push(SqlValue::Text(sc.to_string()));
        }
        let where_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", clauses.join(" AND "))
        };
        let sql = format!("UPDATE continuity_snapshots SET stale = 1 {where_sql}");
        self.with_writer(|conn| {
            let affected = conn.execute(&sql, params_from_iter(values.iter()))?;
            Ok(affected)
        })
    }

    pub fn delete_continuity_snapshot(&self, snapshot_key: &str) -> Result<usize> {
        let key = snapshot_key.trim();
        if key.is_empty() {
            return Ok(0);
        }
        self.with_writer(|conn| {
            let affected = conn.execute(
                "DELETE FROM continuity_snapshots WHERE snapshot_key = ?1",
                params![key],
            )?;
            Ok(affected)
        })
    }

    pub fn delete_stale_project_snapshots(
        &self,
        active_project_keys: &[String],
    ) -> Result<usize> {
        self.with_writer(|conn| {
            if active_project_keys.is_empty() {
                let affected = conn.execute(
                    "DELETE FROM continuity_snapshots WHERE snapshot_key LIKE 'project:%'",
                    [],
                )?;
                return Ok(affected);
            }
            let ph = vec!["?"; active_project_keys.len()].join(", ");
            let sql = format!(
                "DELETE FROM continuity_snapshots
                 WHERE snapshot_key LIKE 'project:%'
                   AND snapshot_key NOT IN ({ph})"
            );
            let values: Vec<SqlValue> = active_project_keys
                .iter()
                .map(|k| SqlValue::Text(k.clone()))
                .collect();
            let affected = conn.execute(&sql, params_from_iter(values.iter()))?;
            Ok(affected)
        })
    }

    // -----------------------------------------------------------------------
    // Continuity Signals (Idempotent Ingestion Log)
    // -----------------------------------------------------------------------

    /// Default stale lease threshold (5 minutes) after which a `processing` signal is
    /// considered crashed mid-flight and may be reclaimed on retry/replay.
    pub const CONTINUITY_SIGNAL_STALE_SECONDS: i64 = 300;

    pub fn claim_continuity_signal(
        &self,
        event_id: &str,
        source_kind: &str,
        thread_id: Option<&str>,
        run_id: Option<&str>,
        agent_id: Option<&str>,
    ) -> Result<Option<ContinuitySignalRecord>> {
        self.claim_continuity_signal_at(
            event_id,
            source_kind,
            thread_id,
            run_id,
            agent_id,
            Utc::now(),
            ChronoDuration::seconds(Self::CONTINUITY_SIGNAL_STALE_SECONDS),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn claim_continuity_signal_at(
        &self,
        event_id: &str,
        source_kind: &str,
        thread_id: Option<&str>,
        run_id: Option<&str>,
        agent_id: Option<&str>,
        now: DateTime<Utc>,
        stale_after: ChronoDuration,
    ) -> Result<Option<ContinuitySignalRecord>> {
        let eid = event_id.trim();
        if eid.is_empty() {
            anyhow::bail!("continuity signal event_id cannot be empty");
        }
        let clean_source_kind = source_kind.trim().to_string();
        let now_str = now.to_rfc3339();
        let stale_cutoff = (now - stale_after).to_rfc3339();
        let id = Uuid::new_v4().to_string();
        let tid = clean_opt_str(thread_id);
        let rid = clean_opt_str(run_id);
        let aid = clean_opt_str(agent_id);

        let claimed_created_at: Option<DateTime<Utc>> = self.with_writer(|conn| {
            let inserted = conn.execute(
                "INSERT OR IGNORE INTO continuity_signals (
                    id, event_id, source_kind, thread_id, run_id, agent_id,
                    status, extracted_count, error, llm_invoked, created_at, processed_at, updated_at
                 )
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'processing', 0, NULL, 0, ?7, NULL, ?7)",
                params![id, eid, clean_source_kind, tid, rid, aid, now_str],
            )?;
            if inserted > 0 {
                return Ok(Some(now));
            }

            // Atomically reclaim rows that previously failed or whose `processing` lease is stale
            // (> stale_after), while skipping `completed`, `skipped`, and fresh `processing` rows.
            // Rotating `id` also fences any late completion/failure from the superseded worker.
            let reclaimed = conn.execute(
                "UPDATE continuity_signals
                 SET id = ?1,
                     source_kind = ?2,
                     thread_id = ?3,
                     run_id = ?4,
                     agent_id = ?5,
                     status = 'processing',
                     extracted_count = 0,
                     error = NULL,
                     llm_invoked = 0,
                     processed_at = NULL,
                     updated_at = ?6
                 WHERE event_id = ?7
                   AND (
                       status = 'failed'
                       OR (status = 'processing' AND COALESCE(updated_at, created_at) < ?8)
                   )",
                params![
                    id,
                    clean_source_kind,
                    tid,
                    rid,
                    aid,
                    now_str,
                    eid,
                    stale_cutoff,
                ],
            )?;
            if reclaimed == 0 {
                return Ok(None);
            }

            let created_str: Option<String> = conn
                .query_row(
                    "SELECT created_at FROM continuity_signals WHERE id = ?1",
                    params![id],
                    |row| row.get(0),
                )
                .optional()?;
            let created_at = created_str.as_deref().map(parse_dt).unwrap_or(now);
            Ok(Some(created_at))
        })?;

        let Some(created_at) = claimed_created_at else {
            return Ok(None);
        };

        Ok(Some(ContinuitySignalRecord {
            id,
            event_id: eid.to_string(),
            source_kind: clean_source_kind,
            thread_id: tid,
            run_id: rid,
            agent_id: aid,
            status: "processing".to_string(),
            extracted_count: 0,
            error: None,
            created_at,
            processed_at: None,
        }))
    }

    pub fn complete_continuity_signal(&self, id: &str, extracted_count: u32) -> Result<bool> {
        let now_str = Utc::now().to_rfc3339();
        self.with_writer(|conn| {
            let affected = conn.execute(
                "UPDATE continuity_signals
                 SET status = 'completed',
                     extracted_count = ?1,
                     error = NULL,
                     processed_at = ?2,
                     updated_at = ?2
                 WHERE id = ?3 AND status = 'processing'",
                params![extracted_count as i64, now_str, id],
            )?;
            Ok(affected > 0)
        })
    }

    pub fn fail_continuity_signal(&self, id: &str, error: &str) -> Result<bool> {
        let now_str = Utc::now().to_rfc3339();
        self.with_writer(|conn| {
            let affected = conn.execute(
                "UPDATE continuity_signals
                 SET status = 'failed',
                     error = ?1,
                     processed_at = ?2,
                     updated_at = ?2
                 WHERE id = ?3 AND status = 'processing'",
                params![error, now_str, id],
            )?;
            Ok(affected > 0)
        })
    }

    /// Counts recent continuity signals that actually invoked the LLM since `since`.
    /// Deterministic-only signals (`llm_invoked = 0`) are excluded so they never starve
    /// the hourly LLM extraction budget.
    #[cfg(test)]
    pub fn count_recent_continuity_signals(&self, since: DateTime<Utc>) -> Result<usize> {
        self.with_reader(|conn| {
            let count: i64 = conn.query_row(
                "SELECT COUNT(*)
                 FROM continuity_signals
                 WHERE llm_invoked = 1
                   AND COALESCE(updated_at, created_at) >= ?1",
                params![since.to_rfc3339()],
                |row| row.get(0),
            )?;
            Ok(count.max(0) as usize)
        })
    }

    /// Atomically checks the hourly LLM extraction cap against LLM-invoked continuity signals
    /// and marks `signal_id` (when provided) with `llm_invoked = 1` if permitted.
    /// Returns `Ok(true)` when the LLM call is allowed, or `Ok(false)` when rate-limited.
    pub fn try_reserve_continuity_llm_slot(
        &self,
        signal_id: Option<&str>,
        since: DateTime<Utc>,
        max_per_hour: usize,
    ) -> Result<bool> {
        let now_str = Utc::now().to_rfc3339();
        let since_str = since.to_rfc3339();
        let sid = clean_opt_str(signal_id);
        self.with_writer(|conn| {
            if max_per_hour > 0 {
                let count: i64 = conn.query_row(
                    "SELECT COUNT(*)
                     FROM continuity_signals
                     WHERE llm_invoked = 1
                       AND COALESCE(updated_at, created_at) >= ?1",
                    params![since_str],
                    |row| row.get(0),
                )?;
                if (count.max(0) as usize) >= max_per_hour {
                    return Ok(false);
                }
            }
            if let Some(ref claim_id) = sid {
                conn.execute(
                    "UPDATE continuity_signals
                     SET llm_invoked = 1, updated_at = ?1
                     WHERE id = ?2",
                    params![now_str, claim_id],
                )?;
            }
            Ok(true)
        })
    }

    // -----------------------------------------------------------------------
    // Continuity Injections (Provenance)
    // -----------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub fn record_continuity_injection(
        &self,
        run_id: Option<&str>,
        thread_id: Option<&str>,
        agent_id: &str,
        profile: InjectionProfile,
        memory_ids: &[String],
        snapshot_keys: &[String],
        token_estimate: usize,
        latency_ms: u64,
    ) -> Result<ContinuityInjectionRecord> {
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        let id = Uuid::new_v4().to_string();
        let rid = clean_opt_str(run_id);
        let tid = clean_opt_str(thread_id);
        let mem_ids_json = serde_json::to_string(memory_ids)?;
        let snap_keys_json = serde_json::to_string(snapshot_keys)?;

        self.with_writer(|conn| {
            conn.execute(
                "INSERT INTO continuity_injections (
                    id, run_id, thread_id, agent_id, profile,
                    memory_ids_json, snapshot_keys_json, token_estimate, latency_ms, created_at
                 )
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    id,
                    rid,
                    tid,
                    agent_id.trim(),
                    profile.as_str(),
                    mem_ids_json,
                    snap_keys_json,
                    token_estimate as i64,
                    latency_ms as i64,
                    now_str,
                ],
            )?;
            Ok(())
        })?;

        Ok(ContinuityInjectionRecord {
            id,
            run_id: rid,
            thread_id: tid,
            agent_id: agent_id.trim().to_string(),
            profile,
            memory_ids: memory_ids.to_vec(),
            snapshot_keys: snapshot_keys.to_vec(),
            token_estimate,
            latency_ms,
            created_at: now,
        })
    }

    pub fn list_continuity_injections_for_run(
        &self,
        run_id: &str,
    ) -> Result<Vec<ContinuityInjectionRecord>> {
        self.with_reader(|conn| {
            let sql = format!(
                "SELECT {CONTINUITY_INJECTION_COLUMNS}
                 FROM continuity_injections
                 WHERE run_id = ?1
                 ORDER BY created_at DESC"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params![run_id], row_to_continuity_injection)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })
    }

    pub fn last_injection_time_for_thread(&self, thread_id: &str) -> Result<Option<DateTime<Utc>>> {
        self.with_reader(|conn| {
            let ts: Option<String> = conn
                .query_row(
                    "SELECT created_at
                     FROM continuity_injections
                     WHERE thread_id = ?1
                     ORDER BY created_at DESC
                     LIMIT 1",
                    params![thread_id],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(ts.as_deref().map(parse_dt))
        })
    }

    // -----------------------------------------------------------------------
    // Aggregates, Open Loops, Maintenance, Wiki Sync
    // -----------------------------------------------------------------------

    pub fn count_continuity_by_category(
        &self,
        zone: Option<ContextZone>,
    ) -> Result<HashMap<String, usize>> {
        self.with_reader(|conn| {
            let mut counts = HashMap::new();
            if let Some(z) = zone {
                let mut stmt = conn.prepare(
                    "SELECT category, COUNT(*)
                     FROM continuity_memories
                     WHERE status = 'active' AND zone = ?1
                     GROUP BY category",
                )?;
                let rows = stmt.query_map(params![z.as_str()], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                })?;
                for r in rows {
                    let (cat, cnt) = r?;
                    counts.insert(cat, cnt.max(0) as usize);
                }
            } else {
                let mut stmt = conn.prepare(
                    "SELECT category, COUNT(*)
                     FROM continuity_memories
                     WHERE status = 'active'
                     GROUP BY category",
                )?;
                let rows = stmt.query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                })?;
                for r in rows {
                    let (cat, cnt) = r?;
                    counts.insert(cat, cnt.max(0) as usize);
                }
            }
            Ok(counts)
        })
    }

    pub fn count_continuity_entities(&self, zone: Option<ContextZone>) -> Result<usize> {
        self.with_reader(|conn| {
            let count: i64 = if let Some(z) = zone {
                conn.query_row(
                    "SELECT COUNT(*) FROM continuity_entities WHERE zone = ?1",
                    params![z.as_str()],
                    |row| row.get(0),
                )?
            } else {
                conn.query_row("SELECT COUNT(*) FROM continuity_entities", [], |row| {
                    row.get(0)
                })?
            };
            Ok(count.max(0) as usize)
        })
    }

    pub fn count_continuity_snapshots(&self, zone: Option<ContextZone>) -> Result<usize> {
        self.with_reader(|conn| {
            let count: i64 = if let Some(z) = zone {
                conn.query_row(
                    "SELECT COUNT(*) FROM continuity_snapshots WHERE zone = ?1",
                    params![z.as_str()],
                    |row| row.get(0),
                )?
            } else {
                conn.query_row("SELECT COUNT(*) FROM continuity_snapshots", [], |row| {
                    row.get(0)
                })?
            };
            Ok(count.max(0) as usize)
        })
    }

    pub fn list_active_open_loops(
        &self,
        zones: &[ContextZone],
        limit: usize,
    ) -> Result<Vec<ContinuityMemory>> {
        let mut sql = format!(
            "SELECT {CONTINUITY_MEMORY_COLUMNS}
             FROM continuity_memories
             WHERE category = 'goal' AND status = 'active'"
        );
        let mut values: Vec<SqlValue> = Vec::new();
        if !zones.is_empty() {
            let ph = vec!["?"; zones.len()].join(", ");
            sql.push_str(&format!(" AND zone IN ({ph})"));
            for z in zones {
                values.push(SqlValue::Text(z.as_str().to_string()));
            }
        }
        sql.push_str(
            " ORDER BY CASE WHEN due_at IS NULL THEN 1 ELSE 0 END ASC, due_at ASC, pinned DESC, salience DESC, updated_at DESC LIMIT ?",
        );
        values.push(SqlValue::Integer(limit.clamp(1, 200) as i64));

        self.with_reader(|conn| {
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params_from_iter(values.iter()), row_to_continuity_memory)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })
    }

    pub fn apply_continuity_decay_batch(
        &self,
        decay_factor: f32,
        stale_loop_days: u32,
        min_salience: f32,
    ) -> Result<(usize, usize)> {
        let factor = decay_factor.clamp(0.5, 1.0) as f64;
        let floor = min_salience.clamp(0.05, 0.95) as f64;
        let now = Utc::now();
        let decay_cutoff = (now - ChronoDuration::hours(24)).to_rfc3339();
        let stale_cutoff = (now - ChronoDuration::days(stale_loop_days.max(1) as i64)).to_rfc3339();

        self.with_writer(|conn| {
            let decayed = conn.execute(
                "UPDATE continuity_memories
                 SET salience = MAX(?1, salience * ?2)
                 WHERE status = 'active'
                   AND pinned = 0
                   AND category != 'identity'
                   AND category != 'goal'
                   AND salience > ?1
                   AND updated_at <= ?3
                   AND (last_accessed_at IS NULL OR last_accessed_at <= ?3)",
                params![floor, factor, decay_cutoff],
            )?;

            let stale_bumped = conn.execute(
                "UPDATE continuity_memories
                 SET salience = MIN(1.0, salience + 0.1)
                 WHERE status = 'active'
                   AND category = 'goal'
                   AND salience < 0.95
                   AND updated_at <= ?1",
                params![stale_cutoff],
            )?;

            Ok((decayed, stale_bumped))
        })
    }

    pub fn list_high_salience_memories_for_wiki_sync(
        &self,
        min_salience: f32,
        limit: usize,
    ) -> Result<Vec<ContinuityMemory>> {
        self.with_reader(|conn| {
            let sql = format!(
                "SELECT {CONTINUITY_MEMORY_COLUMNS}
                 FROM continuity_memories
                 WHERE status = 'active'
                   AND (pinned = 1 OR salience >= ?1)
                 ORDER BY pinned DESC, salience DESC, updated_at DESC
                 LIMIT ?2"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(
                params![min_salience.clamp(0.0, 1.0) as f64, limit.clamp(1, 200) as i64],
                row_to_continuity_memory,
            )?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })
    }
}

// ---------------------------------------------------------------------------
// Row Mappers & Helpers
// ---------------------------------------------------------------------------

fn row_to_continuity_memory(row: &Row<'_>) -> rusqlite::Result<ContinuityMemory> {
    let category_str: String = row.get(1)?;
    let zone_str: String = row.get(3)?;
    let vis_str: String = row.get(5)?;
    let tags_json: String = row.get(8)?;
    let structured_json: String = row.get(9)?;
    let status_str: String = row.get(10)?;
    let pinned_i: i64 = row.get(12)?;
    let confidence_f: f64 = row.get(13)?;
    let salience_f: f64 = row.get(14)?;
    let evidence_i: i64 = row.get(15)?;
    let access_i: i64 = row.get(16)?;
    let observed_str: String = row.get(17)?;
    let valid_from_str: String = row.get(18)?;
    let valid_to_str: Option<String> = row.get(19)?;
    let due_at_str: Option<String> = row.get(20)?;
    let last_accessed_str: Option<String> = row.get(21)?;
    let created_str: String = row.get(27)?;
    let updated_str: String = row.get(28)?;

    let tags: Vec<String> = serde_json::from_str(&tags_json).unwrap_or_default();
    let structured: serde_json::Value =
        serde_json::from_str(&structured_json).unwrap_or_else(|_| serde_json::json!({}));

    Ok(ContinuityMemory {
        id: row.get(0)?,
        category: MemoryCategory::from_str_loose(&category_str),
        subtype: row.get(2)?,
        zone: ContextZone::from_str_loose(&zone_str),
        scope: row.get(4)?,
        visibility: MemoryVisibility::from_str_loose(&vis_str),
        title: row.get(6)?,
        content: row.get(7)?,
        tags,
        structured,
        status: MemoryStatus::from_str_loose(&status_str),
        superseded_by_id: row.get(11)?,
        pinned: pinned_i != 0,
        confidence: confidence_f as f32,
        salience: salience_f as f32,
        evidence_count: evidence_i.max(0) as u32,
        access_count: access_i.max(0) as u32,
        observed_at: parse_dt(&observed_str),
        valid_from: parse_dt(&valid_from_str),
        valid_to: valid_to_str.as_deref().map(parse_dt),
        due_at: due_at_str.as_deref().map(parse_dt),
        last_accessed_at: last_accessed_str.as_deref().map(parse_dt),
        source_kind: row.get(22)?,
        source_thread_id: row.get(23)?,
        source_run_id: row.get(24)?,
        source_mission_id: row.get(25)?,
        wiki_path: row.get(26)?,
        created_at: parse_dt(&created_str),
        updated_at: parse_dt(&updated_str),
    })
}

fn row_to_continuity_entity(row: &Row<'_>) -> rusqlite::Result<ContinuityEntity> {
    let aliases_json: String = row.get(4)?;
    let zone_str: String = row.get(5)?;
    let last_seen_str: String = row.get(8)?;
    let updated_str: String = row.get(9)?;
    let aliases: Vec<String> = serde_json::from_str(&aliases_json).unwrap_or_default();

    Ok(ContinuityEntity {
        id: row.get(0)?,
        slug: row.get(1)?,
        kind: row.get(2)?,
        name: row.get(3)?,
        aliases,
        zone: ContextZone::from_str_loose(&zone_str),
        scope: row.get(6)?,
        summary: row.get(7)?,
        last_seen_at: parse_dt(&last_seen_str),
        updated_at: parse_dt(&updated_str),
    })
}

fn row_to_continuity_edge(row: &Row<'_>) -> rusqlite::Result<ContinuityEdge> {
    let weight_f: f64 = row.get(6)?;
    let created_str: String = row.get(7)?;
    Ok(ContinuityEdge {
        id: row.get(0)?,
        from_kind: row.get(1)?,
        from_id: row.get(2)?,
        relation: row.get(3)?,
        to_kind: row.get(4)?,
        to_id: row.get(5)?,
        weight: weight_f as f32,
        created_at: parse_dt(&created_str),
    })
}

fn row_to_continuity_snapshot(row: &Row<'_>) -> rusqlite::Result<ContinuitySnapshot> {
    let zone_str: String = row.get(1)?;
    let token_est: i64 = row.get(4)?;
    let cursor_str: Option<String> = row.get(5)?;
    let stale_i: i64 = row.get(6)?;
    let updated_str: String = row.get(7)?;

    Ok(ContinuitySnapshot {
        snapshot_key: row.get(0)?,
        zone: ContextZone::from_str_loose(&zone_str),
        scope: row.get(2)?,
        content_md: row.get(3)?,
        token_estimate: token_est.max(0) as usize,
        source_cursor_ts: cursor_str.as_deref().map(parse_dt),
        stale: stale_i != 0,
        updated_at: parse_dt(&updated_str),
    })
}

fn row_to_continuity_injection(row: &Row<'_>) -> rusqlite::Result<ContinuityInjectionRecord> {
    let profile_str: String = row.get(4)?;
    let mem_ids_json: String = row.get(5)?;
    let snap_keys_json: String = row.get(6)?;
    let token_est: i64 = row.get(7)?;
    let latency_i: i64 = row.get(8)?;
    let created_str: String = row.get(9)?;

    Ok(ContinuityInjectionRecord {
        id: row.get(0)?,
        run_id: row.get(1)?,
        thread_id: row.get(2)?,
        agent_id: row.get(3)?,
        profile: InjectionProfile::from_str_loose(&profile_str),
        memory_ids: serde_json::from_str(&mem_ids_json).unwrap_or_default(),
        snapshot_keys: serde_json::from_str(&snap_keys_json).unwrap_or_default(),
        token_estimate: token_est.max(0) as usize,
        latency_ms: latency_i.max(0) as u64,
        created_at: parse_dt(&created_str),
    })
}

fn like_search_continuity_memories_conn(
    conn: &Connection,
    query_text: &str,
    zones: &[ContextZone],
    statuses: &[MemoryStatus],
    limit_clamped: i64,
) -> Result<Vec<(ContinuityMemory, f32)>> {
    let trimmed = query_text.trim().to_ascii_lowercase();
    let mut clauses: Vec<String> = Vec::new();
    let mut values: Vec<SqlValue> = Vec::new();

    if !statuses.is_empty() {
        let ph = vec!["?"; statuses.len()].join(", ");
        clauses.push(format!("status IN ({ph})"));
        for st in statuses {
            values.push(SqlValue::Text(st.as_str().to_string()));
        }
    }

    if !zones.is_empty() {
        let ph = vec!["?"; zones.len()].join(", ");
        clauses.push(format!("zone IN ({ph})"));
        for z in zones {
            values.push(SqlValue::Text(z.as_str().to_string()));
        }
    }

    let tokens: Vec<String> = extract_search_tokens(&trimmed);
    if !tokens.is_empty() {
        let mut or_parts: Vec<String> = Vec::new();
        for tok in tokens.iter().take(16) {
            let pat = format!("%{tok}%");
            or_parts.push(
                "(LOWER(title) LIKE ? OR LOWER(content) LIKE ? OR LOWER(tags_text) LIKE ? OR LOWER(scope) LIKE ?)"
                    .to_string(),
            );
            for _ in 0..4 {
                values.push(SqlValue::Text(pat.clone()));
            }
        }
        clauses.push(format!("({})", or_parts.join(" OR ")));
    } else if !trimmed.is_empty() {
        let pat = format!("%{trimmed}%");
        clauses.push(
            "(LOWER(title) LIKE ? OR LOWER(content) LIKE ? OR LOWER(tags_text) LIKE ? OR LOWER(scope) LIKE ?)"
                .to_string(),
        );
        for _ in 0..4 {
            values.push(SqlValue::Text(pat.clone()));
        }
    }

    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };
    let sql = format!(
        "SELECT {CONTINUITY_MEMORY_COLUMNS}
         FROM continuity_memories
         {where_sql}
         ORDER BY pinned DESC, salience DESC, updated_at DESC
         LIMIT ?"
    );
    values.push(SqlValue::Integer(limit_clamped));

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(values.iter()), row_to_continuity_memory)?;
    let mut out = Vec::new();
    for r in rows {
        let mem = r?;
        let score = if tokens.is_empty() && trimmed.is_empty() {
            0.0
        } else {
            let title_l = mem.title.to_ascii_lowercase();
            let content_l = mem.content.to_ascii_lowercase();
            let tags_l = mem.tags.join(" ").to_ascii_lowercase();
            let mut hits = 0.0f32;
            let denom = tokens.len().max(1) as f32;
            for tok in &tokens {
                if title_l.contains(tok) {
                    hits += 1.0;
                } else if tags_l.contains(tok) {
                    hits += 0.75;
                } else if content_l.contains(tok) {
                    hits += 0.5;
                }
            }
            if hits == 0.0 && !trimmed.is_empty() && (title_l.contains(&trimmed) || content_l.contains(&trimmed)) {
                hits = 0.5;
            }
            (hits / denom).clamp(0.0, 1.0)
        };
        out.push((mem, score));
    }

    out.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.0.pinned.cmp(&a.0.pinned))
            .then_with(|| {
                b.0.salience
                    .partial_cmp(&a.0.salience)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
    });
    Ok(out)
}

/// Sanitize arbitrary user text into a safe SQLite FTS5 query string so punctuation
/// or FTS5 boolean keywords never raise SQLite syntax errors.
pub(crate) fn sanitize_fts5_query(raw: &str) -> String {
    let tokens = extract_search_tokens(raw);
    if tokens.is_empty() {
        return String::new();
    }
    tokens
        .into_iter()
        .take(16)
        .map(|t| format!("\"{t}\"*"))
        .collect::<Vec<_>>()
        .join(" OR ")
}

fn extract_search_tokens(raw: &str) -> Vec<String> {
    const MAX_TOKENS: usize = 16;
    const HEAD_CAP: usize = 8;

    let filtered: Vec<String> = raw
        .split(|c: char| !c.is_alphanumeric())
        .map(|part| part.trim().to_ascii_lowercase())
        .filter(|lower| lower.len() >= 2 && !is_stop_word(lower))
        .collect();

    let mut seen = HashSet::new();
    let mut head = Vec::new();
    for tok in &filtered {
        if seen.insert(tok.clone()) {
            head.push(tok.clone());
            if head.len() >= HEAD_CAP {
                break;
            }
        }
    }

    if filtered.len() <= HEAD_CAP {
        return head;
    }

    let mut tail_rev = Vec::new();
    for tok in filtered.iter().rev() {
        if head.len() + tail_rev.len() >= MAX_TOKENS {
            break;
        }
        if seen.insert(tok.clone()) {
            tail_rev.push(tok.clone());
        }
    }
    tail_rev.reverse();
    head.extend(tail_rev);
    head
}

fn is_stop_word(w: &str) -> bool {
    matches!(
        w,
        "the"
            | "and"
            | "for"
            | "that"
            | "this"
            | "with"
            | "from"
            | "are"
            | "was"
            | "were"
            | "have"
            | "has"
            | "had"
            | "not"
            | "but"
            | "what"
            | "when"
            | "where"
            | "which"
            | "about"
            | "into"
            | "your"
            | "our"
            | "can"
            | "could"
            | "would"
            | "should"
            | "please"
    )
}

fn normalize_string_list(items: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in items {
        let trimmed = item.trim();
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

fn normalize_slug(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for c in raw.trim().to_ascii_lowercase().chars() {
        if c.is_alphanumeric() {
            out.push(c);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    out.trim_end_matches('-').to_string()
}

fn clean_opt_str(s: Option<&str>) -> Option<String> {
    s.map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string)
}

fn normalized_word_set(s: &str) -> HashSet<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .map(|w| w.trim().to_ascii_lowercase())
        .filter(|w| w.len() >= 3 && !is_stop_word(w))
        .collect()
}

fn jaccard_similarity(a: &HashSet<String>, b: &HashSet<String>) -> f32 {
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }
    let inter = a.intersection(b).count() as f32;
    let union = a.union(b).count() as f32;
    if union == 0.0 {
        0.0
    } else {
        inter / union
    }
}

fn contains_term(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    if needle.len() >= 4 {
        return haystack.contains(needle);
    }
    // For short terms (2-3 bytes like "ai", "db", "ops", "é", "中"), require word boundaries
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(needle) {
        let abs = start + pos;
        let end = abs + needle.len();
        let left_ok = haystack[..abs]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric());
        let right_ok = haystack[end..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_alphanumeric());
        if left_ok && right_ok {
            return true;
        }
        start = abs + haystack[abs..].chars().next().map_or(1, char::len_utf8);
        if start >= haystack.len() {
            break;
        }
    }
    false
}

#[cfg(test)]
impl Database {
    pub(crate) fn set_continuity_memory_updated_at_for_test(
        &self,
        id: &str,
        updated_at: DateTime<Utc>,
    ) -> Result<()> {
        let ts = updated_at.to_rfc3339();
        self.with_writer(|conn| {
            conn.execute(
                "UPDATE continuity_memories SET updated_at = ?1, observed_at = ?1 WHERE id = ?2",
                params![ts, id],
            )?;
            Ok(())
        })
    }

    pub(crate) fn set_continuity_signal_timestamps_for_test(
        &self,
        id: &str,
        created_at: DateTime<Utc>,
        updated_at: DateTime<Utc>,
    ) -> Result<()> {
        let created_str = created_at.to_rfc3339();
        let updated_str = updated_at.to_rfc3339();
        self.with_writer(|conn| {
            conn.execute(
                "UPDATE continuity_signals SET created_at = ?1, updated_at = ?2 WHERE id = ?3",
                params![created_str, updated_str, id],
            )?;
            Ok(())
        })
    }

    pub(crate) fn set_continuity_signal_status_for_test(
        &self,
        id: &str,
        status: &str,
    ) -> Result<()> {
        self.with_writer(|conn| {
            conn.execute(
                "UPDATE continuity_signals SET status = ?1 WHERE id = ?2",
                params![status, id],
            )?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn find_entities_matching_text_handles_multibyte_utf8_aliases_without_panic() {
        let db_path = std::env::temp_dir().join(format!(
            "jarvis-db-cont-utf8-{}.db",
            Uuid::new_v4()
        ));
        let db = Database::open(&db_path).expect("open temp db");

        db.upsert_continuity_entity(
            "accent-entity",
            "topic",
            "Accent Entity",
            &["é".to_string()],
            ContextZone::Global,
            "global",
            "Entity with 2-byte UTF-8 alias",
        )
        .expect("upsert accented entity");

        db.upsert_continuity_entity(
            "cjk-entity",
            "topic",
            "CJK Entity",
            &["中".to_string()],
            ContextZone::Global,
            "global",
            "Entity with 3-byte UTF-8 alias",
        )
        .expect("upsert cjk entity");

        // Embedded inside alphanumeric runs -> must NOT panic and must NOT false-match
        let embedded_accent = db
            .find_entities_matching_text("caféa", &[], 10)
            .expect("find accented embedded");
        assert!(
            embedded_accent.is_empty(),
            "embedded 'é' in 'caféa' should not match word-bounded alias"
        );

        let embedded_cjk = db
            .find_entities_matching_text("a中b", &[], 10)
            .expect("find cjk embedded");
        assert!(
            embedded_cjk.is_empty(),
            "embedded '中' in 'a中b' should not match word-bounded alias"
        );

        // Standalone word-bounded occurrences -> must match cleanly without panic
        let bounded_accent = db
            .find_entities_matching_text("caféa é test", &[], 10)
            .expect("find accented bounded");
        assert!(bounded_accent.iter().any(|e| e.slug == "accent-entity"));

        let bounded_cjk = db
            .find_entities_matching_text("a中b 中 test", &[], 10)
            .expect("find cjk bounded");
        assert!(bounded_cjk.iter().any(|e| e.slug == "cjk-entity"));

        drop(db);
        let _ = fs::remove_file(&db_path);
        let _ = fs::remove_file(format!("{}-wal", db_path.display()));
        let _ = fs::remove_file(format!("{}-shm", db_path.display()));
    }

    #[test]
    fn extract_search_tokens_preserves_head_and_tail_tokens_for_pasted_logs() {
        let long_log = "2026-12-26 alpha01 beta02 gamma03 delta04 epsilon05 zeta06 eta07 theta08 \
                        iota09 kappa10 lambda11 mu12 nu13 xi14 omicron15 pi16 rho17 sigma18 tau19 \
                        upsilon20 phi21 chi22 psi23 omega24 \
                        How do we calibrate the quantum flux capacitor?";

        let tokens = extract_search_tokens(long_log);
        assert!(tokens.len() <= 16, "tokens should be capped at 16");
        assert!(tokens.contains(&"alpha01".to_string()), "head token preserved");
        assert!(tokens.contains(&"quantum".to_string()), "tail token 'quantum' preserved");
        assert!(tokens.contains(&"flux".to_string()), "tail token 'flux' preserved");
        assert!(tokens.contains(&"capacitor".to_string()), "tail token 'capacitor' preserved");

        let fts_q = sanitize_fts5_query(long_log);
        assert!(fts_q.contains("\"quantum\"*"));
        assert!(fts_q.contains("\"capacitor\"*"));
    }

    #[test]
    fn migration_v5_preserves_legacy_entities_and_allows_cross_zone_same_slug_f5_10() {
        let db_path = std::env::temp_dir().join(format!(
            "jarvis-db-cont-v5-upgrade-{}.db",
            Uuid::new_v4()
        ));

        // Seed a DB at v4 schema with old `slug TEXT NOT NULL UNIQUE` on continuity_entities
        // and pre-v5 continuity_signals (without `llm_invoked` or `updated_at`).
        {
            let db = Database::open(&db_path).expect("open temp db");
            let now_str = Utc::now().to_rfc3339();
            db.with_writer(|conn| {
                conn.execute_batch(
                    "DROP TABLE continuity_entities;
                     CREATE TABLE continuity_entities (
                         id TEXT PRIMARY KEY,
                         slug TEXT NOT NULL UNIQUE,
                         kind TEXT NOT NULL DEFAULT 'topic',
                         name TEXT NOT NULL,
                         aliases_json TEXT NOT NULL DEFAULT '[]',
                         zone TEXT NOT NULL DEFAULT 'global',
                         scope TEXT NOT NULL DEFAULT 'global',
                         summary TEXT NOT NULL DEFAULT '',
                         last_seen_at TEXT NOT NULL,
                         updated_at TEXT NOT NULL
                     );
                     DROP TABLE continuity_signals;
                     CREATE TABLE continuity_signals (
                         id TEXT PRIMARY KEY,
                         event_id TEXT NOT NULL UNIQUE,
                         source_kind TEXT NOT NULL,
                         thread_id TEXT,
                         run_id TEXT,
                         agent_id TEXT,
                         status TEXT NOT NULL DEFAULT 'processing',
                         extracted_count INTEGER NOT NULL DEFAULT 0,
                         error TEXT,
                         created_at TEXT NOT NULL,
                         processed_at TEXT
                     );
                     DELETE FROM schema_migrations WHERE version >= 5;",
                )?;
                conn.execute(
                    "INSERT INTO continuity_entities
                        (id, slug, kind, name, aliases_json, zone, scope, summary, last_seen_at, updated_at)
                     VALUES ('ent-legacy-alice', 'alice', 'person', 'Alice Enterprise', '[\"alice-corp\"]', 'enterprise', 'project:corp', 'Legacy enterprise Alice', ?1, ?1)",
                    params![now_str],
                )?;
                conn.execute(
                    "INSERT INTO continuity_signals
                        (id, event_id, source_kind, status, extracted_count, created_at, processed_at)
                     VALUES ('sig-legacy-1', 'evt-legacy-1', 'chat', 'completed', 0, ?1, ?1)",
                    params![now_str],
                )?;
                Ok(())
            })
            .expect("simulate v4 schema");
        }

        // Reopen to trigger v5 migration
        let db = Database::open(&db_path).expect("reopen and migrate to v5");

        // Legacy Enterprise entity must remain intact with its original UUID
        let ent_list = db
            .list_continuity_entities(Some(ContextZone::Enterprise), 10)
            .expect("list enterprise entities");
        assert_eq!(ent_list.len(), 1);
        assert_eq!(ent_list[0].id, "ent-legacy-alice");
        assert_eq!(ent_list[0].slug, "alice");
        assert_eq!(ent_list[0].summary, "Legacy enterprise Alice");

        // Upserting `slug = "alice"` in Personal must coexist with Enterprise `alice`
        let pers_alice = db
            .upsert_continuity_entity(
                "alice",
                "person",
                "Alice Personal",
                &["alice-home".to_string()],
                ContextZone::Personal,
                "global",
                "Personal friend Alice",
            )
            .expect("upsert personal alice");
        assert_ne!(pers_alice.id, "ent-legacy-alice");
        assert_eq!(pers_alice.zone, ContextZone::Personal);

        // Enterprise Alice is still untouched in Enterprise zone
        let ent_after = db
            .list_continuity_entities(Some(ContextZone::Enterprise), 10)
            .expect("list enterprise after personal upsert");
        assert_eq!(ent_after.len(), 1);
        assert_eq!(ent_after[0].id, "ent-legacy-alice");
        assert_eq!(ent_after[0].zone, ContextZone::Enterprise);
        assert_eq!(ent_after[0].summary, "Legacy enterprise Alice");

        // Legacy completed signal has llm_invoked = 0 so it does not consume hourly LLM budget
        let since = Utc::now() - ChronoDuration::hours(1);
        assert_eq!(
            db.count_recent_continuity_signals(since)
                .expect("count legacy llm signals"),
            0
        );

        drop(db);
        let _ = fs::remove_file(&db_path);
        let _ = fs::remove_file(format!("{}-wal", db_path.display()));
        let _ = fs::remove_file(format!("{}-shm", db_path.display()));
    }

    #[test]
    fn claim_continuity_signal_reclaims_failed_and_stale_processing_but_not_fresh_or_completed_f5_10() {
        let db_path = std::env::temp_dir().join(format!(
            "jarvis-db-cont-reclaim-{}.db",
            Uuid::new_v4()
        ));
        let db = Database::open(&db_path).expect("open temp db");
        let now = Utc::now();
        let stale_window = ChronoDuration::seconds(Database::CONTINUITY_SIGNAL_STALE_SECONDS);

        // 1. Failed signal MUST be reclaimed on retry
        let failed_claim = db
            .claim_continuity_signal("evt-failed", "agent_run_completed", None, None, None)
            .expect("claim evt-failed")
            .expect("initial claim succeeds");
        assert!(
            db.fail_continuity_signal(&failed_claim.id, "simulated consolidation error")
                .expect("fail signal")
        );
        let reclaimed_failed = db
            .claim_continuity_signal("evt-failed", "agent_run_completed", None, None, None)
            .expect("reclaim failed signal")
            .expect("failed signal must be reclaimed");
        assert_ne!(
            reclaimed_failed.id, failed_claim.id,
            "reclaim must rotate claim id as a fencing token"
        );
        assert_eq!(reclaimed_failed.status, "processing");
        assert!(reclaimed_failed.error.is_none());
        assert!(
            db.complete_continuity_signal(&reclaimed_failed.id, 2)
                .expect("complete reclaimed failed signal")
        );

        // 2. Fresh `processing` signal MUST NOT be reclaimed; stale (>5m) `processing` signal MUST be reclaimed
        let proc_claim = db
            .claim_continuity_signal_at(
                "evt-stale-proc",
                "agent_run_completed",
                None,
                None,
                None,
                now,
                stale_window,
            )
            .expect("claim evt-stale-proc")
            .expect("initial processing claim succeeds");

        // Fresh at +0s and +4m59s -> NOT reclaimed
        assert!(
            db.claim_continuity_signal_at(
                "evt-stale-proc",
                "agent_run_completed",
                None,
                None,
                None,
                now + ChronoDuration::seconds(299),
                stale_window,
            )
            .expect("attempt reclaim at 4m59s")
            .is_none(),
            "fresh processing signal (<5m old) must NOT be reclaimed"
        );

        // Stale at +5m01s -> IS reclaimed
        let reclaimed_stale = db
            .claim_continuity_signal_at(
                "evt-stale-proc",
                "agent_run_completed",
                None,
                None,
                None,
                now + ChronoDuration::seconds(301),
                stale_window,
            )
            .expect("attempt reclaim at 5m01s")
            .expect("stale processing signal (>5m old) must be reclaimed");
        assert_ne!(reclaimed_stale.id, proc_claim.id);

        // Old superseded worker's late completion MUST be fenced and ignored
        assert!(
            !db.complete_continuity_signal(&proc_claim.id, 99)
                .expect("old worker complete should be fenced"),
            "superseded worker id must not complete reclaimed signal"
        );
        assert!(
            db.complete_continuity_signal(&reclaimed_stale.id, 1)
                .expect("new worker complete succeeds")
        );

        // Also verify real `claim_continuity_signal` reclaims a backdated (>5m) `processing` row
        let backdated_claim = db
            .claim_continuity_signal("evt-backdated", "chat", None, None, None)
            .expect("claim evt-backdated")
            .expect("initial backdated claim");
        let six_min_ago = Utc::now() - ChronoDuration::minutes(6);
        db.set_continuity_signal_timestamps_for_test(&backdated_claim.id, six_min_ago, six_min_ago)
            .expect("backdate processing signal");
        let reclaimed_backdated = db
            .claim_continuity_signal("evt-backdated", "chat", None, None, None)
            .expect("reclaim backdated")
            .expect("backdated processing signal (>5m) must be reclaimed");
        assert_ne!(reclaimed_backdated.id, backdated_claim.id);

        // 3. Completed signal MUST NOT be reclaimed, even when older than 5m
        let completed_claim = db
            .claim_continuity_signal("evt-completed", "chat", None, None, None)
            .expect("claim evt-completed")
            .expect("initial completed claim");
        assert!(
            db.complete_continuity_signal(&completed_claim.id, 1)
                .expect("complete signal")
        );
        let two_hours_ago = Utc::now() - ChronoDuration::hours(2);
        db.set_continuity_signal_timestamps_for_test(
            &completed_claim.id,
            two_hours_ago,
            two_hours_ago,
        )
        .expect("backdate completed signal");
        assert!(
            db.claim_continuity_signal("evt-completed", "chat", None, None, None)
                .expect("attempt reclaim completed")
                .is_none(),
            "completed signal must never be reclaimed"
        );

        // 4. Skipped signal MUST NOT be reclaimed, even when older than 5m
        let skipped_claim = db
            .claim_continuity_signal("evt-skipped", "chat", None, None, None)
            .expect("claim evt-skipped")
            .expect("initial skipped claim");
        db.set_continuity_signal_status_for_test(&skipped_claim.id, "skipped")
            .expect("mark skipped");
        db.set_continuity_signal_timestamps_for_test(
            &skipped_claim.id,
            two_hours_ago,
            two_hours_ago,
        )
        .expect("backdate skipped signal");
        assert!(
            db.claim_continuity_signal("evt-skipped", "chat", None, None, None)
                .expect("attempt reclaim skipped")
                .is_none(),
            "skipped signal must never be reclaimed"
        );

        drop(db);
        let _ = fs::remove_file(&db_path);
        let _ = fs::remove_file(format!("{}-wal", db_path.display()));
        let _ = fs::remove_file(format!("{}-shm", db_path.display()));
    }
}
