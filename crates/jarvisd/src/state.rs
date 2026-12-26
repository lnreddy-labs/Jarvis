use crate::browser::BrowserManager;
use crate::bus::EventBus;
pub use crate::continuity::ContinuityPort;
#[cfg(test)]
use crate::continuity::DefaultContinuityEngine;
use crate::continuity::{ContinuityEventPublisher, ContinuityLlmPort, ContinuityWikiPort};
use crate::db::Database;
use crate::harness::{AgentHarness, HarnessAuthStatus, HarnessCustomToolSpec};
use crate::mcp_store::McpStore;
#[cfg(test)]
use crate::policy::DefaultPolicyEngine;
use crate::policy::PolicyEngine;
use crate::providers::ProviderRegistry;
use crate::secrets::SecretStore;
use crate::wiki::KnowledgeBase;
use crate::workforce::{self, EffectiveCapabilitySpec, WorkforceStatsPort};
use anyhow::{anyhow, Result};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use jarvis_core::config::{
    AutonomyConfig, ContinuityConfig, CopilotSidecarConfig, GuardrailsConfig, McpServerConfig,
    MemoryConfig, NotificationsConfig, SchedulerConfig, VoiceConfig,
};
use jarvis_core::{
    AccountQuotaResponse, AgentDefinition, AgentSummary, AutomationRecord, BudgetBreachInfo,
    CorrelationContext, HarnessStatusResponse, JarvisConfig, MissionStatus,
};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot, watch, Notify};

// ---------------------------------------------------------------------------
// Execution Cancellation & Reason Classification (Phase 2)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum CancelReason {
    UserCanceled(String),
    BudgetExceeded(BudgetBreachInfo),
}

impl CancelReason {
    pub fn display_message(&self) -> String {
        match self {
            Self::UserCanceled(msg) => {
                if msg.trim().is_empty() {
                    "Stopped by user.".to_string()
                } else {
                    msg.clone()
                }
            }
            Self::BudgetExceeded(breach) => format!(
                "Paused: mission budget exceeded ({:?}: observed {:.2} >= limit {:.2}).",
                breach.dimension, breach.observed, breach.limit
            ),
        }
    }

    pub fn is_budget_exceeded(&self) -> bool {
        matches!(self, Self::BudgetExceeded(_))
    }
}

pub struct ActiveRunCancel {
    pub thread_id: String,
    pub mission_id: Option<String>,
    pub session_id: Option<String>,
    pub cancel_tx: watch::Sender<Option<CancelReason>>,
}

pub(crate) struct CancelGuard {
    pub map: Arc<RwLock<HashMap<String, ActiveRunCancel>>>,
    pub run_id: String,
}

impl Drop for CancelGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.map.write() {
            guard.remove(&self.run_id);
        }
    }
}

pub(crate) async fn wait_canceled(rx: &mut watch::Receiver<Option<CancelReason>>) -> CancelReason {
    if let Some(reason) = rx.borrow().clone() {
        return reason;
    }
    while rx.changed().await.is_ok() {
        if let Some(reason) = rx.borrow().clone() {
            return reason;
        }
    }
    std::future::pending::<CancelReason>().await
}

// ---------------------------------------------------------------------------
// Approval & Clarification In-Memory Wakeups
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct AppToolApprovalDecision {
    pub approved: bool,
    pub note: Option<String>,
}

#[derive(Debug)]
pub enum ApprovalWakeup {
    HarnessRpc,
    InProcessTool(oneshot::Sender<AppToolApprovalDecision>),
}

#[derive(Debug)]
pub struct PendingHarnessApproval {
    pub run_id: String,
    #[allow(dead_code)]
    pub thread_id: String,
    #[allow(dead_code)]
    pub agent_id: String,
    pub wakeup: ApprovalWakeup,
}

#[derive(Debug, Clone)]
pub struct PendingHarnessClarification {
    pub run_id: String,
    #[allow(dead_code)]
    pub thread_id: String,
    #[allow(dead_code)]
    pub agent_id: String,
}

// ---------------------------------------------------------------------------
// Layer 3 -> Layer 4D ToolExecutor Port (breaks execution <-> app_tools cycle)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct AppToolCallContext {
    pub agent_id: String,
    pub thread_id: String,
    pub run_id: String,
    pub mission_id: Option<String>,
    pub correlation: CorrelationContext,
}

#[async_trait]
pub trait ToolExecutor: Send + Sync {
    fn specs_for_spec(&self, spec: &EffectiveCapabilitySpec) -> Vec<HarnessCustomToolSpec>;

    async fn execute(
        &self,
        ctx: &AppToolCallContext,
        tool_name: &str,
        arguments: &Value,
    ) -> Result<Value>;
}

// ---------------------------------------------------------------------------
// Layer 3 -> Layer 5 SchedulerPort (breaks state <-> scheduler cycle)
// ---------------------------------------------------------------------------

pub trait SchedulerPort: Send + Sync {
    fn reconcile(&self);
    fn next_run_for_agent(&self, agent: &AgentDefinition) -> Option<DateTime<Utc>>;
}

