pub mod approvals;
pub mod continuity;
pub mod events;
pub mod memory;
pub mod migrations;
pub mod missions;
pub mod runs;
pub mod secrets;
pub mod standing_rules;
pub mod swarms;
pub mod tasks;
pub mod threads;
pub mod usage;

#[cfg(test)]
mod tests;

pub use tasks::parse_task_timestamp;
pub use threads::{
    derive_thread_title_from_prompt, is_generic_thread_title, sanitize_llm_thread_title,
};

use anyhow::{Context, Result};
use chrono::{DateTime, Duration as ChronoDuration, Local, NaiveDate, NaiveDateTime, TimeZone, Utc};
use jarvis_core::{
    ActionCategory, AgentUsageBreakdown, ApprovalRecord, ApprovalStatus, ArchetypeId,
    AttachmentRecord, AutonomyTier, BudgetBreachInfo, BusEvent, ClarificationRecord,
    ContextUsageSnapshot, CorrelationContext, CreateMissionDeliverableRequest,
    CreateStandingRuleRequest, CreateTaskItem, DailyUsageBucket, DeliverableKind,
    DeliverableStatus, EventKind, ExternalThreadRecord, GlobalUsageResponse, MessageRecord,
    MissionBudget, MissionDeliverable, MissionEventRecord, MissionMode, MissionRecord,
    MissionSource, MissionStatus, MissionStepKind, MissionStepRecord, MissionStepStatus,
    MissionUsageBreakdown, MissionUsageSnapshot, ModelUsageBreakdown, RiskLevel, RunRecord,
    RunStatus, StandingRuleRecord, SubagentRunRecord, SubagentToolCallRecord, SwarmMessageRecord,
    SwarmRecord, SwarmWorkerRecord, TaskListSummary, TaskRecord, ThreadRecord,
    ThreadUsageRankItem, ThreadUsageResponse, UpdateMissionDeliverableRequest,
    UpdateStandingRuleRequest, UpdateTaskRequest, UpdateThreadRequest, UsageSummary,
};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex, TryLockError};
use uuid::Uuid;

const READ_POOL_SIZE: usize = 4;

