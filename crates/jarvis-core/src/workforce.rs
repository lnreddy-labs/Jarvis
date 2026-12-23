use crate::agent::{AgentPermissions, ExecutionMode, FilesystemScope, NetworkScope, TriggerSpec};
use crate::missions::MissionBudget;
use crate::policy::AutonomyTier;
use serde::{Deserialize, Serialize};

/// Built-in starter archetypes for persistent specialists and ephemeral mission workers.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum ArchetypeId {
    Engineer,
    Researcher,
    Sentinel,
    Analyst,
    Custom,
}

impl ArchetypeId {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Engineer => "engineer",
            Self::Researcher => "researcher",
            Self::Sentinel => "sentinel",
            Self::Analyst => "analyst",
            Self::Custom => "custom",
        }
    }

    pub fn from_db(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "engineer" => Some(Self::Engineer),
            "researcher" => Some(Self::Researcher),
            "sentinel" => Some(Self::Sentinel),
            "analyst" => Some(Self::Analyst),
            "custom" => Some(Self::Custom),
            _ => None,
        }
    }

    /// Default `AutonomyTier` for newly drafted specialists & ephemeral workers (Phase 0 Decision 3):
    /// `researcher` / `sentinel` -> `Observe`; `engineer` / `analyst` / `custom` -> `Recommend`.
    pub fn default_autonomy_tier(&self) -> AutonomyTier {
        match self {
            Self::Researcher | Self::Sentinel => AutonomyTier::Observe,
            Self::Engineer | Self::Analyst | Self::Custom => AutonomyTier::Recommend,
        }
    }

    /// Canonical default budget profile name (`"quick" | "standard" | "deep"`).
    pub fn default_budget_profile(&self) -> &'static str {
        match self {
            Self::Sentinel => "quick",
            Self::Researcher => "deep",
            Self::Engineer | Self::Analyst | Self::Custom => "standard",
        }
    }
}

/// Optional per-specialist budget defaults declared in `AGENT.md` frontmatter.
/// Resolution order: `CreateMissionRequest.budget -> AGENT.md default_budget -> guardrails.default_mission_budget`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct SpecialistBudgetDefaults {
    /// Named preset: `"quick" | "standard" | "deep" | "custom"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tool_calls: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_wall_clock_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_workers: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_ai_credits: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_premium_requests: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warn_threshold_pct: Option<u8>,
}

impl SpecialistBudgetDefaults {
    /// Resolves these specialist overrides onto a base `MissionBudget` (typically the named
    /// preset if `self.profile` is set, otherwise `fallback`).
    pub fn to_mission_budget(&self, fallback: &MissionBudget) -> MissionBudget {
        let mut base = match self.profile.as_deref() {
            Some(name) if !name.trim().is_empty() && !name.eq_ignore_ascii_case("custom") => {
                MissionBudget::preset(name).unwrap_or_else(|| fallback.clone())
            }
            _ => fallback.clone(),
        };
        if let Some(ref p) = self.profile {
            base.profile = Some(p.clone());
        }
        if self.max_tokens.is_some() {
            base.max_tokens = self.max_tokens;
        }
        if self.max_tool_calls.is_some() {
            base.max_tool_calls = self.max_tool_calls;
        }
        if self.max_wall_clock_secs.is_some() {
            base.max_wall_clock_secs = self.max_wall_clock_secs;
        }
        if self.max_workers.is_some() {
            base.max_workers = self.max_workers;
        }
        if self.max_ai_credits.is_some() {
            base.max_ai_credits = self.max_ai_credits;
        }
        if self.max_premium_requests.is_some() {
            base.max_premium_requests = self.max_premium_requests;
        }
        if let Some(warn) = self.warn_threshold_pct {
            base.warn_threshold_pct = warn.clamp(1, 99);
        }
        base
    }
}

/// Declarative 3-layer memory access contract for a specialist or mission worker.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MemoryScopeConfig {
    /// Additional KV memory scopes readable beyond own `agent:<id>` and `global`/`workspace`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub read_scopes: Vec<String>,
    /// Override KV write scope (defaults to `agent:<id>` for specialists; `mission:<id>` for workers).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_scope: Option<String>,
    /// Whether the specialist can read User Wiki KB pages and receive proactive wiki recall.
    #[serde(default = "default_true")]
    pub wiki_read: bool,
    /// Relative `wiki/` prefixes this specialist is permitted to write (default empty = read-only).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wiki_write_prefixes: Vec<String>,
    /// Whether this specialist maintains a Layer-3 playbook at `wiki/playbooks/<id>.md`.
    #[serde(default = "default_true")]
    pub playbook_enabled: bool,
    /// Optional explicit playbook path override (must stay under `wiki/playbooks/`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playbook_path: Option<String>,
    /// Optional per-specialist override of global `memory.proactive_wiki_recall`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proactive_recall: Option<bool>,
}