// ---------------------------------------------------------------------------
// Layer 3 Mission & Swarm Coordination State (replaces Layer 4 OnceLock globals)
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct MissionCoordinationState {
    pub coordinator_wake_locks: tokio::sync::Mutex<HashSet<String>>,
    pub worker_auto_retries: Mutex<HashMap<String, u8>>,
    pub last_idempotency_prune: Mutex<Option<Instant>>,
    pub active_watchdogs: Mutex<HashMap<String, watch::Sender<bool>>>,
    pub last_briefed_status: Mutex<HashMap<String, MissionStatus>>,
    pub active_brief_observers: Mutex<HashSet<String>>,
    pub dedup_event_rate_limit: Mutex<HashMap<String, Instant>>,
}

impl MissionCoordinationState {
    pub fn new() -> Self {
        Self::default()
    }
}

// ---------------------------------------------------------------------------
// Live-Reconfigurable RunConcurrencyLimiter (Phase 2 — Acyclic Layer 3C)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConcurrencyLane {
    /// Non-mission interactive chat (`jarvis` user replies): dedicated interactive reserve so
    /// saturated background missions never block the user from chatting with Jarvis.
    Interactive,
    /// Background Missions, automations, and swarm workers: bounded by `max_concurrent_runs`.
    Background,
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConcurrencySnapshot {
    pub active_background: usize,
    pub max_background: usize,
    pub active_interactive: usize,
    pub interactive_reserve: usize,
}

struct LimiterState {
    max_background: usize,
    active_background: usize,
    interactive_reserve: usize,
    active_interactive: usize,
}

pub struct RunConcurrencyLimiter {
    state: Mutex<LimiterState>,
    notify: Notify,
}

impl RunConcurrencyLimiter {
    pub fn new(max_background: usize, interactive_reserve: usize) -> Self {
        Self {
            state: Mutex::new(LimiterState {
                max_background: max_background.max(1),
                active_background: 0,
                interactive_reserve: interactive_reserve.max(1),
                active_interactive: 0,
            }),
            notify: Notify::new(),
        }
    }

    pub fn set_limit(&self, new_max_background: usize) {
        let clamped = new_max_background.max(1);
        if let Ok(mut st) = self.state.lock() {
            st.max_background = clamped;
        }
        self.notify.notify_waiters();
    }

    #[cfg(test)]
    pub fn snapshot(&self) -> ConcurrencySnapshot {
        let st = self.state.lock().expect("concurrency limiter poisoned");
        ConcurrencySnapshot {
            active_background: st.active_background,
            max_background: st.max_background,
            active_interactive: st.active_interactive,
            interactive_reserve: st.interactive_reserve,
        }
    }

    /// Acquire a compute slot for the requested lane. Suspends asynchronously until a slot opens.
    pub async fn acquire(self: &Arc<Self>, lane: ConcurrencyLane) -> RunPermitGuard {
        loop {
            let notified = self.notify.notified();
            {
                let mut st = self.state.lock().expect("concurrency limiter poisoned");
                match lane {
                    ConcurrencyLane::Interactive => {
                        if st.active_interactive < st.interactive_reserve {
                            st.active_interactive += 1;
                            return RunPermitGuard {
                                limiter: Arc::clone(self),
                                held_slot: Some(HeldSlot::Interactive),
                            };
                        }
                        if st.active_background < st.max_background {
                            st.active_background += 1;
                            return RunPermitGuard {
                                limiter: Arc::clone(self),
                                held_slot: Some(HeldSlot::Background),
                            };
                        }
                    }
                    ConcurrencyLane::Background => {
                        if st.active_background < st.max_background {
                            st.active_background += 1;
                            return RunPermitGuard {
                                limiter: Arc::clone(self),
                                held_slot: Some(HeldSlot::Background),
                            };
                        }
                    }
                }
            }
            notified.await;
        }
    }

