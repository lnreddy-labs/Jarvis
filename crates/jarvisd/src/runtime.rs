use crate::browser::BrowserManager;
use crate::bus::EventBus;
use crate::db::{
    derive_thread_title_from_prompt, is_generic_thread_title, sanitize_llm_thread_title,
    CreateThreadOptions, Database, UsageRecordInput,
};
use crate::harness::{
    AgentHarness, HarnessAuthStatus, HarnessEvent, HarnessMcpServer, HarnessTurnRequest,
};
use crate::mcp_store::{resolve_map_with_secrets, resolve_template_with_secrets, McpStore};
use crate::providers::{ChatMessage, ModelProvider, ProviderRegistry};
use crate::scheduler::SchedulerManager;
use crate::secrets::SecretStore;
use crate::tools::ToolRegistry;
use crate::wiki::KnowledgeBase;
use anyhow::{anyhow, Result};
use chrono::{Local, Utc};
use jarvis_core::agent::load_agents_from_dir;
use jarvis_core::config::{
    CopilotSidecarConfig, GuardrailsConfig, McpServerConfig, NotificationsConfig, SchedulerConfig,
};
use jarvis_core::{
    AccountQuotaResponse, AgentDefinition, AgentSummary, ApprovalRecord, AutomationRecord,
    AutomationRunSummary, BusEvent, ClarificationRecord, ContextUsageSnapshot, CorrelationContext,
    EventKind, HarnessStatusResponse, InboxEventRequest, InboxEventResponse, JarvisConfig,
    PolicyDecision, PolicyEvaluator, RunAuditBundle, RunRecord, RunStatus, SubagentRunRecord,
    SubagentToolCallRecord, ThreadRecord,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot, watch};
use tracing::{error, info, warn};

pub struct ActiveRunCancel {
    pub thread_id: String,
    pub session_id: Option<String>,
    pub cancel_tx: watch::Sender<bool>,
}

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

struct CancelGuard {
    map: Arc<RwLock<HashMap<String, ActiveRunCancel>>>,
    run_id: String,
}

impl Drop for CancelGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.map.write() {
            guard.remove(&self.run_id);
        }
    }
}

async fn wait_canceled(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
    std::future::pending::<()>().await;
}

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
    pub tools: Arc<ToolRegistry>,
    pub scheduler: Arc<SchedulerManager>,
    pub browser: Arc<BrowserManager>,
    pub agents: RwLock<HashMap<String, AgentDefinition>>,
    pub active_cancels: Arc<RwLock<HashMap<String, ActiveRunCancel>>>,
    pub pending_harness_approvals: Arc<RwLock<HashMap<String, PendingHarnessApproval>>>,
    pub pending_harness_clarifications: Arc<RwLock<HashMap<String, PendingHarnessClarification>>>,
    pub default_working_directory: String,
    pub live_notifications: Arc<RwLock<NotificationsConfig>>,
    pub live_scheduler: RwLock<SchedulerConfig>,
    pub live_guardrails: RwLock<GuardrailsConfig>,
    pub live_redact_secrets: RwLock<bool>,
    pub live_default_working_directory: RwLock<String>,
    pub live_copilot: Arc<RwLock<CopilotSidecarConfig>>,
    pub live_copilot_auth: Arc<RwLock<Option<HarnessAuthStatus>>>,
    pub live_copilot_quota: RwLock<Option<(Instant, AccountQuotaResponse)>>,
    pub started_at: Instant,
}