impl Default for MemoryScopeConfig {
    fn default() -> Self {
        Self {
            read_scopes: Vec::new(),
            write_scope: None,
            wiki_read: true,
            wiki_write_prefixes: Vec::new(),
            playbook_enabled: true,
            playbook_path: None,
            proactive_recall: None,
        }
    }
}

/// Starter archetype template returned by `GET /api/workforce/templates`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpecialistArchetypeTemplate {
    pub id: ArchetypeId,
    pub label: String,
    pub description: String,
    pub default_autonomy_tier: AutonomyTier,
    pub default_budget: MissionBudget,
    pub default_permissions: AgentPermissions,
    pub default_memory_scope: MemoryScopeConfig,
    pub recommended_tools: Vec<String>,
    pub template_markdown: String,
}

/// Built-in starter archetypes for Workforce Studio and ephemeral Mission workers.
pub fn builtin_archetypes() -> Vec<SpecialistArchetypeTemplate> {
    vec![
        builtin_archetype(ArchetypeId::Engineer),
        builtin_archetype(ArchetypeId::Researcher),
        builtin_archetype(ArchetypeId::Sentinel),
        builtin_archetype(ArchetypeId::Analyst),
        builtin_archetype(ArchetypeId::Custom),
    ]
}

/// Look up a single built-in starter archetype template.
pub fn builtin_archetype(id: ArchetypeId) -> SpecialistArchetypeTemplate {
    match id {
        ArchetypeId::Engineer => SpecialistArchetypeTemplate {
            id: ArchetypeId::Engineer,
            label: "Engineer".to_string(),
            description: "Implements code changes, runs tests, reviews diffs, and works in isolated git worktrees.".to_string(),
            default_autonomy_tier: id.default_autonomy_tier(),
            default_budget: MissionBudget::standard(),
            default_permissions: AgentPermissions {
                network: NetworkScope::Restricted,
                filesystem: FilesystemScope::IsolatedWrite,
                execution: ExecutionMode::SandboxOnly,
                auto_approve_tools: Vec::new(),
                require_approval_tools: Vec::new(),
                denied_tools: vec!["jarvis_delete_*".to_string()],
            },
            default_memory_scope: MemoryScopeConfig::default(),
            recommended_tools: vec![
                "jarvis_kb_overview".to_string(),
                "jarvis_kb_read".to_string(),
                "jarvis_memory_search".to_string(),
                "jarvis_swarm_read_board".to_string(),
                "jarvis_swarm_post".to_string(),
                "jarvis_swarm_worktree_diff".to_string(),
                "jarvis_mission_add_deliverable".to_string(),
            ],
            template_markdown: "## Role\nYou are a focused software engineer specialist.\n\n## Workflow\n1. Inspect relevant code and tests before editing.\n2. Keep changes minimal, idiomatic, and verified with tests.\n3. Publish a concise deliverable summarizing changes and verification results.\n".to_string(),
        },
        ArchetypeId::Researcher => SpecialistArchetypeTemplate {
            id: ArchetypeId::Researcher,
            label: "Researcher".to_string(),
            description: "Gathers information, cross-references docs and Knowledge Base, and produces cited research reports.".to_string(),
            default_autonomy_tier: id.default_autonomy_tier(),
            default_budget: MissionBudget::deep(),
            default_permissions: AgentPermissions {
                network: NetworkScope::Open,
                filesystem: FilesystemScope::ReadOnly,
                execution: ExecutionMode::SandboxOnly,
                auto_approve_tools: Vec::new(),
                require_approval_tools: Vec::new(),
                denied_tools: vec!["jarvis_delete_*".to_string()],
            },
            default_memory_scope: MemoryScopeConfig::default(),
            recommended_tools: vec![
                "jarvis_kb_overview".to_string(),
                "jarvis_kb_read".to_string(),
                "jarvis_memory_search".to_string(),
                "jarvis_swarm_read_board".to_string(),
                "jarvis_swarm_post".to_string(),
                "jarvis_mission_add_deliverable".to_string(),
            ],
            template_markdown: "## Role\nYou are a thorough read-only researcher.\n\n## Workflow\n1. Gather primary sources and cross-check existing Knowledge Base pages.\n2. Separate verified facts from open questions.\n3. Deliver a structured markdown report with citations.\n".to_string(),
        },
        ArchetypeId::Sentinel => SpecialistArchetypeTemplate {
            id: ArchetypeId::Sentinel,
            label: "Sentinel".to_string(),
            description: "Monitors feeds, alerts, files, or dashboards on a tight budget and escalates only real changes.".to_string(),
            default_autonomy_tier: id.default_autonomy_tier(),
            default_budget: MissionBudget::quick(),
            default_permissions: AgentPermissions {
                network: NetworkScope::Restricted,
                filesystem: FilesystemScope::ReadOnly,
                execution: ExecutionMode::SandboxOnly,
                auto_approve_tools: vec!["jarvis_memory_save".to_string(), "jarvis_emit_event".to_string()],
                require_approval_tools: vec!["jarvis_send_teams_notification".to_string()],
                denied_tools: vec!["jarvis_delete_*".to_string()],
            },
            default_memory_scope: MemoryScopeConfig::default(),
            recommended_tools: vec![
                "jarvis_memory_search".to_string(),
                "jarvis_memory_save".to_string(),
                "jarvis_emit_event".to_string(),
                "jarvis_mission_add_deliverable".to_string(),
            ],
            template_markdown: "## Role\nYou are a low-noise monitoring sentinel.\n\n## Workflow\n1. Check the target signal and compare against your scoped deduplication memory.\n2. Stay silent when nothing actionable changed.\n3. Emit a structured finding and deliverable when a real anomaly or SLA breach appears.\n".to_string(),
        },
        ArchetypeId::Analyst => SpecialistArchetypeTemplate {
            id: ArchetypeId::Analyst,
            label: "Analyst".to_string(),
            description: "Synthesizes data, tickets, metrics, and briefings into structured tables, plans, and recommendations.".to_string(),
            default_autonomy_tier: id.default_autonomy_tier(),
            default_budget: MissionBudget::standard(),
            default_permissions: AgentPermissions {
                network: NetworkScope::Restricted,
                filesystem: FilesystemScope::ReadOnly,
                execution: ExecutionMode::SandboxOnly,
                auto_approve_tools: Vec::new(),
                require_approval_tools: Vec::new(),
                denied_tools: vec!["jarvis_delete_*".to_string()],
            },
            default_memory_scope: MemoryScopeConfig::default(),
            recommended_tools: vec![
                "jarvis_kb_overview".to_string(),
                "jarvis_kb_read".to_string(),
                "jarvis_memory_search".to_string(),
                "jarvis_list_tasks".to_string(),
                "jarvis_swarm_read_board".to_string(),
                "jarvis_swarm_post".to_string(),
                "jarvis_mission_add_deliverable".to_string(),
            ],
            template_markdown: "## Role\nYou are an analytical synthesizer.\n\n## Workflow\n1. Pull relevant signals, metrics, and context.\n2. Produce crisp tables, prioritized recommendations, and clear risks.\n3. Attach the final analysis as a Mission deliverable.\n".to_string(),
        },
        ArchetypeId::Custom => SpecialistArchetypeTemplate {
            id: ArchetypeId::Custom,
            label: "Custom Specialist".to_string(),
            description: "Blank least-privilege specialist configured for a custom recurring workflow.".to_string(),
            default_autonomy_tier: id.default_autonomy_tier(),
            default_budget: MissionBudget::standard(),
            default_permissions: AgentPermissions {
                network: NetworkScope::Restricted,
                filesystem: FilesystemScope::ReadOnly,
                execution: ExecutionMode::SandboxOnly,
                auto_approve_tools: Vec::new(),
                require_approval_tools: Vec::new(),
                denied_tools: vec!["jarvis_delete_*".to_string()],
            },
            default_memory_scope: MemoryScopeConfig::default(),
            recommended_tools: vec![
                "jarvis_kb_overview".to_string(),
                "jarvis_kb_read".to_string(),
                "jarvis_memory_search".to_string(),
                "jarvis_mission_add_deliverable".to_string(),
            ],
            template_markdown: "## Role\nDescribe this specialist's recurring job and success criteria.\n".to_string(),
        },
    }
}