    fn release(&self, slot: HeldSlot) {
        if let Ok(mut st) = self.state.lock() {
            match slot {
                HeldSlot::Interactive => {
                    st.active_interactive = st.active_interactive.saturating_sub(1);
                }
                HeldSlot::Background => {
                    st.active_background = st.active_background.saturating_sub(1);
                }
            }
        }
        self.notify.notify_waiters();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeldSlot {
    Interactive,
    Background,
}

/// RAII concurrency guard supporting deadlock-free `park()` / `resume()` across human approval
/// and clarification waits (`01-mission-schema.md` §4.2).
pub struct RunPermitGuard {
    limiter: Arc<RunConcurrencyLimiter>,
    held_slot: Option<HeldSlot>,
}

impl RunPermitGuard {
    /// Temporarily release the compute slot while blocked on a human gate (`WaitingApproval`/`WaitingInput`).
    pub fn park(&mut self) {
        if let Some(slot) = self.held_slot.take() {
            self.limiter.release(slot);
        }
    }

    /// Re-acquire a compute slot before resuming harness execution after a human gate resolves.
    pub async fn resume(&mut self, lane: ConcurrencyLane) {
        if self.held_slot.is_some() {
            return;
        }
        let fresh = self.limiter.acquire(lane).await;
        self.held_slot = fresh.held_slot;
        // Prevent double-release when `fresh` drops
        std::mem::forget(fresh);
    }
}

impl Drop for RunPermitGuard {
    fn drop(&mut self) {
        if let Some(slot) = self.held_slot.take() {
            self.limiter.release(slot);
        }
    }
}

/// RAII per-thread execution serialization guard.
/// Releases the per-thread mutex on drop and prunes the map entry when no other waiter holds a reference.
pub struct ThreadRunGuard {
    guard: Option<tokio::sync::OwnedMutexGuard<()>>,
    locks: Arc<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
    thread_id: String,
    mutex: Arc<tokio::sync::Mutex<()>>,
}

impl Drop for ThreadRunGuard {
    fn drop(&mut self) {
        let mut map = self.locks.lock().unwrap_or_else(|e| e.into_inner());
        drop(self.guard.take());
        if map
            .get(&self.thread_id)
            .is_some_and(|existing| Arc::ptr_eq(existing, &self.mutex) && Arc::strong_count(existing) == 2)
        {
            map.remove(&self.thread_id);
        }
    }
}

pub(crate) type RunPermitEntry = (Arc<tokio::sync::Mutex<RunPermitGuard>>, ConcurrencyLane);
pub(crate) type RunPermitMap = Arc<Mutex<HashMap<String, RunPermitEntry>>>;

/// RAII guard that unregisters a live run's `(RunPermitGuard, ConcurrencyLane)` handle on exit.
pub(crate) struct RunPermitRegistryGuard {
    map: RunPermitMap,
    run_id: String,
}

impl Drop for RunPermitRegistryGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.map.lock() {
            guard.remove(&self.run_id);
        }
    }
}

// ---------------------------------------------------------------------------
// Zero-Lag BudgetSignalRegistry (Phase 2 — Acyclic Layer 3C)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum BudgetSignal {
    ToolCallStarted {
        run_id: String,
        #[allow(dead_code)]
        tool_name: String,
    },
    UsageRecorded {
        run_id: String,
        input_tokens: u64,
        output_tokens: u64,
        ai_credits: Option<f64>,
        premium_requests: Option<f64>,
    },
    RunPausedForHuman {
        run_id: String,
    },
    RunResumedFromHuman {
        run_id: String,
    },
}

#[derive(Default)]
pub struct BudgetSignalRegistry {
    next_gen: std::sync::atomic::AtomicU64,
    senders: RwLock<HashMap<String, (u64, mpsc::UnboundedSender<BudgetSignal>)>>,
}

impl BudgetSignalRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, mission_id: &str) -> (u64, mpsc::UnboundedReceiver<BudgetSignal>) {
        let generation = self
            .next_gen
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel)
            .wrapping_add(1);
        let (tx, rx) = mpsc::unbounded_channel();
        if let Ok(mut guard) = self.senders.write() {
            guard.insert(mission_id.to_string(), (generation, tx));
        }
        (generation, rx)
    }

    pub fn unregister(&self, mission_id: &str) {
        if let Ok(mut guard) = self.senders.write() {
            guard.remove(mission_id);
        }
    }

    /// Removes the registered channel for `mission_id` ONLY when its generation still matches
    /// `expected_gen`, preventing a superseded watchdog exiting later from wiping out its replacement.
    pub fn unregister_if_gen(&self, mission_id: &str, expected_gen: u64) {
        if let Ok(mut guard) = self.senders.write() {
            if guard
                .get(mission_id)
                .is_some_and(|(gen, _)| *gen == expected_gen)
            {
                guard.remove(mission_id);
            }
        }
    }

    pub fn emit(&self, mission_id: &str, signal: BudgetSignal) -> bool {
        if let Ok(guard) = self.senders.read() {
            if let Some((_, tx)) = guard.get(mission_id) {
                return tx.send(signal).is_ok();
            }
        }
        false
    }
}

// ---------------------------------------------------------------------------
// AgentRuntime Shared State Container (Layer 3C)
// ---------------------------------------------------------------------------