fn is_in_memory_path(path: &Path) -> bool {
    let raw = path.to_string_lossy();
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == ":memory:" {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("file::memory:") || lower.contains("mode=memory")
}

#[derive(Debug, Clone, Default)]
pub struct CreateThreadOptions {
    pub harness: Option<String>,
    pub working_directory: Option<String>,
    pub permission_mode: Option<String>,
    pub agent_mode: Option<String>,
    pub enabled_mcp_servers: Option<Vec<String>>,
    pub model: Option<String>,
}

#[derive(Debug, Clone)]
pub struct UsageRecordInput {
    pub thread_id: String,
    pub run_id: String,
    pub agent_id: String,
    pub subagent_id: Option<String>,
    pub model: String,
    pub is_byok: bool,
    pub interaction_type: Option<String>,
    pub initiator: Option<String>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub reasoning_tokens: u64,
    pub premium_cost: Option<f64>,
    pub nano_aiu: Option<f64>,
    pub ai_credits_status: Option<String>,
    pub duration_ms: Option<u64>,
    pub api_call_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryRecord {
    pub id: String,
    pub scope: String,
    pub key: String,
    pub value: String,
    pub embedding_model: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct EncryptedSecretRow {
    pub name: String,
    pub scope: String,
    pub description: String,
    pub nonce: Vec<u8>,
    pub ciphertext: Vec<u8>,
    pub masked_hint: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Default)]
pub struct TaskQueryFilter {
    /// `"open"` (default: `todo`, `in_progress`, `waiting`), `"all"`, or an exact status.
    pub status: Option<String>,
    pub overdue_only: bool,
    pub due_before: Option<DateTime<Utc>>,
    pub due_after: Option<DateTime<Utc>>,
    pub no_due_date: bool,
    pub priority: Option<String>,
    pub project: Option<String>,
    pub tag: Option<String>,
    pub search: Option<String>,
    pub limit: Option<usize>,
}

pub struct Database {
    // Declared before `writer` so read-only connections close before the writer on drop,
    // allowing SQLite to cleanly checkpoint and release WAL sidecar files.
    readers: Vec<Mutex<Connection>>,
    reader_cursor: AtomicUsize,
    writer: Mutex<Connection>,
}

impl Database {
    pub fn open(path: &Path) -> Result<Self> {
        let in_memory = is_in_memory_path(path);
        if !in_memory {
            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() {
                    fs::create_dir_all(parent).with_context(|| {
                        format!("failed to create database directory {}", parent.display())
                    })?;
                }
            }
        }

        let writer = Connection::open(path)
            .with_context(|| format!("failed to open SQLite database at {}", path.display()))?;

        writer.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;",
        )?;

        migrations::run_migrations(&writer)
            .context("failed to apply database schema migrations")?;

        let mut readers = Vec::new();
        if !in_memory {
            let read_flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
            readers.reserve(READ_POOL_SIZE);
            for idx in 0..READ_POOL_SIZE {
                let reader = Connection::open_with_flags(path, read_flags).with_context(|| {
                    format!(
                        "failed to open SQLite WAL read-only pool connection #{idx} at {}",
                        path.display()
                    )
                })?;
                reader
                    .execute_batch(
                        "PRAGMA query_only = ON;
                         PRAGMA busy_timeout = 5000;
                         PRAGMA foreign_keys = ON;",
                    )
                    .with_context(|| {
                        format!(
                            "failed to configure SQLite WAL read-only pool connection #{idx} at {}",
                            path.display()
                        )
                    })?;
                readers.push(Mutex::new(reader));
            }
        }

        Ok(Self {
            readers,
            reader_cursor: AtomicUsize::new(0),
            writer: Mutex::new(writer),
        })
    }

    pub(crate) fn with_writer<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&mut Connection) -> Result<T>,
    {
        let mut guard = self
            .writer
            .lock()
            .map_err(|_| anyhow::anyhow!("database writer mutex poisoned"))?;
        f(&mut guard)
    }

    pub(crate) fn with_reader<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&Connection) -> Result<T>,
    {
        if self.readers.is_empty() {
            let guard = self
                .writer
                .lock()
                .map_err(|_| anyhow::anyhow!("database writer mutex poisoned"))?;
            return f(&guard);
        }

        let len = self.readers.len();
        let start = self.reader_cursor.fetch_add(1, AtomicOrdering::Relaxed) % len;
        for offset in 0..len {
            let idx = (start + offset) % len;
            match self.readers[idx].try_lock() {
                Ok(guard) => return f(&guard),
                Err(TryLockError::WouldBlock) => continue,
                Err(TryLockError::Poisoned(_)) => {
                    return Err(anyhow::anyhow!("database reader mutex #{idx} poisoned"));
                }
            }
        }

        let guard = self.readers[start]
            .lock()
            .map_err(|_| anyhow::anyhow!("database reader mutex #{start} poisoned"))?;
        f(&guard)
    }

    #[cfg(test)]
    pub(crate) fn reader_pool_size(&self) -> usize {
        self.readers.len()
    }

    /// Execute a heavy read-oriented database operation on Tokio's blocking thread pool
    /// so SQLite FTS5 searches, graph queries, and aggregations do not block Tokio workers.
    pub async fn read_blocking<F, T>(self: &Arc<Self>, f: F) -> Result<T>
    where
        F: FnOnce(&Database) -> Result<T> + Send + 'static,
        T: Send + 'static,
    {
        let db = Arc::clone(self);
        tokio::task::spawn_blocking(move || f(&db))
            .await
            .map_err(|err| anyhow::anyhow!("database blocking read task failed: {err}"))?
    }

    /// Execute a write-oriented database operation on Tokio's blocking thread pool
    /// so SQLite writer mutex acquisition and commits never block Tokio workers.
    pub async fn write_blocking<F, T>(self: &Arc<Self>, f: F) -> Result<T>
    where
        F: FnOnce(&Database) -> Result<T> + Send + 'static,
        T: Send + 'static,
    {
        let db = Arc::clone(self);
        tokio::task::spawn_blocking(move || f(&db))
            .await
            .map_err(|err| anyhow::anyhow!("database blocking write task failed: {err}"))?
    }
}

pub(super) fn parse_dt(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s)
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now())
}

pub(super) fn normalize_permission_mode(raw: Option<&str>) -> String {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("allow-all") | Some("allow_all") | Some("autopilot") | Some("auto") => {
            "allow-all".to_string()
        }
        Some("assisted") => "assisted".to_string(),
        _ => "manual".to_string(),
    }
}

pub(super) fn normalize_agent_mode(raw: Option<&str>) -> String {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("plan") => "plan".to_string(),
        Some("autopilot") => "autopilot".to_string(),
        _ => "interactive".to_string(),
    }
}

#[cfg(test)]
mod pool_tests {
    use super::*;
    use jarvis_core::{ContextZone, MemoryCategory, MemoryVisibility, UpsertContinuityMemory};
    use rusqlite::params;
    use std::path::PathBuf;
    use std::sync::Barrier;
    use std::thread;

