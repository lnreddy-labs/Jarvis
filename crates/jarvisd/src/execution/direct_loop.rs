use crate::db::{
    derive_thread_title_from_prompt, is_generic_thread_title, sanitize_llm_thread_title,
    CreateThreadOptions,
};
use crate::harness::HarnessAttachment;
use crate::providers::ChatMessage;
use crate::state::{ActiveRunCancel, AgentRuntime, CancelReason};
use anyhow::{anyhow, Result};
use chrono::{DateTime, Local, Utc};
use jarvis_core::{
    parse_leading_agent_mention, parse_swarm_slash_command, AgentDefinition, BusEvent,
    CorrelationContext, CreateSwarmRequest, EventKind, InboxEventRequest, InboxEventResponse,
    MessageRecord, RunAuditBundle, RunRecord, RunStatus, ThreadRecord,
};
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::sync::watch;
use tracing::warn;

impl AgentRuntime {
    pub fn cancel_run(&self, run_id: &str, reason: Option<String>) -> Vec<String> {
        let note = reason
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "Stopped by user.".to_string());

        let (signaled, session_to_cancel) = if let Ok(guard) = self.active_cancels.read() {
            if let Some(entry) = guard.get(run_id) {
                let _ = entry
                    .cancel_tx
                    .send(Some(CancelReason::UserCanceled(note.clone())));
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
            crate::attachment_store::delete_thread_attachments(&self.cfg.daemon.db_path, thread_id);
            if let Some(ref sid) = thread.harness_session_id {
                if let Err(err) = self.harness.delete_session(sid).await {
                    warn!(session_id = %sid, %err, "Failed to delete harness session for deleted thread");
                }
            }
        }
        Ok(deleted)
    }