pub struct AgentRuntime {
    pub cfg: JarvisConfig,
    pub config_path: PathBuf,
    pub mcp_store: Arc<McpStore>,
    pub secrets: Arc<SecretStore>,
    pub kb: Arc<KnowledgeBase>,
    pub db: Arc<Database>,
    pub bus: Arc<EventBus>,
    pub providers: Arc<ProviderRegistry>,
    pub harness: Arc<dyn AgentHarness>,
    pub policy: Arc<dyn PolicyEngine>,
    pub continuity: Arc<dyn ContinuityPort>,
    pub concurrency: Arc<RunConcurrencyLimiter>,
    pub budget_signals: Arc<BudgetSignalRegistry>,
    pub mission_coord: Arc<MissionCoordinationState>,
    pub tool_executor: OnceLock<Arc<dyn ToolExecutor>>,
    pub scheduler: OnceLock<Arc<dyn SchedulerPort>>,
    pub browser: Arc<BrowserManager>,
    pub agents: RwLock<HashMap<String, AgentDefinition>>,
    pub active_cancels: Arc<RwLock<HashMap<String, ActiveRunCancel>>>,
    pub thread_run_locks: Arc<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
    pub run_permits: RunPermitMap,
    pub pending_harness_approvals: Arc<RwLock<HashMap<String, PendingHarnessApproval>>>,
    pub pending_harness_clarifications: Arc<RwLock<HashMap<String, PendingHarnessClarification>>>,
    pub default_working_directory: String,
    pub live_notifications: Arc<RwLock<NotificationsConfig>>,
    pub live_scheduler: RwLock<SchedulerConfig>,
    pub live_memory: Arc<RwLock<MemoryConfig>>,
    pub live_guardrails: RwLock<GuardrailsConfig>,
    pub live_autonomy: RwLock<AutonomyConfig>,
    pub live_voice: RwLock<VoiceConfig>,
    pub live_redact_secrets: RwLock<bool>,
    pub live_default_working_directory: RwLock<String>,
    pub live_copilot: Arc<RwLock<CopilotSidecarConfig>>,
    pub live_copilot_auth: Arc<RwLock<Option<HarnessAuthStatus>>>,
    pub live_copilot_quota: RwLock<Option<(Instant, AccountQuotaResponse)>>,
    pub started_at: Instant,
}

impl AgentRuntime {
    /// Production constructor accepting injected Layer 2 ports (`PolicyEngine`, `ContinuityPort`)
    /// wired from the composition root (`main.rs`).
    #[allow(clippy::too_many_arguments)]
    pub fn new_with_services(
        cfg: JarvisConfig,
        db: Arc<Database>,
        bus: Arc<EventBus>,
        providers: Arc<ProviderRegistry>,
        harness: Arc<dyn AgentHarness>,
        policy: Arc<dyn PolicyEngine>,
        continuity: Arc<dyn ContinuityPort>,
        live_copilot: Arc<RwLock<CopilotSidecarConfig>>,
        live_copilot_auth: Arc<RwLock<Option<HarnessAuthStatus>>>,
        live_memory: Arc<RwLock<MemoryConfig>>,
        mcp_store: Arc<McpStore>,
        secrets: Arc<SecretStore>,
        kb: Arc<KnowledgeBase>,
        agents_list: Vec<AgentDefinition>,
    ) -> Self {
        let mut map = HashMap::new();
        for a in agents_list {
            map.insert(a.meta.id.clone(), a);
        }
        let default_working_directory = cfg
            .daemon
            .default_working_directory
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| {
                std::env::current_dir()
                    .ok()
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_else(|| ".".to_string())
            });
        let browser_profile_dir = Path::new(&cfg.daemon.db_path)
            .parent()
            .unwrap_or_else(|| Path::new("./data"))
            .join("chromium-profile");

        let concurrency = Arc::new(RunConcurrencyLimiter::new(
            cfg.guardrails.max_concurrent_runs,
            2,
        ));
        let budget_signals = Arc::new(BudgetSignalRegistry::new());
        let mission_coord = Arc::new(MissionCoordinationState::new());

        let live_notifications = Arc::new(RwLock::new(cfg.notifications.clone()));
        let live_scheduler = RwLock::new(cfg.scheduler.clone());
        let live_guardrails = RwLock::new(cfg.guardrails.clone());
        let live_autonomy = RwLock::new(cfg.autonomy.clone());
        let live_voice = RwLock::new(cfg.voice.clone());
        let live_redact_secrets = RwLock::new(cfg.security.redact_secrets_in_logs);
        let live_default_working_directory = RwLock::new(default_working_directory.clone());