/// Output of `POST /api/workforce/specialists/:id/dry-run` (forced-`Observe` validation run).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DryRunReport {
    pub specialist_id: String,
    pub run_id: String,
    pub thread_id: String,
    pub passed: bool,
    pub summary: String,
    #[serde(default)]
    pub observed_tools: Vec<String>,
    #[serde(default)]
    pub would_require_approval: Vec<String>,
    #[serde(default)]
    pub would_be_denied: Vec<String>,
    #[serde(default)]
    pub missing_or_disabled_mcps: Vec<String>,
    #[serde(default)]
    pub tokens_used: u64,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// Request payload for `POST /api/workforce/specialists/draft`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DraftSpecialistRequest {
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub archetype: Option<ArchetypeId>,
    #[serde(default)]
    pub autonomy_tier: Option<AutonomyTier>,
    pub instructions: String,
    #[serde(default)]
    pub triggers: Vec<TriggerSpec>,
    #[serde(default)]
    pub mcp_servers: Vec<String>,
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default)]
    pub permissions: Option<AgentPermissions>,
    #[serde(default)]
    pub default_budget: Option<SpecialistBudgetDefaults>,
    #[serde(default)]
    pub memory_scope: Option<MemoryScopeConfig>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub working_directory: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    /// Must be explicitly `true` to bypass the one-time reminder anti-sprawl guardrail.
    #[serde(default)]
    pub allow_one_time_specialist: bool,
    /// Allow updating an existing specialist with the same canonical slug in place.
    #[serde(default)]
    pub overwrite_existing: bool,
}