    fn temp_pool_db_path(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!("jarvis-pool-test-{label}-{}.db", Uuid::new_v4()))
    }

    fn cleanup_db_files(path: &Path) {
        let _ = fs::remove_file(path);
        let _ = fs::remove_file(format!("{}-wal", path.display()));
        let _ = fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn file_backed_db_creates_wal_read_pool_and_supports_concurrent_reads_during_active_write() {
        let path = temp_pool_db_path("wal-concurrent");
        let db = Arc::new(Database::open(&path).expect("open file-backed db"));

        assert_eq!(db.reader_pool_size(), READ_POOL_SIZE);
        assert!(db.reader_pool_size() >= 2);

        let journal_mode: String = db
            .with_writer(|conn| {
                let mode: String = conn.query_row("PRAGMA journal_mode;", [], |r| r.get(0))?;
                Ok(mode)
            })
            .expect("query journal_mode");
        assert_eq!(journal_mode.to_ascii_lowercase(), "wal");

        let seeded = db
            .create_thread("jarvis", "WAL Concurrency Seed")
            .expect("seed thread");

        // Hold an active uncommitted write transaction on the writer connection while
        // multiple reader threads run concurrently through the WAL read-only pool.
        let write_started = Arc::new(Barrier::new(2));
        let allow_commit = Arc::new(Barrier::new(2));

        let writer_db = Arc::clone(&db);
        let b_start = Arc::clone(&write_started);
        let b_commit = Arc::clone(&allow_commit);
        let writer_handle = thread::spawn(move || {
            writer_db
                .with_writer(|conn| {
                    let tx = conn.transaction()?;
                    tx.execute(
                        "INSERT INTO memories (id, scope, key, value, updated_at)
                         VALUES (?1, 'global', 'in_flight_key', 'in_flight_val', ?2)",
                        params![Uuid::new_v4().to_string(), Utc::now().to_rfc3339()],
                    )?;
                    b_start.wait();
                    b_commit.wait();
                    tx.commit()?;
                    Ok(())
                })
                .expect("writer tx succeeds");
        });

        // Wait until the writer owns the writer mutex and has an open write transaction.
        write_started.wait();

        let reader_barrier = Arc::new(Barrier::new(READ_POOL_SIZE));
        let mut reader_handles = Vec::with_capacity(READ_POOL_SIZE);
        for _ in 0..READ_POOL_SIZE {
            let r_db = Arc::clone(&db);
            let r_bar = Arc::clone(&reader_barrier);
            let expected_id = seeded.id.clone();
            reader_handles.push(thread::spawn(move || {
                r_bar.wait();
                let threads = r_db.list_threads().expect("concurrent read threads");
                assert!(threads.iter().any(|t| t.id == expected_id));
                // Snapshot isolation: uncommitted write must not be visible yet.
                let mem_count = r_db.count_memories().expect("concurrent count memories");
                assert_eq!(mem_count, 0);
            }));
        }

        for h in reader_handles {
            h.join().expect("reader thread joined cleanly");
        }

        // Release the writer to commit and verify readers immediately see committed state.
        allow_commit.wait();
        writer_handle.join().expect("writer thread joined cleanly");

        let committed_memories = db.list_all_memories(10).expect("read committed memories");
        assert_eq!(committed_memories.len(), 1);
        assert_eq!(committed_memories[0].key, "in_flight_key");
        assert_eq!(committed_memories[0].value, "in_flight_val");

        drop(db);
        cleanup_db_files(&path);
    }

    #[test]
    fn read_only_pool_connections_reject_write_statements() {
        let path = temp_pool_db_path("readonly-reject");
        let db = Database::open(&path).expect("open file-backed db");
        assert_eq!(db.reader_pool_size(), READ_POOL_SIZE);

        for slot in 0..READ_POOL_SIZE {
            let query_only: i64 = db
                .with_reader(|conn| {
                    let v: i64 = conn.query_row("PRAGMA query_only;", [], |r| r.get(0))?;
                    Ok(v)
                })
                .expect("check PRAGMA query_only");
            assert_eq!(query_only, 1, "slot #{slot} must have PRAGMA query_only = ON");

            let insert_res = db.with_reader(|conn| {
                conn.execute(
                    "INSERT INTO memories (id, scope, key, value, updated_at)
                     VALUES (?1, 'global', 'forbidden', 'nope', ?2)",
                    params![Uuid::new_v4().to_string(), Utc::now().to_rfc3339()],
                )?;
                Ok(())
            });
            assert!(
                insert_res.is_err(),
                "slot #{slot} read-only connection must reject INSERT"
            );

            let ddl_res = db.with_reader(|conn| {
                conn.execute_batch("CREATE TABLE should_not_exist (id INTEGER PRIMARY KEY);")?;
                Ok(())
            });
            assert!(
                ddl_res.is_err(),
                "slot #{slot} read-only connection must reject CREATE TABLE"
            );
        }

        assert_eq!(db.count_memories().expect("count memories"), 0);

        drop(db);
        cleanup_db_files(&path);
    }

    #[test]
    fn in_memory_db_falls_back_to_writer_connection() {
        assert!(is_in_memory_path(Path::new(":memory:")));
        assert!(is_in_memory_path(Path::new("file::memory:?cache=shared")));
        assert!(is_in_memory_path(Path::new(
            "file:jarvis_mem?mode=memory&cache=shared"
        )));
        assert!(!is_in_memory_path(Path::new("/tmp/jarvis.db")));

        let db = Database::open(Path::new(":memory:")).expect("open :memory: db");
        assert_eq!(db.reader_pool_size(), 0);

        let thread = db
            .create_thread("jarvis", "In-Memory Fallback Thread")
            .expect("create thread in memory");
        let fetched = db
            .get_thread(&thread.id)
            .expect("get thread via fallback reader")
            .expect("thread exists");
        assert_eq!(fetched.title, "In-Memory Fallback Thread");

        db.upsert_memory_record("global", "mem_key", "mem_val")
            .expect("upsert memory");
        let listed = db.list_all_memories(10).expect("list memories via fallback");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].key, "mem_key");
    }

    #[tokio::test]
    async fn read_blocking_executes_off_thread_via_spawn_blocking() {
        let path = temp_pool_db_path("read-blocking");
        let db = Arc::new(Database::open(&path).expect("open file-backed db"));

        let saved = db
            .insert_continuity_memory(&UpsertContinuityMemory {
                category: MemoryCategory::Semantic,
                subtype: "architecture".to_string(),
                zone: ContextZone::Global,
                scope: "global".to_string(),
                visibility: Some(MemoryVisibility::Workforce),
                title: "SQLite WAL read pool".to_string(),
                content: "Heavy FTS5 continuity searches execute off-thread via spawn_blocking."
                    .to_string(),
                tags: vec!["sqlite".to_string(), "wal".to_string()],
                structured: None,
                pinned: Some(false),
                confidence: Some(0.9),
                salience: Some(0.8),
                due_at: None,
                source_kind: Some("test".to_string()),
                source_thread_id: None,
                source_run_id: None,
                source_mission_id: None,
                wiki_path: None,
                supersedes_id: None,
            })
            .expect("insert continuity memory");

        let caller_thread = thread::current().id();
        let (blocking_thread, hits) = db
            .read_blocking(|db| {
                let tid = thread::current().id();
                let res = db.fts_search_continuity_memories("WAL read pool", &[], 10)?;
                Ok((tid, res))
            })
            .await
            .expect("read_blocking succeeds");

        assert_ne!(
            blocking_thread, caller_thread,
            "read_blocking must execute on a Tokio spawn_blocking worker thread"
        );
        assert!(
            hits.iter().any(|(m, _)| m.id == saved.id),
            "FTS5 search via read_blocking must find inserted memory"
        );

        drop(db);
        cleanup_db_files(&path);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn write_blocking_does_not_starve_two_worker_runtime() {
        let path = temp_pool_db_path("write-blocking");
        let db = Arc::new(Database::open(&path).expect("open file-backed db"));

        let caller_thread = thread::current().id();
        let mut write_tasks = Vec::new();
        for idx in 0..4usize {
            let db_clone = Arc::clone(&db);
            write_tasks.push(tokio::spawn(async move {
                db_clone
                    .write_blocking(move |db| {
                        let tid = thread::current().id();
                        // Hold the writer lock across a short blocking sleep to simulate slow SQLite commit
                        db.with_writer(|conn| {
                            thread::sleep(std::time::Duration::from_millis(60));
                            conn.execute(
                                "INSERT INTO memories (id, scope, key, value, updated_at)
                                 VALUES (?1, 'global', ?2, 'ok', ?3)",
                                params![
                                    Uuid::new_v4().to_string(),
                                    format!("wb_key_{idx}"),
                                    Utc::now().to_rfc3339()
                                ],
                            )?;
                            Ok(tid)
                        })
                    })
                    .await
                    .expect("write_blocking succeeds")
            }));
        }

        // While all 4 blocking writers (> 2 worker threads) run concurrently, an async task
        // on the 2-worker Tokio runtime must keep making prompt progress without starving.
        let started = std::time::Instant::now();
        let mut ticks = 0u32;
        for _ in 0..5 {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            ticks += 1;
        }
        let elapsed = started.elapsed();
        assert_eq!(ticks, 5);
        assert!(
            elapsed < std::time::Duration::from_millis(180),
            "2-worker Tokio runtime was starved during write_blocking (elapsed={elapsed:?})"
        );

        for task in write_tasks {
            let blocking_tid = task.await.expect("write task joined");
            assert_ne!(
                blocking_tid, caller_thread,
                "write_blocking must execute off the Tokio worker thread"
            );
        }

        assert_eq!(db.count_memories().expect("count memories"), 4);

        drop(db);
        cleanup_db_files(&path);
    }
}