        Self {
            cfg,
            config_path: PathBuf::from("jarvis.toml"),
            mcp_store,
            secrets,
            kb,
            db,
            bus,
            providers,
            harness,
            policy,
            continuity,
            concurrency,
            budget_signals,
            mission_coord,
            tool_executor: OnceLock::new(),
            scheduler: OnceLock::new(),
            browser: Arc::new(BrowserManager::new(browser_profile_dir)),
            agents: RwLock::new(map),
            active_cancels: Arc::new(RwLock::new(HashMap::new())),
            thread_run_locks: Arc::new(Mutex::new(HashMap::new())),
            run_permits: Arc::new(Mutex::new(HashMap::new())),
            pending_harness_approvals: Arc::new(RwLock::new(HashMap::new())),
            pending_harness_clarifications: Arc::new(RwLock::new(HashMap::new())),
            default_working_directory,
            live_notifications,
            live_scheduler,
            live_memory,
            live_guardrails,
            live_autonomy,
            live_voice,
            live_redact_secrets,
            live_default_working_directory,
            live_copilot,
            live_copilot_auth,
            live_copilot_quota: RwLock::new(None),
            started_at: Instant::now(),
        }
    }

    #[cfg(test)]
    pub fn new(
        cfg: JarvisConfig,
        db: Arc<Database>,
        bus: Arc<EventBus>,
        harness: Arc<dyn AgentHarness>,
        mcp_store: Arc<McpStore>,
        kb: Arc<KnowledgeBase>,
        agents_list: Vec<AgentDefinition>,
    ) -> Self {
        let live_copilot = Arc::new(RwLock::new(cfg.providers.copilot.clone()));
        let secrets = Arc::new(SecretStore::new_in_memory(
            Arc::clone(&db),
            cfg.secrets.scrub_subprocess_env,
        ));
        Self::new_with_copilot_cfg(
            cfg,
            db,
            bus,
            harness,
            live_copilot,
            mcp_store,
            secrets,
            kb,
            agents_list,
        )
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub fn new_with_copilot_cfg(
        cfg: JarvisConfig,
        db: Arc<Database>,
        bus: Arc<EventBus>,
        harness: Arc<dyn AgentHarness>,
        live_copilot: Arc<RwLock<CopilotSidecarConfig>>,
        mcp_store: Arc<McpStore>,
        secrets: Arc<SecretStore>,
        kb: Arc<KnowledgeBase>,
        agents_list: Vec<AgentDefinition>,
    ) -> Self {
        let live_copilot_auth = Arc::new(RwLock::new(None));
        let providers = Arc::new(ProviderRegistry::from_config(
            &cfg.providers,
            Arc::clone(&live_copilot),
            Arc::clone(&live_copilot_auth),
            Arc::clone(&harness),
            Arc::clone(&secrets),
        ));
        let policy: Arc<dyn PolicyEngine> = Arc::new(DefaultPolicyEngine::new(
            Arc::clone(&db),
            Arc::clone(&mcp_store),
        ));
        let live_memory = Arc::new(RwLock::new(cfg.memory.clone()));
        let continuity: Arc<dyn ContinuityPort> = Arc::new(DefaultContinuityEngine::new(
            Arc::clone(&db),
            Arc::clone(&bus) as Arc<dyn ContinuityEventPublisher>,
            Arc::clone(&kb) as Arc<dyn ContinuityWikiPort>,
            Arc::clone(&providers) as Arc<dyn ContinuityLlmPort>,
            Arc::clone(&live_memory),
        ));
        Self::new_with_services(
            cfg,
            db,
            bus,
            providers,
            harness,
            policy,
            continuity,
            live_copilot,
            live_copilot_auth,
            live_memory,
            mcp_store,
            secrets,
            kb,
            agents_list,
        )
    }

    pub fn with_config_path(mut self, path: PathBuf) -> Self {
        self.config_path = path;
        self
    }

    pub fn register_tool_executor(&self, executor: Arc<dyn ToolExecutor>) {
        let _ = self.tool_executor.set(executor);
    }

    pub fn register_scheduler(&self, scheduler: Arc<dyn SchedulerPort>) {
        let _ = self.scheduler.set(scheduler);
    }

    pub fn reconcile_scheduler(&self) {
        if let Some(sched) = self.scheduler.get() {
            sched.reconcile();
        }
    }

    pub fn next_run_for_agent(&self, agent: &AgentDefinition) -> Option<DateTime<Utc>> {
        self.scheduler
            .get()
            .and_then(|sched| sched.next_run_for_agent(agent))
    }

    pub fn update_live_guardrails(&self, next: GuardrailsConfig) {
        self.concurrency.set_limit(next.max_concurrent_runs);
        if let Ok(mut guard) = self.live_guardrails.write() {
            *guard = next;
        }
    }

    pub fn scheduler_config(&self) -> SchedulerConfig {
        self.live_scheduler
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| self.cfg.scheduler.clone())
    }

    pub fn memory_config(&self) -> MemoryConfig {
        self.live_memory
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| self.cfg.memory.clone())
    }

    pub fn continuity_config(&self) -> ContinuityConfig {
        self.memory_config().continuity
    }

    pub fn notifications_config(&self) -> NotificationsConfig {
        self.live_notifications
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| self.cfg.notifications.clone())
    }

    pub fn guardrails_config(&self) -> GuardrailsConfig {
        self.live_guardrails
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| self.cfg.guardrails.clone())
    }

    pub fn autonomy_config(&self) -> AutonomyConfig {
        self.live_autonomy
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| self.cfg.autonomy.clone())
    }

    pub fn voice_config(&self) -> VoiceConfig {
        self.live_voice
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| self.cfg.voice.clone())
    }

    pub fn redact_secrets_enabled(&self) -> bool {
        self.live_redact_secrets
            .read()
            .map(|g| *g)
            .unwrap_or(self.cfg.security.redact_secrets_in_logs)
    }

    pub fn current_default_working_directory(&self) -> String {
        self.live_default_working_directory
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| self.default_working_directory.clone())
    }

    pub fn copilot_config(&self) -> CopilotSidecarConfig {
        self.live_copilot
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| self.cfg.providers.copilot.clone())
    }

    pub fn cached_copilot_auth(&self) -> Option<HarnessAuthStatus> {
        self.live_copilot_auth
            .read()
            .ok()
            .and_then(|g| g.clone())
    }

    pub async fn get_account_quota(&self, force_refresh: bool) -> AccountQuotaResponse {
        let copilot_cfg = self.copilot_config();
        let is_byok = !copilot_cfg.mock_mode && copilot_cfg.active_byok().is_some();

        if is_byok {
            return AccountQuotaResponse {
                available: false,
                mode: "byok".to_string(),
                note: Some(
                    "BYOK mode active — token usage is tracked locally in SQLite. Switch to Native GitHub Copilot in Settings → Models for live account quota."
                        .to_string(),
                ),
                snapshots: Vec::new(),
                fetched_at: Utc::now(),
            };
        }

        if !force_refresh {
            if let Ok(guard) = self.live_copilot_quota.read() {
                if let Some((ts, ref cached)) = *guard {
                    if ts.elapsed() < Duration::from_secs(60)
                        && (cached.mode == "github" || cached.mode == "mock")
                    {
                        return cached.clone();
                    }
                }
            }
        }

        let fresh = match self.harness.copilot_quota().await {
            Ok(resp) => resp,
            Err(err) => AccountQuotaResponse {
                available: false,
                mode: "unavailable".to_string(),
                note: Some(format!("Unable to fetch Copilot quota: {err}")),
                snapshots: Vec::new(),
                fetched_at: Utc::now(),
            },
        };

        if let Ok(mut guard) = self.live_copilot_quota.write() {
            *guard = Some((Instant::now(), fresh.clone()));
        }
        fresh
    }

    pub fn persist_settings_to_toml(&self) -> Result<()> {
        let mut disk_cfg = if self.config_path.exists() {
            JarvisConfig::load_raw(&self.config_path).unwrap_or_else(|_| self.cfg.clone())
        } else {
            self.cfg.clone()
        };

        disk_cfg.notifications = self.notifications_config();
        disk_cfg.scheduler = self.scheduler_config();
        disk_cfg.memory = self.memory_config();
        disk_cfg.guardrails = self.guardrails_config();
        disk_cfg.autonomy = self.autonomy_config();
        disk_cfg.voice = self.voice_config();
        disk_cfg.security.redact_secrets_in_logs = self.redact_secrets_enabled();

        let cwd_default = self.current_default_working_directory();
        disk_cfg.daemon.default_working_directory = if cwd_default.trim().is_empty() {
            None
        } else {
            Some(cwd_default)
        };

        disk_cfg.providers.copilot = self.copilot_config();

        let provider_status = self.providers.status();
        disk_cfg.providers.default = provider_status.active_provider.clone();
        let active_model = provider_status.active_model.clone();
        if !active_model.trim().is_empty() {
            match provider_status.active_provider.as_str() {
                "gemini" => disk_cfg.providers.gemini.model = active_model,
                "openai_compat" => disk_cfg.providers.openai_compat.model = active_model,
                "copilot" => {
                    disk_cfg.providers.copilot.model = active_model.clone();
                    if let Ok(mut guard) = self.live_copilot.write() {
                        guard.model = active_model;
                    }
                }
                other => {
                    if let Some(custom) = disk_cfg.providers.custom.get_mut(other) {
                        custom.model = active_model;
                    }
                }
            }
        }

        disk_cfg.save(&self.config_path)
    }

    pub fn default_enabled_mcp_names(&self) -> Vec<String> {
        self.mcp_store.default_enabled_names()
    }

    pub fn default_chat_mcp_names(&self) -> Vec<String> {
        self.mcp_store
            .default_enabled_names()
            .into_iter()
            .filter(|name| !name.eq_ignore_ascii_case("playwright"))
            .collect()
    }

    pub fn mcp_servers_snapshot(&self) -> Vec<McpServerConfig> {
        self.mcp_store.list()
    }

    pub fn toggle_mcp_server(&self, id: &str, enabled: bool) -> Result<Option<McpServerConfig>> {
        self.mcp_store.toggle_server(id, enabled)
    }

    pub async fn harness_status(&self) -> HarnessStatusResponse {
        let builtin_tools = self.harness.list_builtin_tools().await.unwrap_or_default();
        HarnessStatusResponse {
            active_harness: self.harness.name().to_string(),
            capabilities: self.harness.capabilities(),
            builtin_tools,
            default_working_directory: self.current_default_working_directory(),
        }
    }

    // -----------------------------------------------------------------------
    // Workforce Registry Delegates (backed by Layer 3A `workforce::registry`)
    // -----------------------------------------------------------------------

    pub fn list_agent_summaries(&self) -> Vec<AgentSummary> {
        workforce::list_agent_summaries(&self.agents, &self.cfg.providers.default, &self.db)
    }

    pub fn get_agent(&self, agent_id: &str) -> Result<AgentDefinition> {
        let guard = self.agents.read().expect("agents rwlock poisoned");
        guard
            .get(agent_id)
            .cloned()
            .ok_or_else(|| anyhow!("agent `{agent_id}` not found"))
    }

    pub fn reload_agents(&self) -> Result<usize> {
        let count = workforce::reload_agents_map(Path::new(&self.cfg.daemon.agents_dir), &self.agents)?;
        self.reconcile_scheduler();
        Ok(count)
    }

    pub fn archive_automation_on_disk(&self, agent_id: &str, archived: bool) -> Result<AgentDefinition> {
        let def = workforce::archive_automation_on_disk(
            Path::new(&self.cfg.daemon.agents_dir),
            agent_id,
            archived,
        )?;
        let _ = self.reload_agents();
        Ok(def)
    }

    pub fn build_automation_record(&self, agent: &AgentDefinition) -> AutomationRecord {
        let runs = self.db.list_runs(250).unwrap_or_default();
        let next_run_at = self.next_run_for_agent(agent);
        let active_missions = self
            .db
            .count_active_missions_by_agent()
            .unwrap_or_default()
            .get(&agent.meta.id)
            .copied()
            .unwrap_or(0);
        workforce::build_automation_record(agent, &runs, next_run_at, active_missions)
    }

    pub fn list_automations(&self) -> Vec<AutomationRecord> {
        let agents: Vec<AgentDefinition> = {
            let guard = self.agents.read().expect("agents rwlock poisoned");
            guard
                .values()
                .filter(|a| a.meta.id != "jarvis")
                .cloned()
                .collect()
        };
        let runs = self.db.list_runs(300).unwrap_or_default();
        let active_missions = self.db.count_active_missions_by_agent().unwrap_or_default();
        let mut out: Vec<AutomationRecord> = agents
            .iter()
            .map(|a| {
                let next_run = self.next_run_for_agent(a);
                let active_count = active_missions.get(&a.meta.id).copied().unwrap_or(0);
                workforce::build_automation_record(a, &runs, next_run, active_count)
            })
            .collect();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    pub fn get_automation(&self, agent_id: &str) -> Result<AutomationRecord> {
        let agent = self.get_agent(agent_id)?;
        Ok(self.build_automation_record(&agent))
    }

    /// Cancel all active runs belonging to a specific Mission with a typed `CancelReason`
    /// (used by Phase 2 `MissionBudgetWatchdog` and `MissionService::cancel_mission`).
    pub fn cancel_mission_runs(
        &self,
        mission_id: &str,
        reason: CancelReason,
    ) -> Vec<(String, Option<String>)> {
        let mut canceled = Vec::new();
        if let Ok(guard) = self.active_cancels.read() {
            for (run_id, entry) in guard.iter() {
                if entry.mission_id.as_deref() == Some(mission_id) {
                    let _ = entry.cancel_tx.send(Some(reason.clone()));
                    canceled.push((run_id.clone(), entry.session_id.clone()));
                }
            }
        }
        canceled
    }

    /// Acquires the exclusive per-thread execution lock for `thread_id`, ensuring overlapping runs
    /// on the same thread/session execute strictly sequentially and never hold a global concurrency
    /// permit while waiting behind an earlier turn on the same thread.
    pub async fn acquire_thread_run_lock(&self, thread_id: &str) -> ThreadRunGuard {
        let mutex = {
            let mut map = self
                .thread_run_locks
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            Arc::clone(
                map.entry(thread_id.to_string())
                    .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
            )
        };
        let guard = Arc::clone(&mutex).lock_owned().await;
        ThreadRunGuard {
            guard: Some(guard),
            locks: Arc::clone(&self.thread_run_locks),
            thread_id: thread_id.to_string(),
            mutex,
        }
    }

    pub(crate) fn register_run_permit(
        &self,
        run_id: &str,
        permit: Arc<tokio::sync::Mutex<RunPermitGuard>>,
        lane: ConcurrencyLane,
    ) -> RunPermitRegistryGuard {
        if let Ok(mut guard) = self.run_permits.lock() {
            guard.insert(run_id.to_string(), (permit, lane));
        }
        RunPermitRegistryGuard {
            map: Arc::clone(&self.run_permits),
            run_id: run_id.to_string(),
        }
    }

    pub(crate) async fn park_run_permit(&self, run_id: &str) {
        let maybe_permit = self
            .run_permits
            .lock()
            .ok()
            .and_then(|guard| guard.get(run_id).map(|(p, _)| Arc::clone(p)));
        if let Some(permit_lock) = maybe_permit {
            permit_lock.lock().await.park();
        }
    }

    pub(crate) async fn resume_run_permit(&self, run_id: &str) {
        let maybe_entry = self
            .run_permits
            .lock()
            .ok()
            .and_then(|guard| guard.get(run_id).map(|(p, lane)| (Arc::clone(p), *lane)));
        if let Some((permit_lock, lane)) = maybe_entry {
            permit_lock.lock().await.resume(lane).await;
        }
    }
}