/// Request payload for `POST /api/workforce/specialists/:id/dry-run`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DryRunSpecialistRequest {
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub working_directory: Option<String>,
    #[serde(default)]
    pub max_tool_calls: Option<u32>,
    #[serde(default)]
    pub max_wall_clock_secs: Option<u64>,
}

/// Request payload for `POST /api/workforce/specialists/:id/activate`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ActivateSpecialistRequest {
    /// Enable scheduled/event triggers upon activation (default true).
    #[serde(default = "default_true")]
    pub enable_triggers: bool,
    #[serde(default)]
    pub autonomy_tier_override: Option<AutonomyTier>,
    #[serde(default)]
    pub note: Option<String>,
}

fn default_true() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_archetypes_follow_decision_3_defaults() {
        let templates = builtin_archetypes();
        assert_eq!(templates.len(), 5);

        assert_eq!(
            builtin_archetype(ArchetypeId::Researcher).default_autonomy_tier,
            AutonomyTier::Observe
        );
        assert_eq!(
            builtin_archetype(ArchetypeId::Sentinel).default_autonomy_tier,
            AutonomyTier::Observe
        );
        assert_eq!(
            builtin_archetype(ArchetypeId::Engineer).default_autonomy_tier,
            AutonomyTier::Recommend
        );
        assert_eq!(
            builtin_archetype(ArchetypeId::Analyst).default_autonomy_tier,
            AutonomyTier::Recommend
        );
        assert_eq!(
            builtin_archetype(ArchetypeId::Custom).default_autonomy_tier,
            AutonomyTier::Recommend
        );

        assert_eq!(
            builtin_archetype(ArchetypeId::Sentinel).default_budget.profile.as_deref(),
            Some("quick")
        );
        assert_eq!(
            builtin_archetype(ArchetypeId::Engineer).default_budget.profile.as_deref(),
            Some("standard")
        );
        assert_eq!(
            builtin_archetype(ArchetypeId::Researcher).default_budget.profile.as_deref(),
            Some("deep")
        );
    }

    #[test]
    fn specialist_budget_defaults_merge_onto_preset() {
        let defs = SpecialistBudgetDefaults {
            profile: Some("quick".to_string()),
            max_tool_calls: Some(25),
            ..Default::default()
        };
        let resolved = defs.to_mission_budget(&MissionBudget::standard());
        assert_eq!(resolved.profile.as_deref(), Some("quick"));
        assert_eq!(resolved.max_tokens, Some(150_000));
        assert_eq!(resolved.max_tool_calls, Some(25));
        assert_eq!(resolved.max_wall_clock_secs, Some(300));
    }
}
