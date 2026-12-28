use crate::db::UsageRecordInput;
use crate::execution::{
    dedupe_repeated_reasoning, merge_reasoning_text, normalize_assistant_text_for_dedupe,
    record_committed_reasoning_sections, strip_committed_reasoning_sections, truncate_preview,
};
use crate::harness::{HarnessAttachment, HarnessEvent, HarnessTurnRequest};
use crate::policy::{classify_harness_permission, PolicyCallSource, PolicyEvalContext, PolicyRequest};
use crate::state::{
    AgentRuntime, AppToolCallContext, ApprovalWakeup, BudgetSignal, CancelGuard, CancelReason,
    ConcurrencyLane, PendingHarnessApproval, PendingHarnessClarification, wait_canceled,
};
use chrono::Utc;
use jarvis_core::{
    AgentDefinition, BusEvent, ClarificationRecord, ContextUsageSnapshot, CorrelationContext,
    EventKind, PolicyDecision, RunRecord, RunStatus, SubagentRunRecord, SubagentToolCallRecord,
    ThreadRecord,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tracing::{error, warn};

/// Extracts the target resource identifier (URL, file path, MCP server, or shell command)
/// from harness permission arguments so Stage 4 standing rule `resource_pattern` globs match.
pub(crate) fn extract_harness_target_resource(tool_args: &Value) -> Option<String> {
    const RESOURCE_KEYS: &[&str] = &[
        "url",
        "path",
        "serverName",
        "fullCommandText",
        "fileName",
        "command",
    ];
    for key in RESOURCE_KEYS {
        if let Some(val) = tool_args
            .get(*key)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(val.to_string());
        }
    }
    None
}

/// Awaits the harness event consumer up to `timeout`; on timeout, aborts and joins the task so
/// a stalled consumer can never detach and append late DB writes onto a finalized run.
pub(crate) async fn drain_or_abort_consumer(
    mut handle: tokio::task::JoinHandle<()>,
    timeout: Duration,
    run_id: &str,
) -> bool {
    if tokio::time::timeout(timeout, &mut handle).await.is_err() {
        warn!(
            run_id = %run_id,
            timeout_ms = timeout.as_millis() as u64,
            "Harness event consumer did not finish within drain window; aborting task"
        );
        handle.abort();
        let _ = handle.await;
        false
    } else {
        true
    }
}