// ---------------------------------------------------------------------------
// Layer 3 Port Implementations (L1 Workforce & L2 Continuity -> L0 Services)
// ---------------------------------------------------------------------------

impl WorkforceStatsPort for Database {
    fn latest_run_at_by_agent(&self) -> Result<HashMap<String, DateTime<Utc>>> {
        Database::latest_run_at_by_agent(self)
    }

    fn count_active_missions_by_agent(&self) -> Result<HashMap<String, usize>> {
        Database::count_active_missions_by_agent(self)
    }
}

impl ContinuityEventPublisher for EventBus {
    fn publish(&self, event: jarvis_core::BusEvent) -> Result<()> {
        EventBus::publish(self, event)
    }
}

impl ContinuityWikiPort for KnowledgeBase {
    fn read_page_content(&self, rel_path: &str) -> Result<Option<String>> {
        match self.read_page(rel_path) {
            Ok(page) => Ok(Some(page.content)),
            Err(_) => Ok(None),
        }
    }

    fn write_page(&self, rel_path: &str, content: &str, log_note: Option<&str>) -> Result<()> {
        self.write_wiki_page(rel_path, content, log_note)?;
        Ok(())
    }
}

#[async_trait]
impl ContinuityLlmPort for ProviderRegistry {
    fn is_available(&self) -> bool {
        self.resolve_fast_utility().is_some()
    }