impl AgentRuntime {
    #[allow(dead_code)]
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
        let tools = Arc::new(ToolRegistry::new(cfg.clone(), db.clone(), bus.clone()));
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
        let live_notifications = Arc::new(RwLock::new(cfg.notifications.clone()));
        let live_scheduler = RwLock::new(cfg.scheduler.clone());
        let live_guardrails = RwLock::new(cfg.guardrails.clone());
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
            tools,
            scheduler: Arc::new(SchedulerManager::new()),
            browser: Arc::new(BrowserManager::new(browser_profile_dir)),
            agents: RwLock::new(map),
            active_cancels: Arc::new(RwLock::new(HashMap::new())),
            pending_harness_approvals: Arc::new(RwLock::new(HashMap::new())),
            pending_harness_clarifications: Arc::new(RwLock::new(HashMap::new())),
            default_working_directory,
            live_notifications,
            live_scheduler,
            live_guardrails,
            live_redact_secrets,
            live_default_working_directory,
            live_copilot,
            live_copilot_auth,
            live_copilot_quota: RwLock::new(None),
            started_at: Instant::now(),
        }
    }

    pub fn with_config_path(mut self, path: PathBuf) -> Self {
        self.config_path = path;
        self
    }

    pub fn scheduler_config(&self) -> SchedulerConfig {
        self.live_scheduler
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| self.cfg.scheduler.clone())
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
        disk_cfg.guardrails = self.guardrails_config();
        disk_cfg.security.redact_secrets_in_logs = self.redact_secrets_enabled();

        let cwd_default = self.current_default_working_directory();
        disk_cfg.daemon.default_working_directory = if cwd_default.trim().is_empty() {
            None
        } else {
            Some(cwd_default)
        };

        // Persist live Copilot SDK config (mode, model, preserved BYOK config, etc.)
        disk_cfg.providers.copilot = self.copilot_config();

        // Keep active default provider & model in sync with live ProviderRegistry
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

    /// Default MCP servers attached to new general chat threads (`jarvis`).
    /// Heavy browser automation MCPs (`playwright`) stay opt-in per chat thread (1-click in Tools)
    /// so casual chats don't spin up Chromium or inject ~25 browser tool schemas, while browser
    /// automations that explicitly declare `mcp_servers: [playwright]` still get it automatically.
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

    pub fn cancel_run(&self, run_id: &str, reason: Option<String>) -> Vec<String> {
        let note = reason
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "Stopped by user.".to_string());

        let (signaled, session_to_cancel) = if let Ok(guard) = self.active_cancels.read() {
            if let Some(entry) = guard.get(run_id) {
                let _ = entry.cancel_tx.send(true);
                (true, entry.session_id.clone())
            } else {
                (false, None)
            }
        } else {
            (false, None)
        };

        if let Some(sid) = session_to_cancel {
            let harness = Arc::clone(&self.harness);
            tokio::spawn(async move {
                let _ = harness.cancel_session(&sid, None).await;
            });
        }

        if !signaled {
            // Also clear stale/paused runs in SQLite so the UI immediately unlocks
            if let Ok(runs) = self.db.list_runs(200) {
                if let Some(run) = runs.into_iter().find(|r| r.id == run_id) {
                    if matches!(
                        run.status,
                        RunStatus::Running
                            | RunStatus::WaitingApproval
                            | RunStatus::WaitingInput
                            | RunStatus::WaitingAuth
                    ) {
                        if let Ok(Some(thread)) = self.db.get_thread(&run.thread_id) {
                            if let Some(sid) = thread.harness_session_id {
                                let harness = Arc::clone(&self.harness);
                                tokio::spawn(async move {
                                    let _ = harness.cancel_session(&sid, None).await;
                                });
                            }
                        }
                        self.clear_pending_for_run(run_id);
                        let _ = self.db.update_run(
                            run_id,
                            RunStatus::Canceled,
                            run.steps_taken,
                            Some(note.clone()),
                        );
                        let _ = self.bus.publish(BusEvent::new(
                            format!("agent.{}.canceled", run.agent_id),
                            EventKind::AgentRunCanceled,
                            Some(run.agent_id),
                            Some(run.thread_id),
                            Some(run.id),
                            CorrelationContext {
                                correlation_id: run.correlation_id,
                                hop_count: 0,
                                causation_event_id: None,
                            },
                            json!({ "reason": note }),
                        ));
                        return vec![run_id.to_string()];
                    }
                }
            }
            return Vec::new();
        }

        vec![run_id.to_string()]
    }

    pub fn cancel_thread_runs(&self, thread_id: &str, reason: Option<String>) -> Vec<String> {
        let mut target_ids: Vec<String> = Vec::new();
        if let Ok(guard) = self.active_cancels.read() {
            for (run_id, entry) in guard.iter() {
                if entry.thread_id == thread_id {
                    target_ids.push(run_id.clone());
                }
            }
        }
        if let Ok(runs) = self.db.list_runs(200) {
            for run in runs {
                if run.thread_id == thread_id
                    && matches!(
                        run.status,
                        RunStatus::Running
                            | RunStatus::WaitingApproval
                            | RunStatus::WaitingInput
                            | RunStatus::WaitingAuth
                    )
                    && !target_ids.contains(&run.id)
                {
                    target_ids.push(run.id);
                }
            }
        }

        // Also send a direct session cancel if the thread has an active harness session
        if let Ok(Some(thread)) = self.db.get_thread(thread_id) {
            if let Some(sid) = thread.harness_session_id {
                let harness = Arc::clone(&self.harness);
                tokio::spawn(async move {
                    let _ = harness.cancel_session(&sid, None).await;
                });
            }
        }

        let mut canceled = Vec::new();
        for rid in target_ids {
            canceled.extend(self.cancel_run(&rid, reason.clone()));
        }
        canceled
    }

    pub async fn delete_thread(&self, thread_id: &str) -> Result<Option<ThreadRecord>> {
        let _ = self.cancel_thread_runs(thread_id, Some("Thread deleted.".to_string()));
        let deleted = self.db.delete_thread(thread_id)?;
        if let Some(ref thread) = deleted {
            if let Some(ref sid) = thread.harness_session_id {
                if let Err(err) = self.harness.delete_session(sid).await {
                    warn!(session_id = %sid, %err, "Failed to delete harness session for deleted thread");
                }
            }
        }
        Ok(deleted)
    }

    fn clear_pending_for_run(&self, run_id: &str) {
        if let Ok(mut guard) = self.pending_harness_approvals.write() {
            guard.retain(|_, v| v.run_id != run_id);
        }
        if let Ok(mut guard) = self.pending_harness_clarifications.write() {
            guard.retain(|_, v| v.run_id != run_id);
        }
    }

    pub fn list_agent_summaries(&self) -> Vec<AgentSummary> {
        let guard = self.agents.read().expect("agents rwlock poisoned");
        let mut list: Vec<AgentSummary> = guard
            .values()
            .map(|a| AgentSummary {
                id: a.meta.id.clone(),
                name: a.meta.name.clone(),
                version: a.meta.version.clone(),
                description: a.meta.description.clone(),
                enabled: a.meta.enabled,
                provider: a
                    .meta
                    .provider
                    .clone()
                    .unwrap_or_else(|| self.providers.default_name()),
                triggers: a.meta.triggers.clone(),
                tools: a.meta.tools.clone(),
                mcp_servers: a.meta.mcp_servers.clone(),
            })
            .collect();
        list.sort_by(|a, b| a.id.cmp(&b.id));
        list
    }

    pub fn get_agent(&self, agent_id: &str) -> Result<AgentDefinition> {
        let guard = self.agents.read().expect("agents rwlock poisoned");
        guard
            .get(agent_id)
            .cloned()
            .ok_or_else(|| anyhow!("agent `{agent_id}` not found"))
    }

    pub fn reload_agents(&self) -> Result<usize> {
        let loaded = load_agents_from_dir(Path::new(&self.cfg.daemon.agents_dir))?;
        let default_mcp = self.default_chat_mcp_names();
        if let Some(primary) = loaded.iter().find(|a| a.meta.id == "jarvis") {
            let default_dir = self.current_default_working_directory();
            let _ = self.db.get_or_create_default_thread_with_defaults(
                &primary.meta.id,
                "New thread",
                Some(&default_dir),
                &default_mcp,
            );
        }
        let count = loaded.len();
        let mut map = HashMap::new();
        for agent in loaded {
            map.insert(agent.meta.id.clone(), agent);
        }
        {
            let mut guard = self.agents.write().expect("agents rwlock poisoned");
            *guard = map;
        }
        self.scheduler.reconcile();
        info!(count, dir = %self.cfg.daemon.agents_dir, "Reloaded AGENT.md definitions and reconciled scheduler");
        Ok(count)
    }

    pub fn build_automation_record(
        &self,
        agent: &AgentDefinition,
        all_runs: &[RunRecord],
    ) -> AutomationRecord {
        let agent_runs: Vec<&RunRecord> = all_runs
            .iter()
            .filter(|r| r.agent_id == agent.meta.id)
            .collect();

        let total_runs = agent_runs.len();
        let failed_runs = agent_runs
            .iter()
            .filter(|r| r.status == RunStatus::Failed)
            .count();

        let active_run_id = agent_runs
            .iter()
            .find(|r| {
                matches!(
                    r.status,
                    RunStatus::Running
                        | RunStatus::WaitingApproval
                        | RunStatus::WaitingInput
                        | RunStatus::WaitingAuth
                )
            })
            .map(|r| r.id.clone());

        let recent_runs: Vec<AutomationRunSummary> = agent_runs
            .into_iter()
            .take(15)
            .map(|r| {
                let duration_ms = r.finished_at.map(|fin| {
                    (fin - r.started_at).num_milliseconds().max(0) as u64
                });
                AutomationRunSummary {
                    id: r.id.clone(),
                    thread_id: r.thread_id.clone(),
                    trigger_source: r.trigger_source.clone(),
                    status: r.status.clone(),
                    steps_taken: r.steps_taken,
                    error: r.error.clone(),
                    started_at: r.started_at,
                    finished_at: r.finished_at,
                    duration_ms,
                }
            })
            .collect();

        let last_run = recent_runs.first().cloned();
        let next_run_at = self.scheduler.next_run_for_agent(agent);

        AutomationRecord {
            id: agent.meta.id.clone(),
            name: agent.meta.name.clone(),
            version: agent.meta.version.clone(),
            description: agent.meta.description.clone(),
            enabled: agent.meta.enabled,
            instructions: agent.instructions.clone(),
            triggers: agent.meta.triggers.clone(),
            provider: agent.meta.provider.clone(),
            model: agent.meta.model.clone(),
            working_directory: agent.meta.working_directory.clone(),
            permission_mode: agent
                .meta
                .permission_mode
                .clone()
                .unwrap_or_else(|| "manual".to_string()),
            agent_mode: agent
                .meta
                .agent_mode
                .clone()
                .unwrap_or_else(|| "autopilot".to_string()),
            fresh_thread_per_run: agent.meta.fresh_thread_per_run.unwrap_or(true),
            max_steps: agent.meta.max_steps,
            mcp_servers: agent.meta.mcp_servers.clone(),
            tools: agent.meta.tools.clone(),
            next_run_at,
            last_run,
            recent_runs,
            total_runs,
            failed_runs,
            active_run_id,
        }
    }

    pub fn list_automations(&self) -> Vec<AutomationRecord> {
        let all_runs = self.db.list_runs(500).unwrap_or_default();
        let agents: Vec<AgentDefinition> = {
            let guard = self.agents.read().expect("agents rwlock poisoned");
            guard
                .values()
                .filter(|a| a.meta.id != "jarvis")
                .cloned()
                .collect()
        };
        let mut records: Vec<AutomationRecord> = agents
            .iter()
            .map(|a| self.build_automation_record(a, &all_runs))
            .collect();
        records.sort_by(|a, b| {
            b.enabled
                .cmp(&a.enabled)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        records
    }

    pub fn get_automation(&self, agent_id: &str) -> Result<AutomationRecord> {
        let agent = self.get_agent(agent_id)?;
        let all_runs = self.db.list_runs(500).unwrap_or_default();
        Ok(self.build_automation_record(&agent, &all_runs))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn trigger_agent(
        self: &Arc<Self>,
        agent_id: &str,
        prompt: Option<String>,
        thread_id: Option<String>,
        trigger_source: &str,
        correlation: CorrelationContext,
        dry_run: bool,
        attachments: Vec<Value>,
    ) -> Result<RunRecord> {
        self.trigger_agent_with_fresh_thread(
            agent_id,
            prompt,
            thread_id,
            None,
            trigger_source,
            correlation,
            dry_run,
            attachments,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn trigger_agent_with_fresh_thread(
        self: &Arc<Self>,
        agent_id: &str,
        prompt: Option<String>,
        thread_id: Option<String>,
        fresh_thread_override: Option<bool>,
        trigger_source: &str,
        correlation: CorrelationContext,
        dry_run: bool,
        attachments: Vec<Value>,
    ) -> Result<RunRecord> {
        let agent = self.get_agent(agent_id)?;
        let default_mcp = self.default_enabled_mcp_names();
        let use_fresh_thread = fresh_thread_override
            .unwrap_or_else(|| agent.meta.fresh_thread_per_run.unwrap_or(true));

        let thread = match thread_id {
            Some(tid) => self
                .db
                .get_thread(&tid)?
                .ok_or_else(|| anyhow!("thread `{tid}` not found"))?,
            None if use_fresh_thread => {
                let stamp = Local::now().format("%b %d, %H:%M");
                let title = if dry_run {
                    format!("[Dry Run] {} · {}", agent.meta.name, stamp)
                } else {
                    format!("{} · {}", agent.meta.name, stamp)
                };
                let opts = CreateThreadOptions {
                    harness: None,
                    working_directory: agent.meta.working_directory.clone(),
                    permission_mode: agent.meta.permission_mode.clone(),
                    agent_mode: agent
                        .meta
                        .agent_mode
                        .clone()
                        .or_else(|| Some("autopilot".to_string())),
                    enabled_mcp_servers: Some(agent.meta.mcp_servers.clone()),
                    model: agent.meta.model.clone(),
                };
                let default_dir = self.current_default_working_directory();
                self.db.create_thread_with_options(
                    &agent.meta.id,
                    &title,
                    opts,
                    Some(&default_dir),
                    &default_mcp,
                )?
            }
            None => {
                let default_dir = self.current_default_working_directory();
                self.db.get_or_create_default_thread_with_defaults(
                    &agent.meta.id,
                    &agent.meta.name,
                    agent
                        .meta
                        .working_directory
                        .as_deref()
                        .or(Some(default_dir.as_str())),
                    if agent.meta.mcp_servers.is_empty() {
                        &default_mcp
                    } else {
                        &agent.meta.mcp_servers
                    },
                )?
            }
        };

        let trigger_prompt = prompt.unwrap_or_else(|| {
            format!(
                "Proactive `{trigger_source}` trigger fired for agent `{}`. Follow your AGENT.md runbook and report status.",
                agent.meta.name
            )
        });

        let user_msg = self
            .db
            .append_message(&thread.id, "user", &trigger_prompt, None, None)?;

        let _ = self.bus.publish(BusEvent::new(
            format!("thread.{}.message", thread.id),
            EventKind::MessagePosted,
            Some(agent.meta.id.clone()),
            Some(thread.id.clone()),
            None,
            correlation.clone(),
            json!({ "message": user_msg }),
        ));

        self.spawn_run(
            agent,
            thread,
            trigger_prompt,
            extract_attachment_data_urls(&attachments),
            dry_run,
            trigger_source.to_string(),
            correlation,
        )
    }

    pub async fn handle_user_reply(
        self: &Arc<Self>,
        thread_id: &str,
        content: &str,
        dry_run: bool,
        attachments: Vec<Value>,
    ) -> Result<RunRecord> {
        self.handle_user_reply_with_correlation(
            thread_id,
            content,
            dry_run,
            attachments,
            CorrelationContext::root(),
        )
        .await
    }

    pub async fn handle_user_reply_with_correlation(
        self: &Arc<Self>,
        thread_id: &str,
        content: &str,
        dry_run: bool,
        attachments: Vec<Value>,
        correlation: CorrelationContext,
    ) -> Result<RunRecord> {
        let mut thread = self
            .db
            .get_thread(thread_id)?
            .ok_or_else(|| anyhow!("thread `{thread_id}` not found"))?;
        let agent = self.get_agent(&thread.agent_id)?;

        // Auto-title new/generic threads from the user's first message (instant + async LLM polish)
        if is_generic_thread_title(&thread.title)
            || (thread.agent_id == "jarvis" && thread.title.eq_ignore_ascii_case(&agent.meta.name))
        {
            let instant_title = derive_thread_title_from_prompt(content);
            if !is_generic_thread_title(&instant_title) {
                let _ = self
                    .db
                    .update_thread_title_preserve_time(thread_id, &instant_title);
                thread.title = instant_title.clone();
                let _ = self.bus.publish_ephemeral(BusEvent::new(
                    format!("thread.{thread_id}.updated"),
                    EventKind::CustomTopic,
                    Some(agent.meta.id.clone()),
                    Some(thread_id.to_string()),
                    None,
                    correlation.clone(),
                    json!({ "thread_title": instant_title }),
                ));

                // Background LLM smart title polish (uses fast direct HTTP provider if available)
                if content.trim().chars().count() >= 18 {
                    if let Some((provider, model_override)) = self.providers.resolve_fast_utility() {
                        let rt = Arc::clone(self);
                        let tid = thread_id.to_string();
                        let aid = agent.meta.id.clone();
                        let expected_title = instant_title;
                        let snippet: String = content.trim().chars().take(600).collect();
                        let corr = correlation.clone();
                        tokio::spawn(async move {
                            let messages = vec![
                                ChatMessage {
                                    role: "system".to_string(),
                                    content: "Generate a concise 3 to 6 word title for this chat thread based on the user's message. Output ONLY the plain title text with no quotes, markdown, or trailing punctuation.".to_string(),
                                    images: Vec::new(),
                                    tool_call_id: None,
                                    name: None,
                                },
                                ChatMessage {
                                    role: "user".to_string(),
                                    content: snippet,
                                    images: Vec::new(),
                                    tool_call_id: None,
                                    name: None,
                                },
                            ];
                            if let Ok(resp) =
                                provider.complete(model_override.as_deref(), &messages, &[]).await
                            {
                                if let Some(refined) = resp
                                    .content
                                    .as_deref()
                                    .and_then(sanitize_llm_thread_title)
                                {
                                    // Respect manual user renames that happened in the meantime
                                    let unchanged = rt
                                        .db
                                        .get_thread(&tid)
                                        .ok()
                                        .flatten()
                                        .map(|t| t.title == expected_title)
                                        .unwrap_or(false);
                                    if unchanged && refined != expected_title {
                                        let _ = rt.db.update_thread_title_preserve_time(&tid, &refined);
                                        let _ = rt.bus.publish_ephemeral(BusEvent::new(
                                            format!("thread.{tid}.updated"),
                                            EventKind::CustomTopic,
                                            Some(aid),
                                            Some(tid),
                                            None,
                                            corr,
                                            json!({ "thread_title": refined }),
                                        ));
                                    }
                                }
                            }
                        });
                    }
                }
            }
        }

        let msg = self
            .db
            .append_message(thread_id, "user", content, None, None)?;
        let _ = self.bus.publish(BusEvent::new(
            format!("thread.{thread_id}.message"),
            EventKind::MessagePosted,
            Some(agent.meta.id.clone()),
            Some(thread_id.to_string()),
            None,
            correlation.clone(),
            json!({ "message": msg }),
        ));

        self.spawn_run(
            agent,
            thread,
            content.to_string(),
            extract_attachment_data_urls(&attachments),
            dry_run,
            "user_reply".to_string(),
            correlation,
        )
    }

    pub async fn replay_run(
        self: &Arc<Self>,
        run_id: &str,
        dry_run: bool,
    ) -> Result<RunRecord> {
        let orig = self
            .db
            .get_run(run_id)?
            .ok_or_else(|| anyhow!("run `{run_id}` not found"))?;
        let prompt = self
            .db
            .get_latest_user_prompt_for_thread(&orig.thread_id)
            .ok()
            .flatten();
        self.trigger_agent_with_fresh_thread(
            &orig.agent_id,
            prompt,
            None,
            Some(true),
            "replay",
            CorrelationContext::root(),
            dry_run,
            Vec::new(),
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_run(
        self: &Arc<Self>,
        agent: AgentDefinition,
        thread: ThreadRecord,
        user_prompt: String,
        attachments: Vec<String>,
        dry_run: bool,
        trigger_source: String,
        correlation: CorrelationContext,
    ) -> Result<RunRecord> {
        let run = self.db.create_run_with_meta(
            &agent.meta.id,
            &thread.id,
            &correlation.correlation_id,
            &trigger_source,
            dry_run,
            correlation.hop_count,
        )?;

        let (cancel_tx, cancel_rx) = watch::channel(false);
        if let Ok(mut guard) = self.active_cancels.write() {
            guard.insert(
                run.id.clone(),
                ActiveRunCancel {
                    thread_id: thread.id.clone(),
                    session_id: thread.harness_session_id.clone(),
                    cancel_tx,
                },
            );
        }

        let rt = Arc::clone(self);
        let run_for_task = run.clone();
        tokio::spawn(async move {
            rt.execute_started_run(
                agent,
                thread,
                run_for_task,
                user_prompt,
                attachments,
                dry_run,
                trigger_source,
                correlation,
                cancel_rx,
            )
            .await;
        });

        Ok(run)
    }

    pub async fn resolve_approval(
        self: &Arc<Self>,
        approval_id: &str,
        approved: bool,
        scope: &str,
        note: Option<String>,
    ) -> Result<ApprovalRecord> {
        let decided = self
            .db
            .decide_approval(approval_id, approved, note.clone())?
            .ok_or_else(|| anyhow!("approval `{approval_id}` not found or already decided"))?;

        let correlation = self
            .db
            .get_run(&decided.run_id)
            .ok()
            .flatten()
            .map(|r| CorrelationContext {
                correlation_id: r.correlation_id,
                hop_count: r.hop_count,
                causation_event_id: None,
            })
            .unwrap_or_else(CorrelationContext::root);
        let _ = self.bus.publish(BusEvent::new(
            format!("approval.{}", decided.id),
            EventKind::ApprovalDecided,
            Some(decided.agent_id.clone()),
            Some(decided.thread_id.clone()),
            Some(decided.run_id.clone()),
            correlation.clone(),
            json!({
                "approval_id": decided.id,
                "approved": approved,
                "tool_name": decided.tool_name,
                "note": note,
            }),
        ));

        // If this approval belongs to a live Copilot SDK harness turn, resume it directly via RPC.
        let harness_pending = self
            .pending_harness_approvals
            .write()
            .ok()
            .and_then(|mut g| g.remove(approval_id));

        if let Some(pending) = harness_pending {
            let _ = self
                .db
                .update_run(&pending.run_id, RunStatus::Running, 0, None);
            match pending.wakeup {
                ApprovalWakeup::HarnessRpc => {
                    self.harness
                        .respond_permission(approval_id, approved, scope, note)
                        .await?;
                }
                ApprovalWakeup::InProcessTool(tx) => {
                    let _ = tx.send(AppToolApprovalDecision { approved, note });
                }
            }
            return Ok(decided);
        }

        // Durable restart-safe wakeup: if this approval belonged to a Copilot SDK harness thread
        // whose live RPC handle was lost across a daemon restart, resume the persisted session
        // by injecting the human's decision as a follow-up turn instead of failing in the legacy tool runner.
        if let Ok(Some(thread)) = self.db.get_thread(&decided.thread_id) {
            if thread.harness.eq_ignore_ascii_case("copilot") || thread.harness_session_id.is_some() {
                let agent = self.get_agent(&decided.agent_id)?;
                let note_suffix = note
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| format!(" Note from user: {s}"))
                    .unwrap_or_default();
                let resume_prompt = if approved {
                    format!(
                        "Durable approval wakeup (approval `{}`): The user APPROVED the previously paused action `{}` (scope: `{}`).{} Resume and proceed cleanly with this approved decision.",
                        decided.id, decided.tool_name, scope, note_suffix
                    )
                } else {
                    format!(
                        "Durable approval wakeup (approval `{}`): The user REJECTED the previously paused action `{}`.{} Do NOT execute that action; acknowledge the rejection and summarize any next steps.",
                        decided.id, decided.tool_name, note_suffix
                    )
                };
                let _ = self
                    .db
                    .update_run(&decided.run_id, RunStatus::Completed, 0, None);
                let _ = self.db.append_message(
                    &decided.thread_id,
                    "user",
                    &resume_prompt,
                    None,
                    None,
                );
                let _ = self.spawn_run(
                    agent,
                    thread,
                    resume_prompt,
                    Vec::new(),
                    false,
                    "approval_resumed".to_string(),
                    correlation,
                );
                return Ok(decided);
            }
        }

        // Legacy non-harness provider path: execute tool in Rust and resume run
        let agent = self.get_agent(&decided.agent_id)?;
        if approved {
            let exec_result = if crate::app_tools::is_app_tool(&decided.tool_name) {
                let ctx = crate::app_tools::AppToolContext {
                    agent_id: decided.agent_id.clone(),
                    thread_id: decided.thread_id.clone(),
                    run_id: decided.run_id.clone(),
                    correlation: correlation.clone(),
                };
                crate::app_tools::execute_app_tool(self, &ctx, &decided.tool_name, &decided.tool_args)
                    .await
            } else {
                self.tools
                    .execute(
                        &agent,
                        &decided.thread_id,
                        &decided.run_id,
                        &correlation,
                        &decided.tool_name,
                        &decided.tool_args,
                    )
                    .await
            };

            let summary = match exec_result {
                Ok(val) => format!(
                    "Approved tool `{}` executed successfully:\n```json\n{}\n```",
                    decided.tool_name,
                    serde_json::to_string_pretty(&val).unwrap_or_default()
                ),
                Err(err) => format!("Approved tool `{}` failed: {}", decided.tool_name, err),
            };

            let tool_msg = self.db.append_message(
                &decided.thread_id,
                "tool",
                &summary,
                Some(decided.tool_name.clone()),
                Some(decided.tool_args.clone()),
            )?;

            let _ = self.bus.publish(BusEvent::new(
                format!("thread.{}.message", decided.thread_id),
                EventKind::MessagePosted,
                Some(decided.agent_id.clone()),
                Some(decided.thread_id.clone()),
                Some(decided.run_id.clone()),
                correlation.clone(),
                json!({ "message": tool_msg }),
            ));

            if let Ok(Some(thread)) = self.db.get_thread(&decided.thread_id) {
                let _ = self.spawn_run(
                    agent,
                    thread,
                    summary,
                    Vec::new(),
                    false,
                    "approval_resumed".to_string(),
                    correlation,
                );
            }
        } else {
            let reason_txt = note.unwrap_or_else(|| "Rejected by user".to_string());
            let reject_msg = self.db.append_message(
                &decided.thread_id,
                "assistant",
                &format!(
                    "Action `{}` was rejected ({reason_txt}). I will not execute it.",
                    decided.tool_name
                ),
                None,
                None,
            )?;
            let _ = self
                .db
                .update_run(&decided.run_id, RunStatus::Completed, 0, None);
            let _ = self.bus.publish(BusEvent::new(
                format!("thread.{}.message", decided.thread_id),
                EventKind::MessagePosted,
                Some(decided.agent_id.clone()),
                Some(decided.thread_id.clone()),
                Some(decided.run_id.clone()),
                correlation,
                json!({ "message": reject_msg }),
            ));
        }

        Ok(decided)
    }

    /// Executes a Jarvis control-plane app tool during a live harness turn, enforcing
    /// explicit human approval whenever `app_tool_approval_reason` flags the call
    /// (across all thread permission modes: `manual`, `assisted`, and `allow-all`).
    pub async fn execute_harness_app_tool(
        self: &Arc<Self>,
        ctx: &crate::app_tools::AppToolContext,
        tool_name: &str,
        arguments: &Value,
        step_num: usize,
    ) -> (bool, String, Option<String>) {
        if let Some(reason) =
            crate::app_tools::app_tool_approval_reason(self, ctx, tool_name, arguments)
        {
            let approval_id = uuid::Uuid::new_v4().to_string();
            let (tx, rx) = oneshot::channel::<AppToolApprovalDecision>();

            let approval = match self.db.create_approval_with_id(
                &approval_id,
                &ctx.run_id,
                &ctx.thread_id,
                &ctx.agent_id,
                tool_name,
                arguments.clone(),
                &reason,
            ) {
                Ok(rec) => rec,
                Err(err) => {
                    error!(
                        approval_id = %approval_id,
                        tool = %tool_name,
                        %err,
                        "Failed to persist control-plane approval request; blocking tool execution"
                    );
                    let msg = format!("Failed to create approval gate for `{tool_name}`: {err}");
                    return (false, format!("Error: {msg}"), Some(msg));
                }
            };

            let _ = self.db.update_run(
                &ctx.run_id,
                RunStatus::WaitingApproval,
                step_num,
                None,
            );
            if let Ok(mut g) = self.pending_harness_approvals.write() {
                g.insert(
                    approval_id.clone(),
                    PendingHarnessApproval {
                        run_id: ctx.run_id.clone(),
                        thread_id: ctx.thread_id.clone(),
                        agent_id: ctx.agent_id.clone(),
                        wakeup: ApprovalWakeup::InProcessTool(tx),
                    },
                );
            }
            let _ = self.bus.publish(BusEvent::new(
                format!("approval.requested.{}", ctx.agent_id),
                EventKind::ApprovalRequested,
                Some(ctx.agent_id.clone()),
                Some(ctx.thread_id.clone()),
                Some(ctx.run_id.clone()),
                ctx.correlation.clone(),
                json!({ "approval": approval, "kind": "control_plane" }),
            ));

            match rx.await {
                Ok(decision) if decision.approved => {}
                Ok(decision) => {
                    let note_suffix = decision
                        .note
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|n| format!(" User note: {n}"))
                        .unwrap_or_default();
                    let msg = format!(
                        "Rejected by user: `{tool_name}` ({reason}) was not approved.{note_suffix} Do NOT retry or bypass this action via shell, PowerShell, or another tool; acknowledge the rejection clearly to the user."
                    );
                    return (false, msg, Some("Rejected by user".to_string()));
                }
                Err(_) => {
                    let msg = format!(
                        "Action `{tool_name}` was canceled before approval was granted."
                    );
                    return (false, msg, Some("Canceled".to_string()));
                }
            }
        }

        match crate::app_tools::execute_app_tool(self, ctx, tool_name, arguments).await {
            Ok(val) => {
                let text =
                    serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string());
                (true, text, None)
            }
            Err(err) => {
                let msg = err.to_string();
                (false, format!("Error: {msg}"), Some(msg))
            }
        }
    }

    pub async fn resolve_clarification(
        self: &Arc<Self>,
        clarification_id: &str,
        answer: Option<String>,
        remember: bool,
        dismissed: bool,
    ) -> Result<(ClarificationRecord, Option<String>)> {
        let clean_answer = answer
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let updated = self
            .db
            .answer_clarification(
                clarification_id,
                clean_answer.clone(),
                remember && !dismissed && clean_answer.is_some(),
                dismissed,
            )?
            .ok_or_else(|| {
                anyhow!("clarification `{clarification_id}` not found or already answered")
            })?;

        let mut memory_key: Option<String> = None;
        if remember && !dismissed {
            if let Some(ref ans) = clean_answer {
                let key = updated
                    .remember_key
                    .clone()
                    .filter(|k| !k.trim().is_empty())
                    .unwrap_or_else(|| format!("clarification:{}", derive_memory_slug(&updated.question)));
                let _ = self
                    .db
                    .upsert_memory_record(&updated.agent_id, &key, ans);
                let _ = self
                    .kb
                    .upsert_remembered_fact(&updated.agent_id, &key, ans);
                memory_key = Some(key);
            }
        }

        let correlation = CorrelationContext {
            correlation_id: updated.correlation_id.clone(),
            hop_count: 0,
            causation_event_id: None,
        };
        let _ = self.bus.publish(BusEvent::new(
            format!("clarification.{}", updated.id),
            EventKind::ClarificationAnswered,
            Some(updated.agent_id.clone()),
            Some(updated.thread_id.clone()),
            Some(updated.run_id.clone()),
            correlation,
            json!({
                "clarification_id": updated.id,
                "answer": updated.answer,
                "dismissed": dismissed,
                "remembered": updated.remembered,
                "memory_key": memory_key,
            }),
        ));

        let harness_pending = self
            .pending_harness_clarifications
            .write()
            .ok()
            .and_then(|mut g| g.remove(clarification_id));

        if let Some(pending) = harness_pending {
            let _ = self
                .db
                .update_run(&pending.run_id, RunStatus::Running, 0, None);
            let answer_str = clean_answer.unwrap_or_default();
            let was_freeform = dismissed
                || !updated
                    .options
                    .iter()
                    .any(|opt| opt.eq_ignore_ascii_case(&answer_str));
            self.harness
                .respond_user_input(clarification_id, answer_str, was_freeform, dismissed)
                .await?;
        } else if !dismissed {
            // Durable restart-safe wakeup: resume sleeping thread cleanly if daemon restarted
            // while waiting for the human's clarification answer.
            if let Some(answer_str) = clean_answer {
                if let Ok(Some(thread)) = self.db.get_thread(&updated.thread_id) {
                    if let Ok(agent) = self.get_agent(&updated.agent_id) {
                        let resume_prompt = format!(
                            "Answer to your clarification question \"{}\": {}",
                            updated.question, answer_str
                        );
                        let _ = self
                            .db
                            .update_run(&updated.run_id, RunStatus::Completed, 0, None);
                        let _ = self.db.append_message(
                            &updated.thread_id,
                            "user",
                            &resume_prompt,
                            None,
                            None,
                        );
                        let _ = self.spawn_run(
                            agent,
                            thread,
                            resume_prompt,
                            Vec::new(),
                            false,
                            "clarification_resumed".to_string(),
                            CorrelationContext {
                                correlation_id: updated.correlation_id.clone(),
                                hop_count: 0,
                                causation_event_id: None,
                            },
                        );
                    }
                }
            }
        }

        Ok((updated, memory_key))
    }

    /// Unified headless inbox entrypoint (`POST /api/inbox/:source`).
    /// Routes external events or human replies to:
    /// 1. Direct approval/clarification resolution (by ID),
    /// 2. An existing sleeping Jarvis thread mapped in `external_threads`, or
    /// 3. A newly created thread for the matching specialist agent.
    pub async fn ingest_inbox_event(
        self: &Arc<Self>,
        source: &str,
        req: InboxEventRequest,
    ) -> Result<InboxEventResponse> {
        let normalized_source = source
            .trim()
            .to_ascii_lowercase()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
            .collect::<String>();
        let source_key = if normalized_source.is_empty() {
            "external".to_string()
        } else {
            normalized_source
        };
        let event_type = req
            .event_type
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("message")
            .to_ascii_lowercase();
        let topic = req
            .topic
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("inbox.{source_key}.{event_type}"));
        let correlation = CorrelationContext::root();

        // 1. Direct approval decision via external channel (e.g. Teams/Slack reply)
        if let (Some(approval_id), Some(approved)) = (
            req.approval_id.as_deref().map(str::trim).filter(|s| !s.is_empty()),
            req.approval_decision,
        ) {
            let note = if req.message.trim().is_empty() {
                req.sender.as_ref().map(|s| format!("Decided via {source_key} by {s}"))
            } else {
                Some(req.message.trim().to_string())
            };
            let decided = self
                .resolve_approval(approval_id, approved, "once", note)
                .await?;
            let _ = self.bus.publish(BusEvent::new(
                topic.clone(),
                EventKind::InboxEventReceived,
                Some(decided.agent_id.clone()),
                Some(decided.thread_id.clone()),
                Some(decided.run_id.clone()),
                correlation.clone(),
                json!({
                    "source": source_key,
                    "action": "approval_resolved",
                    "approval_id": decided.id,
                    "approved": approved,
                    "sender": req.sender,
                }),
            ));
            return Ok(InboxEventResponse {
                accepted: true,
                action: "approval_resolved".to_string(),
                topic,
                correlation_id: correlation.correlation_id,
                thread_id: Some(decided.thread_id),
                run_id: Some(decided.run_id),
                agent_id: Some(decided.agent_id),
                external_thread: None,
            });
        }

        // 2. Direct clarification answer via external channel
        if let Some(clarification_id) = req
            .clarification_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let answer = if req.message.trim().is_empty() {
                None
            } else {
                Some(req.message.trim().to_string())
            };
            let (updated, _) = self
                .resolve_clarification(clarification_id, answer, false, false)
                .await?;
            let _ = self.bus.publish(BusEvent::new(
                topic.clone(),
                EventKind::InboxEventReceived,
                Some(updated.agent_id.clone()),
                Some(updated.thread_id.clone()),
                Some(updated.run_id.clone()),
                correlation.clone(),
                json!({
                    "source": source_key,
                    "action": "clarification_answered",
                    "clarification_id": updated.id,
                    "sender": req.sender,
                }),
            ));
            return Ok(InboxEventResponse {
                accepted: true,
                action: "clarification_answered".to_string(),
                topic,
                correlation_id: correlation.correlation_id,
                thread_id: Some(updated.thread_id),
                run_id: Some(updated.run_id),
                agent_id: Some(updated.agent_id),
                external_thread: None,
            });
        }

        let clean_external_id = req
            .external_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());

        let sender_prefix = req
            .sender
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| format!(" from {s}"))
            .unwrap_or_default();
        let ext_suffix = clean_external_id
            .as_deref()
            .map(|id| format!(" ({id})"))
            .unwrap_or_default();
        let formatted_message = if req.message.trim().is_empty() {
            format!(
                "[Inbox event: {topic}{ext_suffix}{sender_prefix}]\n{}",
                serde_json::to_string_pretty(&req.metadata).unwrap_or_default()
            )
        } else {
            format!(
                "[Inbox {source_key}/{event_type}{ext_suffix}{sender_prefix}]\n{}",
                req.message.trim()
            )
        };

        // 3. Wake an existing sleeping thread mapped in `external_threads`
        if let Some(ref ext_id) = clean_external_id {
            if let Ok(Some(existing)) = self.db.get_external_thread(&source_key, ext_id) {
                if self.db.get_thread(&existing.thread_id)?.is_some() {
                    let run = self
                        .handle_user_reply_with_correlation(
                            &existing.thread_id,
                            &formatted_message,
                            req.dry_run,
                            Vec::new(),
                            correlation.clone(),
                        )
                        .await?;
                    let updated_ext = self.db.upsert_external_thread(
                        &source_key,
                        ext_id,
                        &existing.thread_id,
                        Some(&run.id),
                        &existing.agent_id,
                        req.title.as_deref().or(existing.title.as_deref()),
                        &req.metadata,
                    )?;
                    let _ = self.bus.publish(BusEvent::new(
                        topic.clone(),
                        EventKind::InboxEventReceived,
                        Some(existing.agent_id.clone()),
                        Some(existing.thread_id.clone()),
                        Some(run.id.clone()),
                        correlation.clone(),
                        json!({
                            "source": source_key,
                            "external_id": ext_id,
                            "action": "thread_woken",
                            "sender": req.sender,
                            "metadata": req.metadata,
                        }),
                    ));
                    return Ok(InboxEventResponse {
                        accepted: true,
                        action: "thread_woken".to_string(),
                        topic,
                        correlation_id: correlation.correlation_id,
                        thread_id: Some(existing.thread_id),
                        run_id: Some(run.id),
                        agent_id: Some(existing.agent_id),
                        external_thread: Some(updated_ext),
                    });
                }
            }
        }

        // 4. Resolve target specialist agent and start a new thread
        let target_agent_id = self.resolve_inbox_agent_id(&source_key, req.agent_id.as_deref())?;
        let agent = self.get_agent(&target_agent_id)?;
        let thread_title = req
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .or_else(|| {
                clean_external_id
                    .as_deref()
                    .map(|id| format!("[{source_key}] {id}"))
            })
            .unwrap_or_else(|| format!("[{source_key}] {}", derive_thread_title_from_prompt(&req.message)));

        let default_mcp = self.default_enabled_mcp_names();
        let thread = self.db.create_thread_with_options(
            &agent.meta.id,
            &thread_title,
            CreateThreadOptions {
                harness: None,
                working_directory: agent.meta.working_directory.clone(),
                permission_mode: agent.meta.permission_mode.clone(),
                agent_mode: agent.meta.agent_mode.clone(),
                enabled_mcp_servers: if agent.meta.mcp_servers.is_empty() {
                    None
                } else {
                    Some(agent.meta.mcp_servers.clone())
                },
                model: agent.meta.model.clone(),
            },
            Some(&self.current_default_working_directory()),
            &default_mcp,
        )?;

        let run = self
            .trigger_agent(
                &agent.meta.id,
                Some(formatted_message),
                Some(thread.id.clone()),
                &format!("inbox:{source_key}"),
                correlation.clone(),
                req.dry_run,
                Vec::new(),
            )
            .await?;

        let ext_record = if let Some(ref ext_id) = clean_external_id {
            Some(self.db.upsert_external_thread(
                &source_key,
                ext_id,
                &thread.id,
                Some(&run.id),
                &agent.meta.id,
                Some(&thread_title),
                &req.metadata,
            )?)
        } else {
            None
        };

        let _ = self.bus.publish(BusEvent::new(
            topic.clone(),
            EventKind::InboxEventReceived,
            Some(agent.meta.id.clone()),
            Some(thread.id.clone()),
            Some(run.id.clone()),
            correlation.clone(),
            json!({
                "source": source_key,
                "external_id": clean_external_id,
                "action": "thread_created",
                "sender": req.sender,
                "metadata": req.metadata,
            }),
        ));

        Ok(InboxEventResponse {
            accepted: true,
            action: "thread_created".to_string(),
            topic,
            correlation_id: correlation.correlation_id,
            thread_id: Some(thread.id),
            run_id: Some(run.id),
            agent_id: Some(agent.meta.id),
            external_thread: ext_record,
        })
    }

    fn resolve_inbox_agent_id(&self, source: &str, requested: Option<&str>) -> Result<String> {
        let guard = self.agents.read().expect("agents rwlock poisoned");
        if let Some(req_id) = requested.map(str::trim).filter(|s| !s.is_empty()) {
            if guard.contains_key(req_id) {
                return Ok(req_id.to_string());
            }
            return Err(anyhow!("requested agent `{req_id}` not found"));
        }
        let preferred: &[&str] = match source {
            "jira" | "linear" => &["jira-autoprep", "jarvis"],
            "github" | "gitlab" => &["github-reviewer", "jarvis"],
            "wiz" | "armorcode" | "security" => &["vuln-triage", "security-triage", "jarvis"],
            "file_monitor" | "file-monitor" | "ops" => &["prod-file-monitor", "jarvis"],
            "timesheet" => &["friday-timesheet", "jarvis"],
            _ => &["jarvis"],
        };
        for cand in preferred {
            if guard.contains_key(*cand) {
                return Ok((*cand).to_string());
            }
        }
        guard
            .keys()
            .next()
            .cloned()
            .ok_or_else(|| anyhow!("no agents loaded to handle inbox event"))
    }

    /// Assemble a self-contained, secret-redacted compliance/audit bundle for a run.
    pub fn build_run_audit_bundle(&self, run_id: &str) -> Result<Option<RunAuditBundle>> {
        let Some(mut run) = self.db.get_run(run_id)? else {
            return Ok(None);
        };
        let thread = self.db.get_thread(&run.thread_id)?;
        let mut messages = self.db.list_messages(&run.thread_id, 500)?;
        let mut approvals = self.db.list_approvals_for_run(run_id)?;
        let mut clarifications = self.db.list_clarifications_for_run(run_id)?;
        let mut events = self.db.list_events_for_run(run_id, 500)?;
        let mut subagents = self.db.list_subagent_runs_for_run(run_id)?;

        if self.redact_secrets_enabled() {
            if let Some(ref err) = run.error {
                run.error = Some(crate::redact::redact_str(err));
            }
            for m in &mut messages {
                m.content = crate::redact::redact_str(&m.content);
                if let Some(ref args) = m.tool_args {
                    m.tool_args = Some(crate::redact::redact_json(args));
                }
            }
            for a in &mut approvals {
                a.tool_args = crate::redact::redact_json(&a.tool_args);
                a.reason = crate::redact::redact_str(&a.reason);
                if let Some(ref note) = a.decision_note {
                    a.decision_note = Some(crate::redact::redact_str(note));
                }
            }
            for c in &mut clarifications {
                c.question = crate::redact::redact_str(&c.question);
                if let Some(ref ctx) = c.context {
                    c.context = Some(crate::redact::redact_str(ctx));
                }
                if let Some(ref ans) = c.answer {
                    c.answer = Some(crate::redact::redact_str(ans));
                }
            }
            for e in &mut events {
                e.payload = crate::redact::redact_json(&e.payload);
            }
            for s in &mut subagents {
                if let Some(ref p) = s.prompt {
                    s.prompt = Some(crate::redact::redact_str(p));
                }
                if let Some(ref out) = s.output_text {
                    s.output_text = Some(crate::redact::redact_str(out));
                }
                if let Some(ref err) = s.error {
                    s.error = Some(crate::redact::redact_str(err));
                }
                for tc in &mut s.tool_calls {
                    tc.arguments = crate::redact::redact_json(&tc.arguments);
                    if let Some(ref prev) = tc.result_preview {
                        tc.result_preview = Some(crate::redact::redact_str(prev));
                    }
                    if let Some(ref err) = tc.error {
                        tc.error = Some(crate::redact::redact_str(err));
                    }
                }
            }
        }

        Ok(Some(RunAuditBundle {
            exported_at: Utc::now(),
            run,
            thread,
            messages,
            approvals,
            clarifications,
            events,
            subagents,
        }))
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_started_run(
        self: Arc<Self>,
        agent: AgentDefinition,
        thread: ThreadRecord,
        mut run: RunRecord,
        user_prompt: String,
        attachments: Vec<String>,
        dry_run: bool,
        trigger_source: String,
        correlation: CorrelationContext,
        cancel_rx: watch::Receiver<bool>,
    ) {
        let _cancel_guard = CancelGuard {
            map: Arc::clone(&self.active_cancels),
            run_id: run.id.clone(),
        };

        let _ = self.bus.publish(BusEvent::new(
            format!("agent.{}.started", agent.meta.id),
            EventKind::AgentRunStarted,
            Some(agent.meta.id.clone()),
            Some(thread.id.clone()),
            Some(run.id.clone()),
            correlation.clone(),
            json!({ "trigger_source": trigger_source }),
        ));

        let (provider, resolved_model) = match self.providers.resolve(agent.meta.provider.as_deref())
        {
            Ok(resolved) => resolved,
            Err(err) => {
                let msg = err.to_string();
                let _ = self
                    .db
                    .update_run(&run.id, RunStatus::Failed, 0, Some(msg.clone()));
                let _ = self.bus.publish(BusEvent::new(
                    format!("agent.{}.failed", agent.meta.id),
                    EventKind::AgentRunFailed,
                    Some(agent.meta.id.clone()),
                    Some(thread.id.clone()),
                    Some(run.id.clone()),
                    correlation,
                    json!({ "error": msg }),
                ));
                return;
            }
        };

        let effective_model = thread
            .model
            .clone()
            .filter(|m| !m.trim().is_empty())
            .or_else(|| agent.meta.model.clone())
            .or(resolved_model);

        if provider.name() == self.harness.name() {
            self.execute_harness_run(
                &agent,
                &thread,
                &mut run,
                user_prompt,
                attachments,
                dry_run,
                effective_model,
                correlation,
                cancel_rx,
            )
            .await;
        } else {
            self.execute_legacy_provider_run(
                &agent,
                &thread.id,
                &mut run,
                provider,
                effective_model.as_deref(),
                correlation,
                cancel_rx,
            )
            .await;
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_harness_run(
        self: &Arc<Self>,
        agent: &AgentDefinition,
        thread: &ThreadRecord,
        run: &mut RunRecord,
        user_prompt: String,
        attachments: Vec<String>,
        dry_run: bool,
        effective_model: Option<String>,
        correlation: CorrelationContext,
        mut cancel_rx: watch::Receiver<bool>,
    ) {
        let session_id = match thread
            .harness_session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(existing) => existing.to_string(),
            None => {
                let generated = format!("jarvis-{}", thread.id);
                let _ = self
                    .db
                    .set_thread_harness_session_id(&thread.id, Some(&generated));
                generated
            }
        };

        if let Ok(mut guard) = self.active_cancels.write() {
            if let Some(entry) = guard.get_mut(&run.id) {
                entry.session_id = Some(session_id.clone());
            }
        }

        let system_instruction = self.build_harness_system_instruction(agent, thread, dry_run);
        let working_directory = thread
            .working_directory
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| self.current_default_working_directory());

        let mcp_servers = self.build_thread_mcp_servers(thread).await;
        let custom_tools = crate::app_tools::harness_specs_for_agent(agent);

        let req = HarnessTurnRequest {
            session_id: session_id.clone(),
            thread_id: thread.id.clone(),
            run_id: run.id.clone(),
            model: effective_model,
            prompt: user_prompt,
            attachments,
            system_instruction: Some(system_instruction),
            working_directory: Some(working_directory),
            additional_directories: vec![self.kb.root_dir_display()],
            permission_mode: thread.permission_mode.clone(),
            agent_mode: thread.agent_mode.clone(),
            mcp_servers,
            custom_tools,
            timeout_ms: Some(300_000),
        };

        let (event_tx, mut event_rx) = mpsc::unbounded_channel::<HarnessEvent>();
        let steps_counter = Arc::new(AtomicUsize::new(0));

        // Spawn live HarnessEvent consumer task
        let consumer_runtime = Arc::clone(self);
        let consumer_db = Arc::clone(&self.db);
        let consumer_bus = Arc::clone(&self.bus);
        let consumer_approvals = Arc::clone(&self.pending_harness_approvals);
        let consumer_clarifications = Arc::clone(&self.pending_harness_clarifications);
        let consumer_steps = Arc::clone(&steps_counter);
        let c_agent_id = agent.meta.id.clone();
        let c_agent_name = agent.meta.name.clone();
        let c_thread_id = thread.id.clone();
        let c_run_id = run.id.clone();
        let c_corr = correlation.clone();
        let latest_task_complete: Arc<std::sync::Mutex<Option<String>>> =
            Arc::new(std::sync::Mutex::new(None));
        let consumer_task_complete = Arc::clone(&latest_task_complete);

        let consumer_handle = tokio::spawn(async move {
            let mut subagent_states: HashMap<String, SubagentRunRecord> = HashMap::new();
            let make_subagent_record_id = |sid: &str| format!("{c_run_id}:{sid}");

            while let Some(ev) = event_rx.recv().await {
                match ev {
                    HarnessEvent::Delta { delta, subagent_id } => {
                        if let Some(sid) = subagent_id {
                            let rec_id = make_subagent_record_id(&sid);
                            if let Some(rec) = subagent_states.get_mut(&sid) {
                                let buf = rec.output_text.get_or_insert_with(String::new);
                                if buf.len() < 65_536 {
                                    buf.push_str(&delta);
                                }
                            }
                            consumer_bus.publish_ephemeral(BusEvent::new(
                                format!("thread.{c_thread_id}.subagent_delta"),
                                EventKind::MessageDelta,
                                Some(c_agent_id.clone()),
                                Some(c_thread_id.clone()),
                                Some(c_run_id.clone()),
                                c_corr.clone(),
                                json!({
                                    "delta": delta,
                                    "subagent_id": sid,
                                    "subagent_record_id": rec_id,
                                }),
                            ));
                        } else {
                            consumer_bus.publish_ephemeral(BusEvent::new(
                                format!("thread.{c_thread_id}.delta"),
                                EventKind::MessageDelta,
                                Some(c_agent_id.clone()),
                                Some(c_thread_id.clone()),
                                Some(c_run_id.clone()),
                                c_corr.clone(),
                                json!({ "delta": delta }),
                            ));
                        }
                    }
                    HarnessEvent::ReasoningDelta { delta, subagent_id } => {
                        if let Some(sid) = subagent_id {
                            let rec_id = make_subagent_record_id(&sid);
                            if let Some(rec) = subagent_states.get_mut(&sid) {
                                let buf = rec.reasoning_text.get_or_insert_with(String::new);
                                if buf.len() < 32_768 {
                                    buf.push_str(&delta);
                                }
                            }
                            consumer_bus.publish_ephemeral(BusEvent::new(
                                format!("thread.{c_thread_id}.subagent_reasoning"),
                                EventKind::ReasoningDelta,
                                Some(c_agent_id.clone()),
                                Some(c_thread_id.clone()),
                                Some(c_run_id.clone()),
                                c_corr.clone(),
                                json!({
                                    "delta": delta,
                                    "subagent_id": sid,
                                    "subagent_record_id": rec_id,
                                }),
                            ));
                        } else {
                            consumer_bus.publish_ephemeral(BusEvent::new(
                                format!("thread.{c_thread_id}.reasoning"),
                                EventKind::ReasoningDelta,
                                Some(c_agent_id.clone()),
                                Some(c_thread_id.clone()),
                                Some(c_run_id.clone()),
                                c_corr.clone(),
                                json!({ "delta": delta }),
                            ));
                        }
                    }
                    HarnessEvent::ToolStart {
                        tool_call_id,
                        tool_name,
                        arguments,
                        subagent_id,
                        parent_tool_call_id,
                    } => {
                        let step_num = consumer_steps.fetch_add(1, Ordering::AcqRel) + 1;
                        let _ = consumer_db.update_run(&c_run_id, RunStatus::Running, step_num, None);

                        if let Some(sid) = subagent_id.clone() {
                            let rec = subagent_states.entry(sid.clone()).or_insert_with(|| {
                                SubagentRunRecord {
                                    id: make_subagent_record_id(&sid),
                                    subagent_id: sid.clone(),
                                    run_id: c_run_id.clone(),
                                    thread_id: c_thread_id.clone(),
                                    parent_subagent_id: None,
                                    tool_call_id: parent_tool_call_id.clone(),
                                    name: sid.clone(),
                                    display_name: sid.clone(),
                                    agent_type: None,
                                    execution_mode: None,
                                    model: None,
                                    description: None,
                                    prompt: None,
                                    status: "running".to_string(),
                                    tool_calls: Vec::new(),
                                    output_text: None,
                                    reasoning_text: None,
                                    error: None,
                                    total_tool_calls: 0,
                                    total_tokens: None,
                                    usage: None,
                                    duration_ms: None,
                                    started_at: Utc::now(),
                                    finished_at: None,
                                }
                            });
                            if let Some(existing_tc) = rec
                                .tool_calls
                                .iter_mut()
                                .find(|tc| tc.tool_call_id == tool_call_id)
                            {
                                existing_tc.tool_name = tool_name.clone();
                                existing_tc.arguments = arguments.clone();
                                existing_tc.status = "running".to_string();
                            } else {
                                rec.tool_calls.push(SubagentToolCallRecord {
                                    tool_call_id: tool_call_id.clone(),
                                    tool_name: tool_name.clone(),
                                    arguments: arguments.clone(),
                                    status: "running".to_string(),
                                    result_preview: None,
                                    error: None,
                                    started_at: Utc::now(),
                                    finished_at: None,
                                });
                            }
                            rec.total_tool_calls = rec.total_tool_calls.max(rec.tool_calls.len());
                            let _ = consumer_db.upsert_subagent_run(rec);
                            let _ = consumer_bus.publish(BusEvent::new(
                                "subagent.updated",
                                EventKind::SubagentEvent,
                                Some(c_agent_id.clone()),
                                Some(c_thread_id.clone()),
                                Some(c_run_id.clone()),
                                c_corr.clone(),
                                json!({
                                    "event_type": "subagent.updated",
                                    "subagent_id": sid,
                                    "subagent_name": rec.display_name,
                                    "summary": format!("Running `{tool_name}`"),
                                    "subagent": rec,
                                }),
                            ));
                        }

                        let _ = consumer_bus.publish(BusEvent::new(
                            format!("tool.{tool_name}.started"),
                            EventKind::ToolCallStarted,
                            Some(c_agent_id.clone()),
                            Some(c_thread_id.clone()),
                            Some(c_run_id.clone()),
                            c_corr.clone(),
                            json!({
                                "tool_call_id": tool_call_id,
                                "tool": tool_name,
                                "tool_name": tool_name,
                                "args": arguments,
                                "subagent_id": subagent_id,
                                "parent_tool_call_id": parent_tool_call_id,
                            }),
                        ));
                    }
                    HarnessEvent::ToolComplete {
                        tool_call_id,
                        tool_name,
                        success,
                        result_preview,
                        error,
                        subagent_id,
                        parent_tool_call_id,
                        spawned_subagent_id,
                    } => {
                        let lowered = tool_name.trim().to_ascii_lowercase();
                        let normalized_tool =
                            lowered.strip_prefix("tool.").unwrap_or(&lowered);
                        let is_task_complete = normalized_tool == "task_complete";

                        let summary_text = if success {
                            let trimmed = result_preview.trim();
                            if trimmed.is_empty() {
                                format!("Tool `{tool_name}` completed.")
                            } else {
                                let max_chars = if is_task_complete {
                                    32_000
                                } else {
                                    2_000
                                };
                                truncate_preview(trimmed, max_chars)
                            }
                        } else {
                            let err_msg = error.as_deref().unwrap_or("Tool execution failed");
                            format!("Tool `{tool_name}` failed: {err_msg}")
                        };

                        if is_task_complete && success && subagent_id.is_none() {
                            let trimmed = result_preview.trim();
                            if !trimmed.is_empty() {
                                if let Ok(mut guard) = consumer_task_complete.lock() {
                                    *guard = Some(truncate_preview(trimmed, 32_000));
                                }
                            }
                        }

                        if let Some(sid) = subagent_id.clone() {
                            if let Some(rec) = subagent_states.get_mut(&sid) {
                                let now = Utc::now();
                                if let Some(tc) = rec
                                    .tool_calls
                                    .iter_mut()
                                    .find(|tc| tc.tool_call_id == tool_call_id)
                                {
                                    tc.status = if success {
                                        "completed".to_string()
                                    } else {
                                        "failed".to_string()
                                    };
                                    tc.result_preview = if result_preview.trim().is_empty() {
                                        None
                                    } else {
                                        Some(truncate_preview(&result_preview, 1200))
                                    };
                                    tc.error = error.clone();
                                    tc.finished_at = Some(now);
                                } else {
                                    rec.tool_calls.push(SubagentToolCallRecord {
                                        tool_call_id: tool_call_id.clone(),
                                        tool_name: tool_name.clone(),
                                        arguments: Value::Null,
                                        status: if success {
                                            "completed".to_string()
                                        } else {
                                            "failed".to_string()
                                        },
                                        result_preview: if result_preview.trim().is_empty() {
                                            None
                                        } else {
                                            Some(truncate_preview(&result_preview, 1200))
                                        },
                                        error: error.clone(),
                                        started_at: now,
                                        finished_at: Some(now),
                                    });
                                }
                                rec.total_tool_calls = rec.total_tool_calls.max(rec.tool_calls.len());
                                let _ = consumer_db.upsert_subagent_run(rec);
                                let _ = consumer_bus.publish(BusEvent::new(
                                    "subagent.updated",
                                    EventKind::SubagentEvent,
                                    Some(c_agent_id.clone()),
                                    Some(c_thread_id.clone()),
                                    Some(c_run_id.clone()),
                                    c_corr.clone(),
                                    json!({
                                        "event_type": "subagent.updated",
                                        "subagent_id": sid,
                                        "subagent_name": rec.display_name,
                                        "summary": format!("Finished `{tool_name}`"),
                                        "subagent": rec,
                                    }),
                                ));
                            }
                        } else {
                            // If this was the parent's `task` tool completing, attach its final output to the spawned subagent record
                            if let Some(spawned_sid) = spawned_subagent_id.as_deref() {
                                if let Some(rec) = subagent_states.get_mut(spawned_sid) {
                                    let trimmed = result_preview.trim();
                                    let should_fill = rec
                                        .output_text
                                        .as_deref()
                                        .map(|s| s.trim().is_empty())
                                        .unwrap_or(true);
                                    if should_fill && !trimmed.is_empty() {
                                        rec.output_text = Some(trimmed.to_string());
                                        let _ = consumer_db.upsert_subagent_run(rec);
                                        let _ = consumer_bus.publish(BusEvent::new(
                                            "subagent.updated",
                                            EventKind::SubagentEvent,
                                            Some(c_agent_id.clone()),
                                            Some(c_thread_id.clone()),
                                            Some(c_run_id.clone()),
                                            c_corr.clone(),
                                            json!({
                                                "event_type": "subagent.updated",
                                                "subagent_id": spawned_sid,
                                                "subagent_name": rec.display_name,
                                                "summary": rec.description,
                                                "subagent": rec,
                                            }),
                                        ));
                                    }
                                }
                            }

                            // Skip appending `task_complete` as a duplicate tool message in chat;
                            // its summary is merged cleanly into the single final assistant message below.
                            if !is_task_complete {
                                if let Ok(tool_msg) = consumer_db.append_message(
                                    &c_thread_id,
                                    "tool",
                                    &summary_text,
                                    Some(tool_name.clone()),
                                    Some(json!({
                                        "tool_call_id": tool_call_id,
                                        "success": success,
                                    })),
                                ) {
                                    let _ = consumer_bus.publish(BusEvent::new(
                                        format!("thread.{c_thread_id}.message"),
                                        EventKind::MessagePosted,
                                        Some(c_agent_id.clone()),
                                        Some(c_thread_id.clone()),
                                        Some(c_run_id.clone()),
                                        c_corr.clone(),
                                        json!({ "message": tool_msg }),
                                    ));
                                }
                            }
                        }

                        let _ = consumer_bus.publish(BusEvent::new(
                            format!("tool.{tool_name}.completed"),
                            EventKind::ToolCallCompleted,
                            Some(c_agent_id.clone()),
                            Some(c_thread_id.clone()),
                            Some(c_run_id.clone()),
                            c_corr.clone(),
                            json!({
                                "tool_call_id": tool_call_id,
                                "tool": tool_name,
                                "tool_name": tool_name,
                                "success": success,
                                "result_preview": truncate_preview(&result_preview, 500),
                                "error": error,
                                "subagent_id": subagent_id,
                                "parent_tool_call_id": parent_tool_call_id,
                            }),
                        ));
                    }
                    HarnessEvent::Subagent {
                        event_type,
                        agent_id: sub_id,
                        agent_name: sub_name,
                        summary,
                        raw,
                    } => {
                        let raw_str = |k: &str| -> Option<String> {
                            raw.get(k)
                                .and_then(|v| v.as_str())
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(|s| s.to_string())
                        };
                        let raw_u64 = |k: &str| -> Option<u64> { raw.get(k).and_then(|v| v.as_u64()) };

                        let canonical_sid = sub_id
                            .clone()
                            .filter(|s| !s.trim().is_empty())
                            .or_else(|| raw_str("tool_call_id"));

                        let persisted_record: Option<SubagentRunRecord> = if let Some(sid) =
                            canonical_sid.as_deref()
                        {
                            let now = Utc::now();
                            let rec = subagent_states.entry(sid.to_string()).or_insert_with(|| {
                                let name = raw_str("agent_name")
                                    .or_else(|| sub_name.clone())
                                    .unwrap_or_else(|| "subagent".to_string());
                                let display = raw_str("agent_display_name")
                                    .or_else(|| sub_name.clone())
                                    .unwrap_or_else(|| name.clone());
                                SubagentRunRecord {
                                    id: make_subagent_record_id(sid),
                                    subagent_id: sid.to_string(),
                                    run_id: c_run_id.clone(),
                                    thread_id: c_thread_id.clone(),
                                    parent_subagent_id: raw_str("parent_subagent_id"),
                                    tool_call_id: raw_str("tool_call_id"),
                                    name,
                                    display_name: display,
                                    agent_type: raw_str("agent_type"),
                                    execution_mode: raw_str("execution_mode"),
                                    model: raw_str("model"),
                                    description: raw_str("description").or_else(|| summary.clone()),
                                    prompt: raw_str("prompt"),
                                    status: "running".to_string(),
                                    tool_calls: Vec::new(),
                                    output_text: None,
                                    reasoning_text: None,
                                    error: None,
                                    total_tool_calls: 0,
                                    total_tokens: None,
                                    usage: None,
                                    duration_ms: None,
                                    started_at: now,
                                    finished_at: None,
                                }
                            });

                            if let Some(v) = raw_str("agent_name") {
                                rec.name = v;
                            }
                            if let Some(v) = raw_str("agent_display_name") {
                                rec.display_name = v;
                            }
                            if let Some(v) = raw_str("parent_subagent_id") {
                                rec.parent_subagent_id = Some(v);
                            }
                            if let Some(v) = raw_str("tool_call_id") {
                                rec.tool_call_id = Some(v);
                            }
                            if let Some(v) = raw_str("agent_type") {
                                rec.agent_type = Some(v);
                            }
                            if let Some(v) = raw_str("execution_mode") {
                                rec.execution_mode = Some(v);
                            }
                            if let Some(v) = raw_str("model") {
                                rec.model = Some(v);
                            }
                            if let Some(v) = raw_str("description") {
                                rec.description = Some(v);
                            }
                            if let Some(v) = raw_str("prompt") {
                                rec.prompt = Some(v);
                            }

                            match event_type.as_str() {
                                "subagent.started" => {
                                    rec.status = "running".to_string();
                                }
                                "subagent.configured" => {}
                                "subagent.message" => {
                                    if let Some(txt) = raw_str("output_text") {
                                        rec.output_text = Some(txt);
                                    }
                                }
                                "subagent.completed" => {
                                    let cancelled = raw
                                        .get("cancelled")
                                        .and_then(|v| v.as_bool())
                                        .unwrap_or(false);
                                    rec.status = if cancelled {
                                        "canceled".to_string()
                                    } else {
                                        "completed".to_string()
                                    };
                                    rec.finished_at = Some(now);
                                    if let Some(ms) = raw_u64("duration_ms") {
                                        rec.duration_ms = Some(ms);
                                    } else if rec.duration_ms.is_none() {
                                        rec.duration_ms =
                                            Some((now - rec.started_at).num_milliseconds().max(0) as u64);
                                    }
                                    if let Some(tok) = raw_u64("total_tokens") {
                                        rec.total_tokens = Some(tok);
                                    }
                                    if let Some(calls) = raw_u64("total_tool_calls") {
                                        rec.total_tool_calls =
                                            rec.total_tool_calls.max(calls as usize);
                                    }
                                }
                                "subagent.failed" => {
                                    rec.status = "failed".to_string();
                                    rec.finished_at = Some(now);
                                    rec.error = raw_str("error").or_else(|| summary.clone());
                                    if let Some(ms) = raw_u64("duration_ms") {
                                        rec.duration_ms = Some(ms);
                                    } else if rec.duration_ms.is_none() {
                                        rec.duration_ms =
                                            Some((now - rec.started_at).num_milliseconds().max(0) as u64);
                                    }
                                    if let Some(tok) = raw_u64("total_tokens") {
                                        rec.total_tokens = Some(tok);
                                    }
                                    if let Some(calls) = raw_u64("total_tool_calls") {
                                        rec.total_tool_calls =
                                            rec.total_tool_calls.max(calls as usize);
                                    }
                                }
                                _ => {}
                            }

                            if event_type != "subagent.selected" {
                                let _ = consumer_db.upsert_subagent_run(rec);
                                Some(rec.clone())
                            } else {
                                None
                            }
                        } else {
                            None
                        };

                        let _ = consumer_bus.publish(BusEvent::new(
                            format!("subagent.{event_type}"),
                            EventKind::SubagentEvent,
                            Some(c_agent_id.clone()),
                            Some(c_thread_id.clone()),
                            Some(c_run_id.clone()),
                            c_corr.clone(),
                            json!({
                                "event_type": event_type,
                                "subagent_id": canonical_sid.or(sub_id),
                                "subagent_name": sub_name,
                                "summary": summary,
                                "subagent": persisted_record,
                                "raw": raw,
                            }),
                        ));
                    }
                    HarnessEvent::PermissionRequest {
                        approval_id,
                        kind,
                        tool_name,
                        tool_args,
                        reason,
                    } => {
                        match consumer_db.create_approval_with_id(
                            &approval_id,
                            &c_run_id,
                            &c_thread_id,
                            &c_agent_id,
                            &tool_name,
                            tool_args,
                            &reason,
                        ) {
                            Ok(approval) => {
                                let step_num = consumer_steps.load(Ordering::Acquire);
                                let _ = consumer_db.update_run(
                                    &c_run_id,
                                    RunStatus::WaitingApproval,
                                    step_num,
                                    None,
                                );
                                if let Ok(mut g) = consumer_approvals.write() {
                                    g.insert(
                                        approval_id.clone(),
                                        PendingHarnessApproval {
                                            run_id: c_run_id.clone(),
                                            thread_id: c_thread_id.clone(),
                                            agent_id: c_agent_id.clone(),
                                            wakeup: ApprovalWakeup::HarnessRpc,
                                        },
                                    );
                                }
                                let _ = consumer_bus.publish(BusEvent::new(
                                    format!("approval.requested.{c_agent_id}"),
                                    EventKind::ApprovalRequested,
                                    Some(c_agent_id.clone()),
                                    Some(c_thread_id.clone()),
                                    Some(c_run_id.clone()),
                                    c_corr.clone(),
                                    json!({ "approval": approval, "kind": kind }),
                                ));
                            }
                            Err(err) => {
                                error!(approval_id = %approval_id, %err, "Failed to persist harness approval request");
                            }
                        }
                    }
                    HarnessEvent::UserInputRequest {
                        clarification_id,
                        question,
                        choices,
                        allow_freeform,
                    } => {
                        let record = ClarificationRecord {
                            id: clarification_id.clone(),
                            run_id: c_run_id.clone(),
                            thread_id: c_thread_id.clone(),
                            parent_thread_id: None,
                            parent_run_id: None,
                            correlation_id: c_corr.correlation_id.clone(),
                            agent_id: c_agent_id.clone(),
                            agent_name: c_agent_name.clone(),
                            question,
                            context: if allow_freeform {
                                None
                            } else {
                                Some("Select one of the options below.".to_string())
                            },
                            options: choices,
                            remember_key: None,
                            status: "pending".to_string(),
                            answer: None,
                            remembered: false,
                            created_at: Utc::now(),
                            answered_at: None,
                        };
                        match consumer_db.create_clarification(record) {
                            Ok(clarification) => {
                                let step_num = consumer_steps.load(Ordering::Acquire);
                                let _ = consumer_db.update_run(
                                    &c_run_id,
                                    RunStatus::WaitingInput,
                                    step_num,
                                    None,
                                );
                                if let Ok(mut g) = consumer_clarifications.write() {
                                    g.insert(
                                        clarification_id.clone(),
                                        PendingHarnessClarification {
                                            run_id: c_run_id.clone(),
                                            thread_id: c_thread_id.clone(),
                                            agent_id: c_agent_id.clone(),
                                        },
                                    );
                                }
                                let _ = consumer_bus.publish(BusEvent::new(
                                    format!("clarification.requested.{c_agent_id}"),
                                    EventKind::ClarificationRequested,
                                    Some(c_agent_id.clone()),
                                    Some(c_thread_id.clone()),
                                    Some(c_run_id.clone()),
                                    c_corr.clone(),
                                    json!({
                                        "clarification": clarification,
                                        "allow_freeform": allow_freeform,
                                    }),
                                ));
                            }
                            Err(err) => {
                                error!(clarification_id = %clarification_id, %err, "Failed to persist harness clarification request");
                            }
                        }
                    }
                    HarnessEvent::ToolInvoke {
                        invocation_id,
                        tool_call_id: _,
                        tool_name,
                        arguments,
                    } => {
                        let rt = Arc::clone(&consumer_runtime);
                        let step_num = consumer_steps.load(Ordering::Acquire);
                        let ctx = crate::app_tools::AppToolContext {
                            agent_id: c_agent_id.clone(),
                            thread_id: c_thread_id.clone(),
                            run_id: c_run_id.clone(),
                            correlation: c_corr.clone(),
                        };
                        tokio::spawn(async move {
                            let (ok, result_text, err_msg) = rt
                                .execute_harness_app_tool(&ctx, &tool_name, &arguments, step_num)
                                .await;
                            if let Err(send_err) = rt
                                .harness
                                .respond_tool_invocation(&invocation_id, ok, result_text, err_msg)
                                .await
                            {
                                error!(
                                    invocation_id = %invocation_id,
                                    tool = %tool_name,
                                    %send_err,
                                    "Failed to deliver custom tool response to harness"
                                );
                            }
                        });
                    }
                    HarnessEvent::Usage(u) => {
                        let input = UsageRecordInput {
                            thread_id: c_thread_id.clone(),
                            run_id: c_run_id.clone(),
                            agent_id: c_agent_id.clone(),
                            subagent_id: u.subagent_id.clone(),
                            model: u.model.clone(),
                            is_byok: u.is_byok,
                            interaction_type: u.interaction_type.clone(),
                            initiator: u.initiator.clone(),
                            input_tokens: u.input_tokens,
                            output_tokens: u.output_tokens,
                            cache_read_tokens: u.cache_read_tokens,
                            cache_write_tokens: u.cache_write_tokens,
                            reasoning_tokens: u.reasoning_tokens,
                            premium_cost: u.cost,
                            nano_aiu: u.nano_aiu,
                            ai_credits_status: u.ai_credits_status.clone(),
                            duration_ms: u.duration_ms,
                            api_call_id: u.api_call_id.clone(),
                        };
                        if let Err(err) = consumer_db.insert_usage_record(&input) {
                            warn!(run_id = %c_run_id, %err, "Failed to persist usage record");
                        }

                        let thread_usage = consumer_db.get_thread_usage(&c_thread_id).ok();
                        let run_usage = consumer_db.get_run_usage(&c_run_id).ok().flatten();
                        let mut subagent_record_id: Option<String> = None;
                        let subagent_usage = if let Some(ref sid) = u.subagent_id {
                            let sub_u = consumer_db
                                .get_subagent_usage(&c_run_id, sid)
                                .ok()
                                .flatten();
                            let state_key = if subagent_states.contains_key(sid) {
                                Some(sid.clone())
                            } else {
                                subagent_states
                                    .iter()
                                    .find(|(_, rec)| rec.tool_call_id.as_deref() == Some(sid.as_str()))
                                    .map(|(k, _)| k.clone())
                            };
                            if let Some(key) = state_key {
                                if let Some(rec) = subagent_states.get_mut(&key) {
                                    subagent_record_id = Some(rec.id.clone());
                                    if let Some(ref su) = sub_u {
                                        rec.usage = Some(su.clone());
                                        rec.total_tokens = Some(su.total_tokens);
                                    }
                                    let _ = consumer_db.upsert_subagent_run(rec);
                                }
                            }
                            sub_u
                        } else {
                            None
                        };

                        consumer_bus.publish_ephemeral(BusEvent::new(
                            format!("thread.{c_thread_id}.usage"),
                            EventKind::UsageUpdated,
                            Some(c_agent_id.clone()),
                            Some(c_thread_id.clone()),
                            Some(c_run_id.clone()),
                            c_corr.clone(),
                            json!({
                                "thread_usage": thread_usage,
                                "run_usage": run_usage,
                                "subagent_id": u.subagent_id,
                                "subagent_record_id": subagent_record_id,
                                "subagent_usage": subagent_usage,
                            }),
                        ));
                    }
                    HarnessEvent::ContextUsage(ctx) => {
                        if ctx.subagent_id.is_none() {
                            let snapshot = ContextUsageSnapshot {
                                current_tokens: ctx.current_tokens,
                                token_limit: ctx.token_limit,
                                messages_length: ctx.messages_length,
                                system_tokens: ctx.system_tokens,
                                conversation_tokens: ctx.conversation_tokens,
                                tool_definitions_tokens: ctx.tool_definitions_tokens,
                                updated_at: Some(Utc::now()),
                            };
                            if let Err(err) =
                                consumer_db.update_thread_context_usage(&c_thread_id, &snapshot)
                            {
                                warn!(
                                    thread_id = %c_thread_id,
                                    %err,
                                    "Failed to persist thread context usage snapshot"
                                );
                            }
                            consumer_bus.publish_ephemeral(BusEvent::new(
                                format!("thread.{c_thread_id}.context"),
                                EventKind::ContextUpdated,
                                Some(c_agent_id.clone()),
                                Some(c_thread_id.clone()),
                                Some(c_run_id.clone()),
                                c_corr.clone(),
                                json!({ "context": snapshot }),
                            ));
                        }
                    }
                }
            }
        });

        let outcome = tokio::select! {
            biased;
            _ = wait_canceled(&mut cancel_rx) => {
                let _ = self.harness.cancel_session(&session_id, None).await;
                None
            }
            res = self.harness.send_turn(req, event_tx) => Some(res),
        };

        // Ensure all streamed events are flushed before posting final assistant message
        let _ = tokio::time::timeout(Duration::from_secs(2), consumer_handle).await;
        self.clear_pending_for_run(&run.id);

        let finalize_status = match &outcome {
            None => ("canceled", Some("Stopped by user.")),
            Some(Ok(_)) => ("completed", None),
            Some(Err(_)) if *cancel_rx.borrow() => ("canceled", Some("Stopped by user.")),
            Some(Err(_)) => ("failed", Some("Parent run failed")),
        };
        if let Ok(finalized) = self.db.finalize_running_subagents_for_run(
            &run.id,
            finalize_status.0,
            finalize_status.1,
        ) {
            for rec in finalized {
                let _ = self.bus.publish(BusEvent::new(
                    format!("subagent.{}", rec.status),
                    EventKind::SubagentEvent,
                    Some(agent.meta.id.clone()),
                    Some(thread.id.clone()),
                    Some(run.id.clone()),
                    correlation.clone(),
                    json!({
                        "event_type": if rec.status == "failed" { "subagent.failed" } else { "subagent.completed" },
                        "subagent_id": rec.subagent_id,
                        "subagent_name": rec.display_name,
                        "summary": rec.description,
                        "subagent": rec,
                    }),
                ));
            }
        }

        let steps_taken = steps_counter.load(Ordering::Acquire);

        match outcome {
            None => {
                let note = "Stopped by user.".to_string();
                let msg = self
                    .db
                    .append_message(&thread.id, "assistant", &note, None, None)
                    .ok();
                let _ = self.db.update_run(
                    &run.id,
                    RunStatus::Canceled,
                    steps_taken,
                    Some(note.clone()),
                );
                if let Some(m) = msg {
                    let _ = self.bus.publish(BusEvent::new(
                        format!("thread.{}.message", thread.id),
                        EventKind::MessagePosted,
                        Some(agent.meta.id.clone()),
                        Some(thread.id.clone()),
                        Some(run.id.clone()),
                        correlation.clone(),
                        json!({ "message": m }),
                    ));
                }
                let _ = self.bus.publish(BusEvent::new(
                    format!("agent.{}.canceled", agent.meta.id),
                    EventKind::AgentRunCanceled,
                    Some(agent.meta.id.clone()),
                    Some(thread.id.clone()),
                    Some(run.id.clone()),
                    correlation,
                    json!({ "steps": steps_taken, "reason": note }),
                ));
                run.status = RunStatus::Canceled;
                run.error = Some(note);
            }
            Some(Ok(result)) => {
                if !result.session_id.is_empty() && result.session_id != session_id {
                    let _ = self
                        .db
                        .set_thread_harness_session_id(&thread.id, Some(&result.session_id));
                }
                let total_steps = steps_taken.max(result.tool_executions.len()).max(1);
                let task_complete_summary = latest_task_complete
                    .lock()
                    .ok()
                    .and_then(|mut g| g.take())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                let raw_content = result.content.trim();
                let final_text = match (raw_content.is_empty(), task_complete_summary) {
                    (true, Some(summary)) => summary,
                    (true, None) => "(completed)".to_string(),
                    (false, Some(summary))
                        if summary.chars().count() > raw_content.chars().count() + 80 =>
                    {
                        // Autopilot runs often stream a brief opening preamble ("I'll open...")
                        // and place the complete report in `task_complete`; emit only that single final report.
                        summary
                    }
                    (false, _) => result.content,
                };
                if let Ok(msg) =
                    self.db
                        .append_message(&thread.id, "assistant", &final_text, None, None)
                {
                    let _ = self.bus.publish(BusEvent::new(
                        format!("thread.{}.message", thread.id),
                        EventKind::MessagePosted,
                        Some(agent.meta.id.clone()),
                        Some(thread.id.clone()),
                        Some(run.id.clone()),
                        correlation.clone(),
                        json!({ "message": msg }),
                    ));
                }
                let _ = self
                    .db
                    .update_run(&run.id, RunStatus::Completed, total_steps, None);
                let _ = self.bus.publish(BusEvent::new(
                    format!("agent.{}.completed", agent.meta.id),
                    EventKind::AgentRunCompleted,
                    Some(agent.meta.id.clone()),
                    Some(thread.id.clone()),
                    Some(run.id.clone()),
                    correlation,
                    json!({
                        "steps": total_steps,
                        "session_id": result.session_id,
                    }),
                ));
                run.status = RunStatus::Completed;
                run.steps_taken = total_steps;
            }
            Some(Err(err)) => {
                if *cancel_rx.borrow() {
                    let note = "Stopped by user.".to_string();
                    let _ = self.db.update_run(
                        &run.id,
                        RunStatus::Canceled,
                        steps_taken,
                        Some(note.clone()),
                    );
                    let _ = self.bus.publish(BusEvent::new(
                        format!("agent.{}.canceled", agent.meta.id),
                        EventKind::AgentRunCanceled,
                        Some(agent.meta.id.clone()),
                        Some(thread.id.clone()),
                        Some(run.id.clone()),
                        correlation,
                        json!({ "steps": steps_taken, "reason": note }),
                    ));
                    return;
                }

                error!(agent_id = %agent.meta.id, run_id = %run.id, %err, "Harness session turn failed");
                let err_str = err.to_string();
                if let Ok(msg) = self.db.append_message(
                    &thread.id,
                    "assistant",
                    &format!("Harness `{}` turn failed: {err_str}", self.harness.name()),
                    None,
                    None,
                ) {
                    let _ = self.bus.publish(BusEvent::new(
                        format!("thread.{}.message", thread.id),
                        EventKind::MessagePosted,
                        Some(agent.meta.id.clone()),
                        Some(thread.id.clone()),
                        Some(run.id.clone()),
                        correlation.clone(),
                        json!({ "message": msg }),
                    ));
                }
                let _ = self.db.update_run(
                    &run.id,
                    RunStatus::Failed,
                    steps_taken,
                    Some(err_str.clone()),
                );
                let _ = self.bus.publish(BusEvent::new(
                    format!("agent.{}.failed", agent.meta.id),
                    EventKind::AgentRunFailed,
                    Some(agent.meta.id.clone()),
                    Some(thread.id.clone()),
                    Some(run.id.clone()),
                    correlation,
                    json!({ "error": err_str }),
                ));
                run.status = RunStatus::Failed;
                run.error = Some(err_str);
            }
        }
    }

    fn build_harness_system_instruction(
        &self,
        agent: &AgentDefinition,
        thread: &ThreadRecord,
        dry_run: bool,
    ) -> String {
        let memories = self.db.list_memories(&agent.meta.id).unwrap_or_default();
        let memory_block = if memories.is_empty() {
            String::new()
        } else {
            let lines: Vec<String> = memories
                .into_iter()
                .map(|(k, v)| format!("- {k}: {v}"))
                .collect();
            format!("\n\n## Persistent Memory\n{}", lines.join("\n"))
        };

        let kb_block = self.kb.prompt_context();

        let control_plane_block = format!(
            "\n\n## Session Context\n\
             - Thread: `{}` (`{}`) | Mode: `{}` / `{}` | Date: `{}`\n\
             - Native `jarvis_*` control-plane tools are available (via tool search if deferred).",
            thread.id,
            thread.title,
            thread.agent_mode,
            thread.permission_mode,
            Local::now().format("%Y-%m-%d %Z"),
        );

        let dry_run_note = if dry_run {
            "\n\n## Dry-Run Mode\nAnalyze and propose steps only; do not perform destructive writes, external mutations, or form submissions."
        } else {
            ""
        };

        format!(
            "You are `{}` ({}) in the Jarvis control plane. Follow your runbook; ask a concise question if intent or required values are unclear.\n\n## Runbook\n{}{}{}{}{}",
            agent.meta.name,
            agent.meta.id,
            agent.instructions,
            control_plane_block,
            kb_block,
            memory_block,
            dry_run_note
        )
    }

    async fn build_thread_mcp_servers(
        &self,
        thread: &ThreadRecord,
    ) -> HashMap<String, HarnessMcpServer> {
        let configured = self.mcp_servers_snapshot();
        let mut out = HashMap::new();
        for srv in configured {
            if !srv.enabled {
                continue;
            }
            if !thread.enabled_mcp_servers.iter().any(|name| name == &srv.name) {
                continue;
            }
            let transport = srv.effective_transport();
            let tools = if srv.tools.is_empty() {
                vec!["*".to_string()]
            } else {
                srv.tools.clone()
            };

            if transport == "http" || transport == "sse" {
                let Some(raw_url) = srv.url.as_deref().map(str::trim).filter(|u| !u.is_empty()) else {
                    continue;
                };
                let resolved_headers = resolve_map_with_secrets(&srv.headers, Some(&self.secrets));
                out.insert(
                    srv.name.clone(),
                    HarnessMcpServer {
                        transport_type: transport.to_string(),
                        command: None,
                        args: Vec::new(),
                        url: Some(resolve_template_with_secrets(raw_url, Some(&self.secrets))),
                        headers: if resolved_headers.is_empty() {
                            None
                        } else {
                            Some(resolved_headers)
                        },
                        env: None,
                        cwd: None,
                        tools,
                    },
                );
                continue;
            }

            let is_playwright = srv.name.eq_ignore_ascii_case("playwright")
                || srv.args.iter().any(|a| a.contains("@playwright/mcp"));
            let mut args = srv.args;

            if is_playwright && !args.iter().any(|a| a == "--cdp-endpoint") {
                match self.browser.ensure_running().await {
                    Ok(_) => {
                        // Strip --user-data-dir <path> because @playwright/mcp cannot combine
                        // --user-data-dir with --cdp-endpoint; the managed Chromium owns the profile.
                        let mut cleaned = Vec::with_capacity(args.len() + 2);
                        let mut i = 0;
                        while i < args.len() {
                            if args[i] == "--user-data-dir" {
                                i += 2;
                                continue;
                            }
                            if args[i].starts_with("--user-data-dir=") {
                                i += 1;
                                continue;
                            }
                            cleaned.push(args[i].clone());
                            i += 1;
                        }
                        cleaned.push("--cdp-endpoint".to_string());
                        cleaned.push(self.browser.cdp_endpoint());
                        args = cleaned;
                        info!(
                            cdp = %self.browser.cdp_endpoint(),
                            "Attached Playwright MCP to shared Jarvis CDP browser"
                        );
                    }
                    Err(err) => {
                        warn!(%err, "Could not start shared CDP browser; falling back to standalone Playwright MCP");
                    }
                }
            }

            let resolved_env = resolve_map_with_secrets(&srv.env, Some(&self.secrets));
            out.insert(
                srv.name.clone(),
                HarnessMcpServer {
                    transport_type: "local".to_string(),
                    command: Some(srv.command),
                    args,
                    url: None,
                    headers: None,
                    env: if resolved_env.is_empty() {
                        None
                    } else {
                        Some(resolved_env)
                    },
                    cwd: srv.cwd,
                    tools,
                },
            );
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_legacy_provider_run(
        self: &Arc<Self>,
        agent: &AgentDefinition,
        thread_id: &str,
        run: &mut RunRecord,
        provider: Arc<dyn ModelProvider>,
        effective_model: Option<&str>,
        correlation: CorrelationContext,
        mut cancel_rx: watch::Receiver<bool>,
    ) {
        let finalize_canceled = |run: &mut RunRecord, step: usize| {
            let note = "Stopped by user.".to_string();
            let msg = self
                .db
                .append_message(thread_id, "assistant", &note, None, None)
                .ok();
            let _ = self
                .db
                .update_run(&run.id, RunStatus::Canceled, step, Some(note.clone()));
            if let Some(m) = msg {
                let _ = self.bus.publish(BusEvent::new(
                    format!("thread.{thread_id}.message"),
                    EventKind::MessagePosted,
                    Some(agent.meta.id.clone()),
                    Some(thread_id.to_string()),
                    Some(run.id.clone()),
                    correlation.clone(),
                    json!({ "message": m }),
                ));
            }
            let _ = self.bus.publish(BusEvent::new(
                format!("agent.{}.canceled", agent.meta.id),
                EventKind::AgentRunCanceled,
                Some(agent.meta.id.clone()),
                Some(thread_id.to_string()),
                Some(run.id.clone()),
                correlation.clone(),
                json!({ "steps": step, "reason": note }),
            ));
            run.status = RunStatus::Canceled;
            run.error = Some(note);
        };

        let mut tool_specs = self.tools.specs_for_agent(agent);
        let mut seen_names: std::collections::HashSet<String> =
            tool_specs.iter().map(|s| s.name.clone()).collect();
        for app_spec in crate::app_tools::provider_specs_for_agent(agent) {
            if seen_names.insert(app_spec.name.clone()) {
                tool_specs.push(app_spec);
            }
        }
        let max_steps = agent
            .meta
            .max_steps
            .min(self.guardrails_config().default_max_steps)
            .max(1);

        for step in 1..=max_steps {
            if *cancel_rx.borrow() {
                finalize_canceled(run, step.saturating_sub(1));
                return;
            }
            run.steps_taken = step;
            let history = match self.build_chat_messages(agent, thread_id) {
                Ok(h) => h,
                Err(err) => {
                    let msg = err.to_string();
                    let _ = self
                        .db
                        .update_run(&run.id, RunStatus::Failed, step, Some(msg));
                    return;
                }
            };
            let completion = tokio::select! {
                biased;
                _ = wait_canceled(&mut cancel_rx) => {
                    finalize_canceled(run, step);
                    return;
                }
                res = provider.complete(effective_model, &history, &tool_specs) => res,
            };
            let response = match completion {
                Ok(r) => r,
                Err(err) => {
                    error!(agent_id = %agent.meta.id, run_id = %run.id, %err, "Provider completion failed");
                    let err_str = err.to_string();
                    if let Ok(msg) = self.db.append_message(
                        thread_id,
                        "assistant",
                        &format!("Run failed calling provider `{}`: {err_str}", provider.name()),
                        None,
                        None,
                    ) {
                        let _ = self.bus.publish(BusEvent::new(
                            format!("thread.{thread_id}.message"),
                            EventKind::MessagePosted,
                            Some(agent.meta.id.clone()),
                            Some(thread_id.to_string()),
                            Some(run.id.clone()),
                            correlation.clone(),
                            json!({ "message": msg }),
                        ));
                    }
                    let _ = self.db.update_run(
                        &run.id,
                        RunStatus::Failed,
                        step,
                        Some(err_str.clone()),
                    );
                    let _ = self.bus.publish(BusEvent::new(
                        format!("agent.{}.failed", agent.meta.id),
                        EventKind::AgentRunFailed,
                        Some(agent.meta.id.clone()),
                        Some(thread_id.to_string()),
                        Some(run.id.clone()),
                        correlation.clone(),
                        json!({ "error": err_str }),
                    ));
                    run.status = RunStatus::Failed;
                    run.error = Some(err_str);
                    return;
                }
            };

            if response.tool_calls.is_empty() {
                let final_text = response
                    .content
                    .unwrap_or_else(|| "(no response text)".to_string());
                if let Ok(msg) =
                    self.db
                        .append_message(thread_id, "assistant", &final_text, None, None)
                {
                    let _ = self.bus.publish(BusEvent::new(
                        format!("thread.{thread_id}.message"),
                        EventKind::MessagePosted,
                        Some(agent.meta.id.clone()),
                        Some(thread_id.to_string()),
                        Some(run.id.clone()),
                        correlation.clone(),
                        json!({ "message": msg }),
                    ));
                }
                let _ = self.db.update_run(&run.id, RunStatus::Completed, step, None);
                let _ = self.bus.publish(BusEvent::new(
                    format!("agent.{}.completed", agent.meta.id),
                    EventKind::AgentRunCompleted,
                    Some(agent.meta.id.clone()),
                    Some(thread_id.to_string()),
                    Some(run.id.clone()),
                    correlation,
                    json!({ "steps": step }),
                ));
                run.status = RunStatus::Completed;
                return;
            }

            // Evaluate and execute requested tool calls under tiered trust policy
            for call in response.tool_calls {
                if *cancel_rx.borrow() {
                    finalize_canceled(run, step);
                    return;
                }
                let decision = if crate::app_tools::is_app_tool(&call.name) {
                    let ctx = crate::app_tools::AppToolContext {
                        agent_id: agent.meta.id.clone(),
                        thread_id: thread_id.to_string(),
                        run_id: run.id.clone(),
                        correlation: correlation.clone(),
                    };
                    if let Some(reason) = crate::app_tools::app_tool_approval_reason(
                        self,
                        &ctx,
                        &call.name,
                        &call.arguments,
                    ) {
                        PolicyDecision::RequireApproval { reason }
                    } else {
                        let declared_risk = self.tools.declared_risk(&call.name);
                        PolicyEvaluator::evaluate(agent, &call.name, declared_risk)
                    }
                } else {
                    let declared_risk = self.tools.declared_risk(&call.name);
                    PolicyEvaluator::evaluate(agent, &call.name, declared_risk)
                };
                match decision {
                    PolicyDecision::RequireApproval { reason } => {
                        if let Ok(approval) = self.db.create_approval(
                            &run.id,
                            thread_id,
                            &agent.meta.id,
                            &call.name,
                            call.arguments.clone(),
                            &reason,
                        ) {
                            let pause_msg = self
                                .db
                                .append_message(
                                    thread_id,
                                    "assistant",
                                    &format!(
                                        "Approval required before running `{}`.\nReason: {reason}\nUse the Approval Queue to approve or reject.",
                                        call.name
                                    ),
                                    Some(call.name.clone()),
                                    Some(call.arguments.clone()),
                                )
                                .ok();
                            let _ = self.db.update_run(
                                &run.id,
                                RunStatus::WaitingApproval,
                                step,
                                None,
                            );
                            let _ = self.bus.publish(BusEvent::new(
                                format!("approval.requested.{}", agent.meta.id),
                                EventKind::ApprovalRequested,
                                Some(agent.meta.id.clone()),
                                Some(thread_id.to_string()),
                                Some(run.id.clone()),
                                correlation.clone(),
                                json!({ "approval": approval, "message": pause_msg }),
                            ));
                        }
                        run.status = RunStatus::WaitingApproval;
                        return;
                    }
                    PolicyDecision::Deny { reason } => {
                        let _ = self.db.append_message(
                            thread_id,
                            "tool",
                            &format!("Tool `{}` denied by policy: {reason}", call.name),
                            Some(call.name.clone()),
                            Some(call.arguments.clone()),
                        );
                    }
                    PolicyDecision::Allow | PolicyDecision::AllowWithNotification => {
                        let _ = self.bus.publish(BusEvent::new(
                            format!("tool.{}.started", call.name),
                            EventKind::ToolCallStarted,
                            Some(agent.meta.id.clone()),
                            Some(thread_id.to_string()),
                            Some(run.id.clone()),
                            correlation.clone(),
                            json!({ "tool": call.name, "tool_name": call.name, "args": call.arguments }),
                        ));

                        let outcome = tokio::select! {
                            biased;
                            _ = wait_canceled(&mut cancel_rx) => {
                                finalize_canceled(run, step);
                                return;
                            }
                            res = async {
                                if crate::app_tools::is_app_tool(&call.name) {
                                    let ctx = crate::app_tools::AppToolContext {
                                        agent_id: agent.meta.id.clone(),
                                        thread_id: thread_id.to_string(),
                                        run_id: run.id.clone(),
                                        correlation: correlation.clone(),
                                    };
                                    crate::app_tools::execute_app_tool(
                                        self,
                                        &ctx,
                                        &call.name,
                                        &call.arguments,
                                    )
                                    .await
                                } else {
                                    self.tools
                                        .execute(
                                            agent,
                                            thread_id,
                                            &run.id,
                                            &correlation,
                                            &call.name,
                                            &call.arguments,
                                        )
                                        .await
                                }
                            } => res,
                        };

                        match outcome {
                            Ok(val) => {
                                let waiting_auth = val
                                    .get("waiting_for_auth")
                                    .and_then(|v| v.as_bool())
                                    .unwrap_or(false);

                                let content = serde_json::to_string_pretty(&val)
                                    .unwrap_or_else(|_| val.to_string());
                                let _ = self.db.append_message(
                                    thread_id,
                                    "tool",
                                    &content,
                                    Some(call.name.clone()),
                                    Some(call.arguments.clone()),
                                );

                                let _ = self.bus.publish(BusEvent::new(
                                    format!("tool.{}.completed", call.name),
                                    EventKind::ToolCallCompleted,
                                    Some(agent.meta.id.clone()),
                                    Some(thread_id.to_string()),
                                    Some(run.id.clone()),
                                    correlation.clone(),
                                    json!({ "tool": call.name, "tool_name": call.name, "waiting_for_auth": waiting_auth }),
                                ));

                                if waiting_auth {
                                    let _ = self.db.append_message(
                                        thread_id,
                                        "assistant",
                                        "Your browser session needs SSO/MFA sign-in. Please authenticate in the Playwright Chromium profile and reply `done` here so I can resume.",
                                        None,
                                        None,
                                    );
                                    let _ = self.db.update_run(
                                        &run.id,
                                        RunStatus::WaitingAuth,
                                        step,
                                        None,
                                    );
                                    let _ = self.bus.publish(BusEvent::new(
                                        format!("agent.{}.waiting_auth", agent.meta.id),
                                        EventKind::AgentWaitingForAuth,
                                        Some(agent.meta.id.clone()),
                                        Some(thread_id.to_string()),
                                        Some(run.id.clone()),
                                        correlation,
                                        json!({ "tool": call.name }),
                                    ));
                                    run.status = RunStatus::WaitingAuth;
                                    return;
                                }
                            }
                            Err(err) => {
                                warn!(tool = %call.name, %err, "Tool execution returned error");
                                let _ = self.db.append_message(
                                    thread_id,
                                    "tool",
                                    &format!("Tool `{}` error: {err}", call.name),
                                    Some(call.name.clone()),
                                    Some(call.arguments.clone()),
                                );
                            }
                        }
                    }
                }
            }
        }

        let err_msg = format!(
            "Run stopped after reaching max_steps guardrail ({max_steps})."
        );
        info!(agent_id = %agent.meta.id, run_id = %run.id, "{err_msg}");
        let _ = self
            .db
            .append_message(thread_id, "assistant", &err_msg, None, None);
        let _ = self
            .db
            .update_run(&run.id, RunStatus::Failed, max_steps, Some(err_msg.clone()));
        run.status = RunStatus::Failed;
        run.error = Some(err_msg);
    }

    fn build_chat_messages(
        &self,
        agent: &AgentDefinition,
        thread_id: &str,
    ) -> Result<Vec<ChatMessage>> {
        let memories = self.db.list_memories(&agent.meta.id)?;
        let memory_block = if memories.is_empty() {
            String::new()
        } else {
            let lines: Vec<String> = memories
                .into_iter()
                .map(|(k, v)| format!("- {k}: {v}"))
                .collect();
            format!("\n\n## Persistent Memory\n{}", lines.join("\n"))
        };

        let kb_block = self.kb.prompt_context();
        let system_prompt = format!(
            "You are `{}` ({}), an autonomous agent running inside the Jarvis personal harness.\nYou support multimodal Vision: whenever a screenshot is attached or captured via `playwright_screenshot`, inspect all visible fields, warnings, and blank inputs, ask targeted clarifying questions before acting, and never claim a form was submitted unless the tool explicitly reports success.\n\n## Runbook\n{}{}{}",
            agent.meta.name, agent.meta.id, agent.instructions, kb_block, memory_block
        );

        let mut msgs = vec![ChatMessage {
            role: "system".to_string(),
            content: system_prompt,
            images: Vec::new(),
            tool_call_id: None,
            name: None,
        }];

        for record in self.db.list_messages(thread_id, 40)? {
            let role = match record.role.as_str() {
                "user" | "assistant" | "system" => record.role,
                _ => "user".to_string(),
            };
            let (cleaned_content, images) = extract_embedded_images(&record.content);
            let content = if let Some(t) = record.tool_name {
                format!("[Tool output: {t}]\n{cleaned_content}")
            } else {
                cleaned_content
            };
            msgs.push(ChatMessage {
                role,
                content,
                images,
                tool_call_id: None,
                name: None,
            });
        }

        Ok(msgs)
    }
}

fn extract_attachment_data_urls(attachments: &[Value]) -> Vec<String> {
    let mut out = Vec::new();
    for item in attachments {
        if let Some(s) = item.as_str() {
            let trimmed = s.trim();
            if trimmed.starts_with("data:") {
                out.push(trimmed.to_string());
            }
        } else if let Some(url) = item.get("data_url").and_then(|v| v.as_str()) {
            let trimmed = url.trim();
            if trimmed.starts_with("data:") {
                out.push(trimmed.to_string());
            }
        }
    }
    out
}

fn truncate_preview(raw: &str, max_chars: usize) -> String {
    if raw.chars().count() <= max_chars {
        return raw.to_string();
    }
    let truncated: String = raw.chars().take(max_chars).collect();
    format!("{truncated}…")
}

fn derive_memory_slug(question: &str) -> String {
    let mut out = String::new();
    let mut prev_sep = false;
    for ch in question.to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            prev_sep = false;
        } else if !prev_sep && !out.is_empty() {
            out.push('_');
            prev_sep = true;
        }
        if out.len() >= 32 {
            break;
        }
    }
    let trimmed = out.trim_matches('_').to_string();
    if trimmed.is_empty() {
        "answer".to_string()
    } else {
        trimmed
    }
}

/// Extract `data:image/...;base64,...` strings from persisted message or JSON tool payloads
/// so multimodal vision models receive them as native `image_url` parts without bloating text tokens.
fn extract_embedded_images(raw: &str) -> (String, Vec<String>) {
    let mut images = Vec::new();
    if let Ok(mut parsed) = serde_json::from_str::<Value>(raw) {
        if let Some(url) = parsed
            .get("screenshot_data_url")
            .and_then(|v| v.as_str())
            .filter(|s| s.starts_with("data:image/"))
        {
            images.push(url.to_string());
            if let Some(obj) = parsed.as_object_mut() {
                obj.insert(
                    "screenshot_data_url".to_string(),
                    json!("[attached as multimodal image]"),
                );
            }
            let cleaned = serde_json::to_string_pretty(&parsed).unwrap_or_else(|_| raw.to_string());
            return (cleaned, images);
        }
    }
    (raw.to_string(), images)
}