impl AgentRuntime {
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn execute_started_run(
        self: Arc<Self>,
        agent: AgentDefinition,
        thread: ThreadRecord,
        mut run: RunRecord,
        user_prompt: String,
        attachments: Vec<HarnessAttachment>,
        dry_run: bool,
        trigger_source: String,
        correlation: CorrelationContext,
        mut cancel_rx: watch::Receiver<Option<CancelReason>>,
    ) {
        let _cancel_guard = CancelGuard {
            map: Arc::clone(&self.active_cancels),
            run_id: run.id.clone(),
        };

        // Serialize overlapping runs on the same thread BEFORE acquiring a global concurrency
        // permit so queued runs on one thread never occupy compute slots while waiting.
        let _thread_guard = tokio::select! {
            biased;
            cancel_reason = wait_canceled(&mut cancel_rx) => {
                let note = cancel_reason.display_message();
                let is_budget = cancel_reason.is_budget_exceeded();
                let _ = self.db.expire_pending_gates_for_run(&run.id, &note);
                let _ = self.db.update_run(&run.id, RunStatus::Canceled, 0, Some(note.clone()));
                let _ = self.bus.publish(
                    BusEvent::new(
                        format!("agent.{}.canceled", agent.meta.id),
                        EventKind::AgentRunCanceled,
                        Some(agent.meta.id.clone()),
                        Some(thread.id.clone()),
                        Some(run.id.clone()),
                        correlation,
                        json!({
                            "steps": 0,
                            "reason": note,
                            "budget_exceeded": is_budget,
                        }),
                    )
                    .with_mission_id(run.mission_id.clone()),
                );
                return;
            }
            guard = self.acquire_thread_run_lock(&thread.id) => guard,
        };

        // Acquire compute slot (interactive chat uses reserved lane so background missions never starve UX).
        let lane = if run.mission_id.is_none() && trigger_source == "user_reply" {
            ConcurrencyLane::Interactive
        } else {
            ConcurrencyLane::Background
        };
        let permit = Arc::new(tokio::sync::Mutex::new(self.concurrency.acquire(lane).await));

        let _ = self.bus.publish(
            BusEvent::new(
                format!("agent.{}.started", agent.meta.id),
                EventKind::AgentRunStarted,
                Some(agent.meta.id.clone()),
                Some(thread.id.clone()),
                Some(run.id.clone()),
                correlation.clone(),
                json!({ "trigger_source": trigger_source }),
            )
            .with_mission_id(run.mission_id.clone()),
        );

        let (_provider, resolved_model) = match self.providers.resolve(agent.meta.provider.as_deref())
        {
            Ok(resolved) => resolved,
            Err(err) => {
                let msg = err.to_string();
                let _ = self.db.expire_pending_gates_for_run(&run.id, &msg);
                let _ = self
                    .db
                    .update_run(&run.id, RunStatus::Failed, 0, Some(msg.clone()));
                let _ = self.bus.publish(
                    BusEvent::new(
                        format!("agent.{}.failed", agent.meta.id),
                        EventKind::AgentRunFailed,
                        Some(agent.meta.id.clone()),
                        Some(thread.id.clone()),
                        Some(run.id.clone()),
                        correlation,
                        json!({ "error": msg }),
                    )
                    .with_mission_id(run.mission_id.clone()),
                );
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

        self.execute_harness_run_with_permit(
            &agent,
            &thread,
            &mut run,
            user_prompt,
            attachments,
            dry_run,
            effective_model,
            correlation,
            cancel_rx,
            Some((permit, lane)),
        )
        .await;
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn execute_harness_run(
        self: &Arc<Self>,
        agent: &AgentDefinition,
        thread: &ThreadRecord,
        run: &mut RunRecord,
        user_prompt: String,
        attachments: Vec<HarnessAttachment>,
        dry_run: bool,
        effective_model: Option<String>,
        correlation: CorrelationContext,
        cancel_rx: watch::Receiver<Option<CancelReason>>,
    ) {
        self.execute_harness_run_with_permit(
            agent,
            thread,
            run,
            user_prompt,
            attachments,
            dry_run,
            effective_model,
            correlation,
            cancel_rx,
            None,
        )
        .await;
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_harness_run_with_permit(
        self: &Arc<Self>,
        agent: &AgentDefinition,
        thread: &ThreadRecord,
        run: &mut RunRecord,
        user_prompt: String,
        attachments: Vec<HarnessAttachment>,
        dry_run: bool,
        effective_model: Option<String>,
        correlation: CorrelationContext,
        mut cancel_rx: watch::Receiver<Option<CancelReason>>,
        permit: Option<(Arc<tokio::sync::Mutex<crate::state::RunPermitGuard>>, ConcurrencyLane)>,
    ) {
        let _permit_reg_guard = permit
            .as_ref()
            .map(|(p, lane)| self.register_run_permit(&run.id, Arc::clone(p), *lane));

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

        let working_directory = thread
            .working_directory
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| self.current_default_working_directory());

        let guardrails = self.guardrails_config();
        let mission_tier = run
            .mission_id
            .as_deref()
            .and_then(|mid| self.db.get_mission(mid).ok().flatten())
            .map(|m| m.autonomy_tier);
        let (capability_spec, is_swarm_worker) = self.resolve_capability_spec_for_thread(
            agent,
            thread,
            mission_tier,
            &working_directory,
            dry_run,
        );
        let mcp_servers = if is_swarm_worker {
            self.build_mcp_servers_for_names(&capability_spec.allowed_mcp_servers)
                .await
        } else if agent.meta.id != thread.agent_id && !agent.meta.mcp_servers.is_empty() {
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
        let (system_instruction, turn_context) = self
            .build_harness_system_instruction_with_continuity(
                agent,
                thread,
                &run.id,
                run.mission_id.as_deref(),
                &user_prompt,
                &working_directory,
                &capability_spec,
                is_swarm_worker,
                dry_run,
            )
            .await;
        let effective_permission_mode = self
            .policy
            .effective_harness_permission_mode(&capability_spec)
            .to_string();

        let custom_tools = if let Some(executor) = self.tool_executor.get() {
            executor.specs_for_spec(&capability_spec)
        } else {
            warn!(
                agent_id = %agent.meta.id,
                "No ToolExecutor registered on AgentRuntime; exposing zero custom app tools to harness"
            );
            Vec::new()
        };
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

        // Do NOT mount the Knowledge Base directory into `additional_directories`;
        // all KB reads and writes must flow through `jarvis_kb_*` tools so indexing,
        // backlinks, personal-memory boundaries, and recoverable trash stay intact.
        let mut additional_directories: Vec<String> = Vec::new();
        if !attachments.is_empty() {
            if let Some(att_dir) = crate::attachment_store::thread_attachments_dir_for_db(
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

        let skill_directories = self.resolved_skill_directories();
        let disabled_skills = self.effective_disabled_skills(agent);

        let req = HarnessTurnRequest {
            session_id: session_id.clone(),
            thread_id: thread.id.clone(),
            run_id: run.id.clone(),
            model: effective_model,
            prompt: user_prompt,
            attachments,
            system_instruction: Some(system_instruction),
            turn_context,
            working_directory: Some(working_directory),
            additional_directories,
            skill_directories,
            disabled_skills,
            permission_mode: effective_permission_mode,
            agent_mode: thread.agent_mode.clone(),
            mcp_servers,
            custom_tools,
            custom_agents,
            selected_agent,
            // Generous per-turn RPC safety backstop; NEVER clamped to active mission wall-clock
            // budget so human approval waits are not killed prematurely (`04-review-checklist` §2.1).
            timeout_ms: Some(300_000),
            idle_timeout_ms: None,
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
        let c_mission_id = run.mission_id.clone();
        let c_spec = capability_spec.clone();
        let c_default_budget = guardrails.default_mission_budget.clone();
        let c_permit = permit.as_ref().map(|(p, _)| Arc::clone(p));
        let c_corr = correlation.clone();
        let c_cancel_rx = cancel_rx.clone();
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

                        if let Some(ref mid) = c_mission_id {
                            consumer_runtime.budget_signals.emit(
                                mid,
                                BudgetSignal::ToolCallStarted {
                                    run_id: c_run_id.clone(),
                                    tool_name: tool_name.clone(),
                                },
                            );
                        }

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

                        if crate::execution::approvals::is_playwright_or_browser_tool(&tool_name) {
                            let (label, url) =
                                crate::execution::approvals::format_browser_action_caption(
                                    &tool_name,
                                    &arguments,
                                );
                            consumer_runtime
                                .browser
                                .associate_active_tab_with_thread_if_unowned(
                                    &c_thread_id,
                                    Some(c_agent_id.clone()),
                                    None,
                                    c_mission_id.clone(),
                                    true,
                                );
                            let snap = consumer_runtime.browser.record_agent_action_for_thread(
                                Some(c_agent_id.clone()),
                                Some(c_thread_id.clone()),
                                tool_name.clone(),
                                label,
                                url,
                            );
                            consumer_bus.publish_ephemeral(
                                BusEvent::new(
                                    "browser.action",
                                    EventKind::CustomTopic,
                                    Some(c_agent_id.clone()),
                                    Some(c_thread_id.clone()),
                                    Some(c_run_id.clone()),
                                    c_corr.clone(),
                                    json!({
                                        "tool": snap.tool,
                                        "label": snap.label,
                                        "url": snap.url,
                                        "agent_id": snap.agent_id,
                                        "thread_id": c_thread_id,
                                        "timestamp_ms": snap.timestamp_ms,
                                    }),
                                )
                                .with_mission_id(c_mission_id.clone()),
                            );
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
                    HarnessEvent::SkillsLoaded {
                        subagent_id,
                        skills,
                        warnings,
                        errors,
                    } => {
                        let _ = consumer_bus.publish(
                            BusEvent::new(
                                "skills.loaded",
                                EventKind::SkillsLoaded,
                                Some(c_agent_id.clone()),
                                Some(c_thread_id.clone()),
                                Some(c_run_id.clone()),
                                c_corr.clone(),
                                json!({
                                    "subagent_id": subagent_id,
                                    "skills": skills,
                                    "warnings": warnings,
                                    "errors": errors,
                                }),
                            )
                            .with_mission_id(c_mission_id.clone()),
                        );
                    }
                    HarnessEvent::SkillInvoked {
                        subagent_id,
                        name,
                        path,
                        description,
                        source,
                        trigger,
                        allowed_tools,
                        arguments,
                    } => {
                        let _ = consumer_bus.publish(
                            BusEvent::new(
                                format!("skills.invoked.{name}"),
                                EventKind::SkillInvoked,
                                Some(c_agent_id.clone()),
                                Some(c_thread_id.clone()),
                                Some(c_run_id.clone()),
                                c_corr.clone(),
                                json!({
                                    "subagent_id": subagent_id,
                                    "name": name,
                                    "path": path,
                                    "description": description,
                                    "source": source,
                                    "trigger": trigger,
                                    "allowed_tools": allowed_tools,
                                    "arguments": arguments,
                                }),
                            )
                            .with_mission_id(c_mission_id.clone()),
                        );
                    }
                    HarnessEvent::PermissionRequest {
                        approval_id,
                        kind,
                        tool_name,
                        tool_args,
                        reason,
                        outside_workspace,
                        advisory_judge,
                    } => {
                        let outside_workspace =
                            outside_workspace || reason.contains("outside working folder");
                        let advisory_approved = advisory_judge.as_ref().is_some_and(|j| {
                            j.status
                                .as_deref()
                                .is_some_and(|s| s.eq_ignore_ascii_case("completed"))
                                && j.recommendation
                                    .as_deref()
                                    .is_some_and(|r| r.eq_ignore_ascii_case("approve"))
                        });
                        let advisory_recommendation = advisory_judge
                            .as_ref()
                            .and_then(|j| j.recommendation.clone());
                        let advisory_rationale = advisory_judge
                            .as_ref()
                            .and_then(|j| j.rationale.clone())
                            .filter(|s| !s.trim().is_empty());
                        let (category, risk) =
                            classify_harness_permission(&kind, &tool_name, outside_workspace);
                        let eval_ctx = PolicyEvalContext {
                            thread_id: c_thread_id.clone(),
                            default_mission_budget: c_default_budget.clone(),
                            budgets_enabled: true,
                        };
                        let policy_req = PolicyRequest {
                            source: PolicyCallSource::HarnessPermissionRpc {
                                outside_workspace,
                                advisory_approved,
                                advisory_rationale,
                            },
                            tool_name: tool_name.clone(),
                            arguments: tool_args.clone(),
                            category,
                            risk,
                            target_resource: extract_harness_target_resource(&tool_args),
                            harness_reason: Some(reason.clone()),
                        };

                        match consumer_runtime
                            .policy
                            .evaluate(&c_spec, &eval_ctx, &policy_req)
                            .await
                        {
                            PolicyDecision::Allow { source, audit_note } => {
                                let browser_tab_id =
                                    crate::execution::approvals::extract_browser_tab_id(&tool_args);
                                if crate::execution::approvals::is_playwright_or_browser_tool(
                                    &tool_name,
                                ) && consumer_runtime.browser.is_human_in_control_for(
                                    Some(&c_thread_id),
                                    browser_tab_id.as_deref(),
                                ) {
                                    let rt_wait = Arc::clone(&consumer_runtime);
                                    let wait_tool = tool_name.clone();
                                    let wait_approval_id = approval_id.clone();
                                    let wait_agent_id = c_agent_id.clone();
                                    let wait_thread_id = c_thread_id.clone();
                                    let wait_tab_id = browser_tab_id.clone();
                                    let wait_run_id = c_run_id.clone();
                                    let wait_mission_id = c_mission_id.clone();
                                    let wait_corr = c_corr.clone();
                                    tokio::spawn(async move {
                                        let resumed = rt_wait
                                            .wait_if_human_controls_browser(
                                                &wait_tool,
                                                &wait_agent_id,
                                                &wait_thread_id,
                                                wait_tab_id.as_deref(),
                                                &wait_run_id,
                                                wait_mission_id.as_deref(),
                                                &wait_corr,
                                            )
                                            .await;
                                        if resumed {
                                            let _ = rt_wait
                                                .harness
                                                .respond_permission(
                                                    &wait_approval_id,
                                                    true,
                                                    "once",
                                                    None,
                                                )
                                                .await;
                                        } else {
                                            let _ = rt_wait
                                                .harness
                                                .respond_permission(
                                                    &wait_approval_id,
                                                    false,
                                                    "once",
                                                    Some("Timed out waiting for human to hand back browser control".to_string()),
                                                )
                                                .await;
                                        }
                                    });
                                } else {
                                    let _ = consumer_runtime
                                        .harness
                                        .respond_permission(&approval_id, true, "once", None)
                                        .await;
                                }
                                let _ = consumer_bus.publish(
                                    BusEvent::new(
                                        format!("policy.allowed.{c_agent_id}"),
                                        EventKind::PolicyDecisionRecorded,
                                        Some(c_agent_id.clone()),
                                        Some(c_thread_id.clone()),
                                        Some(c_run_id.clone()),
                                        c_corr.clone(),
                                        json!({
                                            "tool_name": tool_name,
                                            "kind": kind,
                                            "outcome": "allow",
                                            "source": source,
                                            "audit_note": audit_note,
                                            "advisory_approved": advisory_approved,
                                            "advisory_recommendation": advisory_recommendation,
                                        }),
                                    )
                                    .with_mission_id(c_mission_id.clone()),
                                );
                            }
                            PolicyDecision::Deny {
                                reason: deny_reason,
                                code,
                            } => {
                                let _ = consumer_runtime
                                    .harness
                                    .respond_permission(
                                        &approval_id,
                                        false,
                                        "once",
                                        Some(deny_reason.clone()),
                                    )
                                    .await;
                                let _ = consumer_bus.publish(
                                    BusEvent::new(
                                        format!("policy.denied.{c_agent_id}"),
                                        EventKind::PolicyDecisionRecorded,
                                        Some(c_agent_id.clone()),
                                        Some(c_thread_id.clone()),
                                        Some(c_run_id.clone()),
                                        c_corr.clone(),
                                        json!({
                                            "tool_name": tool_name,
                                            "kind": kind,
                                            "outcome": "deny",
                                            "code": code,
                                            "reason": deny_reason,
                                            "advisory_approved": advisory_approved,
                                            "advisory_recommendation": advisory_recommendation,
                                        }),
                                    )
                                    .with_mission_id(c_mission_id.clone()),
                                );
                            }
                            PolicyDecision::RequireApproval {
                                reason: policy_reason,
                                risk: p_risk,
                                category: p_cat,
                                ..
                            } => {
                                // Register wakeup handle BEFORE persisting to SQLite / publishing
                                // `ApprovalRequested` so immediate concurrent `resolve_approval`
                                // never misses the handle and falls into durable restart wakeup.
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
                                match consumer_db.create_approval_full(
                                    &approval_id,
                                    &c_run_id,
                                    &c_thread_id,
                                    &c_agent_id,
                                    &tool_name,
                                    tool_args,
                                    &policy_reason,
                                    Some(p_risk),
                                    Some(p_cat),
                                ) {
                                    Ok(approval) => {
                                        let still_pending = consumer_approvals
                                            .read()
                                            .ok()
                                            .is_some_and(|g| g.contains_key(&approval_id));
                                        if still_pending {
                                            let step_num = consumer_steps.load(Ordering::Acquire);
                                            let _ = consumer_db.update_run(
                                                &c_run_id,
                                                RunStatus::WaitingApproval,
                                                step_num,
                                                None,
                                            );
                                            // Park compute permit and suspend mission wall-clock after
                                            // persisting the pending approval so watchdog DB sync sees it.
                                            if let Some(ref p_lock) = c_permit {
                                                let mut guard = p_lock.lock().await;
                                                let still_pending_now = consumer_approvals
                                                    .read()
                                                    .ok()
                                                    .is_some_and(|g| g.contains_key(&approval_id));
                                                if still_pending_now {
                                                    guard.park();
                                                }
                                            }
                                            if consumer_approvals
                                                .read()
                                                .ok()
                                                .is_some_and(|g| g.contains_key(&approval_id))
                                            {
                                                if let Some(ref mid) = c_mission_id {
                                                    consumer_runtime.budget_signals.emit(
                                                        mid,
                                                        BudgetSignal::RunPausedForHuman {
                                                            run_id: c_run_id.clone(),
                                                        },
                                                    );
                                                }
                                            }
                                        }
                                        let _ = consumer_bus.publish(
                                            BusEvent::new(
                                                format!("approval.requested.{c_agent_id}"),
                                                EventKind::ApprovalRequested,
                                                Some(c_agent_id.clone()),
                                                Some(c_thread_id.clone()),
                                                Some(c_run_id.clone()),
                                                c_corr.clone(),
                                                json!({
                                                    "approval": approval,
                                                    "kind": kind,
                                                    "risk": p_risk,
                                                    "category": p_cat,
                                                }),
                                            )
                                            .with_mission_id(c_mission_id.clone()),
                                        );
                                    }
                                    Err(err) => {
                                        if let Ok(mut g) = consumer_approvals.write() {
                                            g.remove(&approval_id);
                                        }
                                        error!(approval_id = %approval_id, %err, "Failed to persist harness approval request; denying permission to prevent sidecar hang");
                                        let _ = consumer_runtime
                                            .harness
                                            .respond_permission(
                                                &approval_id,
                                                false,
                                                "once",
                                                Some(format!(
                                                    "Failed to persist approval request: {err}"
                                                )),
                                            )
                                            .await;
                                    }
                                }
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
                            mission_id: c_mission_id.clone(),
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
                                if let Some(ref p_lock) = c_permit {
                                    p_lock.lock().await.park();
                                }
                                if let Some(ref mid) = c_mission_id {
                                    consumer_runtime.budget_signals.emit(
                                        mid,
                                        BudgetSignal::RunPausedForHuman {
                                            run_id: c_run_id.clone(),
                                        },
                                    );
                                }
                                let _ = consumer_bus.publish(
                                    BusEvent::new(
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
                                    )
                                    .with_mission_id(c_mission_id.clone()),
                                );
                            }
                            Err(err) => {
                                error!(clarification_id = %clarification_id, %err, "Failed to persist harness clarification request");
                            }
                        }
                    }
                    HarnessEvent::ToolInvoke {
                        invocation_id,
                        tool_name,
                        arguments,
                    } => {
                        let rt = Arc::clone(&consumer_runtime);
                        let step_num = consumer_steps.load(Ordering::Acquire);
                        let ctx = AppToolCallContext {
                            agent_id: c_agent_id.clone(),
                            thread_id: c_thread_id.clone(),
                            run_id: c_run_id.clone(),
                            mission_id: c_mission_id.clone(),
                            correlation: c_corr.clone(),
                        };
                        let mut tool_cancel_rx = c_cancel_rx.clone();
                        tokio::spawn(async move {
                            let (ok, result_text, err_msg) = tokio::select! {
                                biased;
                                cancel_reason = wait_canceled(&mut tool_cancel_rx) => {
                                    let msg = format!(
                                        "Tool `{tool_name}` aborted: {}",
                                        cancel_reason.display_message()
                                    );
                                    (false, msg.clone(), Some(msg))
                                }
                                res = rt.execute_harness_app_tool(&ctx, &tool_name, &arguments, step_num) => res,
                            };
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

                        if let Some(ref mid) = c_mission_id {
                            let ai_credits = if matches!(u.ai_credits_status.as_deref(), Some("unavailable")) {
                                None
                            } else {
                                u.nano_aiu
                                    .filter(|v| v.is_finite() && *v >= 0.0)
                                    .map(|n| n / 1_000_000_000.0)
                            };
                            consumer_runtime.budget_signals.emit(
                                mid,
                                BudgetSignal::UsageRecorded {
                                    run_id: c_run_id.clone(),
                                    input_tokens: u.input_tokens,
                                    output_tokens: u.output_tokens,
                                    ai_credits,
                                    premium_requests: u.cost.filter(|v| v.is_finite() && *v >= 0.0),
                                },
                            );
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

        let outcome: Result<Result<crate::harness::HarnessTurnResult, anyhow::Error>, CancelReason> =
            tokio::select! {
                biased;
                cancel_reason = wait_canceled(&mut cancel_rx) => {
                    let _ = self.harness.cancel_session(&session_id, None).await;
                    Err(cancel_reason)
                }
                res = self.harness.send_turn_with_correlation(
                    req,
                    event_tx,
                    Some(&correlation.correlation_id),
                ) => Ok(res),
            };

        // Ensure all streamed events are flushed before posting final assistant message;
        // abort and join on timeout so a stalled consumer can never append late DB writes.
        drain_or_abort_consumer(consumer_handle, Duration::from_secs(2), &run.id).await;
        self.clear_pending_for_run(&run.id);

        let observed_cancel = cancel_rx.borrow().clone();
        let cancel_msg_owned: Option<String> = match &outcome {
            Err(reason) => Some(reason.display_message()),
            Ok(Err(_)) => observed_cancel.as_ref().map(CancelReason::display_message),
            Ok(Ok(_)) => None,
        };
        let finalize_status: (&str, Option<&str>) = match &outcome {
            Err(_) => ("canceled", cancel_msg_owned.as_deref()),
            Ok(Ok(_)) => ("completed", None),
            Ok(Err(_)) if observed_cancel.is_some() => ("canceled", cancel_msg_owned.as_deref()),
            Ok(Err(_)) => ("failed", Some("Parent run failed")),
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
            Err(cancel_reason) => {
                let note = cancel_reason.display_message();
                let is_budget = cancel_reason.is_budget_exceeded();
                let _ = self.db.expire_pending_gates_for_run(&run.id, &note);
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
                    let _ = self.bus.publish(
                        BusEvent::new(
                            format!("thread.{}.message", thread.id),
                            EventKind::MessagePosted,
                            Some(agent.meta.id.clone()),
                            Some(thread.id.clone()),
                            Some(run.id.clone()),
                            correlation.clone(),
                            json!({ "message": m }),
                        )
                        .with_mission_id(run.mission_id.clone()),
                    );
                }
                let _ = self.bus.publish(
                    BusEvent::new(
                        format!("agent.{}.canceled", agent.meta.id),
                        EventKind::AgentRunCanceled,
                        Some(agent.meta.id.clone()),
                        Some(thread.id.clone()),
                        Some(run.id.clone()),
                        correlation,
                        json!({
                            "steps": steps_taken,
                            "reason": note,
                            "budget_exceeded": is_budget,
                        }),
                    )
                    .with_mission_id(run.mission_id.clone()),
                );
                run.status = RunStatus::Canceled;
                run.error = Some(note);
            }
            Ok(Ok(result)) => {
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
                let _ = self.bus.publish(
                    BusEvent::new(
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
                    )
                    .with_mission_id(run.mission_id.clone()),
                );
                run.status = RunStatus::Completed;
                run.steps_taken = total_steps;
                // Best-effort compounding memory: archive completed daily briefings into `raw/`.
                self.maybe_archive_daily_briefing(&run);
            }
            Ok(Err(err)) => {
                if let Some(reason) = observed_cancel {
                    let note = reason.display_message();
                    let _ = self.db.expire_pending_gates_for_run(&run.id, &note);
                    let _ = self.db.update_run(
                        &run.id,
                        RunStatus::Canceled,
                        steps_taken,
                        Some(note.clone()),
                    );
                    let _ = self.bus.publish(
                        BusEvent::new(
                            format!("agent.{}.canceled", agent.meta.id),
                            EventKind::AgentRunCanceled,
                            Some(agent.meta.id.clone()),
                            Some(thread.id.clone()),
                            Some(run.id.clone()),
                            correlation,
                            json!({
                                "steps": steps_taken,
                                "reason": note,
                                "budget_exceeded": reason.is_budget_exceeded(),
                            }),
                        )
                        .with_mission_id(run.mission_id.clone()),
                    );
                    run.status = RunStatus::Canceled;
                    run.error = Some(note);
                    return;
                }

                error!(agent_id = %agent.meta.id, run_id = %run.id, %err, "Harness session turn failed");
                let err_str = err.to_string();
                let _ = self.db.expire_pending_gates_for_run(
                    &run.id,
                    &format!("Expired: run failed ({err_str})"),
                );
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
                let _ = self.bus.publish(
                    BusEvent::new(
                        format!("agent.{}.failed", agent.meta.id),
                        EventKind::AgentRunFailed,
                        Some(agent.meta.id.clone()),
                        Some(thread.id.clone()),
                        Some(run.id.clone()),
                        correlation,
                        json!({ "error": err_str }),
                    )
                    .with_mission_id(run.mission_id.clone()),
                );
                run.status = RunStatus::Failed;
                run.error = Some(err_str);
            }
        }
    }

}