    async fn complete_utility(
        &self,
        system_prompt: &str,
        user_prompt: &str,
    ) -> Result<Option<String>> {
        let Some((provider, model_override)) = self.resolve_fast_utility() else {
            return Ok(None);
        };
        let messages = vec![
            crate::providers::ChatMessage {
                role: "system".to_string(),
                content: system_prompt.to_string(),
                images: Vec::new(),
                tool_call_id: None,
                name: None,
            },
            crate::providers::ChatMessage {
                role: "user".to_string(),
                content: user_prompt.to_string(),
                images: Vec::new(),
                tool_call_id: None,
                name: None,
            },
        ];
        let resp = provider
            .complete(model_override.as_deref(), &messages, &[])
            .await?;
        Ok(resp.content)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::{timeout, Duration};

    #[tokio::test]
    async fn run_concurrency_limiter_reserves_interactive_parks_and_reconfigures_live() {
        let limiter = Arc::new(RunConcurrencyLimiter::new(2, 1));

        // 1. Acquire 2 background permits -> saturates background cap
        let mut bg1 = limiter.acquire(ConcurrencyLane::Background).await;
        let _bg2 = limiter.acquire(ConcurrencyLane::Background).await;

        // 3rd background permit must block until a slot opens or limit increases
        let limiter_clone = Arc::clone(&limiter);
        let bg3_task = tokio::spawn(async move {
            limiter_clone.acquire(ConcurrencyLane::Background).await
        });
        tokio::time::sleep(Duration::from_millis(25)).await;
        assert!(
            !bg3_task.is_finished(),
            "bg3 must wait while cap=2 is saturated"
        );

        // 2. Interactive chat reserve MUST NOT be starved while background is full
        let chat_permit = timeout(
            Duration::from_millis(100),
            limiter.acquire(ConcurrencyLane::Interactive),
        )
        .await
        .expect("interactive chat must not starve");
        drop(chat_permit);

        // 3. Parking bg1 releases its slot so bg3 immediately unblocks without deadlock
        bg1.park();
        let bg3 = timeout(Duration::from_millis(200), bg3_task)
            .await
            .expect("bg3 unblocked after park")
            .expect("join");

        // 4. Live-reconfiguring limit upwards wakes a waiting resume()
        let bg1_resume_task = tokio::spawn(async move {
            bg1.resume(ConcurrencyLane::Background).await;
            bg1
        });
        tokio::time::sleep(Duration::from_millis(25)).await;
        assert!(
            !bg1_resume_task.is_finished(),
            "resuming bg1 must wait while cap=2 is occupied by bg2 + bg3"
        );
        limiter.set_limit(3);
        let _bg1_resumed = timeout(Duration::from_millis(200), bg1_resume_task)
            .await
            .expect("bg1 resumed after live set_limit(3)")
            .expect("join");
        let snap = limiter.snapshot();
        assert_eq!(snap.max_background, 3);
        assert_eq!(snap.active_background, 3);
        assert_eq!(snap.active_interactive, 0);
        assert_eq!(snap.interactive_reserve, 1);

        drop(bg3);
    }

    #[tokio::test]
    async fn budget_signal_registry_delivers_and_unregisters() {
        let reg = BudgetSignalRegistry::new();
        let (gen1, mut rx1) = reg.register("m-42");

        reg.emit(
            "m-42",
            BudgetSignal::ToolCallStarted {
                run_id: "r-1".to_string(),
                tool_name: "shell".to_string(),
            },
        );
        let sig = timeout(Duration::from_millis(100), rx1.recv())
            .await
            .expect("signal received")
            .expect("some signal");
        assert!(matches!(sig, BudgetSignal::ToolCallStarted { .. }));

        // Superseding registration with gen2 must survive stale gen1 unregister_if_gen
        let (gen2, mut rx2) = reg.register("m-42");
        assert_ne!(gen1, gen2);
        reg.unregister_if_gen("m-42", gen1);
        assert!(reg.emit(
            "m-42",
            BudgetSignal::ToolCallStarted {
                run_id: "r-2".to_string(),
                tool_name: "read".to_string(),
            },
        ));
        let sig2 = timeout(Duration::from_millis(100), rx2.recv())
            .await
            .expect("gen2 signal received")
            .expect("some signal");
        assert!(matches!(sig2, BudgetSignal::ToolCallStarted { .. }));

        reg.unregister_if_gen("m-42", gen2);
        assert!(rx2.recv().await.is_none());
    }
}
