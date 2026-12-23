use crate::policy::AutonomyTier;
use crate::workforce::{ArchetypeId, MemoryScopeConfig, SpecialistBudgetDefaults};
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum NetworkScope {
    None,
    Restricted,
    Open,
}

impl Default for NetworkScope {
    fn default() -> Self {
        Self::Restricted
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum FilesystemScope {
    ReadOnly,
    IsolatedWrite,
    FullAccess,
}

impl Default for FilesystemScope {
    fn default() -> Self {
        Self::ReadOnly
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum ExecutionMode {
    SandboxOnly,
    HostAllowed,
}

impl Default for ExecutionMode {
    fn default() -> Self {
        Self::SandboxOnly
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentPermissions {
    #[serde(default)]
    pub network: NetworkScope,
    #[serde(default)]
    pub filesystem: FilesystemScope,
    #[serde(default)]
    pub execution: ExecutionMode,
    /// Tools allowed to execute autonomously without human approval.
    #[serde(default)]
    pub auto_approve_tools: Vec<String>,
    /// Tools that always pause for explicit human approval.
    #[serde(default)]
    pub require_approval_tools: Vec<String>,
    /// Hard-blocked tool names or globs (e.g. `"jarvis_delete_*"`), evaluated before all allow rules.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub denied_tools: Vec<String>,
}

impl Default for AgentPermissions {
    fn default() -> Self {
        Self {
            network: NetworkScope::Restricted,
            filesystem: FilesystemScope::ReadOnly,
            execution: ExecutionMode::SandboxOnly,
            auto_approve_tools: Vec::new(),
            require_approval_tools: Vec::new(),
            denied_tools: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum TriggerSpec {
    Cron {
        /// Standard 6-field cron expression (sec min hour dom month dow)
        expression: String,
    },
    Interval {
        /// Polling interval in seconds
        every_secs: u64,
    },
    Event {
        /// Subscribe to an internal event bus topic (e.g. "agent.completed" or "inbox.outlook.*")
        topic: String,
    },
    /// Watch a local directory for new or modified files (debounced).
    WatchFolder {
        path: String,
        #[serde(default)]
        patterns: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        debounce_secs: Option<u64>,
    },
    /// Fire exactly once at an absolute RFC3339 timestamp (e.g. `2026-12-22T22:00:00+05:30`).
    /// One-time automations are automatically archived after they fire.
    Once {
        run_at: String,
    },
    Manual,
}

impl TriggerSpec {
    /// Returns `true` for triggers that fire repeatedly (`cron`, `interval`, `event`, `watch-folder`).
    pub fn is_recurring(&self) -> bool {
        matches!(
            self,
            TriggerSpec::Cron { .. }
                | TriggerSpec::Interval { .. }
                | TriggerSpec::Event { .. }
                | TriggerSpec::WatchFolder { .. }
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentFrontmatter {
    pub id: String,
    pub name: String,
    #[serde(default = "default_version")]
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// Optional provider override ("openai_compat" or "copilot")
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Optional model override
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Optional working directory for automation runs
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_directory: Option<String>,
    /// Optional permission mode ("manual" | "assisted" | "allow-all")
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,
    /// Optional agent mode ("interactive" | "plan" | "autopilot")
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_mode: Option<String>,
    /// Whether each triggered automation run should start in a fresh thread (defaults to true)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fresh_thread_per_run: Option<bool>,
    /// Maximum tool-call loop steps per run
    #[serde(default = "default_max_steps")]
    pub max_steps: usize,
    #[serde(default)]
    pub triggers: Vec<TriggerSpec>,
    #[serde(default)]
    pub mcp_servers: Vec<String>,
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default)]
    pub permissions: AgentPermissions,
    /// Archived automations are hidden from active scheduling (e.g. one-time runs that already fired).
    #[serde(default)]
    pub archived: bool,
    /// RFC3339 timestamp of when the automation was archived.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<String>,
    /// Optional starter archetype (`engineer` | `researcher` | `sentinel` | `analyst` | `custom`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archetype: Option<ArchetypeId>,
    /// Canonical autonomy tier (`observe` | `recommend` | `execute`).
    /// Takes precedence over legacy `permission_mode` when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub autonomy_tier: Option<AutonomyTier>,
    /// Default Mission budget preset / overrides for runs initiated by this specialist.
    #[serde(default, alias = "budget", skip_serializing_if = "Option::is_none")]
    pub default_budget: Option<SpecialistBudgetDefaults>,
    /// 3-layer memory scoping rules.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_scope: Option<MemoryScopeConfig>,
    /// Categorization tags for the Workforce surface.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Draft specialists are never scheduled until promoted via dry-run + activation.
    #[serde(default, skip_serializing_if = "is_false")]
    pub draft: bool,
    /// RFC3339 timestamp of the last guided dry-run verification.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_dry_run_at: Option<String>,
    /// Outcome of the most recent guided dry-run verification.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_dry_run_passed: Option<bool>,
}

fn is_false(v: &bool) -> bool {
    !*v
}

fn default_version() -> String {
    "1.0.0".to_string()
}

fn default_enabled() -> bool {
    true
}

fn default_max_steps() -> usize {
    10
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentDefinition {
    pub meta: AgentFrontmatter,
    pub instructions: String,
    pub source_path: PathBuf,
}

impl AgentDefinition {
    /// Resolve the effective `AutonomyTier` using the Phase 0 precedence chain:
    /// explicit `autonomy_tier` -> legacy `permission_mode` -> archetype default -> `Recommend`.
    pub fn resolved_autonomy_tier(&self) -> AutonomyTier {
        if let Some(tier) = self.meta.autonomy_tier {
            return tier;
        }
        if let Some(ref pm) = self.meta.permission_mode {
            if !pm.trim().is_empty() {
                return AutonomyTier::from_legacy_permission_mode(pm);
            }
        }
        if let Some(archetype) = self.meta.archetype {
            return archetype.default_autonomy_tier();
        }
        AutonomyTier::Recommend
    }

    /// `true` when the agent has at least one `once` trigger and no recurring triggers
    /// (`cron`, `interval`, `event`). `manual` triggers are allowed alongside.
    pub fn is_one_time(&self) -> bool {
        let has_once = self
            .meta
            .triggers
            .iter()
            .any(|t| matches!(t, TriggerSpec::Once { .. }));
        has_once && !self.meta.triggers.iter().any(TriggerSpec::is_recurring)
    }

    /// Parse an `AGENT.md` file formatted with YAML frontmatter delimited by `---`.
    pub fn from_markdown_file(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path)
            .with_context(|| format!("failed to read agent file {}", path.display()))?;
        Self::from_markdown_str(&raw, path.to_path_buf())
    }

    pub fn from_markdown_str(raw: &str, source_path: PathBuf) -> Result<Self> {
        let normalized = raw.replace("\r\n", "\n");
        let trimmed = normalized.trim_start();
        if !trimmed.starts_with("---\n") {
            return Err(anyhow!(
                "AGENT.md at {} must start with YAML frontmatter (`---`)",
                source_path.display()
            ));
        }
        let rest = &trimmed[4..];
        let end_idx = rest.find("\n---\n").ok_or_else(|| {
            anyhow!(
                "AGENT.md at {} is missing closing frontmatter delimiter (`---`)",
                source_path.display()
            )
        })?;

        let yaml_block = &rest[..end_idx];
        let markdown_body = rest[end_idx + 5..].trim().to_string();

        let meta: AgentFrontmatter = serde_yaml::from_str(yaml_block).with_context(|| {
            format!(
                "failed to parse YAML frontmatter in {}",
                source_path.display()
            )
        })?;

        if meta.id.trim().is_empty() {
            return Err(anyhow!("agent id cannot be empty in {}", source_path.display()));
        }

        Ok(Self {
            meta,
            instructions: markdown_body,
            source_path,
        })
    }

    /// Serialize this agent definition back to a valid `AGENT.md` file with YAML frontmatter.
    pub fn to_markdown_string(&self) -> Result<String> {
        let yaml = serde_yaml::to_string(&self.meta)
            .context("failed to serialize AGENT.md frontmatter to YAML")?;
        let yaml_trimmed = yaml.trim_start_matches("---\n").trim();
        let body = self.instructions.trim();
        if body.is_empty() {
            Ok(format!("---\n{yaml_trimmed}\n---\n"))
        } else {
            Ok(format!("---\n{yaml_trimmed}\n---\n\n{body}\n"))
        }
    }
}

/// Discover all `agents/<folder>/AGENT.md` files under `agents_dir`.
pub fn load_agents_from_dir(agents_dir: &Path) -> Result<Vec<AgentDefinition>> {
    let mut agents = Vec::new();
    if !agents_dir.exists() {
        return Ok(agents);
    }

    for entry in fs::read_dir(agents_dir)
        .with_context(|| format!("failed to read agents directory {}", agents_dir.display()))?
    {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            let candidate = path.join("AGENT.md");
            if candidate.exists() {
                agents.push(AgentDefinition::from_markdown_file(&candidate)?);
            }
        }
    }

    agents.sort_by(|a, b| a.meta.id.cmp(&b.meta.id));
    Ok(agents)
}


#[cfg(test)]
mod tests {
    use super::*;

    const ONCE_AGENT: &str = "---\nid: brush-teeth\nname: Brush Teeth\ntriggers:\n- type: once\n  run_at: 2026-12-22T22:00:00+05:30\n- type: manual\n---\n\nRemind the user to brush their teeth.\n";

    #[test]
    fn once_trigger_parses_and_serializes_kebab_case() {
        let def = AgentDefinition::from_markdown_str(ONCE_AGENT, PathBuf::from("AGENT.md")).unwrap();
        assert!(matches!(
            &def.meta.triggers[0],
            TriggerSpec::Once { run_at } if run_at == "2026-12-22T22:00:00+05:30"
        ));
        assert!(!def.meta.archived);
        assert!(def.meta.archived_at.is_none());
        assert!(def.is_one_time());

        let json = serde_json::to_value(&def.meta.triggers[0]).unwrap();
        assert_eq!(json["type"], "once");
        assert_eq!(json["run_at"], "2026-12-22T22:00:00+05:30");
    }

    #[test]
    fn is_one_time_requires_once_and_no_recurring_triggers() {
        let mut def =
            AgentDefinition::from_markdown_str(ONCE_AGENT, PathBuf::from("AGENT.md")).unwrap();
        def.meta.triggers.push(TriggerSpec::Cron {
            expression: "0 9 * * *".into(),
        });
        assert!(!def.is_one_time());

        def.meta.triggers = vec![TriggerSpec::Manual];
        assert!(!def.is_one_time());

        def.meta.triggers = vec![TriggerSpec::Once {
            run_at: "2030-01-01T00:00:00Z".into(),
        }];
        assert!(def.is_one_time());
    }

    #[test]
    fn archived_fields_round_trip_through_markdown() {
        let mut def =
            AgentDefinition::from_markdown_str(ONCE_AGENT, PathBuf::from("AGENT.md")).unwrap();
        let plain = def.to_markdown_string().unwrap();
        assert!(plain.contains("archived: false"));
        assert!(!plain.contains("archived_at"));

        def.meta.archived = true;
        def.meta.enabled = false;
        def.meta.archived_at = Some("2026-12-22T16:30:00+00:00".into());
        let md = def.to_markdown_string().unwrap();
        let parsed = AgentDefinition::from_markdown_str(&md, PathBuf::from("AGENT.md")).unwrap();
        assert!(parsed.meta.archived);
        assert!(!parsed.meta.enabled);
        assert_eq!(
            parsed.meta.archived_at.as_deref(),
            Some("2026-12-22T16:30:00+00:00")
        );
        assert_eq!(parsed.instructions, "Remind the user to brush their teeth.");
    }

    #[test]
    fn workforce_and_autonomy_frontmatter_fields_round_trip_and_preserve_legacy_agents() {
        let legacy = "---\nid: github-reviewer\nname: GitHub Reviewer\npermission_mode: manual\ntriggers:\n- type: manual\n---\n\nReview PRs carefully.\n";
        let legacy_def =
            AgentDefinition::from_markdown_str(legacy, PathBuf::from("AGENT.md")).unwrap();
        assert_eq!(legacy_def.meta.archetype, None);
        assert_eq!(legacy_def.meta.autonomy_tier, None);
        assert!(!legacy_def.meta.draft);
        assert!(legacy_def.meta.permissions.denied_tools.is_empty());
        assert_eq!(legacy_def.resolved_autonomy_tier(), AutonomyTier::Recommend);

        // Legacy round-trip omits unset optional fields cleanly
        let legacy_md = legacy_def.to_markdown_string().unwrap();
        assert!(!legacy_md.contains("archetype:"));
        assert!(!legacy_md.contains("draft:"));
        assert!(!legacy_md.contains("denied_tools:"));

        // Extended AGENT.md with archetype, autonomy_tier, default_budget, memory_scope, denied_tools
        let extended = "---\nid: vuln-triage\nname: Vulnerability Triage\narchetype: sentinel\nautonomy_tier: observe\ndefault_budget:\n  profile: quick\n  max_tool_calls: 25\nmemory_scope:\n  wiki_read: true\n  wiki_write_prefixes: []\n  playbook_enabled: true\ntags: [security, sla]\ndraft: true\nlast_dry_run_at: 2026-12-23T10:00:00Z\nlast_dry_run_passed: true\npermissions:\n  denied_tools: [jarvis_delete_*]\n---\n\nTriage security alerts.\n";
        let ext_def =
            AgentDefinition::from_markdown_str(extended, PathBuf::from("AGENT.md")).unwrap();
        assert_eq!(ext_def.meta.archetype, Some(ArchetypeId::Sentinel));
        assert_eq!(ext_def.meta.autonomy_tier, Some(AutonomyTier::Observe));
        assert_eq!(ext_def.resolved_autonomy_tier(), AutonomyTier::Observe);
        assert_eq!(
            ext_def
                .meta
                .default_budget
                .as_ref()
                .and_then(|b| b.profile.as_deref()),
            Some("quick")
        );
        assert_eq!(
            ext_def
                .meta
                .default_budget
                .as_ref()
                .and_then(|b| b.max_tool_calls),
            Some(25)
        );
        assert!(ext_def.meta.memory_scope.as_ref().unwrap().playbook_enabled);
        assert_eq!(ext_def.meta.tags, vec!["security", "sla"]);
        assert!(ext_def.meta.draft);
        assert_eq!(ext_def.meta.last_dry_run_passed, Some(true));
        assert_eq!(ext_def.meta.permissions.denied_tools, vec!["jarvis_delete_*"]);

        let round_tripped = ext_def.to_markdown_string().unwrap();
        let reparsed =
            AgentDefinition::from_markdown_str(&round_tripped, PathBuf::from("AGENT.md")).unwrap();
        assert_eq!(reparsed.meta.archetype, Some(ArchetypeId::Sentinel));
        assert_eq!(reparsed.meta.autonomy_tier, Some(AutonomyTier::Observe));
        assert!(reparsed.meta.draft);
        assert_eq!(
            reparsed.meta.permissions.denied_tools,
            vec!["jarvis_delete_*"]
        );
    }

    #[test]
    fn existing_repo_agent_markdown_files_parse_and_round_trip() {
        let agents_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("agents");
        if !agents_dir.exists() {
            return;
        }
        let loaded = load_agents_from_dir(&agents_dir).expect("load repo agents");
        let tracked: Vec<_> = loaded
            .into_iter()
            .filter(|a| !a.meta.id.starts_with("brush-teeth-reminder"))
            .collect();
        assert!(!tracked.is_empty(), "expected tracked agents in repo");
        for def in tracked {
            let md = def
                .to_markdown_string()
                .unwrap_or_else(|e| panic!("failed to serialize {}: {e}", def.meta.id));
            let reparsed = AgentDefinition::from_markdown_str(&md, def.source_path.clone())
                .unwrap_or_else(|e| panic!("failed to reparse {}: {e}", def.meta.id));
            assert_eq!(reparsed.meta.id, def.meta.id);
            assert_eq!(reparsed.meta.name, def.meta.name);
            assert_eq!(reparsed.meta.enabled, def.meta.enabled);
            assert_eq!(reparsed.meta.mcp_servers, def.meta.mcp_servers);
            assert_eq!(reparsed.meta.tools, def.meta.tools);
            assert_eq!(reparsed.instructions, def.instructions);
        }
    }
}