    pub(crate) fn clear_pending_for_run(&self, run_id: &str) {
        if let Ok(mut guard) = self.pending_harness_approvals.write() {
            guard.retain(|_, v| v.run_id != run_id);
        }
        if let Ok(mut guard) = self.pending_harness_clarifications.write() {
            guard.retain(|_, v| v.run_id != run_id);
        }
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
            crate::attachment_store::normalize_and_persist_incoming_attachments(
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
            crate::attachment_store::normalize_and_persist_incoming_attachments(
                &self.cfg.daemon.db_path,
                thread_id,
                &attachments,
            );

        // Auto-title new/generic threads from the user's first message (instant + async LLM polish)
        type PendingTitlePolish = (
            Arc<dyn crate::providers::ModelProvider>,
            Option<String>,
            String,
            String,
        );
        let mut pending_title_polish: Option<PendingTitlePolish> = None;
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

                // Queue background LLM smart title polish (spawned once run.id exists so
                // usage_records FK + global usage summary accurately account for utility spend)
                if content.trim().chars().count() >= 18 {
                    if let Some((provider, model_override)) = self.providers.resolve_fast_utility() {
                        let snippet: String = content.trim().chars().take(600).collect();
                        pending_title_polish =
                            Some((provider, model_override, instant_title, snippet));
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

        let title_agent_id = agent.meta.id.clone();
        let title_corr = correlation.clone();

        // Handle `/swarm <goal>`: create Mission-backed Swarm linked to this thread & launch tracked coordinator Plan run
        let run = if let Some(goal) = swarm_goal {
            let detail = crate::missions::swarm::create_swarm_with_source(
                self,
                CreateSwarmRequest {
                    title: None,
                    goal,
                    working_directory: thread.working_directory.clone(),
                    coordinator_thread_id: Some(thread.id.clone()),
                    workers: Vec::new(),
                    auto_start_coordinator: false,
                },
                jarvis_core::MissionSource::Chat,
            )
            .await?;
            let coord_prompt = crate::missions::swarm::build_coordinator_prompt(self, &detail.swarm);
            if let Some(ref mission_id) = detail.swarm.mission_id {
                crate::missions::lifecycle::launch_swarm_coordinator_turn(
                    self,
                    mission_id,
                    &detail.swarm.id,
                    agent,
                    thread,
                    coord_prompt,
                    harness_attachments,
                    dry_run,
                    "swarm_command".to_string(),
                    correlation,
                    false,
                )?
            } else {
                self.spawn_run(
                    agent,
                    thread,
                    coord_prompt,
                    harness_attachments,
                    dry_run,
                    "swarm_command".to_string(),
                    correlation,
                )?
            }
        } else {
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
            )?
        };

        if let Some((provider, model_override, expected_title, snippet)) = pending_title_polish {
            let rt = Arc::clone(self);
            let tid = thread_id.to_string();
            let rid = run.id.clone();
            tokio::spawn(async move {
                rt.run_thread_title_polish(
                    provider,
                    model_override,
                    tid,
                    rid,
                    title_agent_id,
                    expected_title,
                    snippet,
                    title_corr,
                )
                .await;
            });
        }

        Ok(run)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn run_thread_title_polish(
        &self,
        provider: Arc<dyn crate::providers::ModelProvider>,
        model_override: Option<String>,
        tid: String,
        run_id: String,
        aid: String,
        expected_title: String,
        snippet: String,
        corr: CorrelationContext,
    ) {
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
        let started = std::time::Instant::now();
        if let Ok(resp) = provider
            .complete(model_override.as_deref(), &messages, &[])
            .await
        {
            let duration_ms = started.elapsed().as_millis() as u64;
            let input_chars: usize = messages.iter().map(|m| m.content.chars().count()).sum();
            let output_chars: usize = resp
                .content
                .as_deref()
                .map(|s| s.chars().count())
                .unwrap_or(0);
            let input_tokens = input_chars.div_ceil(4).max(1) as u64;
            let output_tokens = if output_chars == 0 {
                0
            } else {
                output_chars.div_ceil(4).max(1) as u64
            };
            let raw_model = if !resp.model.trim().is_empty() {
                resp.model.trim()
            } else {
                model_override.as_deref().unwrap_or("unknown")
            };
            let model_label = if resp.provider_name.trim().is_empty() {
                raw_model.to_string()
            } else {
                format!("{}:{raw_model}", resp.provider_name.trim())
            };
            let usage_input = crate::db::UsageRecordInput {
                thread_id: tid.clone(),
                run_id: run_id.clone(),
                agent_id: "jarvis".to_string(),
                subagent_id: None,
                model: model_label,
                is_byok: true,
                interaction_type: Some("thread_title".to_string()),
                initiator: Some("background_utility".to_string()),
                input_tokens,
                output_tokens,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                reasoning_tokens: 0,
                premium_cost: None,
                nano_aiu: None,
                ai_credits_status: None,
                duration_ms: Some(duration_ms),
                api_call_id: Some(uuid::Uuid::new_v4().to_string()),
            };
            if let Err(err) = self.db.insert_usage_record(&usage_input) {
                warn!(
                    thread_id = %tid,
                    run_id = %run_id,
                    %err,
                    "Failed to record background thread title utility LLM usage"
                );
            }

            if let Some(refined) = resp
                .content
                .as_deref()
                .and_then(sanitize_llm_thread_title)
            {
                // Respect manual user renames that happened in the meantime
                let unchanged = self
                    .db
                    .get_thread(&tid)
                    .ok()
                    .flatten()
                    .map(|t| t.title == expected_title)
                    .unwrap_or(false);
                if unchanged && refined != expected_title {
                    let _ = self.db.update_thread_title_preserve_time(&tid, &refined);
                    self.bus.publish_ephemeral(BusEvent::new(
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
    pub(crate) fn spawn_run(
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

        let (cancel_tx, cancel_rx) = watch::channel::<Option<CancelReason>>(None);
        if let Ok(mut guard) = self.active_cancels.write() {
            guard.insert(
                run.id.clone(),
                ActiveRunCancel {
                    thread_id: thread.id.clone(),
                    mission_id: run.mission_id.clone(),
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
                deduplicated: false,
                mission_id: decided.mission_id,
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
                deduplicated: false,
                mission_id: updated.mission_id,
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
                        deduplicated: false,
                        mission_id: run.mission_id,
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
            deduplicated: false,
            mission_id: run.mission_id,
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
        let mut thread = self.db.get_thread(&run.thread_id)?;
        let mut messages = self.db.list_messages(&run.thread_id, 500)?;
        let mut approvals = self.db.list_approvals_for_run(run_id)?;
        let mut clarifications = self.db.list_clarifications_for_run(run_id)?;
        let mut events = self.db.list_events_for_run(run_id, 500)?;
        let mut subagents = self.db.list_subagent_runs_for_run(run_id)?;

        if self.redact_secrets_enabled() {
            if let Some(ref err) = run.error {
                run.error = Some(crate::redact::redact_str(err));
            }
            if let Some(ref mut t) = thread {
                t.title = crate::redact::redact_str(&t.title);
                if let Some(ref wd) = t.working_directory {
                    t.working_directory = Some(crate::redact::redact_str(wd));
                }
                if let Some(ref sid) = t.harness_session_id {
                    t.harness_session_id = Some(crate::redact::redact_str(sid));
                }
            }
            for m in &mut messages {
                m.content = crate::redact::redact_str(&m.content);
                if let Some(ref reasoning) = m.reasoning_text {
                    m.reasoning_text = Some(crate::redact::redact_str(reasoning));
                }
                if let Some(ref args) = m.tool_args {
                    m.tool_args = Some(crate::redact::redact_json(args));
                }
                for att in &mut m.attachments {
                    att.name = crate::redact::redact_str(&att.name);
                    if let Some(ref p) = att.path {
                        att.path = Some(crate::redact::redact_str(p));
                    }
                    if let Some(ref u) = att.url {
                        att.url = Some(crate::redact::redact_str(u));
                    }
                    if let Some(ref preview) = att.preview_text {
                        att.preview_text = Some(crate::redact::redact_str(preview));
                    }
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
                s.name = crate::redact::redact_str(&s.name);
                s.display_name = crate::redact::redact_str(&s.display_name);
                if let Some(ref desc) = s.description {
                    s.description = Some(crate::redact::redact_str(desc));
                }
                if let Some(ref p) = s.prompt {
                    s.prompt = Some(crate::redact::redact_str(p));
                }
                if let Some(ref out) = s.output_text {
                    s.output_text = Some(crate::redact::redact_str(out));
                }
                if let Some(ref reasoning) = s.reasoning_text {
                    s.reasoning_text = Some(crate::redact::redact_str(reasoning));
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::EventBus;
    use crate::db::Database;
    use crate::harness::{AgentHarness, HarnessEvent, HarnessTurnRequest, HarnessTurnResult};
    use crate::mcp_store::McpStore;
    use crate::wiki::KnowledgeBase;
    use async_trait::async_trait;
    use jarvis_core::{HarnessCapabilities, HarnessToolSummary, JarvisConfig, SubagentRunRecord};
    use std::sync::Arc;
    use tokio::sync::mpsc;

    struct DummyHarness;

    #[async_trait]
    impl AgentHarness for DummyHarness {
        fn name(&self) -> &str {
            "copilot"
        }
        fn capabilities(&self) -> HarnessCapabilities {
            HarnessCapabilities {
                filesystem: false,
                shell: false,
                mcp: false,
                subagents: false,
                streaming: false,
                approvals: false,
                clarifications: false,
                infinite_sessions: false,
            }
        }
        async fn list_builtin_tools(&self) -> Result<Vec<HarnessToolSummary>> {
            Ok(Vec::new())
        }
        async fn send_turn(
            &self,
            req: HarnessTurnRequest,
            _tx: mpsc::UnboundedSender<HarnessEvent>,
        ) -> Result<HarnessTurnResult> {
            Ok(HarnessTurnResult {
                session_id: req.session_id,
                content: "ok".to_string(),
                reasoning_text: None,
                already_committed: false,
                tool_executions: Vec::new(),
            })
        }
        async fn respond_permission(
            &self,
            _: &str,
            _: bool,
            _: &str,
            _: Option<String>,
        ) -> Result<()> {
            Ok(())
        }
        async fn configure_session(
            &self,
            _: &str,
            _: Option<&str>,
            _: Option<&str>,
        ) -> Result<()> {
            Ok(())
        }
        async fn respond_user_input(
            &self,
            _: &str,
            _: String,
            _: bool,
            _: bool,
        ) -> Result<()> {
            Ok(())
        }
        async fn respond_tool_invocation(
            &self,
            _: &str,
            _: bool,
            _: String,
            _: Option<String>,
        ) -> Result<()> {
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
    fn build_run_audit_bundle_redacts_reasoning_text_and_thread_fields() {
        let dir =
            std::env::temp_dir().join(format!("jarvis-audit-redact-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();

        let mut cfg = JarvisConfig::default();
        cfg.daemon.db_path = dir.join("jarvis.db").to_string_lossy().to_string();
        cfg.daemon.agents_dir = dir.join("agents").to_string_lossy().to_string();
        cfg.daemon.mcp_config_path = dir.join("mcp.json").to_string_lossy().to_string();
        cfg.daemon.knowledge_dir = dir.join("knowledge").to_string_lossy().to_string();
        cfg.security.redact_secrets_in_logs = true;

        let jarvis_dir = dir.join("agents").join("jarvis");
        std::fs::create_dir_all(&jarvis_dir).unwrap();
        std::fs::write(
            jarvis_dir.join("AGENT.md"),
            "---\nid: jarvis\nname: Jarvis\nversion: 1.0.0\ndescription: Primary assistant\nenabled: true\ntriggers:\n  - type: manual\n---\n\n# Jarvis\n",
        )
        .unwrap();

        let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
        let bus = Arc::new(EventBus::new(db.clone(), 3));
        let mcp_store = Arc::new(McpStore::load_or_migrate(dir.join("mcp.json"), &[]).unwrap());
        let kb = Arc::new(KnowledgeBase::open(dir.join("knowledge")).unwrap());
        let agents = jarvis_core::agent::load_agents_from_dir(&dir.join("agents")).unwrap();
        let harness: Arc<dyn AgentHarness> = Arc::new(DummyHarness);
        let rt = Arc::new(AgentRuntime::new(
            cfg,
            db.clone(),
            bus,
            harness,
            mcp_store,
            kb,
            agents,
        ));

        let raw_msg_secret = "ghp_ReasoningLeakSecret1234567890";
        let raw_sub_secret = "glpat-SubagentReasoningSecret987654";
        let raw_title_secret = "xapp-1-ThreadTitleSecret999999";

        let thread = db
            .create_thread("jarvis", &format!("Debug key {raw_title_secret}"))
            .unwrap();
        let run = db
            .create_run("jarvis", &thread.id, "corr-audit-1", "manual")
            .unwrap();

        db.append_message_full(
            &thread.id,
            "assistant",
            "Completed analysis.",
            Some(format!("Thinking with token {raw_msg_secret}")),
            None,
            None,
            Vec::new(),
        )
        .unwrap();

        db.upsert_subagent_run(&SubagentRunRecord {
            id: "sub-rec-1".to_string(),
            subagent_id: "sub-1".to_string(),
            run_id: run.id.clone(),
            thread_id: thread.id.clone(),
            parent_subagent_id: None,
            tool_call_id: None,
            name: "analyst".to_string(),
            display_name: "Analyst".to_string(),
            agent_type: None,
            execution_mode: None,
            model: None,
            description: Some("Inspect headers".to_string()),
            prompt: Some("Analyze".to_string()),
            status: "completed".to_string(),
            tool_calls: Vec::new(),
            output_text: Some("All clear.".to_string()),
            reasoning_text: Some(format!("Subagent thought saw {raw_sub_secret}")),
            error: None,
            total_tool_calls: 0,
            total_tokens: None,
            usage: None,
            duration_ms: None,
            started_at: Utc::now(),
            finished_at: Some(Utc::now()),
        })
        .unwrap();

        let bundle = rt
            .build_run_audit_bundle(&run.id)
            .unwrap()
            .expect("audit bundle present");
        let serialized = serde_json::to_string(&bundle).unwrap();

        assert!(
            !serialized.contains(raw_msg_secret),
            "message reasoning_text secret leaked into audit bundle"
        );
        assert!(
            !serialized.contains(raw_sub_secret),
            "subagent reasoning_text secret leaked into audit bundle"
        );
        assert!(
            !serialized.contains(raw_title_secret),
            "thread title secret leaked into audit bundle"
        );

        assert_eq!(
            bundle.thread.as_ref().map(|t| t.title.as_str()),
            Some("Debug key [REDACTED]")
        );
        assert_eq!(
            bundle.messages[0].reasoning_text.as_deref(),
            Some("Thinking with token [REDACTED]")
        );
        assert_eq!(
            bundle.subagents[0].reasoning_text.as_deref(),
            Some("Subagent thought saw [REDACTED]")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}