pub mod approvals;
pub mod direct_loop;
pub mod harness_loop;
#[cfg(test)]
pub mod ports;

#[cfg(test)]
mod tests;

use crate::harness::{HarnessCustomAgentConfig, HarnessMcpServer};
use crate::mcp_store::{resolve_map_with_secrets, resolve_template_with_secrets};
use crate::state::AgentRuntime;
use crate::workforce::{resolve_for_agent, EffectiveCapabilitySpec};
use anyhow::Result;
use chrono::{Duration, Local, Utc};
use jarvis_core::{
    AgentDefinition, AutonomyTier, ContextRequest, ContextZone, CorrelationContext,
    InjectionProfile, MemoryCategory, MemoryVisibility, ThreadRecord, WikiLibrarianRunResponse,
};
use serde_json::json;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tracing::{info, warn};

impl AgentRuntime {
    /// Resolves the authoritative `EffectiveCapabilitySpec` for a thread, returning
    /// `(spec, is_swarm_worker)`. Swarm worker threads are detected via SQLite
    /// (`swarm_workers.thread_id`), never by mutable thread title prefixes.
    pub(crate) fn resolve_capability_spec_for_thread(
        &self,
        agent: &AgentDefinition,
        thread: &ThreadRecord,
        mission_tier: Option<AutonomyTier>,
        working_directory: &str,
        dry_run: bool,
    ) -> (EffectiveCapabilitySpec, bool) {
        if let Ok(Some((swarm, worker))) = self.db.find_swarm_worker_by_thread_id(&thread.id) {
            let workspace_is_worktree =
                worker.workspace_mode == "worktree" || worker.worktree_path.is_some();
            let (_arch, mut spec) = crate::missions::swarm::resolve_worker_capability_spec(
                self,
                &swarm,
                &worker.roster_name,
                Some(worker.agent_id.as_str()),
                worker.archetype,
                working_directory,
                workspace_is_worktree,
            );
            if let Some(mt) = mission_tier {
                spec.autonomy_tier = spec.autonomy_tier.narrow(mt);
            }
            if dry_run {
                spec.dry_run = true;
                spec.autonomy_tier = AutonomyTier::Observe;
                spec.use_assisted_judge = false;
            }
            return (spec, true);
        }

        let guardrails = self.guardrails_config();
        let spec = resolve_for_agent(
            agent,
            Some(thread.permission_mode.as_str()),
            mission_tier,
            &thread.enabled_mcp_servers,
            &self.default_enabled_mcp_names(),
            PathBuf::from(working_directory),
            &guardrails.default_mission_budget,
            self.memory_config().proactive_wiki_recall,
            dry_run,
        );
        (spec, false)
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

    /// Builds `(static_system_instruction, dynamic_turn_context)` for a harness turn.
    ///
    /// Keeping `static_system_instruction` stable across turns preserves warm Copilot SDK
    /// sessions (`systemInstructionHash` stability), while `dynamic_turn_context` delivers
    /// per-turn Continuity injections (`OrchestratorFull` / `OrchestratorDelta` / scoped profiles),
    /// proactive wiki recall, and current local time on EVERY turn including warm sessions.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn build_harness_system_instruction_with_continuity(
        &self,
        agent: &AgentDefinition,
        thread: &ThreadRecord,
        run_id: &str,
        mission_id: Option<&str>,
        user_prompt: &str,
        working_directory: &str,
        capability_spec: &EffectiveCapabilitySpec,
        is_swarm_worker: bool,
        dry_run: bool,
    ) -> (String, Option<String>) {
        let continuity_cfg = self.continuity_config();
        let is_swarm_worker_thread = is_swarm_worker
            || matches!(
                capability_spec.origin,
                crate::workforce::spec::WorkerOrigin::EphemeralWorker
            );
        let continuity_block = if continuity_cfg.enabled {
            let last_injection = self
                .db
                .last_injection_time_for_thread(&thread.id)
                .ok()
                .flatten();

            // Swarm worker initial turns already receive a SwarmWorkerMinimal block directly in
            // their initial brief (`missions/swarm.rs`); skip duplicate injection right after.
            let skip_duplicate_swarm_injection = is_swarm_worker_thread
                && last_injection.is_some_and(|ts| (Utc::now() - ts) <= Duration::seconds(60));

            if skip_duplicate_swarm_injection {
                None
            } else {
                let warm_since = if thread
                    .harness_session_id
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|s| !s.is_empty())
                {
                    last_injection.filter(|ts| (Utc::now() - *ts) <= Duration::hours(2))
                } else {
                    None
                };

                let base_profile = if is_swarm_worker_thread {
                    InjectionProfile::SwarmWorkerMinimal
                } else {
                    capability_spec.memory_scope.injection_profile
                };

                let (profile, since_ts, budget_tokens) = match (base_profile, warm_since) {
                    (InjectionProfile::OrchestratorFull, Some(last_ts)) => (
                        InjectionProfile::OrchestratorDelta,
                        Some(last_ts),
                        continuity_cfg.delta_budget_tokens,
                    ),
                    (InjectionProfile::OrchestratorFull, None) => (
                        InjectionProfile::OrchestratorFull,
                        None,
                        continuity_cfg.full_budget_tokens,
                    ),
                    (InjectionProfile::SpecialistScoped, _) => (
                        InjectionProfile::SpecialistScoped,
                        warm_since,
                        continuity_cfg.specialist_budget_tokens,
                    ),
                    (InjectionProfile::SwarmWorkerMinimal, _) => (
                        InjectionProfile::SwarmWorkerMinimal,
                        None,
                        continuity_cfg.swarm_budget_tokens,
                    ),
                    (other, _) => (other, warm_since, continuity_cfg.full_budget_tokens),
                };

                let scope_meta = json!({
                    "thread_id": thread.id,
                    "mission_id": mission_id,
                });
                let inferred_scope = jarvis_core::infer_scope_from_context(
                    Some(working_directory),
                    &scope_meta,
                );
                let inferred_zone = jarvis_core::infer_zone_from_context(
                    Some(working_directory),
                    Some(&inferred_scope),
                    &continuity_cfg.default_zone,
                );

                let base_zones: Vec<ContextZone> = if is_swarm_worker_thread {
                    vec![ContextZone::Global, ContextZone::Enterprise]
                } else {
                    capability_spec.memory_scope.continuity_zones.clone()
                };
                let mut allowed_zones: Vec<ContextZone> = base_zones
                    .into_iter()
                    .filter(|z| match inferred_zone {
                        ContextZone::Global => true,
                        active => *z == ContextZone::Global || *z == active,
                    })
                    .collect();
                if allowed_zones.is_empty() {
                    allowed_zones.push(ContextZone::Global);
                }
                let effective_zone = if allowed_zones.contains(&inferred_zone) {
                    inferred_zone
                } else {
                    ContextZone::Global
                };

                let mut allowed_scopes: Vec<String> = if is_swarm_worker_thread {
                    let mut scopes = vec!["global".to_string(), "workspace".to_string()];
                    for s in &capability_spec.memory_scope.read_scopes {
                        if s != "*" && !scopes.contains(s) {
                            scopes.push(s.clone());
                        }
                    }
                    scopes
                } else {
                    capability_spec.memory_scope.read_scopes.clone()
                };
                if !inferred_scope.is_empty() && !allowed_scopes.contains(&inferred_scope) {
                    allowed_scopes.push(inferred_scope);
                }
                if let Some(mid) = mission_id {
                    let ms = format!("mission:{mid}");
                    if !allowed_scopes.contains(&ms) {
                        allowed_scopes.push(ms);
                    }
                }

                let allowed_categories = if is_swarm_worker_thread {
                    vec![MemoryCategory::Semantic, MemoryCategory::Procedural]
                } else {
                    capability_spec.memory_scope.continuity_categories.clone()
                };
                let allowed_visibilities = if is_swarm_worker_thread {
                    vec![MemoryVisibility::Workforce]
                } else {
                    capability_spec.memory_scope.continuity_visibilities.clone()
                };

                let ctx_req = ContextRequest {
                    agent_id: agent.meta.id.clone(),
                    thread_id: Some(thread.id.clone()),
                    run_id: Some(run_id.to_string()),
                    mission_id: mission_id.map(str::to_string),
                    user_prompt: user_prompt.to_string(),
                    working_directory: Some(working_directory.to_string()),
                    zone: effective_zone,
                    allowed_zones,
                    allowed_scopes,
                    allowed_categories,
                    allowed_visibilities,
                    profile,
                    budget_tokens: Some(budget_tokens),
                    since_ts,
                    dry_run,
                };

                match self.continuity.prepare_injection(&ctx_req).await {
                    Ok(rendered) if !rendered.prompt_block.trim().is_empty() => {
                        Some(rendered.prompt_block.trim().to_string())
                    }
                    Ok(_) => None,
                    Err(err) => {
                        warn!(
                            agent_id = %agent.meta.id,
                            thread_id = %thread.id,
                            %err,
                            "Continuity prepare_injection failed; continuing without continuity block"
                        );
                        None
                    }
                }
            }
        } else {
            None
        };

