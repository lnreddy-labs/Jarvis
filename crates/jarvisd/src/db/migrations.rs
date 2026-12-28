use anyhow::{Context, Result};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashSet;
use uuid::Uuid;

const MIGRATION_001: &str = include_str!("migrations/001_initial.sql");

pub(super) struct Migration {
    pub(super) version: i64,
    pub(super) name: &'static str,
    pub(super) apply: fn(&Connection) -> Result<()>,
}

const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        name: "001_initial_schema",
        apply: apply_initial_schema,
    },
    Migration {
        version: 2,
        name: "002_additive_baseline",
        apply: apply_additive_migrations,
    },
    Migration {
        version: 3,
        name: "003_events_monotonic_seq",
        apply: apply_events_monotonic_seq,
    },
    Migration {
        version: 4,
        name: "004_event_consumer_cursors",
        apply: apply_event_consumer_cursors,
    },
    Migration {
        version: 5,
        name: "005_continuity_entity_zone_and_signals",
        apply: apply_continuity_entity_zone_and_signals,
    },
    Migration {
        version: 6,
        name: "006_swarm_worker_base_commit_sha",
        apply: apply_swarm_worker_base_commit_sha,
    },
];

pub(super) fn run_migrations(conn: &Connection) -> Result<()> {
    run_migrations_with(conn, MIGRATIONS)
}

pub(super) fn run_migrations_with(conn: &Connection, migrations: &[Migration]) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
            version INTEGER PRIMARY KEY,
            name TEXT NOT NULL,
            applied_at TEXT NOT NULL
        );",
    )
    .context("failed to initialize schema_migrations table")?;

    for migration in migrations {
        let already_applied: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM schema_migrations WHERE version = ?1",
                params![migration.version],
                |row| row.get(0),
            )
            .optional()
            .with_context(|| {
                format!(
                    "failed to query schema_migrations for v{} ({})",
                    migration.version, migration.name
                )
            })?;
        if already_applied.is_some() {
            continue;
        }

        let tx = conn.unchecked_transaction().with_context(|| {
            format!(
                "failed to start transaction for schema migration v{} ({})",
                migration.version, migration.name
            )
        })?;

        (migration.apply)(&tx).with_context(|| {
            format!(
                "failed to apply schema migration v{} ({})",
                migration.version, migration.name
            )
        })?;

        tx.execute(
            "INSERT INTO schema_migrations (version, name, applied_at) VALUES (?1, ?2, ?3)",
            params![migration.version, migration.name, Utc::now().to_rfc3339()],
        )
        .with_context(|| {
            format!(
                "failed to record schema migration v{} ({})",
                migration.version, migration.name
            )
        })?;

        tx.commit().with_context(|| {
            format!(
                "failed to commit schema migration v{} ({})",
                migration.version, migration.name
            )
        })?;
    }

    Ok(())
}

fn apply_initial_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(MIGRATION_001)
        .context("failed to apply 001_initial.sql migration")
}

