use crate::browser::BrowserManager;
use crate::bus::EventBus;
use crate::db::{
    derive_thread_title_from_prompt, is_generic_thread_title, sanitize_llm_thread_title,
    CreateThreadOptions, Database, UsageRecordInput,
};
use crate::harness::{
    AgentHarness, HarnessAttachment, HarnessAuthStatus, HarnessCustomAgentConfig, HarnessEvent,
    HarnessMcpServer, HarnessTurnRequest,
};
use crate::mcp_store::{resolve_map_with_secrets, resolve_template_with_secrets, McpStore};
use crate::providers::{ChatMessage, ProviderRegistry};
use crate::scheduler::SchedulerManager;
use crate::secrets::SecretStore;
use crate::wiki::KnowledgeBase;
use anyhow::{anyhow, Result};
use chrono::{DateTime, Local, Utc};
use jarvis_core::agent::load_agents_from_dir;
use jarvis_core::config::{
    CopilotSidecarConfig, GuardrailsConfig, McpServerConfig, MemoryConfig, NotificationsConfig,
    SchedulerConfig, VoiceConfig,
};
use jarvis_core::{
    AccountQuotaResponse, AgentDefinition, AgentSummary, ApprovalRecord, AutomationRecord,
    AutomationRunSummary, BusEvent, ClarificationRecord, ContextUsageSnapshot, CorrelationContext,
    CreateSwarmRequest, EventKind, HarnessStatusResponse, InboxEventRequest, InboxEventResponse,
    JarvisConfig, MessageRecord, RunAuditBundle, RunRecord, RunStatus, SubagentRunRecord,
    SubagentToolCallRecord, ThreadRecord, WikiLibrarianRunResponse,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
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
    pub scheduler: Arc<SchedulerManager>,
    pub browser: Arc<BrowserManager>,
    pub agents: RwLock<HashMap<String, AgentDefinition>>,
    pub active_cancels: Arc<RwLock<HashMap<String, ActiveRunCancel>>>,
    pub pending_harness_approvals: Arc<RwLock<HashMap<String, PendingHarnessApproval>>>,
    pub pending_harness_clarifications: Arc<RwLock<HashMap<String, PendingHarnessClarification>>>,
    pub default_working_directory: String,
    pub live_notifications: Arc<RwLock<NotificationsConfig>>,
    pub live_scheduler: RwLock<SchedulerConfig>,
    pub live_memory: RwLock<MemoryConfig>,
    pub live_guardrails: RwLock<GuardrailsConfig>,
    pub live_voice: RwLock<VoiceConfig>,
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
        let live_memory = RwLock::new(cfg.memory.clone());
        let live_guardrails = RwLock::new(cfg.guardrails.clone());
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
            scheduler: Arc::new(SchedulerManager::new()),
            browser: Arc::new(BrowserManager::new(browser_profile_dir)),
            agents: RwLock::new(map),
            active_cancels: Arc::new(RwLock::new(HashMap::new())),
            pending_harness_approvals: Arc::new(RwLock::new(HashMap::new())),
            pending_harness_clarifications: Arc::new(RwLock::new(HashMap::new())),
            default_working_directory,
            live_notifications,
            live_scheduler,
            live_memory,
            live_guardrails,
            live_voice,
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

    pub fn memory_config(&self) -> MemoryConfig {
        self.live_memory
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| self.cfg.memory.clone())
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
        disk_cfg.voice = self.voice_config();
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
            crate::attachments::delete_thread_attachments(&self.cfg.daemon.db_path, thread_id);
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
                archived: a.meta.archived,
                archived_at: a.meta.archived_at.clone(),
                is_one_time: a.is_one_time(),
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

    /// Deterministically archive or unarchive an automation on disk (`AGENT.md`), reload
    /// agents (reconciling the live scheduler), and publish a live UI refresh event.
    pub fn archive_automation_on_disk(
        &self,
        agent_id: &str,
        archived: bool,
    ) -> Result<AgentDefinition> {
        if agent_id.trim().is_empty() || agent_id == "jarvis" {
            return Err(anyhow!("cannot archive primary assistant `jarvis`"));
        }
        let mut def = self.get_agent(agent_id)?;
        def.meta.archived = archived;
        def.meta.archived_at = if archived {
            Some(Utc::now().to_rfc3339())
        } else {
            None
        };
        def.meta.enabled = !archived;

        let dir = PathBuf::from(&self.cfg.daemon.agents_dir).join(&def.meta.id);
        let path = dir.join("AGENT.md");
        def.source_path = path.clone();

        let markdown = def.to_markdown_string()?;
        std::fs::create_dir_all(&dir)?;
        std::fs::write(&path, markdown)?;
        self.reload_agents()?;

        self.bus.publish_ephemeral(BusEvent::new(
            "control_plane.automation_updated",
            EventKind::CustomTopic,
            Some(def.meta.id.clone()),
            None,
            None,
            CorrelationContext::root(),
            json!({
                "id": def.meta.id,
                "action": if archived { "archived" } else { "unarchived" },
                "archived": def.meta.archived,
                "enabled": def.meta.enabled,
            }),
        ));

        self.get_agent(&def.meta.id)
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
            archived: agent.meta.archived,
            archived_at: agent.meta.archived_at.clone(),
            is_one_time: agent.is_one_time(),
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

    /// Latest non-empty assistant message in `thread_id`, optionally restricted to messages
    /// created at/after `since` (e.g. a run's `started_at`).
    pub fn latest_assistant_message_since(
        &self,
        thread_id: &str,
        since: Option<DateTime<Utc>>,
    ) -> Option<MessageRecord> {
        let msgs = self.db.list_messages(thread_id, 5000).ok()?;
        msgs.into_iter().rev().find(|m| {
            m.role == "assistant"
                && m.tool_name.is_none()
                && !m.content.trim().is_empty()
                && since.map(|s| m.created_at >= s).unwrap_or(true)
        })
    }

    /// When a `daily-briefing` (or Today-triggered briefing) run completes with substantive output,
    /// archive it into the Personal Knowledge Base `raw/` layer so daily history compounds.
    /// Never fails the run: all errors are logged and swallowed.
    pub fn maybe_archive_daily_briefing(&self, run: &RunRecord) {
        let is_briefing =
            run.agent_id == "daily-briefing" || run.trigger_source == "today_briefing";
        if !is_briefing || run.dry_run {
            return;
        }
        let Some(msg) = self.latest_assistant_message_since(&run.thread_id, Some(run.started_at))
        else {
            return;
        };
        let content = msg.content.trim();
        if content.chars().count() <= 80 {
            return;
        }
        let date = Utc::now().format("%Y-%m-%d");
        let title = format!("Daily Briefing — {date}");
        let source = format!(
            "automation:{} · thread {} · run {}",
            run.agent_id, run.thread_id, run.id
        );
        match self
            .kb
            .archive_digest_to_raw("daily-briefing", &title, &source, content)
        {
            Ok(path) => {
                self.bus.publish_ephemeral(BusEvent::new(
                    "control_plane.kb_updated",
                    EventKind::CustomTopic,
                    Some(run.agent_id.clone()),
                    Some(run.thread_id.clone()),
                    Some(run.id.clone()),
                    CorrelationContext::root(),
                    json!({ "path": path, "title": title, "source": "daily_briefing_archive" }),
                ));
            }
            Err(err) => {
                warn!(run_id = %run.id, %err, "Failed to archive daily briefing into knowledge base");
            }
        }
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

        let (persisted_attachments, harness_attachments) =
            crate::attachments::normalize_and_persist_incoming_attachments(
                &self.cfg.daemon.db_path,
                &thread.id,
                &attachments,
            );

        let user_msg = self.db.append_message_full(
            &thread.id,
            "user",
            &trigger_prompt,
            None,
            None,
            None,
            persisted_attachments,
        )?;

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
            harness_attachments,
            dry_run,
            trigger_source.to_string(),
            correlation,
        )
    }

    /// Triggers an internal continuation run on an existing thread WITHOUT appending
    /// a visible `role: "user"` message to `messages` (e.g. reactive Swarm coordinator
    /// wakeups so the main chat only displays the clean assistant response).
    pub async fn trigger_internal_continuation(
        self: &Arc<Self>,
        agent_id: &str,
        thread_id: &str,
        prompt: String,
        trigger_source: &str,
        correlation: CorrelationContext,
    ) -> Result<RunRecord> {
        let agent = self.get_agent(agent_id)?;
        let thread = self
            .db
            .get_thread(thread_id)?
            .ok_or_else(|| anyhow!("thread `{thread_id}` not found"))?;
        self.spawn_run(
            agent,
            thread,
            prompt,
            Vec::new(),
            false,
            trigger_source.to_string(),
            correlation,
        )
    }

    #[allow(dead_code)]
    pub async fn handle_user_reply(
        self: &Arc<Self>,
        thread_id: &str,
        content: &str,
        dry_run: bool,
        attachments: Vec<Value>,
    ) -> Result<RunRecord> {
        self.handle_user_reply_with_options(
            thread_id,
            content,
            dry_run,
            attachments,
            None,
            CorrelationContext::root(),
        )
        .await
    }

    pub async fn handle_user_reply_with_target(
        self: &Arc<Self>,
        thread_id: &str,
        content: &str,
        dry_run: bool,
        attachments: Vec<Value>,
        target_agent_id: Option<String>,
    ) -> Result<RunRecord> {
        self.handle_user_reply_with_options(
            thread_id,
            content,
            dry_run,
            attachments,
            target_agent_id,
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
        self.handle_user_reply_with_options(
            thread_id,
            content,
            dry_run,
            attachments,
            None,
            correlation,
        )
        .await
    }

    pub async fn handle_user_reply_with_options(
        self: &Arc<Self>,
        thread_id: &str,
        content: &str,
        dry_run: bool,
        attachments: Vec<Value>,
        target_agent_id: Option<String>,
        correlation: CorrelationContext,
    ) -> Result<RunRecord> {
        let mut thread = self
            .db
            .get_thread(thread_id)?
            .ok_or_else(|| anyhow!("thread `{thread_id}` not found"))?;

        let loaded_agent_ids: Vec<String> = {
            let guard = self.agents.read().expect("agents rwlock poisoned");
            guard.keys().cloned().collect()
        };

        // Check for `/swarm <goal>` chat shortcut before standard routing
        let swarm_goal = parse_swarm_slash_command(content);

        // Determine effective target agent for this turn:
        // 1. Explicit `target_agent_id` (if non-empty and matches a loaded agent ID), OR
        // 2. Leading `@<agent-id>` prefix matching a loaded agent ID (never mistaking `@file/path`), OR
        // 3. Thread's default owner agent.
        let (effective_agent_id, stripped_prompt): (String, Option<String>) = if swarm_goal.is_some()
        {
            ("jarvis".to_string(), None)
        } else if let Some(explicit_id) = target_agent_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|req_id| {
                loaded_agent_ids
                    .iter()
                    .find(|id| id.eq_ignore_ascii_case(req_id))
                    .cloned()
            })
        {
            // If the user also typed a leading `@<same-agent>`, strip it cleanly for the prompt
            let cleaned = parse_leading_agent_mention(content, &loaded_agent_ids)
                .filter(|(mentioned_id, _)| mentioned_id.eq_ignore_ascii_case(&explicit_id))
                .map(|(_, rest)| rest.to_string())
                .filter(|s| !s.trim().is_empty());
            (explicit_id, cleaned)
        } else if let Some((mentioned_id, rest)) =
            parse_leading_agent_mention(content, &loaded_agent_ids)
        {
            let cleaned = if rest.trim().is_empty() {
                None
            } else {
                Some(rest.to_string())
            };
            (mentioned_id, cleaned)
        } else {
            (thread.agent_id.clone(), None)
        };

        let agent = self
            .get_agent(&effective_agent_id)
            .or_else(|_| self.get_agent(&thread.agent_id))?;

        let (persisted_attachments, harness_attachments) =
            crate::attachments::normalize_and_persist_incoming_attachments(
                &self.cfg.daemon.db_path,
                thread_id,
                &attachments,
            );

        // Auto-title new/generic threads from the user's first message (instant + async LLM polish)
        if is_generic_thread_title(&thread.title)
            || (thread.agent_id == "jarvis" && thread.title.eq_ignore_ascii_case(&agent.meta.name))
        {
            let title_seed = if let Some(ref goal) = swarm_goal {
                format!("Swarm: {goal}")
            } else if content.trim().is_empty() {
                persisted_attachments
                    .first()
                    .map(|a| format!("Attachment: {}", a.name))
                    .unwrap_or_default()
            } else {
                stripped_prompt
                    .clone()
                    .unwrap_or_else(|| content.to_string())
            };
            let instant_title = derive_thread_title_from_prompt(&title_seed);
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

        let msg = self.db.append_message_full(
            thread_id,
            "user",
            content,
            None,
            None,
            None,
            persisted_attachments,
        )?;
        let _ = self.bus.publish(BusEvent::new(
            format!("thread.{thread_id}.message"),
            EventKind::MessagePosted,
            Some(agent.meta.id.clone()),
            Some(thread_id.to_string()),
            None,
            correlation.clone(),
            json!({ "message": msg }),
        ));

        // Handle `/swarm <goal>`: create Swarm linked to this thread & launch coordinator run
        if let Some(goal) = swarm_goal {
            let detail = crate::swarm::create_swarm(
                self,
                CreateSwarmRequest {
                    title: None,
                    goal,
                    working_directory: thread.working_directory.clone(),
                    coordinator_thread_id: Some(thread.id.clone()),
                    workers: Vec::new(),
                    auto_start_coordinator: false,
                },
            )
            .await?;
            let coord_prompt = crate::swarm::build_coordinator_prompt(self, &detail.swarm);
            return self.spawn_run(
                agent,
                thread,
                coord_prompt,
                harness_attachments,
                dry_run,
                "swarm_command".to_string(),
                correlation,
            );
        }

        let harness_prompt = if let Some(clean_rest) = stripped_prompt {
            clean_rest
        } else if content.trim().is_empty() && !harness_attachments.is_empty() {
            "Please inspect the attached file(s).".to_string()
        } else {
            content.to_string()
        };

        self.spawn_run(
            agent,
            thread,
            harness_prompt,
            harness_attachments,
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
        attachments: Vec<HarnessAttachment>,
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

        // Durable restart-safe wakeup: if this approval's live RPC handle was lost across a
        // daemon restart, resume the persisted harness session by injecting the human's decision
        // as a follow-up turn.
        if let Ok(Some(thread)) = self.db.get_thread(&decided.thread_id) {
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
                let msg = format!("{err:#}");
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
        attachments: Vec<HarnessAttachment>,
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

        let (_provider, resolved_model) = match self.providers.resolve(agent.meta.provider.as_deref())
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

        let effective_model = if agent.meta.id != thread.agent_id {
            agent
                .meta
                .model
                .clone()
                .filter(|m| !m.trim().is_empty())
                .or_else(|| thread.model.clone().filter(|m| !m.trim().is_empty()))
                .or(resolved_model)
        } else {
            thread
                .model
                .clone()
                .filter(|m| !m.trim().is_empty())
                .or_else(|| agent.meta.model.clone())
                .or(resolved_model)
        };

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
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_harness_run(
        self: &Arc<Self>,
        agent: &AgentDefinition,
        thread: &ThreadRecord,
        run: &mut RunRecord,
        user_prompt: String,
        attachments: Vec<HarnessAttachment>,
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

        let system_instruction =
            self.build_harness_system_instruction(agent, thread, &user_prompt, dry_run);
        let working_directory = thread
            .working_directory
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| self.current_default_working_directory());

        let mcp_servers = if agent.meta.id != thread.agent_id && !agent.meta.mcp_servers.is_empty()
        {
            let mut merged = thread.enabled_mcp_servers.clone();
            for name in &agent.meta.mcp_servers {
                if !merged.iter().any(|existing| existing == name) {
                    merged.push(name.clone());
                }
            }
            self.build_mcp_servers_for_names(&merged).await
        } else {
            self.build_thread_mcp_servers(thread).await
        };
        let custom_tools = crate::app_tools::harness_specs_for_agent(agent);
        let custom_agents = self.build_custom_agents_for_session().await;
        let selected_agent = if agent.meta.id != "jarvis"
            && custom_agents.iter().any(|c| c.name == agent.meta.id)
        {
            Some(agent.meta.id.clone())
        } else {
            None
        };
        let assistant_speaker_agent_id =
            if agent.meta.id != "jarvis" || agent.meta.id != thread.agent_id {
                Some(agent.meta.id.clone())
            } else {
                None
            };

        let mut additional_directories = vec![self.kb.root_dir_display()];
        if !attachments.is_empty() {
            if let Some(att_dir) = crate::attachments::thread_attachments_dir_for_db(
                &self.cfg.daemon.db_path,
                &thread.id,
            ) {
                if att_dir.is_dir() {
                    let abs = std::fs::canonicalize(&att_dir).unwrap_or(att_dir);
                    let raw = abs.to_string_lossy().to_string();
                    #[cfg(target_os = "windows")]
                    let clean = raw.strip_prefix(r"\\?\").unwrap_or(&raw).to_string();
                    #[cfg(not(target_os = "windows"))]
                    let clean = raw;
                    additional_directories.push(clean);
                }
            }
        }

        let req = HarnessTurnRequest {
            session_id: session_id.clone(),
            thread_id: thread.id.clone(),
            run_id: run.id.clone(),
            model: effective_model,
            prompt: user_prompt,
            attachments,
            system_instruction: Some(system_instruction),
            working_directory: Some(working_directory),
            additional_directories,
            permission_mode: thread.permission_mode.clone(),
            agent_mode: thread.agent_mode.clone(),
            mcp_servers,
            custom_tools,
            custom_agents,
            selected_agent,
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
        let c_speaker_agent_id = assistant_speaker_agent_id.clone();
        let c_thread_id = thread.id.clone();
        let c_run_id = run.id.clone();
        let c_corr = correlation.clone();
        let latest_task_complete: Arc<std::sync::Mutex<Option<String>>> =
            Arc::new(std::sync::Mutex::new(None));
        let consumer_task_complete = Arc::clone(&latest_task_complete);
        let root_reasoning_buf: Arc<std::sync::Mutex<String>> =
            Arc::new(std::sync::Mutex::new(String::new()));
        let consumer_reasoning_buf = Arc::clone(&root_reasoning_buf);
        let committed_reasoning_sections: Arc<std::sync::Mutex<std::collections::HashSet<String>>> =
            Arc::new(std::sync::Mutex::new(std::collections::HashSet::new()));
        let consumer_committed_reasoning = Arc::clone(&committed_reasoning_sections);
        let committed_assistant_count = Arc::new(AtomicUsize::new(0));
        let consumer_committed_count = Arc::clone(&committed_assistant_count);
        let last_committed_len = Arc::new(AtomicUsize::new(0));
        let consumer_last_committed_len = Arc::clone(&last_committed_len);
        let last_committed_assistant_text: Arc<std::sync::Mutex<Option<String>>> =
            Arc::new(std::sync::Mutex::new(None));
        let consumer_last_committed_text = Arc::clone(&last_committed_assistant_text);
        let had_tool_since_last_assistant = Arc::new(AtomicBool::new(false));
        let consumer_had_tool = Arc::clone(&had_tool_since_last_assistant);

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
                    HarnessEvent::ReasoningDelta {
                        delta,
                        is_snapshot,
                        subagent_id,
                    } => {
                        if let Some(sid) = subagent_id {
                            let rec_id = make_subagent_record_id(&sid);
                            if is_snapshot {
                                let cleaned = dedupe_repeated_reasoning(&delta);
                                if !cleaned.is_empty() {
                                    if let Some(rec) = subagent_states.get_mut(&sid) {
                                        rec.reasoning_text = Some(truncate_preview(&cleaned, 32_768));
                                    }
                                    consumer_bus.publish_ephemeral(BusEvent::new(
                                        format!("thread.{c_thread_id}.subagent_reasoning"),
                                        EventKind::ReasoningDelta,
                                        Some(c_agent_id.clone()),
                                        Some(c_thread_id.clone()),
                                        Some(c_run_id.clone()),
                                        c_corr.clone(),
                                        json!({
                                            "text": cleaned,
                                            "subagent_id": sid,
                                            "subagent_record_id": rec_id,
                                        }),
                                    ));
                                }
                            } else {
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
                            }
                        } else if is_snapshot {
                            let cleaned = consumer_committed_reasoning
                                .lock()
                                .ok()
                                .map(|seen| strip_committed_reasoning_sections(&delta, &seen))
                                .unwrap_or_else(|| dedupe_repeated_reasoning(&delta));
                            if !cleaned.is_empty() {
                                let changed = if let Ok(mut buf) = consumer_reasoning_buf.lock() {
                                    if *buf == cleaned {
                                        false
                                    } else {
                                        *buf = truncate_preview(&cleaned, 65_536);
                                        true
                                    }
                                } else {
                                    true
                                };
                                if changed {
                                    consumer_bus.publish_ephemeral(BusEvent::new(
                                        format!("thread.{c_thread_id}.reasoning"),
                                        EventKind::ReasoningDelta,
                                        Some(c_agent_id.clone()),
                                        Some(c_thread_id.clone()),
                                        Some(c_run_id.clone()),
                                        c_corr.clone(),
                                        json!({ "text": cleaned }),
                                    ));
                                }
                            }
                        } else {
                            let snapshot: Option<String> =
                                if let Ok(mut buf) = consumer_reasoning_buf.lock() {
                                    let cur_trim = buf.trim();
                                    let delta_trim = delta.trim();
                                    if delta_trim.len() >= 16
                                        && (cur_trim == delta_trim
                                            || cur_trim.ends_with(delta_trim))
                                    {
                                        None
                                    } else if cur_trim.len() >= 16
                                        && delta.starts_with(buf.as_str())
                                    {
                                        let cleaned = dedupe_repeated_reasoning(&delta);
                                        if cleaned == *buf {
                                            None
                                        } else {
                                            *buf = truncate_preview(&cleaned, 65_536);
                                            Some(buf.clone())
                                        }
                                    } else {
                                        let mut next = buf.clone();
                                        if next.len() < 65_536 {
                                            next.push_str(&delta);
                                        }
                                        let cleaned = dedupe_repeated_reasoning(&next);
                                        if cleaned == *buf {
                                            None
                                        } else {
                                            *buf = truncate_preview(&cleaned, 65_536);
                                            Some(buf.clone())
                                        }
                                    }
                                } else {
                                    Some(dedupe_repeated_reasoning(&delta))
                                };
                            if let Some(text) = snapshot {
                                consumer_bus.publish_ephemeral(BusEvent::new(
                                    format!("thread.{c_thread_id}.reasoning"),
                                    EventKind::ReasoningDelta,
                                    Some(c_agent_id.clone()),
                                    Some(c_thread_id.clone()),
                                    Some(c_run_id.clone()),
                                    c_corr.clone(),
                                    json!({ "text": text }),
                                ));
                            }
                        }
                    }
                    HarnessEvent::AssistantMessage {
                        content,
                        reasoning_text,
                    } => {
                        let buffered_reasoning = consumer_reasoning_buf
                            .lock()
                            .ok()
                            .map(|mut g| std::mem::take(&mut *g))
                            .unwrap_or_default();
                        let combined_reasoning = merge_reasoning_text(
                            &buffered_reasoning,
                            reasoning_text.as_deref(),
                        )
                        .and_then(|r| {
                            let stripped = consumer_committed_reasoning
                                .lock()
                                .ok()
                                .map(|seen| strip_committed_reasoning_sections(&r, &seen))
                                .unwrap_or(r);
                            if stripped.is_empty() {
                                None
                            } else {
                                Some(stripped)
                            }
                        });

                        if content.trim().is_empty() {
                            if let Some(r) = combined_reasoning {
                                if let Ok(mut buf) = consumer_reasoning_buf.lock() {
                                    *buf = r;
                                }
                            }
                        } else {
                            let norm = normalize_assistant_text_for_dedupe(&content);
                            let is_consecutive_dup = !consumer_had_tool.load(Ordering::Acquire)
                                && consumer_last_committed_text
                                    .lock()
                                    .ok()
                                    .and_then(|g| g.clone())
                                    .as_deref()
                                    == Some(norm.as_str());

                            if !is_consecutive_dup {
                                if let Some(ref r) = combined_reasoning {
                                    if let Ok(mut seen) = consumer_committed_reasoning.lock() {
                                        record_committed_reasoning_sections(r, &mut seen);
                                    }
                                }
                                if let Ok(msg) = consumer_db.append_message_with_agent(
                                    &c_thread_id,
                                    "assistant",
                                    &content,
                                    c_speaker_agent_id.clone(),
                                    combined_reasoning,
                                    None,
                                    None,
                                ) {
                                    consumer_committed_count.fetch_add(1, Ordering::AcqRel);
                                    consumer_last_committed_len
                                        .store(content.trim().chars().count(), Ordering::Release);
                                    if let Ok(mut guard) = consumer_last_committed_text.lock() {
                                        *guard = Some(norm);
                                    }
                                    consumer_had_tool.store(false, Ordering::Release);
                                    let _ = consumer_bus.publish(BusEvent::new(
                                        format!("thread.{c_thread_id}.message"),
                                        EventKind::MessagePosted,
                                        Some(c_agent_id.clone()),
                                        Some(c_thread_id.clone()),
                                        Some(c_run_id.clone()),
                                        c_corr.clone(),
                                        json!({ "message": msg }),
                                    ));
                                }
                            }
                            consumer_bus.publish_ephemeral(BusEvent::new(
                                format!("thread.{c_thread_id}.delta"),
                                EventKind::MessageDelta,
                                Some(c_agent_id.clone()),
                                Some(c_thread_id.clone()),
                                Some(c_run_id.clone()),
                                c_corr.clone(),
                                json!({ "clear": true }),
                            ));
                            consumer_bus.publish_ephemeral(BusEvent::new(
                                format!("thread.{c_thread_id}.reasoning"),
                                EventKind::ReasoningDelta,
                                Some(c_agent_id.clone()),
                                Some(c_thread_id.clone()),
                                Some(c_run_id.clone()),
                                c_corr.clone(),
                                json!({ "clear": true }),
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

                        if subagent_id.is_none() {
                            consumer_had_tool.store(true, Ordering::Release);
                        }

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
                        if subagent_id.is_none() {
                            consumer_had_tool.store(true, Ordering::Release);
                        }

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
                    .append_message_with_agent(
                        &thread.id,
                        "assistant",
                        &note,
                        assistant_speaker_agent_id.clone(),
                        None,
                        None,
                        None,
                    )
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
                let remaining_buffered_reasoning = root_reasoning_buf
                    .lock()
                    .ok()
                    .map(|mut g| std::mem::take(&mut *g))
                    .unwrap_or_default();
                let final_reasoning = merge_reasoning_text(
                    &remaining_buffered_reasoning,
                    result.reasoning_text.as_deref(),
                )
                .and_then(|r| {
                    let stripped = committed_reasoning_sections
                        .lock()
                        .ok()
                        .map(|seen| strip_committed_reasoning_sections(&r, &seen))
                        .unwrap_or(r);
                    if stripped.is_empty() {
                        None
                    } else {
                        Some(stripped)
                    }
                });
                let committed_count = committed_assistant_count.load(Ordering::Acquire);
                let prev_committed_len = last_committed_len.load(Ordering::Acquire);
                let raw_content = result.content.trim();

                let mut text_to_append: Option<String> = if result.already_committed && committed_count > 0 {
                    // The final assistant message was already persisted via `session.assistant_message`.
                    // Only append `task_complete` if autopilot put a substantially fuller report there.
                    task_complete_summary
                        .filter(|summary| summary.chars().count() > prev_committed_len + 80)
                } else {
                    match (raw_content.is_empty(), task_complete_summary) {
                        (true, Some(summary)) => Some(summary),
                        (true, None) if committed_count > 0 => None,
                        (true, None) => Some("(completed)".to_string()),
                        (false, Some(summary))
                            if raw_content.chars().count() <= 140
                                && summary.chars().count() > raw_content.chars().count() + 80 =>
                        {
                            // Autopilot runs sometimes stream only a brief opening preamble
                            // and place the complete report in `task_complete`.
                            Some(summary)
                        }
                        (false, _) => Some(result.content),
                    }
                };

                if let Some(ref txt) = text_to_append {
                    if !had_tool_since_last_assistant.load(Ordering::Acquire) {
                        let norm = normalize_assistant_text_for_dedupe(txt);
                        let matches_last = last_committed_assistant_text
                            .lock()
                            .ok()
                            .and_then(|g| g.clone())
                            .as_deref()
                            == Some(norm.as_str());
                        if !norm.is_empty() && matches_last {
                            text_to_append = None;
                        }
                    }
                }

                if let Some(final_text) = text_to_append {
                    if let Ok(msg) = self.db.append_message_with_agent(
                        &thread.id,
                        "assistant",
                        &final_text,
                        assistant_speaker_agent_id.clone(),
                        final_reasoning,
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
                // Best-effort compounding memory: archive completed daily briefings into `raw/`.
                self.maybe_archive_daily_briefing(&run);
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
                if let Ok(msg) = self.db.append_message_with_agent(
                    &thread.id,
                    "assistant",
                    &format!("Harness `{}` turn failed: {err_str}", self.harness.name()),
                    assistant_speaker_agent_id.clone(),
                    None,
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

    /// Trigger the Automatic Wiki Librarian on a fresh thread to compile uncompiled `raw/` sources.
    pub async fn trigger_wiki_librarian(
        self: &Arc<Self>,
        trigger_source: &str,
    ) -> Result<WikiLibrarianRunResponse> {
        let lint = self.kb.lint()?;
        let uncompiled: Vec<String> = lint
            .uncompiled_raw_sources
            .into_iter()
            .map(|p| p.path)
            .collect();
        if uncompiled.is_empty() {
            return Ok(WikiLibrarianRunResponse {
                triggered: false,
                uncompiled_count: 0,
                thread_id: None,
                run_id: None,
                message: "All raw sources are already compiled into your Wiki.".to_string(),
            });
        }

        let count = uncompiled.len();
        let prompt = self.kb.build_librarian_prompt(&uncompiled);
        let run = self
            .trigger_agent_with_fresh_thread(
                "jarvis",
                Some(prompt),
                None,
                Some(true),
                trigger_source,
                CorrelationContext::root(),
                false,
                Vec::new(),
            )
            .await?;

        let title = format!("Wiki Librarian · {}", Local::now().format("%Y-%m-%d"));
        let _ = self.db.update_thread_title_preserve_time(&run.thread_id, &title);

        Ok(WikiLibrarianRunResponse {
            triggered: true,
            uncompiled_count: count,
            thread_id: Some(run.thread_id),
            run_id: Some(run.id),
            message: format!("Wiki Librarian started for {count} uncompiled raw source(s)."),
        })
    }

    fn build_harness_system_instruction(
        &self,
        agent: &AgentDefinition,
        thread: &ThreadRecord,
        user_prompt: &str,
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
        let proactive_recall = if self.memory_config().proactive_wiki_recall && !dry_run {
            self.kb.proactive_recall_block(user_prompt, 3, 4500)
        } else {
            String::new()
        };

        let control_plane_block = format!(
            "\n\n## Session Context\n\
             - Thread: `{}` (`{}`) | Mode: `{}` / `{}` | Local time: `{}`\n\
             - Native `jarvis_*` control-plane tools are available (via tool search if deferred).",
            thread.id,
            thread.title,
            thread.agent_mode,
            thread.permission_mode,
            Local::now().format("%Y-%m-%d %H:%M:%S %:z"),
        );

        let tasks_block = if agent.meta.id == "jarvis" {
            "\n\n## Native Tasks & Reminders\n\
             - Whenever the user shares pending work, to-dos, deadlines, or asks to track, query, update, snooze, or complete tasks/reminders, use `jarvis_create_tasks`, `jarvis_list_tasks`, `jarvis_update_task`, and `jarvis_delete_task` directly.\n\
             - Do NOT create separate `AGENT.md` automations for normal personal tasks or reminders.\n\
             - Use RFC-3339 timestamps with the current local timezone offset (from Local time above) for `due_at`/`remind_at`, or `YYYY-MM-DD` for date-only deadlines."
        } else {
            ""
        };

        let delegation_block = if agent.meta.id == "jarvis" {
            let mut specialists: Vec<String> = {
                let guard = self.agents.read().expect("agents rwlock poisoned");
                let mut list: Vec<&AgentDefinition> = guard
                    .values()
                    .filter(|a| a.meta.id != "jarvis" && a.meta.enabled && !a.meta.archived)
                    .collect();
                list.sort_by(|a, b| a.meta.id.cmp(&b.meta.id));
                list.into_iter()
                    .map(|a| {
                        let desc = a.meta.description.trim();
                        if desc.is_empty() {
                            format!("- `@{}` ({})", a.meta.id, a.meta.name)
                        } else {
                            format!("- `@{}` ({}): {}", a.meta.id, a.meta.name, desc)
                        }
                    })
                    .collect()
            };
            if specialists.is_empty() {
                specialists.push("- (No specialist agents enabled yet; users can create them in Agent Studio.)".to_string());
            }
            format!(
                "\n\n## Specialist Agents & Multi-Agent Swarm\n\
                 Available custom agents:\n{}\n\
                 - You can delegate focused subtasks directly to these specialist custom agents as subagents when their expertise matches.\n\
                 - For larger tasks that benefit from parallel coordinated workers with a shared message board (and optional isolated git worktrees), launch and orchestrate a Swarm using `jarvis_swarm_create`, `jarvis_swarm_add_worker`, `jarvis_swarm_post`, `jarvis_swarm_read_board`, `jarvis_swarm_read_worker`, `jarvis_swarm_update_status`, `jarvis_swarm_stop_swarm`, `jarvis_swarm_stop_worker`, and `jarvis_swarm_retry_worker`.",
                specialists.join("\n")
            )
        } else {
            String::new()
        };

        let linked_swarms_block = if agent.meta.id == "jarvis" {
            let linked = self
                .db
                .list_swarms_for_coordinator_thread(&thread.id)
                .unwrap_or_default();
            if linked.is_empty() {
                String::new()
            } else {
                let mut entries = Vec::new();
                for swarm in linked.into_iter().take(3) {
                    let goal_preview = truncate_preview(&swarm.goal, 220);
                    let mut lines = vec![format!(
                        "- Swarm `{}` (id: `{}`, status: `{}`) — Goal: {}",
                        swarm.title, swarm.id, swarm.status, goal_preview
                    )];
                    if swarm.workers.is_empty() {
                        lines.push("  - (No workers spawned yet)".to_string());
                    } else {
                        for w in &swarm.workers {
                            let summary_suffix = w
                                .last_summary
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(|s| format!(" — {}", truncate_preview(s, 180)))
                                .unwrap_or_default();
                            let status_badge = match w.status.as_str() {
                                "blocked" => "blocked — WAITING FOR APPROVAL".to_string(),
                                "error" => "error — NEEDS RETRY/ATTENTION".to_string(),
                                other => other.to_string(),
                            };
                            lines.push(format!(
                                "  - `@{}` [{}] ({}){}",
                                w.roster_name, status_badge, w.role, summary_suffix
                            ));
                        }
                    }
                    entries.push(lines.join("\n"));
                }
                format!(
                    "\n\n## Linked Swarms for This Thread\n{}\n\
                     You have full access to inspect any swarm board (`jarvis_swarm_read_board`), read any worker's full conversation & tool calls (`jarvis_swarm_read_worker`), steer workers (`jarvis_swarm_post`), stop a swarm (`jarvis_swarm_stop_swarm`), retry a worker (`jarvis_swarm_retry_worker`), or update swarm status (`jarvis_swarm_update_status`).\n\
                     ### Swarm Lifecycle Rules\n\
                     - If the user asks to stop, cancel, or abort the swarm -> call `jarvis_swarm_stop_swarm` IMMEDIATELY.\n\
                     - If a worker failed (approval timeout, transient error, or `error` status) -> call `jarvis_swarm_retry_worker` immediately (or adjust its model/instructions) rather than leaving it dead.\n\
                     - If a worker is `blocked` waiting for approval, let the user know they can approve it in the Swarm Board or Approvals panel.",
                    entries.join("\n")
                )
            }
        } else {
            String::new()
        };

        let dry_run_note = if dry_run {
            "\n\n## Dry-Run Mode\nAnalyze and propose steps only; do not perform destructive writes, external mutations, or form submissions."
        } else {
            ""
        };

        format!(
            "You are `{}` ({}) in the Jarvis control plane. Follow your runbook; ask a concise question if intent or required values are unclear.\n\n## Runbook\n{}{}{}{}{}{}{}{}{}",
            agent.meta.name,
            agent.meta.id,
            agent.instructions,
            control_plane_block,
            tasks_block,
            delegation_block,
            linked_swarms_block,
            kb_block,
            proactive_recall,
            memory_block,
            dry_run_note
        )
    }

    pub async fn build_custom_agents_for_session(&self) -> Vec<HarnessCustomAgentConfig> {
        let specialists: Vec<AgentDefinition> = {
            let guard = self.agents.read().expect("agents rwlock poisoned");
            let mut list: Vec<AgentDefinition> = guard
                .values()
                .filter(|a| a.meta.id != "jarvis" && a.meta.enabled && !a.meta.archived)
                .cloned()
                .collect();
            list.sort_by(|a, b| a.meta.id.cmp(&b.meta.id));
            list
        };

        let mut out = Vec::with_capacity(specialists.len());
        for agent in specialists {
            let mcp_servers = self
                .build_mcp_servers_for_names(&agent.meta.mcp_servers)
                .await;
            let prompt = if agent.instructions.trim().is_empty() {
                format!(
                    "You are {} ({}). {}",
                    agent.meta.name, agent.meta.id, agent.meta.description
                )
            } else {
                agent.instructions.clone()
            };
            let display_name = {
                let s = agent.meta.name.trim();
                if s.is_empty() {
                    None
                } else {
                    Some(s.to_string())
                }
            };
            let description = {
                let s = agent.meta.description.trim();
                if s.is_empty() {
                    None
                } else {
                    Some(s.to_string())
                }
            };
            let model = agent
                .meta
                .model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string());

            out.push(HarnessCustomAgentConfig {
                name: agent.meta.id,
                display_name,
                description,
                prompt,
                tools: None,
                mcp_servers,
                model,
                infer: true,
            });
        }
        out
    }

    async fn build_thread_mcp_servers(
        &self,
        thread: &ThreadRecord,
    ) -> HashMap<String, HarnessMcpServer> {
        self.build_mcp_servers_for_names(&thread.enabled_mcp_servers)
            .await
    }

    async fn build_mcp_servers_for_names(
        &self,
        enabled_names: &[String],
    ) -> HashMap<String, HarnessMcpServer> {
        if enabled_names.is_empty() {
            return HashMap::new();
        }
        let configured = self.mcp_servers_snapshot();
        let mut out = HashMap::new();
        for srv in configured {
            if !srv.enabled {
                continue;
            }
            if !enabled_names.iter().any(|name| name == &srv.name) {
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
}

fn normalize_assistant_text_for_dedupe(s: &str) -> String {
    s.replace("\r\n", "\n").trim().to_string()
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

fn normalize_reasoning_key(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn split_glued_bold_headings(raw: &str) -> String {
    // Separate glued markdown bold headings like `...posts.**Checking tool status**\n`
    // into `...posts.\n\n**Checking tool status**\n`.
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len() + 16);
    let mut i = 0;
    while i < bytes.len() {
        if i > 0 && i + 4 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'*' {
            let prev = out.chars().next_back();
            let prev_is_glued = prev.is_some_and(|c| !c.is_whitespace() && c != '*');
            if prev_is_glued {
                // Find closing `**` on the same line within 140 bytes
                if let Some(rel_end) = raw[i + 2..].find("**") {
                    let inner = &raw[i + 2..i + 2 + rel_end];
                    let valid_heading = inner.len() >= 3
                        && inner.len() <= 140
                        && !inner.contains('\n')
                        && !inner.contains('*');
                    let after_idx = i + 2 + rel_end + 2;
                    let followed_by_eol = raw[after_idx..]
                        .trim_start_matches([' ', '\t'])
                        .starts_with('\n')
                        || raw[after_idx..].trim().is_empty();
                    if valid_heading && followed_by_eol {
                        out.push_str("\n\n");
                        out.push_str(&raw[i..after_idx]);
                        i = after_idx;
                        continue;
                    }
                }
            }
        }
        if let Some(ch) = raw[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn is_bold_heading_paragraph(para: &str) -> bool {
    let t = para.trim();
    t.len() >= 6
        && t.len() <= 144
        && t.starts_with("**")
        && t.ends_with("**")
        && !t[2..t.len() - 2].contains('\n')
        && !t[2..t.len() - 2].contains('*')
}

fn dedupe_repeated_reasoning(raw: &str) -> String {
    let normalized = raw.replace("\r\n", "\n");
    let mut current = split_glued_bold_headings(&normalized).trim().to_string();
    if current.is_empty() {
        return current;
    }

    // Pass 1: exact or whitespace-normalized halving (A+A, A\nA, A\n\nA)
    for _ in 0..4 {
        if current.len() < 24 {
            break;
        }

        let half = current.len() / 2;
        if current.len() % 2 == 0
            && current.is_char_boundary(half)
            && current[..half] == current[half..]
        {
            current = current[..half].trim().to_string();
            continue;
        }

        let mut mid = half;
        while mid > 0 && !current.is_char_boundary(mid) {
            mid -= 1;
        }
        if current[mid..].chars().next().is_some_and(char::is_whitespace) {
            let ws_start = current[..mid].trim_end().len();
            let ws_end = current.len() - current[mid..].trim_start().len();
            if ws_start >= 12
                && normalize_reasoning_key(&current[..ws_start])
                    == normalize_reasoning_key(&current[ws_end..])
            {
                current = current[..ws_start].trim().to_string();
                continue;
            }
        }

        break;
    }

    // Pass 2: collapse repeated multi-paragraph cycles ([P1, P2, P1, P2] -> [P1, P2])
    // and deduplicate logical thought sections (**Heading** + body).
    let raw_paras: Vec<String> = current
        .split("\n\n")
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect();

    if raw_paras.len() <= 1 {
        return raw_paras.into_iter().next().unwrap_or_default();
    }

    let mut paras = raw_paras;
    let mut changed = true;
    let mut guard = 0;
    while changed && guard < 8 {
        changed = false;
        guard += 1;
        let max_period = (paras.len() / 2).min(6);
        for period in 1..=max_period {
            let mut next: Vec<String> = Vec::with_capacity(paras.len());
            let mut i = 0;
            while i < paras.len() {
                if next.len() >= period && i + period <= paras.len() {
                    let matches = (0..period).all(|k| {
                        normalize_reasoning_key(&next[next.len() - period + k])
                            == normalize_reasoning_key(&paras[i + k])
                    });
                    if matches {
                        i += period;
                        changed = true;
                        continue;
                    }
                }
                next.push(paras[i].clone());
                i += 1;
            }
            paras = next;
        }
    }

    let mut sections: Vec<String> = Vec::new();
    let mut buf: Vec<String> = Vec::new();
    for para in paras {
        if is_bold_heading_paragraph(&para) && !buf.is_empty() {
            sections.push(buf.join("\n\n"));
            buf = vec![para];
        } else {
            buf.push(para);
        }
    }
    if !buf.is_empty() {
        sections.push(buf.join("\n\n"));
    }

    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut unique: Vec<String> = Vec::new();
    for sec in sections {
        let key = normalize_reasoning_key(&sec);
        if key.is_empty() || !seen.insert(key) {
            continue;
        }
        unique.push(sec);
    }

    unique.join("\n\n").trim().to_string()
}

fn split_reasoning_sections(raw: &str) -> Vec<String> {
    let cleaned = dedupe_repeated_reasoning(raw);
    if cleaned.is_empty() {
        return Vec::new();
    }
    let paras: Vec<String> = cleaned
        .split("\n\n")
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect();
    let mut sections: Vec<String> = Vec::new();
    let mut buf: Vec<String> = Vec::new();
    for para in paras {
        if is_bold_heading_paragraph(&para) && !buf.is_empty() {
            sections.push(buf.join("\n\n"));
            buf = vec![para];
        } else {
            buf.push(para);
        }
    }
    if !buf.is_empty() {
        sections.push(buf.join("\n\n"));
    }
    sections
}

fn strip_committed_reasoning_sections(
    raw: &str,
    committed: &std::collections::HashSet<String>,
) -> String {
    if raw.trim().is_empty() {
        return String::new();
    }
    if committed.is_empty() {
        return dedupe_repeated_reasoning(raw);
    }
    let kept: Vec<String> = split_reasoning_sections(raw)
        .into_iter()
        .filter(|sec| {
            let key = normalize_reasoning_key(sec);
            !key.is_empty() && !committed.contains(&key)
        })
        .collect();
    kept.join("\n\n").trim().to_string()
}

fn record_committed_reasoning_sections(
    raw: &str,
    committed: &mut std::collections::HashSet<String>,
) {
    for sec in split_reasoning_sections(raw) {
        let key = normalize_reasoning_key(&sec);
        if !key.is_empty() {
            committed.insert(key);
        }
    }
}

fn merge_reasoning_text(buffered: &str, explicit: Option<&str>) -> Option<String> {
    // Trust the authoritative explicit reasoning from the harness when present;
    // never concatenate buffered + explicit (that was a primary source of duplication).
    let b = explicit.map(dedupe_repeated_reasoning).unwrap_or_default();
    if !b.is_empty() {
        return Some(b);
    }
    let a = dedupe_repeated_reasoning(buffered);
    if a.is_empty() {
        None
    } else {
        Some(a)
    }
}

/// Parses a leading `@<agent-id>` prefix against the loaded agent IDs (case-insensitive).
/// Returns `(canonical_agent_id, remaining_prompt)` only when the token immediately after `@`
/// exactly matches a loaded agent ID and is followed by whitespace, `:`, `,`, or end-of-string
/// (never mistaking `@file/path` or `@Cargo.toml` for an agent).
pub fn parse_leading_agent_mention<'a>(
    content: &'a str,
    loaded_agent_ids: &[String],
) -> Option<(String, &'a str)> {
    let trimmed = content.trim_start();
    let after_at = trimmed.strip_prefix('@')?;
    let mut end = 0;
    for (idx, ch) in after_at.char_indices() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            end = idx + ch.len_utf8();
        } else {
            break;
        }
    }
    if end == 0 {
        return None;
    }
    let token = &after_at[..end];
    let rest = &after_at[end..];
    // Reject file/path references like `@crates/foo` or `@foo.rs`
    if let Some(next_ch) = rest.chars().next() {
        if !next_ch.is_whitespace() && next_ch != ':' && next_ch != ',' {
            return None;
        }
    }
    let matched = loaded_agent_ids
        .iter()
        .find(|id| id.eq_ignore_ascii_case(token))?
        .clone();
    let cleaned_rest = rest
        .trim_start_matches(|c: char| c == ':' || c == ',')
        .trim_start();
    Some((matched, cleaned_rest))
}

/// Parses a leading `/swarm <goal>` chat command (case-insensitive).
/// Returns `Some(goal)` when a non-empty goal is provided after `/swarm`.
pub fn parse_swarm_slash_command(content: &str) -> Option<String> {
    let trimmed = content.trim();
    if trimmed.len() < 7 {
        return None;
    }
    let prefix = trimmed.get(..6)?;
    if !prefix.eq_ignore_ascii_case("/swarm") {
        return None;
    }
    let rest = &trimmed[6..];
    let first = rest.chars().next()?;
    if !first.is_whitespace() {
        return None;
    }
    let goal = rest.trim();
    if goal.is_empty() {
        None
    } else {
        Some(goal.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::{AgentHarness, HarnessTurnResult};
    use async_trait::async_trait;
    use jarvis_core::{AgentFrontmatter, AgentPermissions, HarnessCapabilities, HarnessToolSummary};

    struct DummyHarness;

    #[async_trait]
    impl AgentHarness for DummyHarness {
        fn name(&self) -> &str {
            "dummy"
        }
        fn capabilities(&self) -> HarnessCapabilities {
            HarnessCapabilities {
                filesystem: true,
                shell: true,
                mcp: true,
                subagents: true,
                streaming: true,
                approvals: true,
                clarifications: true,
                infinite_sessions: true,
            }
        }
        async fn list_builtin_tools(&self) -> Result<Vec<HarnessToolSummary>> {
            Ok(Vec::new())
        }
        async fn send_turn(
            &self,
            req: HarnessTurnRequest,
            _event_tx: mpsc::UnboundedSender<HarnessEvent>,
        ) -> Result<HarnessTurnResult> {
            Ok(HarnessTurnResult {
                session_id: req.session_id,
                content: "ok".to_string(),
                reasoning_text: None,
                already_committed: false,
                tool_executions: Vec::new(),
            })
        }
        async fn respond_permission(&self, _: &str, _: bool, _: &str, _: Option<String>) -> Result<()> {
            Ok(())
        }
        async fn configure_session(&self, _: &str, _: Option<&str>, _: Option<&str>) -> Result<()> {
            Ok(())
        }
        async fn respond_user_input(&self, _: &str, _: String, _: bool, _: bool) -> Result<()> {
            Ok(())
        }
        async fn respond_tool_invocation(&self, _: &str, _: bool, _: String, _: Option<String>) -> Result<()> {
            Ok(())
        }
        async fn cancel_session(&self, _: &str, _: Option<&str>) -> Result<()> {
            Ok(())
        }
        async fn delete_session(&self, _: &str) -> Result<()> {
            Ok(())
        }
    }

    #[test]
    fn parse_leading_agent_mention_matches_loaded_agents_and_ignores_paths() {
        let agents = vec![
            "jarvis".to_string(),
            "github-reviewer".to_string(),
            "vuln-triage".to_string(),
        ];

        assert_eq!(
            parse_leading_agent_mention("@github-reviewer check PR #42", &agents),
            Some(("github-reviewer".to_string(), "check PR #42"))
        );
        assert_eq!(
            parse_leading_agent_mention("  @GITHUB-REVIEWER: inspect diff", &agents),
            Some(("github-reviewer".to_string(), "inspect diff"))
        );
        assert_eq!(
            parse_leading_agent_mention("@vuln-triage", &agents),
            Some(("vuln-triage".to_string(), ""))
        );
        // Must NOT mistake file paths or unknown tokens for agents
        assert_eq!(
            parse_leading_agent_mention("@github-reviewer/README.md check this", &agents),
            None
        );
        assert_eq!(
            parse_leading_agent_mention("@jarvis.toml check config", &agents),
            None
        );
        assert_eq!(
            parse_leading_agent_mention("@unknown-agent hello", &agents),
            None
        );
    }

    #[test]
    fn dedupe_repeated_reasoning_collapses_exact_back_to_back_and_preserves_normal_text() {
        let single = "**Checking tool status and updates**\n\nI need to call for an update on the status and post that it's done.";
        let glued = format!("{single}{single}");
        assert_eq!(dedupe_repeated_reasoning(&glued), single);

        let spaced = format!("{single}\n\n{single}");
        assert_eq!(dedupe_repeated_reasoning(&spaced), single);

        // Multi-step prefix followed by glued duplicate (what old halving missed!)
        let prefix = "**Planning**\n\nLet me inspect the active workers first.";
        let prefixed_glued = format!("{prefix}\n\n{single}{single}");
        assert_eq!(
            dedupe_repeated_reasoning(&prefixed_glued),
            format!("{prefix}\n\n{single}")
        );

        // Multi-paragraph cycle [P1, P2, P1, P2] after a prefix
        let prefixed_spaced = format!("{prefix}\n\n{single}\n\n{single}");
        assert_eq!(
            dedupe_repeated_reasoning(&prefixed_spaced),
            format!("{prefix}\n\n{single}")
        );

        // Whitespace / CRLF differences between copies
        let crlf_dup = format!("{}\r\n\r\n{}", single, single.replace('\n', "\r\n"));
        assert_eq!(dedupe_repeated_reasoning(&crlf_dup), single);

        let normal = "**Checking**\n\nI need to call the tool.\n\n**Summarizing**\n\nNow I will summarize the findings.";
        assert_eq!(dedupe_repeated_reasoning(normal), normal);

        // merge_reasoning_text trusts explicit authoritative reasoning without concatenating buffered
        assert_eq!(
            merge_reasoning_text(&glued, Some(single)),
            Some(single.to_string())
        );
        assert_eq!(
            merge_reasoning_text("Earlier buffered draft that is longer than explicit", Some("Final clean thought")),
            Some("Final clean thought".to_string())
        );

        // Cross-step turn deduplication (pre-tool thought must never repeat on post-tool message)
        let mut committed = std::collections::HashSet::new();
        let step1 = "**Planning worker launch**\n\nI need to launch two workers with a minute delay.";
        record_committed_reasoning_sections(step1, &mut committed);
        assert_eq!(strip_committed_reasoning_sections(step1, &committed), "");
        let step2_with_leak = format!("{step1}\n\n**Summarizing results**\n\nAll files created.");
        assert_eq!(
            strip_committed_reasoning_sections(&step2_with_leak, &committed),
            "**Summarizing results**\n\nAll files created."
        );
    }

    #[test]
    fn parse_swarm_slash_command_parses_goal_cleanly() {
        assert_eq!(
            parse_swarm_slash_command("/swarm Build auth and tests"),
            Some("Build auth and tests".to_string())
        );
        assert_eq!(
            parse_swarm_slash_command("  /SWARM\nShip v2  "),
            Some("Ship v2".to_string())
        );
        assert_eq!(parse_swarm_slash_command("/swarm"), None);
        assert_eq!(parse_swarm_slash_command("/swarm   "), None);
        assert_eq!(parse_swarm_slash_command("/swarming hello"), None);
    }

    #[tokio::test]
    async fn build_custom_agents_for_session_maps_enabled_specialists() {
        let dir = std::env::temp_dir().join(format!("jarvis-custom-agents-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
        let bus = Arc::new(EventBus::new(Arc::clone(&db), 4));
        let mcp_store = Arc::new(McpStore::load_or_migrate(dir.join("mcp.json"), &[]).unwrap());
        let kb = Arc::new(KnowledgeBase::open(dir.join("kb")).unwrap());
        let harness: Arc<dyn AgentHarness> = Arc::new(DummyHarness);

        let make_agent = |id: &str, name: &str, enabled: bool, model: Option<&str>| AgentDefinition {
            meta: AgentFrontmatter {
                id: id.to_string(),
                name: name.to_string(),
                version: "1.0.0".to_string(),
                description: format!("Desc for {id}"),
                enabled,
                provider: None,
                model: model.map(|s| s.to_string()),
                working_directory: None,
                permission_mode: None,
                agent_mode: None,
                fresh_thread_per_run: Some(true),
                max_steps: 10,
                triggers: Vec::new(),
                mcp_servers: Vec::new(),
                tools: Vec::new(),
                permissions: AgentPermissions::default(),
                archived: false,
                archived_at: None,
            },
            instructions: format!("Instructions for {id}"),
            source_path: dir.join(format!("{id}/AGENT.md")),
        };

        let rt = AgentRuntime::new(
            JarvisConfig::default(),
            db,
            bus,
            harness,
            mcp_store,
            kb,
            vec![
                make_agent("jarvis", "Jarvis", true, None),
                make_agent("github-reviewer", "PR Reviewer", true, Some("claude-sonnet-4.5")),
                make_agent("disabled-bot", "Disabled Bot", false, None),
                make_agent("alpha-helper", "Alpha Helper", true, None),
            ],
        );

        let custom = rt.build_custom_agents_for_session().await;
        assert_eq!(custom.len(), 2);
        // Sorted deterministically by agent ID
        assert_eq!(custom[0].name, "alpha-helper");
        assert_eq!(custom[0].display_name.as_deref(), Some("Alpha Helper"));
        assert!(custom[0].infer);
        assert_eq!(custom[1].name, "github-reviewer");
        assert_eq!(custom[1].model.as_deref(), Some("claude-sonnet-4.5"));
        assert_eq!(custom[1].prompt, "Instructions for github-reviewer");
        assert!(custom[1].infer);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn archive_automation_on_disk_round_trips_and_unarchives() {
        let dir = std::env::temp_dir().join(format!("jarvis-archive-disk-{}", uuid::Uuid::new_v4()));
        let agents_dir = dir.join("agents");
        let reminder_dir = agents_dir.join("brush-teeth");
        std::fs::create_dir_all(&reminder_dir).unwrap();

        let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
        let bus = Arc::new(EventBus::new(Arc::clone(&db), 8));
        let mcp_store = Arc::new(McpStore::load_or_migrate(dir.join("mcp.json"), &[]).unwrap());
        let kb = Arc::new(KnowledgeBase::open(dir.join("kb")).unwrap());
        let harness: Arc<dyn AgentHarness> = Arc::new(DummyHarness);

        let initial_def = AgentDefinition {
            meta: AgentFrontmatter {
                id: "brush-teeth".to_string(),
                name: "Brush Teeth".to_string(),
                version: "1.0.0".to_string(),
                description: "One-time reminder".to_string(),
                enabled: true,
                provider: None,
                model: None,
                working_directory: None,
                permission_mode: None,
                agent_mode: None,
                fresh_thread_per_run: Some(true),
                max_steps: 5,
                triggers: vec![jarvis_core::TriggerSpec::Once {
                    run_at: "2030-01-01T10:00:00Z".to_string(),
                }],
                mcp_servers: Vec::new(),
                tools: Vec::new(),
                permissions: AgentPermissions::default(),
                archived: false,
                archived_at: None,
            },
            instructions: "Remind the user to brush teeth.".to_string(),
            source_path: reminder_dir.join("AGENT.md"),
        };
        std::fs::write(&initial_def.source_path, initial_def.to_markdown_string().unwrap()).unwrap();

        let mut cfg = JarvisConfig::default();
        cfg.daemon.agents_dir = agents_dir.to_string_lossy().to_string();
        let rt = AgentRuntime::new(cfg, db, bus, harness, mcp_store, kb, vec![initial_def]);

        // Archive it on disk
        let archived = rt
            .archive_automation_on_disk("brush-teeth", true)
            .expect("archive");
        assert!(archived.meta.archived);
        assert!(!archived.meta.enabled);
        assert!(archived.meta.archived_at.is_some());
        assert!(archived.is_one_time());

        // Reloaded from disk directly verifies persistence
        let on_disk = AgentDefinition::from_markdown_file(&reminder_dir.join("AGENT.md")).unwrap();
        assert!(on_disk.meta.archived);
        assert!(!on_disk.meta.enabled);
        assert!(on_disk.meta.archived_at.is_some());

        // Archived agent is skipped by build_custom_agents_for_session
        let custom = rt.build_custom_agents_for_session().await;
        assert!(custom.is_empty());

        // Unarchive restores enabled=true and clears archived_at
        let unarchived = rt
            .archive_automation_on_disk("brush-teeth", false)
            .expect("unarchive");
        assert!(!unarchived.meta.archived);
        assert!(unarchived.meta.enabled);
        assert!(unarchived.meta.archived_at.is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    struct DuplicateReplayHarness;

    #[async_trait]
    impl AgentHarness for DuplicateReplayHarness {
        fn name(&self) -> &str {
            "duplicate-replay"
        }
        fn capabilities(&self) -> HarnessCapabilities {
            HarnessCapabilities {
                filesystem: true,
                shell: true,
                mcp: true,
                subagents: true,
                streaming: true,
                approvals: true,
                clarifications: true,
                infinite_sessions: true,
            }
        }
        async fn list_builtin_tools(&self) -> Result<Vec<HarnessToolSummary>> {
            Ok(Vec::new())
        }
        async fn send_turn(
            &self,
            req: HarnessTurnRequest,
            event_tx: mpsc::UnboundedSender<HarnessEvent>,
        ) -> Result<HarnessTurnResult> {
            let preamble = "Launching two workers to inspect the repo.";
            // 1. Pre-tool assistant message
            let _ = event_tx.send(HarnessEvent::AssistantMessage {
                content: preamble.to_string(),
                reasoning_text: None,
            });
            // 2. Back-to-back duplicate (with CRLF + trailing space) and NO intervening tool -> MUST be suppressed
            let _ = event_tx.send(HarnessEvent::AssistantMessage {
                content: format!("{preamble}\r\n  "),
                reasoning_text: None,
            });
            // 3. Intervening root tool call
            let _ = event_tx.send(HarnessEvent::ToolStart {
                tool_call_id: "tc-1".to_string(),
                tool_name: "read_file".to_string(),
                arguments: json!({ "path": "README.md" }),
                subagent_id: None,
                parent_tool_call_id: None,
            });
            let _ = event_tx.send(HarnessEvent::ToolComplete {
                tool_call_id: "tc-1".to_string(),
                tool_name: "read_file".to_string(),
                success: true,
                result_preview: "ok".to_string(),
                error: None,
                subagent_id: None,
                parent_tool_call_id: None,
                spawned_subagent_id: None,
            });
            // 4. Identical text AFTER a root tool call -> MUST be persisted
            let _ = event_tx.send(HarnessEvent::AssistantMessage {
                content: preamble.to_string(),
                reasoning_text: None,
            });
            // 5. Final result repeats the same text with already_committed=false and no tool -> MUST be suppressed
            Ok(HarnessTurnResult {
                session_id: req.session_id,
                content: preamble.to_string(),
                reasoning_text: None,
                already_committed: false,
                tool_executions: Vec::new(),
            })
        }
        async fn respond_permission(&self, _: &str, _: bool, _: &str, _: Option<String>) -> Result<()> {
            Ok(())
        }
        async fn configure_session(&self, _: &str, _: Option<&str>, _: Option<&str>) -> Result<()> {
            Ok(())
        }
        async fn respond_user_input(&self, _: &str, _: String, _: bool, _: bool) -> Result<()> {
            Ok(())
        }
        async fn respond_tool_invocation(&self, _: &str, _: bool, _: String, _: Option<String>) -> Result<()> {
            Ok(())
        }
        async fn cancel_session(&self, _: &str, _: Option<&str>) -> Result<()> {
            Ok(())
        }
        async fn delete_session(&self, _: &str) -> Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn consecutive_duplicate_assistant_messages_are_suppressed_unless_tool_intervenes() {
        let dir = std::env::temp_dir().join(format!("jarvis-dedupe-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
        let bus = Arc::new(EventBus::new(Arc::clone(&db), 32));
        let mcp_store = Arc::new(McpStore::load_or_migrate(dir.join("mcp.json"), &[]).unwrap());
        let kb = Arc::new(KnowledgeBase::open(dir.join("kb")).unwrap());
        let harness: Arc<dyn AgentHarness> = Arc::new(DuplicateReplayHarness);

        let jarvis = AgentDefinition {
            meta: AgentFrontmatter {
                id: "jarvis".to_string(),
                name: "Jarvis".to_string(),
                version: "1.0.0".to_string(),
                description: "Primary assistant".to_string(),
                enabled: true,
                provider: None,
                model: None,
                working_directory: None,
                permission_mode: None,
                agent_mode: None,
                fresh_thread_per_run: Some(true),
                max_steps: 5,
                triggers: Vec::new(),
                mcp_servers: Vec::new(),
                tools: Vec::new(),
                permissions: AgentPermissions::default(),
                archived: false,
                archived_at: None,
            },
            instructions: "Be helpful.".to_string(),
            source_path: dir.join("jarvis/AGENT.md"),
        };

        let rt = Arc::new(AgentRuntime::new(
            JarvisConfig::default(),
            Arc::clone(&db),
            bus,
            harness,
            mcp_store,
            kb,
            vec![jarvis.clone()],
        ));

        let thread = db
            .get_or_create_default_thread_with_defaults("jarvis", "Test", None, &[])
            .unwrap();
        let mut run = db
            .create_run_with_meta("jarvis", &thread.id, "corr-1", "test", false, 0)
            .unwrap();
        let (_cancel_tx, cancel_rx) = watch::channel(false);

        rt.execute_harness_run(
            &jarvis,
            &thread,
            &mut run,
            "run test".to_string(),
            Vec::new(),
            false,
            None,
            CorrelationContext::root(),
            cancel_rx,
        )
        .await;

        let messages = db.list_messages(&thread.id, 100).unwrap();
        let assistant_msgs: Vec<&MessageRecord> =
            messages.iter().filter(|m| m.role == "assistant").collect();
        let tool_msgs: Vec<&MessageRecord> =
            messages.iter().filter(|m| m.role == "tool").collect();

        assert_eq!(tool_msgs.len(), 1, "expected 1 tool message");
        assert_eq!(
            assistant_msgs.len(),
            2,
            "expected exactly 2 assistant messages (pre-tool + post-tool), got: {:?}",
            assistant_msgs.iter().map(|m| &m.content).collect::<Vec<_>>()
        );
        assert_eq!(
            assistant_msgs[0].content,
            "Launching two workers to inspect the repo."
        );
        assert_eq!(
            assistant_msgs[1].content,
            "Launching two workers to inspect the repo."
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