        let system_instruction = self.compose_harness_system_instruction(
            agent,
            thread,
            dry_run,
            !continuity_cfg.enabled,
        );

        let proactive_recall = if self.memory_config().proactive_wiki_recall && !dry_run {
            let block = self.kb.proactive_recall_block(user_prompt, 3, 4500);
            let trimmed = block.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        } else {
            None
        };

        let mut turn_parts: Vec<String> = Vec::new();
        let continuity_has_time = continuity_block
            .as_deref()
            .is_some_and(|b| b.contains("Local time:"));
        if !continuity_has_time {
            turn_parts.push(format!(
                "## Turn Context\n- Local time: `{}`",
                Local::now().format("%Y-%m-%d %H:%M:%S %:z")
            ));
        }
        if let Some(block) = continuity_block {
            turn_parts.push(block);
        }
        if let Some(recall) = proactive_recall {
            turn_parts.push(recall);
        }

        let turn_context = if turn_parts.is_empty() {
            None
        } else {
            Some(turn_parts.join("\n\n"))
        };

        (system_instruction, turn_context)
    }

    fn compose_harness_system_instruction(
        &self,
        agent: &AgentDefinition,
        thread: &ThreadRecord,
        dry_run: bool,
        include_legacy_memories: bool,
    ) -> String {
        let memory_block = if include_legacy_memories {
            let memories = self.db.list_memories(&agent.meta.id).unwrap_or_default();
            if memories.is_empty() {
                String::new()
            } else {
                let lines: Vec<String> = memories
                    .into_iter()
                    .map(|(k, v)| format!("- {k}: {v}"))
                    .collect();
                format!("\n\n## Persistent Memory\n{}", lines.join("\n"))
            }
        } else {
            String::new()
        };

        // Layer 3 Specialist Playbook injection (capped at 2,000 chars)
        let playbook_block = if agent.meta.id != "jarvis" {
            self.kb
                .read_playbook(&agent.meta.id)
                .ok()
                .flatten()
                .map(|p| {
                    let trimmed = truncate_preview(p.content.trim(), 2_000);
                    format!("\n\n## Specialist Playbook (`{}`)\n{trimmed}", p.path)
                })
                .unwrap_or_default()
        } else {
            String::new()
        };

        let kb_block = self.kb.prompt_context();

        let control_plane_block = format!(
            "\n\n## Session Context\n\
             - Thread: `{}` (`{}`) | Mode: `{}` / `{}`\n\
             - Native `jarvis_*` control-plane tools are available (via tool search if deferred).",
            thread.id,
            thread.title,
            thread.agent_mode,
            thread.permission_mode,
        );

        let tasks_block = if agent.meta.id == "jarvis" {
            "\n\n## Native Tasks & Reminders\n\
             - Whenever the user shares pending work, to-dos, deadlines, or asks to track, query, update, snooze, or complete tasks/reminders, use `jarvis_create_tasks`, `jarvis_list_tasks`, `jarvis_update_task`, and `jarvis_delete_task` directly.\n\
             - Do NOT create separate `AGENT.md` automations for normal personal tasks or reminders.\n\
             - Use RFC-3339 timestamps with the current local timezone offset (from Local time in Turn Context) for `due_at`/`remind_at`, or `YYYY-MM-DD` for date-only deadlines."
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
            playbook_block,
            control_plane_block,
            tasks_block,
            delegation_block,
            linked_swarms_block,
            kb_block,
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
                skills: agent.meta.skills,
                mcp_servers,
                model,
                infer: true,
            });
        }
        out
    }

    pub(crate) async fn build_thread_mcp_servers(
        &self,
        thread: &ThreadRecord,
    ) -> HashMap<String, HarnessMcpServer> {
        self.build_mcp_servers_for_names(&thread.enabled_mcp_servers)
            .await
    }

    pub(crate) async fn build_mcp_servers_for_names(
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

pub(crate) fn normalize_assistant_text_for_dedupe(s: &str) -> String {
    s.replace("\r\n", "\n").trim().to_string()
}

pub(crate) fn truncate_preview(raw: &str, max_chars: usize) -> String {
    if raw.chars().count() <= max_chars {
        return raw.to_string();
    }
    let truncated: String = raw.chars().take(max_chars).collect();
    format!("{truncated}…")
}

pub(crate) fn derive_memory_slug(question: &str) -> String {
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

pub(crate) fn dedupe_repeated_reasoning(raw: &str) -> String {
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

pub(crate) fn strip_committed_reasoning_sections(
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

pub(crate) fn record_committed_reasoning_sections(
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

pub(crate) fn merge_reasoning_text(buffered: &str, explicit: Option<&str>) -> Option<String> {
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

#[cfg(test)]
pub use jarvis_core::{parse_leading_agent_mention, parse_swarm_slash_command};