fn apply_additive_migrations(conn: &Connection) -> Result<()> {
    // --- Existing v1 additive columns ---
    let thread_columns: &[(&str, &str)] = &[
        (
            "harness",
            "ALTER TABLE threads ADD COLUMN harness TEXT NOT NULL DEFAULT 'copilot'",
        ),
        (
            "harness_session_id",
            "ALTER TABLE threads ADD COLUMN harness_session_id TEXT",
        ),
        (
            "working_directory",
            "ALTER TABLE threads ADD COLUMN working_directory TEXT",
        ),
        (
            "permission_mode",
            "ALTER TABLE threads ADD COLUMN permission_mode TEXT NOT NULL DEFAULT 'manual'",
        ),
        (
            "agent_mode",
            "ALTER TABLE threads ADD COLUMN agent_mode TEXT NOT NULL DEFAULT 'interactive'",
        ),
        (
            "enabled_mcp_servers_json",
            "ALTER TABLE threads ADD COLUMN enabled_mcp_servers_json TEXT NOT NULL DEFAULT '[]'",
        ),
        ("model", "ALTER TABLE threads ADD COLUMN model TEXT"),
        (
            "context_usage_json",
            "ALTER TABLE threads ADD COLUMN context_usage_json TEXT",
        ),
    ];
    for (col_name, ddl) in thread_columns {
        ensure_column(conn, "threads", col_name, ddl)?;
    }

    let run_columns: &[(&str, &str)] = &[
        (
            "dry_run",
            "ALTER TABLE runs ADD COLUMN dry_run INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "hop_count",
            "ALTER TABLE runs ADD COLUMN hop_count INTEGER NOT NULL DEFAULT 0",
        ),
    ];
    for (col_name, ddl) in run_columns {
        ensure_column(conn, "runs", col_name, ddl)?;
    }

    ensure_column(
        conn,
        "messages",
        "reasoning_text",
        "ALTER TABLE messages ADD COLUMN reasoning_text TEXT",
    )?;
    ensure_column(
        conn,
        "messages",
        "attachments_json",
        "ALTER TABLE messages ADD COLUMN attachments_json TEXT",
    )?;
    ensure_column(
        conn,
        "messages",
        "agent_id",
        "ALTER TABLE messages ADD COLUMN agent_id TEXT",
    )?;

    // --- Existing v1 secondary tables ---
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS clarifications (
            id TEXT PRIMARY KEY,
            run_id TEXT NOT NULL,
            thread_id TEXT NOT NULL,
            parent_thread_id TEXT,
            parent_run_id TEXT,
            correlation_id TEXT NOT NULL,
            agent_id TEXT NOT NULL,
            agent_name TEXT NOT NULL,
            question TEXT NOT NULL,
            context TEXT,
            options_json TEXT NOT NULL DEFAULT '[]',
            remember_key TEXT,
            status TEXT NOT NULL DEFAULT 'pending',
            answer TEXT,
            remembered INTEGER NOT NULL DEFAULT 0,
            created_at TEXT NOT NULL,
            answered_at TEXT,
            FOREIGN KEY (run_id) REFERENCES runs(id) ON DELETE CASCADE,
            FOREIGN KEY (thread_id) REFERENCES threads(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_clarifications_status_created
            ON clarifications (status, created_at DESC);
        CREATE TABLE IF NOT EXISTS clarification_meta (
            clarification_id TEXT PRIMARY KEY,
            recommended_index INTEGER,
            mission_id TEXT,
            FOREIGN KEY (clarification_id) REFERENCES clarifications(id) ON DELETE CASCADE
        );
        CREATE TABLE IF NOT EXISTS subagent_runs (
            id TEXT PRIMARY KEY,
            subagent_id TEXT NOT NULL,
            run_id TEXT NOT NULL,
            thread_id TEXT NOT NULL,
            parent_subagent_id TEXT,
            tool_call_id TEXT,
            name TEXT NOT NULL,
            display_name TEXT NOT NULL,
            agent_type TEXT,
            execution_mode TEXT,
            model TEXT,
            description TEXT,
            prompt TEXT,
            status TEXT NOT NULL DEFAULT 'running',
            tool_calls_json TEXT NOT NULL DEFAULT '[]',
            output_text TEXT,
            reasoning_text TEXT,
            error TEXT,
            total_tool_calls INTEGER NOT NULL DEFAULT 0,
            total_tokens INTEGER,
            duration_ms INTEGER,
            started_at TEXT NOT NULL,
            finished_at TEXT,
            FOREIGN KEY (run_id) REFERENCES runs(id) ON DELETE CASCADE,
            FOREIGN KEY (thread_id) REFERENCES threads(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_subagent_runs_thread_started
            ON subagent_runs (thread_id, started_at DESC);
        CREATE INDEX IF NOT EXISTS idx_subagent_runs_status_started
            ON subagent_runs (status, started_at DESC);
        CREATE TABLE IF NOT EXISTS external_threads (
            id TEXT PRIMARY KEY,
            source TEXT NOT NULL,
            external_id TEXT NOT NULL,
            thread_id TEXT NOT NULL,
            run_id TEXT,
            agent_id TEXT NOT NULL,
            title TEXT,
            metadata_json TEXT NOT NULL DEFAULT '{}',
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            UNIQUE(source, external_id),
            FOREIGN KEY (thread_id) REFERENCES threads(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_external_threads_thread
            ON external_threads (thread_id, updated_at DESC);
        CREATE TABLE IF NOT EXISTS usage_records (
            id TEXT PRIMARY KEY,
            thread_id TEXT NOT NULL,
            run_id TEXT NOT NULL,
            agent_id TEXT NOT NULL,
            subagent_id TEXT,
            model TEXT NOT NULL,
            is_byok INTEGER NOT NULL DEFAULT 0,
            interaction_type TEXT,
            initiator TEXT,
            input_tokens INTEGER NOT NULL DEFAULT 0,
            output_tokens INTEGER NOT NULL DEFAULT 0,
            cache_read_tokens INTEGER NOT NULL DEFAULT 0,
            cache_write_tokens INTEGER NOT NULL DEFAULT 0,
            reasoning_tokens INTEGER NOT NULL DEFAULT 0,
            premium_cost REAL,
            nano_aiu REAL,
            ai_credits_status TEXT,
            duration_ms INTEGER,
            api_call_id TEXT,
            created_at TEXT NOT NULL,
            FOREIGN KEY (thread_id) REFERENCES threads(id) ON DELETE CASCADE,
            FOREIGN KEY (run_id) REFERENCES runs(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_usage_records_thread
            ON usage_records (thread_id, created_at DESC);
        CREATE INDEX IF NOT EXISTS idx_usage_records_run
            ON usage_records (run_id, created_at DESC);
        CREATE INDEX IF NOT EXISTS idx_usage_records_subagent
            ON usage_records (run_id, subagent_id, created_at DESC);
        CREATE TABLE IF NOT EXISTS secrets (
            name TEXT PRIMARY KEY,
            scope TEXT NOT NULL DEFAULT 'custom',
            description TEXT NOT NULL DEFAULT '',
            nonce BLOB NOT NULL,
            ciphertext BLOB NOT NULL,
            masked_hint TEXT NOT NULL,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS swarms (
            id TEXT PRIMARY KEY,
            title TEXT NOT NULL,
            goal TEXT NOT NULL,
            status TEXT NOT NULL DEFAULT 'active',
            coordinator_thread_id TEXT,
            working_directory TEXT,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_swarms_updated
            ON swarms (updated_at DESC);
        CREATE TABLE IF NOT EXISTS swarm_workers (
            id TEXT PRIMARY KEY,
            swarm_id TEXT NOT NULL,
            roster_name TEXT NOT NULL,
            agent_id TEXT NOT NULL,
            role TEXT NOT NULL DEFAULT 'worker',
            model TEXT,
            workspace_mode TEXT NOT NULL DEFAULT 'inherit',
            worktree_path TEXT,
            status TEXT NOT NULL DEFAULT 'waiting',
            thread_id TEXT NOT NULL,
            active_run_id TEXT,
            last_seen_seq INTEGER NOT NULL DEFAULT 0,
            last_summary TEXT,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            UNIQUE(swarm_id, roster_name),
            FOREIGN KEY (swarm_id) REFERENCES swarms(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_swarm_workers_swarm
            ON swarm_workers (swarm_id, created_at ASC);
        CREATE TABLE IF NOT EXISTS swarm_messages (
            id TEXT PRIMARY KEY,
            swarm_id TEXT NOT NULL,
            seq INTEGER NOT NULL,
            sender TEXT NOT NULL,
            mentions_json TEXT NOT NULL DEFAULT '[]',
            content TEXT NOT NULL,
            kind TEXT NOT NULL DEFAULT 'update',
            created_at TEXT NOT NULL,
            UNIQUE(swarm_id, seq),
            FOREIGN KEY (swarm_id) REFERENCES swarms(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_swarm_messages_swarm_seq
            ON swarm_messages (swarm_id, seq ASC);
        CREATE INDEX IF NOT EXISTS idx_swarms_coordinator_thread
            ON swarms (coordinator_thread_id, updated_at DESC);
        CREATE TABLE IF NOT EXISTS tasks (
            id TEXT PRIMARY KEY,
            title TEXT NOT NULL,
            notes TEXT NOT NULL DEFAULT '',
            status TEXT NOT NULL DEFAULT 'todo',
            priority TEXT NOT NULL DEFAULT 'medium',
            due_at TEXT,
            remind_at TEXT,
            reminded_at TEXT,
            project TEXT,
            tags_json TEXT NOT NULL DEFAULT '[]',
            notify_teams INTEGER NOT NULL DEFAULT 1,
            source_thread_id TEXT,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            completed_at TEXT
        );
        CREATE INDEX IF NOT EXISTS idx_tasks_status_due ON tasks(status, due_at);
        CREATE INDEX IF NOT EXISTS idx_tasks_remind ON tasks(status, remind_at, reminded_at);",
    )?;

    ensure_column(
        conn,
        "swarms",
        "coordinator_last_seen_seq",
        "ALTER TABLE swarms ADD COLUMN coordinator_last_seen_seq INTEGER NOT NULL DEFAULT 0",
    )?;

    // --- Phase 2 & Phase 3 Tables (created BEFORE additive FK columns for PRAGMA foreign_keys = ON) ---
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS missions (
            id TEXT PRIMARY KEY,
            title TEXT NOT NULL,
            goal TEXT NOT NULL,
            mode TEXT NOT NULL DEFAULT 'single',
            status TEXT NOT NULL DEFAULT 'queued',
            source TEXT NOT NULL DEFAULT 'chat',
            source_ref TEXT,
            idempotency_key TEXT,
            owner_agent_id TEXT NOT NULL DEFAULT 'jarvis',
            coordinator_thread_id TEXT REFERENCES threads(id) ON DELETE SET NULL,
            swarm_id TEXT REFERENCES swarms(id) ON DELETE SET NULL,
            working_directory TEXT,
            model TEXT,
            autonomy_tier TEXT NOT NULL DEFAULT 'recommend',
            priority TEXT NOT NULL DEFAULT 'normal',
            budget_json TEXT NOT NULL DEFAULT '{}',
            usage_json TEXT NOT NULL DEFAULT '{}',
            elapsed_active_ms INTEGER NOT NULL DEFAULT 0,
            resumed_at TEXT,
            pause_reason TEXT,
            budget_breach_json TEXT,
            summary TEXT,
            error TEXT,
            correlation_id TEXT NOT NULL,
            metadata_json TEXT NOT NULL DEFAULT '{}',
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            started_at TEXT,
            finished_at TEXT
        );
        CREATE UNIQUE INDEX IF NOT EXISTS idx_missions_idempotency_key
            ON missions (idempotency_key)
            WHERE idempotency_key IS NOT NULL;
        CREATE INDEX IF NOT EXISTS idx_missions_status_updated
            ON missions (status, updated_at DESC);
        CREATE INDEX IF NOT EXISTS idx_missions_owner_status
            ON missions (owner_agent_id, status, updated_at DESC);
        CREATE INDEX IF NOT EXISTS idx_missions_coordinator_thread
            ON missions (coordinator_thread_id)
            WHERE coordinator_thread_id IS NOT NULL;
        CREATE INDEX IF NOT EXISTS idx_missions_swarm_id
            ON missions (swarm_id)
            WHERE swarm_id IS NOT NULL;
        CREATE INDEX IF NOT EXISTS idx_missions_correlation
            ON missions (correlation_id);

        CREATE TABLE IF NOT EXISTS mission_steps (
            id TEXT PRIMARY KEY,
            mission_id TEXT NOT NULL REFERENCES missions(id) ON DELETE CASCADE,
            step_index INTEGER NOT NULL DEFAULT 0,
            step_kind TEXT NOT NULL DEFAULT 'turn',
            title TEXT NOT NULL,
            agent_id TEXT NOT NULL,
            archetype TEXT,
            roster_name TEXT,
            status TEXT NOT NULL DEFAULT 'pending',
            thread_id TEXT REFERENCES threads(id) ON DELETE SET NULL,
            run_id TEXT REFERENCES runs(id) ON DELETE SET NULL,
            swarm_worker_id TEXT REFERENCES swarm_workers(id) ON DELETE SET NULL,
            model TEXT,
            tool_calls_count INTEGER NOT NULL DEFAULT 0,
            summary TEXT,
            error TEXT,
            started_at TEXT,
            finished_at TEXT,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_mission_steps_mission_order
            ON mission_steps (mission_id, step_index ASC, created_at ASC);
        CREATE INDEX IF NOT EXISTS idx_mission_steps_run
            ON mission_steps (run_id)
            WHERE run_id IS NOT NULL;
        CREATE INDEX IF NOT EXISTS idx_mission_steps_swarm_worker
            ON mission_steps (swarm_worker_id)
            WHERE swarm_worker_id IS NOT NULL;

        CREATE TABLE IF NOT EXISTS mission_deliverables (
            id TEXT PRIMARY KEY,
            mission_id TEXT NOT NULL REFERENCES missions(id) ON DELETE CASCADE,
            step_id TEXT REFERENCES mission_steps(id) ON DELETE SET NULL,
            run_id TEXT REFERENCES runs(id) ON DELETE SET NULL,
            thread_id TEXT REFERENCES threads(id) ON DELETE SET NULL,
            agent_id TEXT,
            kind TEXT NOT NULL DEFAULT 'markdown_report',
            title TEXT NOT NULL,
            summary TEXT,
            content TEXT,
            file_path TEXT,
            uri TEXT,
            mime_type TEXT,
            size_bytes INTEGER,
            checksum_sha256 TEXT,
            status TEXT NOT NULL DEFAULT 'ready',
            metadata_json TEXT NOT NULL DEFAULT '{}',
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_mission_deliverables_mission_created
            ON mission_deliverables (mission_id, created_at DESC);
        CREATE INDEX IF NOT EXISTS idx_mission_deliverables_status
            ON mission_deliverables (mission_id, status);

        CREATE TABLE IF NOT EXISTS mission_events (
            id TEXT PRIMARY KEY,
            mission_id TEXT NOT NULL REFERENCES missions(id) ON DELETE CASCADE,
            seq INTEGER NOT NULL,
            kind TEXT NOT NULL,
            actor TEXT NOT NULL DEFAULT 'system',
            from_status TEXT,
            to_status TEXT,
            run_id TEXT,
            step_id TEXT,
            summary TEXT NOT NULL,
            payload_json TEXT NOT NULL DEFAULT '{}',
            created_at TEXT NOT NULL,
            UNIQUE(mission_id, seq)
        );
        CREATE INDEX IF NOT EXISTS idx_mission_events_mission_seq
            ON mission_events (mission_id, seq ASC);

        CREATE TABLE IF NOT EXISTS idempotency_records (
            key TEXT PRIMARY KEY,
            scope TEXT NOT NULL,
            resource_type TEXT NOT NULL,
            resource_id TEXT NOT NULL,
            request_hash TEXT,
            response_json TEXT,
            created_at TEXT NOT NULL,
            expires_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_idempotency_records_expires
            ON idempotency_records (expires_at ASC);

        CREATE TABLE IF NOT EXISTS standing_rules (
            id TEXT PRIMARY KEY,
            agent_id TEXT,
            tool_pattern TEXT NOT NULL,
            category TEXT,
            resource_pattern TEXT,
            max_risk TEXT NOT NULL DEFAULT 'medium',
            enabled INTEGER NOT NULL DEFAULT 1,
            note TEXT,
            created_at TEXT NOT NULL,
            expires_at TEXT,
            last_matched_at TEXT,
            match_count INTEGER NOT NULL DEFAULT 0
        );
        CREATE INDEX IF NOT EXISTS idx_standing_rules_agent_enabled
            ON standing_rules (agent_id, enabled, created_at DESC);

        CREATE TABLE IF NOT EXISTS approval_relay_tokens (
            token_hash TEXT PRIMARY KEY,
            approval_id TEXT NOT NULL,
            action TEXT NOT NULL,
            channel TEXT NOT NULL,
            expires_at TEXT NOT NULL,
            consumed_at TEXT,
            created_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_approval_relay_tokens_approval
            ON approval_relay_tokens (approval_id, created_at DESC);
        CREATE INDEX IF NOT EXISTS idx_approval_relay_tokens_expires
            ON approval_relay_tokens (expires_at ASC);",
    )?;

    // --- Additive nullable FK & metadata columns on existing tables ---
    ensure_column(
        conn,
        "threads",
        "mission_id",
        "ALTER TABLE threads ADD COLUMN mission_id TEXT REFERENCES missions(id) ON DELETE SET NULL",
    )?;
    ensure_column(
        conn,
        "runs",
        "mission_id",
        "ALTER TABLE runs ADD COLUMN mission_id TEXT REFERENCES missions(id) ON DELETE SET NULL",
    )?;
    ensure_column(
        conn,
        "runs",
        "mission_step_id",
        "ALTER TABLE runs ADD COLUMN mission_step_id TEXT REFERENCES mission_steps(id) ON DELETE SET NULL",
    )?;
    ensure_column(
        conn,
        "swarms",
        "mission_id",
        "ALTER TABLE swarms ADD COLUMN mission_id TEXT REFERENCES missions(id) ON DELETE SET NULL",
    )?;
    ensure_column(
        conn,
        "swarm_workers",
        "archetype",
        "ALTER TABLE swarm_workers ADD COLUMN archetype TEXT",
    )?;
    ensure_column(
        conn,
        "tasks",
        "mission_id",
        "ALTER TABLE tasks ADD COLUMN mission_id TEXT REFERENCES missions(id) ON DELETE SET NULL",
    )?;
    ensure_column(
        conn,
        "events",
        "mission_id",
        "ALTER TABLE events ADD COLUMN mission_id TEXT",
    )?;
    ensure_column(
        conn,
        "approvals",
        "risk",
        "ALTER TABLE approvals ADD COLUMN risk TEXT",
    )?;
    ensure_column(
        conn,
        "approvals",
        "category",
        "ALTER TABLE approvals ADD COLUMN category TEXT",
    )?;

    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_threads_mission
            ON threads (mission_id) WHERE mission_id IS NOT NULL;
         CREATE INDEX IF NOT EXISTS idx_runs_mission_started
            ON runs (mission_id, started_at DESC) WHERE mission_id IS NOT NULL;
         CREATE UNIQUE INDEX IF NOT EXISTS idx_swarms_mission
            ON swarms (mission_id) WHERE mission_id IS NOT NULL;
         CREATE INDEX IF NOT EXISTS idx_tasks_mission
            ON tasks (mission_id) WHERE mission_id IS NOT NULL;
         CREATE INDEX IF NOT EXISTS idx_events_mission_created
            ON events (mission_id, created_at DESC) WHERE mission_id IS NOT NULL;",
    )?;

    backfill_legacy_swarms_to_missions(conn)?;

    // --- Continuity Engine Tables (Layer 0) ---
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS continuity_memories (
            id TEXT PRIMARY KEY,
            category TEXT NOT NULL,
            subtype TEXT NOT NULL DEFAULT '',
            zone TEXT NOT NULL DEFAULT 'global',
            scope TEXT NOT NULL DEFAULT 'global',
            visibility TEXT NOT NULL DEFAULT 'orchestrator',
            title TEXT NOT NULL,
            content TEXT NOT NULL,
            tags_json TEXT NOT NULL DEFAULT '[]',
            tags_text TEXT NOT NULL DEFAULT '',
            structured_json TEXT NOT NULL DEFAULT '{}',
            status TEXT NOT NULL DEFAULT 'active',
            superseded_by_id TEXT,
            pinned INTEGER NOT NULL DEFAULT 0,
            confidence REAL NOT NULL DEFAULT 0.8,
            salience REAL NOT NULL DEFAULT 0.6,
            evidence_count INTEGER NOT NULL DEFAULT 1,
            access_count INTEGER NOT NULL DEFAULT 0,
            observed_at TEXT NOT NULL,
            valid_from TEXT NOT NULL,
            valid_to TEXT,
            due_at TEXT,
            last_accessed_at TEXT,
            source_kind TEXT NOT NULL DEFAULT 'manual',
            source_thread_id TEXT,
            source_run_id TEXT,
            source_mission_id TEXT,
            wiki_path TEXT,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_continuity_memories_cat_status_zone
            ON continuity_memories (category, status, zone);
        CREATE INDEX IF NOT EXISTS idx_continuity_memories_scope_status
            ON continuity_memories (scope, status);
        CREATE INDEX IF NOT EXISTS idx_continuity_memories_due
            ON continuity_memories (due_at);

        CREATE TABLE IF NOT EXISTS continuity_entities (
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
        CREATE INDEX IF NOT EXISTS idx_continuity_entities_slug
            ON continuity_entities (slug);

        CREATE TABLE IF NOT EXISTS continuity_edges (
            id TEXT PRIMARY KEY,
            from_kind TEXT NOT NULL,
            from_id TEXT NOT NULL,
            relation TEXT NOT NULL,
            to_kind TEXT NOT NULL,
            to_id TEXT NOT NULL,
            weight REAL NOT NULL DEFAULT 1.0,
            created_at TEXT NOT NULL,
            UNIQUE(from_kind, from_id, relation, to_kind, to_id)
        );
        CREATE INDEX IF NOT EXISTS idx_continuity_edges_from
            ON continuity_edges (from_kind, from_id);
        CREATE INDEX IF NOT EXISTS idx_continuity_edges_to
            ON continuity_edges (to_kind, to_id);

        CREATE TABLE IF NOT EXISTS continuity_snapshots (
            snapshot_key TEXT PRIMARY KEY,
            zone TEXT NOT NULL DEFAULT 'global',
            scope TEXT NOT NULL DEFAULT 'global',
            content_md TEXT NOT NULL DEFAULT '',
            token_estimate INTEGER NOT NULL DEFAULT 0,
            source_cursor_ts TEXT,
            stale INTEGER NOT NULL DEFAULT 0,
            updated_at TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS continuity_signals (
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
        CREATE INDEX IF NOT EXISTS idx_continuity_signals_event
            ON continuity_signals (event_id);

        CREATE TABLE IF NOT EXISTS continuity_injections (
            id TEXT PRIMARY KEY,
            run_id TEXT,
            thread_id TEXT,
            agent_id TEXT NOT NULL,
            profile TEXT NOT NULL,
            memory_ids_json TEXT NOT NULL DEFAULT '[]',
            snapshot_keys_json TEXT NOT NULL DEFAULT '[]',
            token_estimate INTEGER NOT NULL DEFAULT 0,
            latency_ms INTEGER NOT NULL DEFAULT 0,
            created_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_continuity_injections_run
            ON continuity_injections (run_id);
        CREATE INDEX IF NOT EXISTS idx_continuity_injections_thread_created
            ON continuity_injections (thread_id, created_at DESC);",
    )?;

    // FTS5 virtual table + sync triggers (handled gracefully in case SQLite lacks FTS5)
    if let Err(err) = conn.execute_batch(
        "CREATE VIRTUAL TABLE IF NOT EXISTS continuity_memories_fts USING fts5(
            title,
            content,
            tags_text,
            scope,
            content='continuity_memories',
            content_rowid='rowid'
        );
        CREATE TRIGGER IF NOT EXISTS continuity_memories_ai AFTER INSERT ON continuity_memories BEGIN
            INSERT INTO continuity_memories_fts(rowid, title, content, tags_text, scope)
            VALUES (new.rowid, new.title, new.content, new.tags_text, new.scope);
        END;
        CREATE TRIGGER IF NOT EXISTS continuity_memories_ad AFTER DELETE ON continuity_memories BEGIN
            INSERT INTO continuity_memories_fts(continuity_memories_fts, rowid, title, content, tags_text, scope)
            VALUES ('delete', old.rowid, old.title, old.content, old.tags_text, old.scope);
        END;
        CREATE TRIGGER IF NOT EXISTS continuity_memories_au AFTER UPDATE OF title, content, tags_text, scope ON continuity_memories BEGIN
            INSERT INTO continuity_memories_fts(continuity_memories_fts, rowid, title, content, tags_text, scope)
            VALUES ('delete', old.rowid, old.title, old.content, old.tags_text, old.scope);
            INSERT INTO continuity_memories_fts(rowid, title, content, tags_text, scope)
            VALUES (new.rowid, new.title, new.content, new.tags_text, new.scope);
        END;",
    ) {
        tracing::warn!(error = %err, "SQLite FTS5 unavailable for continuity_memories_fts; falling back to LIKE search");
    }

    Ok(())
}

fn apply_events_monotonic_seq(conn: &Connection) -> Result<()> {
    ensure_column(
        conn,
        "events",
        "seq",
        "ALTER TABLE events ADD COLUMN seq INTEGER",
    )?;
    conn.execute_batch(
        "UPDATE events SET seq = rowid WHERE seq IS NULL;
         CREATE UNIQUE INDEX IF NOT EXISTS idx_events_seq ON events(seq);",
    )
    .context("failed to backfill events.seq and create idx_events_seq")?;
    Ok(())
}

fn apply_event_consumer_cursors(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS event_consumer_cursors (
            consumer_id TEXT PRIMARY KEY,
            last_seq INTEGER NOT NULL,
            updated_at TEXT NOT NULL
        );",
    )
    .context("failed to create event_consumer_cursors table")?;
    Ok(())
}

fn apply_continuity_entity_zone_and_signals(conn: &Connection) -> Result<()> {
    // 1. Rebuild `continuity_entities` with composite `UNIQUE(zone, slug)` so entities with the
    //    same slug in different zones (e.g. `Enterprise` vs `Personal`) coexist cleanly without
    //    overwriting each other's zone, while preserving all existing rows and UUID primary keys
    //    referenced by `continuity_edges`.
    conn.execute_batch(
        "DROP TABLE IF EXISTS continuity_entities_new;
         CREATE TABLE continuity_entities_new (
             id TEXT PRIMARY KEY,
             slug TEXT NOT NULL,
             kind TEXT NOT NULL DEFAULT 'topic',
             name TEXT NOT NULL,
             aliases_json TEXT NOT NULL DEFAULT '[]',
             zone TEXT NOT NULL DEFAULT 'global',
             scope TEXT NOT NULL DEFAULT 'global',
             summary TEXT NOT NULL DEFAULT '',
             last_seen_at TEXT NOT NULL,
             updated_at TEXT NOT NULL,
             UNIQUE(zone, slug)
         );
         INSERT INTO continuity_entities_new (
             id, slug, kind, name, aliases_json, zone, scope, summary, last_seen_at, updated_at
         )
         SELECT id, slug, kind, name, aliases_json, zone, scope, summary, last_seen_at, updated_at
         FROM continuity_entities;
         DROP TABLE continuity_entities;
         ALTER TABLE continuity_entities_new RENAME TO continuity_entities;
         CREATE INDEX IF NOT EXISTS idx_continuity_entities_zone_slug
             ON continuity_entities (zone, slug);
         CREATE INDEX IF NOT EXISTS idx_continuity_entities_slug
             ON continuity_entities (slug);",
    )
    .context("failed to migrate continuity_entities to UNIQUE(zone, slug)")?;

    // 2. Track whether a signal actually invoked the LLM (`llm_invoked`) and when its claim/state
    //    was last updated (`updated_at`) so hourly LLM caps only count LLM-executed signals and
    //    stale `processing` signals (>5m) can be atomically reclaimed.
    ensure_column(
        conn,
        "continuity_signals",
        "llm_invoked",
        "ALTER TABLE continuity_signals ADD COLUMN llm_invoked INTEGER NOT NULL DEFAULT 0",
    )?;
    ensure_column(
        conn,
        "continuity_signals",
        "updated_at",
        "ALTER TABLE continuity_signals ADD COLUMN updated_at TEXT",
    )?;
    conn.execute_batch(
        "UPDATE continuity_signals
         SET updated_at = COALESCE(processed_at, created_at)
         WHERE updated_at IS NULL;
         CREATE INDEX IF NOT EXISTS idx_continuity_signals_llm_updated
             ON continuity_signals (llm_invoked, updated_at);",
    )
    .context("failed to backfill continuity_signals.updated_at and create index")?;

    Ok(())
}

fn apply_swarm_worker_base_commit_sha(conn: &Connection) -> Result<()> {
    ensure_column(
        conn,
        "swarm_workers",
        "base_commit_sha",
        "ALTER TABLE swarm_workers ADD COLUMN base_commit_sha TEXT",
    )?;
    Ok(())
}

/// Idempotent legacy `swarms -> missions` backfill (`WHERE mission_id IS NULL`).
/// Leaves standalone chat threads (`mission_id IS NULL`) and standalone tasks completely untouched.
pub(super) fn backfill_legacy_swarms_to_missions(conn: &Connection) -> Result<usize> {
    struct LegacySwarmRow {
        id: String,
        title: String,
        goal: String,
        status: String,
        coordinator_thread_id: Option<String>,
        working_directory: Option<String>,
        created_at: String,
        updated_at: String,
    }

    struct LegacyWorkerRow {
        id: String,
        roster_name: String,
        agent_id: String,
        archetype: Option<String>,
        role: String,
        model: Option<String>,
        status: String,
        thread_id: String,
        active_run_id: Option<String>,
        last_summary: Option<String>,
        created_at: String,
        updated_at: String,
    }

    let legacy_swarms: Vec<LegacySwarmRow> = {
        let mut stmt = conn.prepare(
            "SELECT id, title, goal, status, coordinator_thread_id, working_directory, created_at, updated_at
             FROM swarms
             WHERE mission_id IS NULL
             ORDER BY created_at ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(LegacySwarmRow {
                id: row.get(0)?,
                title: row.get(1)?,
                goal: row.get(2)?,
                status: row.get(3)?,
                coordinator_thread_id: row.get(4)?,
                working_directory: row.get(5)?,
                created_at: row.get(6)?,
                updated_at: row.get(7)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        out
    };

    if legacy_swarms.is_empty() {
        return Ok(0);
    }

    let now_str = Utc::now().to_rfc3339();
    let mut migrated = 0usize;

    for swarm in legacy_swarms {
        let mission_id = Uuid::new_v4().to_string();
        let correlation_id = Uuid::new_v4().to_string();
        let (mission_status, pause_reason, finished_at): (&str, Option<&str>, Option<&str>) =
            match swarm.status.trim().to_ascii_lowercase().as_str() {
                "active" => ("running", None, None),
                "paused" => ("interrupted", Some("Migrated from paused swarm"), None),
                "completed" => ("completed", None, Some(swarm.updated_at.as_str())),
                "failed" => ("failed", None, Some(swarm.updated_at.as_str())),
                _ => ("interrupted", Some("Migrated from legacy swarm"), None),
            };

        // Only keep coordinator_thread_id if the referenced thread still exists (FK safety).
        let valid_coord_tid: Option<String> = match swarm.coordinator_thread_id.as_deref() {
            Some(tid) if !tid.trim().is_empty() => {
                let exists: i64 = conn.query_row(
                    "SELECT COUNT(1) FROM threads WHERE id = ?1",
                    params![tid],
                    |row| row.get(0),
                )?;
                (exists > 0).then(|| tid.to_string())
            }
            _ => None,
        };

        conn.execute(
            "INSERT INTO missions (
                id, title, goal, mode, status, source, source_ref, owner_agent_id,
                coordinator_thread_id, swarm_id, working_directory, autonomy_tier, priority,
                budget_json, usage_json, elapsed_active_ms, pause_reason, correlation_id,
                metadata_json, created_at, updated_at, started_at, finished_at
             )
             VALUES (
                ?1, ?2, ?3, 'swarm', ?4, 'chat', ?5, 'jarvis',
                ?6, ?7, ?8, 'recommend', 'normal',
                '{}', '{}', 0, ?9, ?10,
                '{\"migrated_from_swarm\":true}', ?11, ?12, ?11, ?13
             )",
            params![
                mission_id,
                swarm.title,
                swarm.goal,
                mission_status,
                format!("swarm:{}", swarm.id),
                valid_coord_tid,
                swarm.id,
                swarm.working_directory,
                pause_reason,
                correlation_id,
                swarm.created_at,
                swarm.updated_at,
                finished_at,
            ],
        )?;

        conn.execute(
            "UPDATE swarms SET mission_id = ?1 WHERE id = ?2",
            params![mission_id, swarm.id],
        )?;

        let mut linked_thread_ids: Vec<String> = Vec::new();
        if let Some(ref tid) = valid_coord_tid {
            linked_thread_ids.push(tid.clone());
        }

        let workers: Vec<LegacyWorkerRow> = {
            let mut stmt = conn.prepare(
                "SELECT id, roster_name, agent_id, archetype, role, model, status, thread_id,
                        active_run_id, last_summary, created_at, updated_at
                 FROM swarm_workers
                 WHERE swarm_id = ?1
                 ORDER BY created_at ASC",
            )?;
            let rows = stmt.query_map(params![swarm.id], |row| {
                Ok(LegacyWorkerRow {
                    id: row.get(0)?,
                    roster_name: row.get(1)?,
                    agent_id: row.get(2)?,
                    archetype: row.get(3)?,
                    role: row.get(4)?,
                    model: row.get(5)?,
                    status: row.get(6)?,
                    thread_id: row.get(7)?,
                    active_run_id: row.get(8)?,
                    last_summary: row.get(9)?,
                    created_at: row.get(10)?,
                    updated_at: row.get(11)?,
                })
            })?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            out
        };

        for (idx, w) in workers.into_iter().enumerate() {
            let step_id = Uuid::new_v4().to_string();
            let step_status = match w.status.trim().to_ascii_lowercase().as_str() {
                "working" => "running",
                "blocked" => "waiting_approval",
                "done" => "completed",
                "error" => "failed",
                "stopped" => "canceled",
                _ => "pending",
            };
            let thread_exists: i64 = conn.query_row(
                "SELECT COUNT(1) FROM threads WHERE id = ?1",
                params![w.thread_id],
                |row| row.get(0),
            )?;
            let valid_worker_tid = (thread_exists > 0).then(|| w.thread_id.clone());
            if let Some(ref tid) = valid_worker_tid {
                linked_thread_ids.push(tid.clone());
            }
            let valid_run_id: Option<String> = match w.active_run_id.as_deref() {
                Some(rid) if !rid.trim().is_empty() => {
                    let exists: i64 = conn.query_row(
                        "SELECT COUNT(1) FROM runs WHERE id = ?1",
                        params![rid],
                        |row| row.get(0),
                    )?;
                    (exists > 0).then(|| rid.to_string())
                }
                _ => None,
            };

            let title = if w.role.trim().is_empty() {
                format!("@{}", w.roster_name)
            } else {
                format!("@{} ({})", w.roster_name, w.role)
            };

            conn.execute(
                "INSERT INTO mission_steps (
                    id, mission_id, step_index, step_kind, title, agent_id, archetype,
                    roster_name, status, thread_id, run_id, swarm_worker_id, model,
                    tool_calls_count, summary, created_at, updated_at
                 )
                 VALUES (?1, ?2, ?3, 'worker', ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 0, ?13, ?14, ?15)",
                params![
                    step_id,
                    mission_id,
                    (idx as i64) + 1,
                    title,
                    w.agent_id,
                    w.archetype,
                    w.roster_name,
                    step_status,
                    valid_worker_tid,
                    valid_run_id,
                    w.id,
                    w.model,
                    w.last_summary,
                    w.created_at,
                    w.updated_at,
                ],
            )?;
        }

        for tid in &linked_thread_ids {
            conn.execute(
                "UPDATE threads SET mission_id = ?1 WHERE id = ?2 AND mission_id IS NULL",
                params![mission_id, tid],
            )?;
            conn.execute(
                "UPDATE runs SET mission_id = ?1 WHERE thread_id = ?2 AND mission_id IS NULL",
                params![mission_id, tid],
            )?;
        }

        conn.execute(
            "INSERT INTO mission_events (id, mission_id, seq, kind, actor, to_status, summary, payload_json, created_at)
             VALUES (?1, ?2, 1, 'created', 'system', ?3, 'Migrated from legacy swarm', ?4, ?5)",
            params![
                Uuid::new_v4().to_string(),
                mission_id,
                mission_status,
                serde_json::json!({ "swarm_id": swarm.id }).to_string(),
                now_str,
            ],
        )?;

        migrated += 1;
    }

    Ok(migrated)
}

fn ensure_column(
    conn: &Connection,
    table: &str,
    col_name: &str,
    ddl: &str,
) -> Result<()> {
    let mut cols = HashSet::new();
    let pragma = format!("PRAGMA table_info({table})");
    let mut stmt = conn.prepare(&pragma)?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
    for r in rows {
        cols.insert(r?);
    }
    if !cols.contains(col_name) {
        conn.execute_batch(ddl)?;
    }
    Ok(())
}
