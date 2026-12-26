use anyhow::{anyhow, Result};
use chrono::{DateTime, Utc};
use jarvis_core::agent::load_agents_from_dir;
use jarvis_core::{
    AgentDefinition, AgentSummary, AutomationRecord, AutomationRunSummary, RunRecord, RunStatus,
};
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, RwLock};

/// Narrow Layer 1 port for runtime agent summary statistics.
/// Implemented for Layer 0 `Database` in Layer 3 (`state.rs`) so `workforce/` stays
/// decoupled from SQLite and directly unit-testable with in-memory mocks.
pub trait WorkforceStatsPort: Send + Sync {
    fn latest_run_at_by_agent(&self) -> Result<HashMap<String, DateTime<Utc>>>;
    fn count_active_missions_by_agent(&self) -> Result<HashMap<String, usize>>;
}

impl<T: WorkforceStatsPort + ?Sized> WorkforceStatsPort for Arc<T> {
    fn latest_run_at_by_agent(&self) -> Result<HashMap<String, DateTime<Utc>>> {
        (**self).latest_run_at_by_agent()
    }

    fn count_active_missions_by_agent(&self) -> Result<HashMap<String, usize>> {
        (**self).count_active_missions_by_agent()
    }
}

pub fn reload_agents_map(
    agents_dir: &Path,
    agents_lock: &RwLock<HashMap<String, AgentDefinition>>,
) -> Result<usize> {
    let loaded = load_agents_from_dir(agents_dir)?;
    let count = loaded.len();
    let mut map = HashMap::new();
    for a in loaded {
        map.insert(a.meta.id.clone(), a);
    }
    let mut guard = agents_lock.write().expect("agents rwlock poisoned");
    *guard = map;
    Ok(count)
}

pub fn list_agent_summaries(
    agents_lock: &RwLock<HashMap<String, AgentDefinition>>,
    default_provider: &str,
    stats: &(impl WorkforceStatsPort + ?Sized),
) -> Vec<AgentSummary> {
    let latest_runs = stats.latest_run_at_by_agent().unwrap_or_default();
    let active_missions = stats.count_active_missions_by_agent().unwrap_or_default();

    let guard = agents_lock.read().expect("agents rwlock poisoned");
    let mut out: Vec<AgentSummary> = guard
        .values()
        .map(|a| {
            let is_one_time = a.is_one_time();
            let resolved_tier = a.resolved_autonomy_tier();
            AgentSummary {
                id: a.meta.id.clone(),
                name: a.meta.name.clone(),
                version: a.meta.version.clone(),
                description: a.meta.description.clone(),
                enabled: a.meta.enabled,
                provider: a
                    .meta
                    .provider
                    .clone()
                    .unwrap_or_else(|| default_provider.to_string()),
                triggers: a.meta.triggers.clone(),
                tools: a.meta.tools.clone(),
                mcp_servers: a.meta.mcp_servers.clone(),
                archived: a.meta.archived,
                archived_at: a.meta.archived_at.clone(),
                is_one_time,
                archetype: a.meta.archetype,
                autonomy_tier: Some(resolved_tier),
                default_budget: a.meta.default_budget.clone(),
                memory_scope: a.meta.memory_scope.clone(),
                tags: a.meta.tags.clone(),
                draft: a.meta.draft,
                last_dry_run_at: a.meta.last_dry_run_at.clone(),
                last_dry_run_passed: a.meta.last_dry_run_passed,
                last_run_at: latest_runs.get(&a.meta.id).copied(),
                active_mission_count: active_missions.get(&a.meta.id).copied().unwrap_or(0),
            }
        })
        .collect();
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

pub fn archive_automation_on_disk(
    agents_dir: &Path,
    agent_id: &str,
    archived: bool,
) -> Result<AgentDefinition> {
    if agent_id == "jarvis" {
        return Err(anyhow!("`jarvis` cannot be archived"));
    }
    let path = agents_dir.join(agent_id).join("AGENT.md");
    let mut def = AgentDefinition::from_markdown_file(&path)?;
    if archived {
        def.meta.archived = true;
        def.meta.enabled = false;
        def.meta.archived_at = Some(Utc::now().to_rfc3339());
    } else {
        def.meta.archived = false;
        def.meta.enabled = true;
        def.meta.archived_at = None;
    }
    let markdown = def.to_markdown_string()?;
    fs::write(&path, markdown)?;
    Ok(def)
}

pub fn build_automation_record(
    agent: &AgentDefinition,
    all_runs: &[RunRecord],
    next_run_at: Option<DateTime<Utc>>,
    active_mission_count: usize,
) -> AutomationRecord {
    let mut agent_runs: Vec<&RunRecord> = all_runs
        .iter()
        .filter(|r| r.agent_id == agent.meta.id)
        .collect();
    agent_runs.sort_by(|a, b| b.started_at.cmp(&a.started_at));

    let total_runs = agent_runs.len();
    let failed_runs = agent_runs
        .iter()
        .filter(|r| matches!(r.status, RunStatus::Failed))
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

    let to_summary = |r: &RunRecord| AutomationRunSummary {
        id: r.id.clone(),
        thread_id: r.thread_id.clone(),
        trigger_source: r.trigger_source.clone(),
        status: r.status.clone(),
        steps_taken: r.steps_taken,
        error: r.error.clone(),
        started_at: r.started_at,
        finished_at: r.finished_at,
        duration_ms: r.duration_ms,
    };

    let last_run_at = agent_runs.first().map(|r| r.started_at);
    let last_run = agent_runs.first().map(|r| to_summary(r));
    let recent_runs: Vec<AutomationRunSummary> =
        agent_runs.into_iter().take(8).map(to_summary).collect();

    let is_one_time = agent.is_one_time();
    let resolved_tier = agent.resolved_autonomy_tier();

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
        is_one_time,
        archetype: agent.meta.archetype,
        autonomy_tier: Some(resolved_tier),
        default_budget: agent.meta.default_budget.clone(),
        memory_scope: agent.meta.memory_scope.clone(),
        tags: agent.meta.tags.clone(),
        draft: agent.meta.draft,
        last_dry_run_at: agent.meta.last_dry_run_at.clone(),
        last_dry_run_passed: agent.meta.last_dry_run_passed,
        last_run_at,
        active_mission_count,
    }
}
