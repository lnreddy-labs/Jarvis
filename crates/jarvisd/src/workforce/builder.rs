use anyhow::{anyhow, Result};
use chrono::Utc;
use jarvis_core::config::McpServerConfig;
use jarvis_core::{
    builtin_archetype, ActivateSpecialistRequest, AgentDefinition, AgentFrontmatter, ArchetypeId,
    DraftSpecialistRequest, SpecialistBudgetDefaults, TriggerSpec,
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SprawlCheckOutcome {
    Clean,
    ReminderSprawlWarning {
        message: String,
    },
    DuplicateCandidate {
        existing_id: String,
        archived: bool,
        similarity: f32,
        recommendation: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DraftSpecialistResult {
    pub action: String, // "drafted" | "updated_draft"
    pub specialist_id: String,
    pub agent: AgentDefinition,
    pub warnings: Vec<String>,
    pub missing_or_disabled_mcps: Vec<String>,
}

/// Canonicalizes a specialist slug into lowercase kebab-case and strips date/timestamp/version
/// sprawl suffixes (`-20261222`, `-2026-12-22`, `-123456`, `-v2`).
pub fn canonicalize_specialist_id(raw: &str) -> String {
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
    }
    let slug = slug.trim_matches('-').to_string();
    let mut parts: Vec<&str> = slug.split('-').filter(|p| !p.is_empty()).collect();

    // Iteratively strip trailing date/timestamp/version segments
    loop {
        let len = parts.len();
        if len >= 4
            && is_digits(parts[len - 3], 4)
            && is_digits(parts[len - 2], 2)
            && is_digits(parts[len - 1], 2)
        {
            // trailing -YYYY-MM-DD
            parts.truncate(len - 3);
            continue;
        }
        if len >= 2 {
            let last = parts[len - 1];
            let is_yyyymmdd = last.len() == 8
                && last.chars().all(|c| c.is_ascii_digit())
                && (last.starts_with("20") || last.starts_with("19"));
            let is_long_digits = last.len() >= 4 && last.chars().all(|c| c.is_ascii_digit());
            let is_version_suffix = last.len() >= 2
                && last.starts_with('v')
                && last[1..].chars().all(|c| c.is_ascii_digit());
            if is_yyyymmdd || is_long_digits || is_version_suffix {
                parts.pop();
                continue;
            }
        }
        break;
    }

    parts.join("-")
}

fn is_digits(s: &str, expected_len: usize) -> bool {
    s.len() == expected_len && s.chars().all(|c| c.is_ascii_digit())
}

fn token_set(s: &str) -> HashSet<String> {
    canonicalize_specialist_id(s)
        .split('-')
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect()
}

fn jaccard_similarity(a: &HashSet<String>, b: &HashSet<String>) -> f32 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let inter = a.intersection(b).count() as f32;
    let union = a.union(b).count() as f32;
    if union == 0.0 {
        0.0
    } else {
        inter / union
    }
}

/// Anti-sprawl check before writing a new `AGENT.md` directory:
/// 1. Blocks one-off personal reminder sprawl unless `allow_one_time_specialist == true`.
/// 2. Detects canonical slug collisions (e.g. `brush-teeth-reminder-20261222` -> `brush-teeth-reminder`)
///    and high-overlap near-duplicates across both active AND archived specialists.
pub fn check_anti_sprawl(
    req: &DraftSpecialistRequest,
    existing: &[AgentDefinition],
) -> SprawlCheckOutcome {
    let raw_id = req.id.as_deref().unwrap_or(&req.name);
    let canonical = canonicalize_specialist_id(raw_id);

    // 1. One-time reminder anti-sprawl guardrail
    let has_once = req
        .triggers
        .iter()
        .any(|t| matches!(t, TriggerSpec::Once { .. }));
    let has_recurring = req.triggers.iter().any(TriggerSpec::is_recurring);
    let text_lower = format!("{} {} {}", req.name, req.description, req.instructions).to_ascii_lowercase();
    let looks_like_reminder = text_lower.contains("remind")
        || text_lower.contains("reminder")
        || text_lower.contains("alarm")
        || text_lower.contains("to-do")
        || text_lower.contains("todo");

    if has_once && !has_recurring && looks_like_reminder && !req.allow_one_time_specialist {
        return SprawlCheckOutcome::ReminderSprawlWarning {
            message: "One-time reminders belong in native Tasks (`jarvis_create_tasks`), not throwaway AGENT.md specialists. Pass `allow_one_time_specialist: true` only for a genuine one-off scheduled specialist job.".to_string(),
        };
    }

    if req.overwrite_existing {
        return SprawlCheckOutcome::Clean;
    }

    // 2. Canonical slug collision & Jaccard overlap across active + archived specialists
    let req_tokens = token_set(&format!("{} {}", canonical, req.name));
    for agent in existing {
        if agent.meta.id == "jarvis" {
            continue;
        }
        let existing_canon = canonicalize_specialist_id(&agent.meta.id);
        if !canonical.is_empty() && existing_canon == canonical {
            return SprawlCheckOutcome::DuplicateCandidate {
                existing_id: agent.meta.id.clone(),
                archived: agent.meta.archived,
                similarity: 1.0,
                recommendation: format!(
                    "Specialist `{}` already exists (archived: {}). Update or unarchive it in place instead of creating a duplicate.",
                    agent.meta.id, agent.meta.archived
                ),
            };
        }
        let ex_tokens = token_set(&format!("{} {}", agent.meta.id, agent.meta.name));
        let sim = jaccard_similarity(&req_tokens, &ex_tokens);
        if sim >= 0.75 {
            return SprawlCheckOutcome::DuplicateCandidate {
                existing_id: agent.meta.id.clone(),
                archived: agent.meta.archived,
                similarity: sim,
                recommendation: format!(
                    "Near-duplicate specialist `{}` detected (similarity {:.0}%). Consider updating it in place with `overwrite_existing: true`.",
                    agent.meta.id,
                    sim * 100.0
                ),
            };
        }
    }

    SprawlCheckOutcome::Clean
}

/// Step 2 of Jarvis's guided Create & Dry-Run lifecycle:
/// Validates slug/anti-sprawl/MCPs, applies archetype default `AutonomyTier`
/// (`researcher`/`sentinel` -> `Observe`; `engineer`/`analyst`/`custom` -> `Recommend`),
/// and writes `agents/<id>/AGENT.md` with `draft: true, enabled: false`.
pub fn draft_specialist(
    agents_dir: &Path,
    req: &DraftSpecialistRequest,
    existing: &[AgentDefinition],
    available_mcps: &[McpServerConfig],
) -> Result<DraftSpecialistResult> {
    let name = req.name.trim();
    if name.is_empty() {
        return Err(anyhow!("specialist `name` cannot be empty"));
    }
    if req.instructions.trim().is_empty() {
        return Err(anyhow!("specialist `instructions` cannot be empty"));
    }

    let raw_id = req
        .id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(name);
    let specialist_id = canonicalize_specialist_id(raw_id);
    if specialist_id.is_empty() {
        return Err(anyhow!(
            "could not derive a valid specialist id from `{raw_id}`"
        ));
    }
    if specialist_id == "jarvis" {
        return Err(anyhow!("`jarvis` is reserved for the primary orchestrator"));
    }

    match check_anti_sprawl(req, existing) {
        SprawlCheckOutcome::Clean => {}
        SprawlCheckOutcome::ReminderSprawlWarning { message } => {
            return Err(anyhow!("sprawl_guardrail: {message}"));
        }
        SprawlCheckOutcome::DuplicateCandidate {
            existing_id,
            recommendation,
            ..
        } => {
            return Err(anyhow!(
                "duplicate_specialist `{existing_id}`: {recommendation}"
            ));
        }
    }

    let archetype = req.archetype.unwrap_or(ArchetypeId::Custom);
    let template = builtin_archetype(archetype);
    let existing_def = existing.iter().find(|a| a.meta.id == specialist_id);
    let is_update = existing_def.is_some();

    let autonomy_tier = req
        .autonomy_tier
        .unwrap_or_else(|| archetype.default_autonomy_tier());

    let permissions = req
        .permissions
        .clone()
        .unwrap_or_else(|| template.default_permissions.clone());

    let default_budget = req.default_budget.clone().or_else(|| {
        Some(SpecialistBudgetDefaults {
            profile: Some(archetype.default_budget_profile().to_string()),
            ..Default::default()
        })
    });

    let triggers = if req.triggers.is_empty() {
        vec![TriggerSpec::Manual]
    } else {
        req.triggers.clone()
    };

    // Check requested MCP servers without ever auto-enabling disabled MCPs
    let mut warnings = Vec::new();
    let mut missing_or_disabled_mcps = Vec::new();
    for mcp_name in &req.mcp_servers {
        match available_mcps.iter().find(|s| s.name == *mcp_name) {
            None => {
                missing_or_disabled_mcps.push(mcp_name.clone());
                warnings.push(format!(
                    "Requested MCP server `{mcp_name}` is not configured in mcp.json."
                ));
            }
            Some(srv) if !srv.enabled => {
                missing_or_disabled_mcps.push(mcp_name.clone());
                warnings.push(format!(
                    "Requested MCP server `{mcp_name}` is currently disabled and will NOT be auto-enabled."
                ));
            }
            Some(_) => {}
        }
    }

    let dir = agents_dir.join(&specialist_id);
    let path = dir.join("AGENT.md");

    let def = AgentDefinition {
        meta: AgentFrontmatter {
            id: specialist_id.clone(),
            name: name.to_string(),
            version: existing_def
                .map(|a| a.meta.version.clone())
                .unwrap_or_else(|| "1.0.0".to_string()),
            description: req.description.trim().to_string(),
            // Draft specialists are disabled until verified via dry-run and explicitly activated
            enabled: false,
            provider: existing_def.and_then(|a| a.meta.provider.clone()),
            model: req.model.clone(),
            working_directory: req.working_directory.clone(),
            permission_mode: None,
            agent_mode: Some("autopilot".to_string()),
            fresh_thread_per_run: Some(true),
            max_steps: 10,
            triggers,
            mcp_servers: req.mcp_servers.clone(),
            tools: if req.tools.is_empty() {
                template.recommended_tools.clone()
            } else {
                req.tools.clone()
            },
            skills: existing_def
                .map(|a| a.meta.skills.clone())
                .unwrap_or_default(),
            disabled_skills: existing_def
                .map(|a| a.meta.disabled_skills.clone())
                .unwrap_or_default(),
            permissions,
            archived: false,
            archived_at: None,
            archetype: Some(archetype),
            autonomy_tier: Some(autonomy_tier),
            default_budget,
            memory_scope: req
                .memory_scope
                .clone()
                .or(Some(template.default_memory_scope)),
            tags: req.tags.clone(),
            draft: true,
            last_dry_run_at: None,
            last_dry_run_passed: None,
            personality: existing_def.and_then(|a| a.meta.personality.clone()),
            voice: existing_def.and_then(|a| a.meta.voice.clone()),
        },
        instructions: req.instructions.trim().to_string(),
        source_path: path.clone(),
    };

    let markdown = def.to_markdown_string()?;
    fs::create_dir_all(&dir)?;
    fs::write(&path, markdown)?;

    Ok(DraftSpecialistResult {
        action: if is_update {
            "updated_draft".to_string()
        } else {
            "drafted".to_string()
        },
        specialist_id,
        agent: def,
        warnings,
        missing_or_disabled_mcps,
    })
}

/// Step 3 persistence helper: stamps dry-run verification timestamp & outcome into `AGENT.md`.
pub fn record_dry_run_outcome(
    agents_dir: &Path,
    specialist_id: &str,
    passed: bool,
) -> Result<AgentDefinition> {
    let path = agents_dir.join(specialist_id).join("AGENT.md");
    let mut def = AgentDefinition::from_markdown_file(&path)?;
    def.meta.last_dry_run_at = Some(Utc::now().to_rfc3339());
    def.meta.last_dry_run_passed = Some(passed);
    let markdown = def.to_markdown_string()?;
    fs::write(&path, markdown)?;
    Ok(def)
}

/// Step 4 of Jarvis's guided Create & Dry-Run lifecycle:
/// Promotes a drafted specialist (`draft: false`, `enabled: req.enable_triggers`).
pub fn activate_specialist(
    agents_dir: &Path,
    specialist_id: &str,
    req: &ActivateSpecialistRequest,
) -> Result<AgentDefinition> {
    if specialist_id == "jarvis" {
        return Err(anyhow!("`jarvis` is already active"));
    }
    let path = agents_dir.join(specialist_id).join("AGENT.md");
    let mut def = AgentDefinition::from_markdown_file(&path)?;
    def.meta.draft = false;
    def.meta.archived = false;
    def.meta.archived_at = None;
    def.meta.enabled = req.enable_triggers;
    if let Some(tier) = req.autonomy_tier_override {
        def.meta.autonomy_tier = Some(tier);
    }
    // Single source of truth: rely strictly on `autonomy_tier` (legacy `permission_mode` is read-only fallback).
    def.meta.permission_mode = None;
    let markdown = def.to_markdown_string()?;
    fs::write(&path, markdown)?;
    Ok(def)
}
