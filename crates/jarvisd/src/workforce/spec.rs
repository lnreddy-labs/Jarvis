use crate::workforce::archetypes::{
    ephemeral_worker_allowed_app_tools, BASELINE_APP_TOOLS, READ_AND_MEMORY_APP_TOOLS,
};
use jarvis_core::{
    builtin_archetype, AgentDefinition, AgentPermissions, ArchetypeId, AutonomyTier, ContextZone,
    ExecutionMode, FilesystemScope, InjectionProfile, MemoryCategory, MemoryScopeConfig,
    MemoryVisibility, MissionBudget, NetworkScope,
};
use std::collections::BTreeSet;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerOrigin {
    Orchestrator,
    PersistentSpecialist,
    EphemeralWorker,
}

/// Resolved 3-layer memory permissions for a single execution subject.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedMemoryScope {
    /// KV scopes readable by this subject (e.g. `global`, `workspace`, `agent:<id>`, `mission:<id>`).
    pub read_scopes: Vec<String>,
    /// KV scopes writable by this subject.
    pub allowed_write_scopes: Vec<String>,
    /// Default KV scope when tool call omits `scope`.
    pub default_write_scope: String,
    /// Allowed relative `wiki/` write prefixes (`["*"]` for `jarvis`, narrow prefixes for specialists, empty for workers).
    pub wiki_write_prefixes: Vec<String>,
    /// Layer 3 specialist playbook path (`wiki/playbooks/<id>.md`), if applicable.
    pub playbook_path: Option<String>,
    /// Whether this subject may write to its Layer 3 playbook.
    pub playbook_writable: bool,
    /// Continuity memory categories accessible to this subject.
    pub continuity_categories: Vec<MemoryCategory>,
    /// Continuity context zones accessible to this subject.
    pub continuity_zones: Vec<ContextZone>,
    /// Continuity visibility tiers accessible to this subject.
    pub continuity_visibilities: Vec<MemoryVisibility>,
    /// Default Continuity injection profile for this subject.
    pub injection_profile: InjectionProfile,
}

/// Normalize a user/tool-supplied Knowledge Base relative path into a canonical
/// slash-separated form (prepending `wiki/` for bare page paths, matching `wiki.rs`).
/// Returns `None` for empty paths or parent-directory traversal (`..`).
pub(crate) fn normalize_wiki_path(raw: &str) -> Option<String> {
    let trimmed = raw
        .trim()
        .replace('\\', "/")
        .trim_start_matches("./")
        .trim_start_matches('/')
        .to_string();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return None;
    }
    if trimmed.split('/').any(|seg| seg == "..") {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let prefixed = if lower == "schema.md"
        || lower == "index.md"
        || lower == "log.md"
        || lower == "raw"
        || lower.starts_with("raw/")
        || lower == "wiki"
        || lower.starts_with("wiki/")
        || lower == ".trash"
        || lower.starts_with(".trash/")
    {
        trimmed
    } else {
        format!("wiki/{trimmed}")
    };
    Some(prefixed)
}

/// Returns `true` when `rel_path` targets personal memory inside the Knowledge Base
/// (`wiki/preferences/*`). Specialists may read personal memory, never modify or delete it.
pub(crate) fn is_personal_wiki_path(rel_path: &str) -> bool {
    let Some(norm) = normalize_wiki_path(rel_path) else {
        return false;
    };
    let lower = norm.to_ascii_lowercase();
    lower == "wiki/preferences" || lower.starts_with("wiki/preferences/")
}

/// Returns `true` when `rel_path` targets immutable raw sources (`raw/*`).
pub(crate) fn is_raw_kb_path(rel_path: &str) -> bool {
    let Some(norm) = normalize_wiki_path(rel_path) else {
        return false;
    };
    let lower = norm.to_ascii_lowercase();
    lower == "raw" || lower.starts_with("raw/")
}

fn is_personal_kv_scope(scope: &str) -> bool {
    let lower = scope.trim().to_ascii_lowercase();
    matches!(lower.as_str(), "*" | "global" | "workspace" | "jarvis" | "user")
}

impl ResolvedMemoryScope {
    pub fn can_write_personal_memory(&self) -> bool {
        self.wiki_write_prefixes.iter().any(|p| p == "*")
    }

    pub fn can_write_kv_scope(&self, scope: &str) -> bool {
        let trimmed = scope.trim();
        self.allowed_write_scopes
            .iter()
            .any(|s| s == "*" || s.eq_ignore_ascii_case(trimmed))
    }

    pub fn can_ingest_kb(&self) -> bool {
        !self.wiki_write_prefixes.is_empty()
    }

    pub fn can_write_wiki_path(&self, rel_path: &str) -> bool {
        let Some(norm) = normalize_wiki_path(rel_path) else {
            return false;
        };
        let lower = norm.to_ascii_lowercase();

        // System-managed and immutable KB paths are never writable via wiki page edits
        if lower == "raw"
            || lower.starts_with("raw/")
            || lower == "index.md"
            || lower == "log.md"
            || lower == ".trash"
            || lower.starts_with(".trash/")
        {
            return false;
        }

        // Main Jarvis retains full personal Knowledge Base access
        if self.can_write_personal_memory() {
            return true;
        }

        // Personal memory (`wiki/preferences/*`) and core `SCHEMA.md` are read-only for specialists
        if lower == "schema.md" || is_personal_wiki_path(&norm) {
            return false;
        }

        // Layer-3 specialist playbooks: only the owning specialist may edit its own playbook
        if lower == "wiki/playbooks" || lower.starts_with("wiki/playbooks/") {
            if self.playbook_writable {
                if let Some(ref pb) = self.playbook_path {
                    let norm_pb = pb
                        .trim()
                        .replace('\\', "/")
                        .trim_start_matches('/')
                        .to_ascii_lowercase();
                    let target = if lower.ends_with(".md") {
                        lower
                    } else {
                        format!("{lower}.md")
                    };
                    if target == norm_pb {
                        return true;
                    }
                }
            }
            return false;
        }

        self.wiki_write_prefixes.iter().any(|prefix| {
            let p = prefix
                .trim()
                .replace('\\', "/")
                .trim_start_matches('/')
                .to_ascii_lowercase();
            !p.is_empty() && lower.starts_with(&p)
        })
    }

    pub fn can_delete_wiki_path(&self, rel_path: &str) -> bool {
        let Some(norm) = normalize_wiki_path(rel_path) else {
            return false;
        };
        let lower = norm.to_ascii_lowercase();
        if matches!(lower.as_str(), "schema.md" | "index.md" | "log.md")
            || lower == ".trash"
            || lower.starts_with(".trash/")
        {
            return false;
        }
        if self.can_write_personal_memory() {
            return true;
        }
        self.can_write_wiki_path(&norm)
    }
}

/// Unified runtime capability envelope for Jarvis, persistent specialists, and ephemeral mission workers.
#[derive(Debug, Clone)]
pub struct EffectiveCapabilitySpec {
    pub origin: WorkerOrigin,
    pub agent_id: String,
    pub autonomy_tier: AutonomyTier,
    pub legacy_permission_mode: String,
    pub use_assisted_judge: bool,
    pub permissions: AgentPermissions,
    pub allowed_app_tools: BTreeSet<String>,
    pub allowed_mcp_servers: Vec<String>,
    pub memory_scope: ResolvedMemoryScope,
    pub dry_run: bool,
}

impl EffectiveCapabilitySpec {
    #[cfg(test)]
    pub fn is_orchestrator(&self) -> bool {
        matches!(self.origin, WorkerOrigin::Orchestrator)
    }

    #[cfg(test)]
    pub fn is_ephemeral_worker(&self) -> bool {
        matches!(self.origin, WorkerOrigin::EphemeralWorker)
    }
}

/// Resolve an `EffectiveCapabilitySpec` for `jarvis` or a persistent `AGENT.md` specialist.
#[allow(clippy::too_many_arguments)]
pub fn resolve_for_agent(
    agent: &AgentDefinition,
    thread_permission_mode: Option<&str>,
    mission_tier_override: Option<AutonomyTier>,
    thread_mcps: &[String],
    globally_enabled_mcps: &[String],
    _working_directory: PathBuf,
    _default_budget: &MissionBudget,
    _global_proactive_recall: bool,
    dry_run: bool,
) -> EffectiveCapabilitySpec {
    let is_jarvis = agent.meta.id == "jarvis";
    let origin = if is_jarvis {
        WorkerOrigin::Orchestrator
    } else {
        WorkerOrigin::PersistentSpecialist
    };

    let legacy_pm = thread_permission_mode
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            agent
                .meta
                .permission_mode
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or("manual")
        .to_ascii_lowercase();

    let base_tier = if let Some(explicit) = agent.meta.autonomy_tier {
        explicit
    } else if !legacy_pm.is_empty() && thread_permission_mode.is_some() {
        AutonomyTier::from_legacy_permission_mode(&legacy_pm)
    } else {
        agent.resolved_autonomy_tier()
    };

    let autonomy_tier = if dry_run {
        AutonomyTier::Observe
    } else if let Some(override_tier) = mission_tier_override {
        // For specialists, mission override narrows unless orchestrator explicitly elevated
        if is_jarvis {
            override_tier
        } else {
            base_tier.narrow(override_tier)
        }
    } else {
        base_tier
    };

    let use_assisted_judge = !dry_run && legacy_pm == "assisted" && autonomy_tier == AutonomyTier::Recommend;

    let mut allowed_app_tools = BTreeSet::new();
    if is_jarvis {
        allowed_app_tools.insert("*".to_string());
    } else {
        for t in BASELINE_APP_TOOLS {
            allowed_app_tools.insert((*t).to_string());
        }
        for t in READ_AND_MEMORY_APP_TOOLS {
            allowed_app_tools.insert((*t).to_string());
        }
        for t in &agent.meta.tools {
            if t == "teams_post_message" {
                allowed_app_tools.insert("jarvis_send_teams_notification".to_string());
            } else if t == "jarvis_mission_add_deliverable" {
                allowed_app_tools.insert("jarvis_mission_record_deliverable".to_string());
            }
            allowed_app_tools.insert(t.clone());
        }
        strip_denied_tools(&mut allowed_app_tools, &agent.meta.permissions.denied_tools);
    }

    let enabled_set: BTreeSet<String> = globally_enabled_mcps.iter().cloned().collect();
    let requested_mcps = if !thread_mcps.is_empty() {
        thread_mcps.to_vec()
    } else {
        agent.meta.mcp_servers.clone()
    };
    let allowed_mcp_servers: Vec<String> = requested_mcps
        .into_iter()
        .filter(|m| enabled_set.is_empty() || enabled_set.contains(m))
        .collect();

    let memory_scope = resolve_memory_scope_for_agent(agent, is_jarvis);

    EffectiveCapabilitySpec {
        origin,
        agent_id: agent.meta.id.clone(),
        autonomy_tier,
        legacy_permission_mode: legacy_pm,
        use_assisted_judge,
        permissions: agent.meta.permissions.clone(),
        allowed_app_tools,
        allowed_mcp_servers,
        memory_scope,
        dry_run,
    }
}

/// Resolve an `EffectiveCapabilitySpec` for an ephemeral mission/swarm worker.
///
/// Security invariants:
/// - **NEVER falls back to `jarvis`** when `base_specialist` is `None` or `"jarvis"`; uses the
///   explicit `archetype` (defaulting to `ArchetypeId::Analyst`).
/// - Strictly monotonically narrows `AutonomyTier`, `AgentPermissions`, MCPs, and memory writes
///   against the parent Mission's bounds.
#[allow(clippy::too_many_arguments)]
pub fn resolve_for_ephemeral_worker(
    mission_id: &str,
    _worker_id: &str,
    _roster_name: &str,
    base_specialist: Option<&AgentDefinition>,
    requested_archetype: Option<ArchetypeId>,
    parent_mission_tier: AutonomyTier,
    worker_tier_override: Option<AutonomyTier>,
    parent_allowed_mcps: &[String],
    globally_enabled_mcps: &[String],
    _working_directory: PathBuf,
    workspace_is_worktree: bool,
    _budget: MissionBudget,
    _global_proactive_recall: bool,
    dry_run: bool,
) -> EffectiveCapabilitySpec {
    // Reject fallback to `jarvis` orchestrator for ephemeral workers
    let specialist = base_specialist.filter(|a| a.meta.id != "jarvis");

    let base_archetype = requested_archetype
        .or_else(|| specialist.and_then(|s| s.meta.archetype))
        .unwrap_or(ArchetypeId::Analyst);
    let template = builtin_archetype(base_archetype);

    let base_tier = specialist
        .map(AgentDefinition::resolved_autonomy_tier)
        .unwrap_or(template.default_autonomy_tier);

    // Strictly monotonic narrowing: never exceed parent mission OR base spec
    let mut autonomy_tier = parent_mission_tier.narrow(base_tier);
    if let Some(ov) = worker_tier_override {
        autonomy_tier = autonomy_tier.narrow(ov);
    }
    if dry_run {
        autonomy_tier = AutonomyTier::Observe;
    }

    let mut permissions = match specialist {
        Some(sp) => narrow_permissions(&sp.meta.permissions, &template.default_permissions),
        None => template.default_permissions.clone(),
    };
    if workspace_is_worktree && permissions.filesystem == FilesystemScope::ReadOnly && base_archetype == ArchetypeId::Engineer {
        permissions.filesystem = FilesystemScope::IsolatedWrite;
    }
    // Ephemeral workers can never hold FullAccess or HostAllowed by default
    if permissions.filesystem == FilesystemScope::FullAccess {
        permissions.filesystem = FilesystemScope::IsolatedWrite;
    }
    if permissions.execution == ExecutionMode::HostAllowed {
        permissions.execution = ExecutionMode::SandboxOnly;
    }
    if !permissions.denied_tools.iter().any(|t| t == "jarvis_delete_*") {
        permissions.denied_tools.push("jarvis_delete_*".to_string());
    }

    let mut allowed_app_tools = ephemeral_worker_allowed_app_tools(base_archetype);
    for t in BASELINE_APP_TOOLS {
        allowed_app_tools.insert((*t).to_string());
    }
    if let Some(sp) = specialist {
        for t in &sp.meta.tools {
            if !t.starts_with("jarvis_delete_")
                && t != "jarvis_manage_mcp"
                && t != "jarvis_manage_thread"
                && t != "jarvis_upsert_automation"
                && t != "*"
            {
                if t == "jarvis_mission_add_deliverable" {
                    allowed_app_tools.insert("jarvis_mission_record_deliverable".to_string());
                }
                allowed_app_tools.insert(t.clone());
            }
        }
    }
    strip_denied_tools(&mut allowed_app_tools, &permissions.denied_tools);

    // Intersect MCPs: base specialist MCPs (if any) ∩ parent_allowed_mcps (if any) ∩ globally_enabled_mcps
    let global_set: BTreeSet<String> = globally_enabled_mcps.iter().cloned().collect();
    let parent_set: BTreeSet<String> = parent_allowed_mcps.iter().cloned().collect();
    let candidate_mcps: Vec<String> = specialist
        .map(|s| s.meta.mcp_servers.clone())
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| parent_allowed_mcps.to_vec());
    let allowed_mcp_servers: Vec<String> = candidate_mcps
        .into_iter()
        .filter(|m| {
            (parent_set.is_empty() || parent_set.contains(m))
                && (global_set.is_empty() || global_set.contains(m))
        })
        .collect();

    let mission_scope = format!("mission:{mission_id}");
    let mut read_scopes = vec![
        mission_scope.clone(),
        "global".to_string(),
        "workspace".to_string(),
    ];
    let playbook_path = specialist.map(|sp| {
        read_scopes.push(format!("agent:{}", sp.meta.id));
        read_scopes.push(sp.meta.id.clone());
        format!("wiki/playbooks/{}.md", sp.meta.id)
    });

    let memory_scope = ResolvedMemoryScope {
        read_scopes,
        allowed_write_scopes: vec![mission_scope.clone()],
        default_write_scope: mission_scope,
        // All agents & workers can autonomously maintain the shared Wiki (`wiki/`);
        // personal memory (`wiki/preferences/*`), `SCHEMA.md`, `raw/`, and Layer-3 playbooks
        // remain protected by `ResolvedMemoryScope::can_write_wiki_path`.
        wiki_write_prefixes: vec!["wiki/".to_string()],
        playbook_path,
        // Ephemeral workers have read-only access to Layer 3 specialist playbooks
        playbook_writable: false,
        continuity_categories: vec![MemoryCategory::Semantic, MemoryCategory::Procedural],
        continuity_zones: vec![ContextZone::Global, ContextZone::Enterprise],
        continuity_visibilities: vec![MemoryVisibility::Workforce],
        injection_profile: InjectionProfile::SwarmWorkerMinimal,
    };

    let agent_id = match specialist {
        Some(sp) => sp.meta.id.clone(),
        None => format!("archetype:{}", base_archetype.as_str()),
    };

    EffectiveCapabilitySpec {
        origin: WorkerOrigin::EphemeralWorker,
        agent_id,
        autonomy_tier,
        legacy_permission_mode: match autonomy_tier {
            AutonomyTier::Observe => "manual".to_string(),
            AutonomyTier::Recommend => "manual".to_string(),
            AutonomyTier::Execute => "allow-all".to_string(),
        },
        use_assisted_judge: false,
        permissions,
        allowed_app_tools,
        allowed_mcp_servers,
        memory_scope,
        dry_run,
    }
}

fn resolve_memory_scope_for_agent(
    agent: &AgentDefinition,
    is_jarvis: bool,
) -> ResolvedMemoryScope {
    if is_jarvis {
        return ResolvedMemoryScope {
            read_scopes: vec!["global".into(), "workspace".into(), "jarvis".into()],
            allowed_write_scopes: vec!["*".into()],
            default_write_scope: "global".into(),
            wiki_write_prefixes: vec!["*".into()],
            playbook_path: None,
            playbook_writable: true,
            continuity_categories: vec![
                MemoryCategory::Identity,
                MemoryCategory::Episodic,
                MemoryCategory::Semantic,
                MemoryCategory::Goal,
                MemoryCategory::Procedural,
            ],
            continuity_zones: vec![
                ContextZone::Global,
                ContextZone::Enterprise,
                ContextZone::Personal,
            ],
            continuity_visibilities: vec![
                MemoryVisibility::Orchestrator,
                MemoryVisibility::Workforce,
            ],
            injection_profile: InjectionProfile::OrchestratorFull,
        };
    }

    let cfg: MemoryScopeConfig = agent.meta.memory_scope.clone().unwrap_or_default();
    let own_scope = format!("agent:{}", agent.meta.id);
    let mut read_scopes = vec![
        own_scope.clone(),
        agent.meta.id.clone(),
        "global".to_string(),
        "workspace".to_string(),
    ];
    for extra in &cfg.read_scopes {
        if !read_scopes.contains(extra) {
            read_scopes.push(extra.clone());
        }
    }

    let default_write_scope = cfg
        .write_scope
        .clone()
        .filter(|s| !s.trim().is_empty() && !is_personal_kv_scope(s))
        .unwrap_or_else(|| own_scope.clone());
    let mut allowed_write_scopes = vec![default_write_scope.clone(), own_scope, agent.meta.id.clone()];
    allowed_write_scopes.sort();
    allowed_write_scopes.dedup();

    let playbook_path = if cfg.playbook_enabled {
        Some(
            cfg.playbook_path
                .clone()
                .filter(|p| p.starts_with("wiki/playbooks/"))
                .unwrap_or_else(|| format!("wiki/playbooks/{}.md", agent.meta.id)),
        )
    } else {
        None
    };

    // Autonomy-first default: all specialists have read/write access to the shared Wiki (`wiki/`).
    // Personal memory (`wiki/preferences/*`), `SCHEMA.md`, `raw/`, and other specialists'
    // Layer-3 playbooks remain protected by `ResolvedMemoryScope::can_write_wiki_path`.
    let wiki_write_prefixes = vec!["wiki/".to_string()];

    ResolvedMemoryScope {
        read_scopes,
        allowed_write_scopes,
        default_write_scope,
        wiki_write_prefixes,
        playbook_path,
        playbook_writable: cfg.playbook_enabled,
        continuity_categories: vec![
            MemoryCategory::Semantic,
            MemoryCategory::Goal,
            MemoryCategory::Procedural,
            MemoryCategory::Episodic,
        ],
        continuity_zones: vec![ContextZone::Global, ContextZone::Enterprise],
        continuity_visibilities: vec![
            MemoryVisibility::Workforce,
            MemoryVisibility::SpecialistOnly,
        ],
        injection_profile: InjectionProfile::SpecialistScoped,
    }
}

fn narrow_permissions(a: &AgentPermissions, b: &AgentPermissions) -> AgentPermissions {
    let network = match (&a.network, &b.network) {
        (NetworkScope::None, _) | (_, NetworkScope::None) => NetworkScope::None,
        (NetworkScope::Restricted, _) | (_, NetworkScope::Restricted) => NetworkScope::Restricted,
        (NetworkScope::Open, NetworkScope::Open) => NetworkScope::Open,
    };
    let filesystem = match (&a.filesystem, &b.filesystem) {
        (FilesystemScope::ReadOnly, _) | (_, FilesystemScope::ReadOnly) => {
            FilesystemScope::ReadOnly
        }
        (FilesystemScope::IsolatedWrite, _) | (_, FilesystemScope::IsolatedWrite) => {
            FilesystemScope::IsolatedWrite
        }
        (FilesystemScope::FullAccess, FilesystemScope::FullAccess) => FilesystemScope::FullAccess,
    };
    let execution = match (&a.execution, &b.execution) {
        (ExecutionMode::SandboxOnly, _) | (_, ExecutionMode::SandboxOnly) => {
            ExecutionMode::SandboxOnly
        }
        (ExecutionMode::HostAllowed, ExecutionMode::HostAllowed) => ExecutionMode::HostAllowed,
    };

    let mut denied: BTreeSet<String> = a.denied_tools.iter().cloned().collect();
    denied.extend(b.denied_tools.iter().cloned());

    let mut require_approval: BTreeSet<String> = a.require_approval_tools.iter().cloned().collect();
    require_approval.extend(b.require_approval_tools.iter().cloned());

    let auto_approve: Vec<String> = a
        .auto_approve_tools
        .iter()
        .filter(|t| !denied.contains(*t) && !require_approval.contains(*t))
        .cloned()
        .collect();

    AgentPermissions {
        network,
        filesystem,
        execution,
        auto_approve_tools: auto_approve,
        require_approval_tools: require_approval.into_iter().collect(),
        denied_tools: denied.into_iter().collect(),
    }
}

fn strip_denied_tools(allowed: &mut BTreeSet<String>, denied_patterns: &[String]) {
    if denied_patterns.is_empty() {
        return;
    }
    allowed.retain(|tool| {
        !denied_patterns
            .iter()
            .any(|pattern| tool_glob_matches(pattern, tool))
    });
}

fn tool_glob_matches(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.trim().to_ascii_lowercase().chars().collect();
    let t: Vec<char> = text.trim().to_ascii_lowercase().chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_idx: Option<usize> = None;
    let mut match_idx: usize = 0;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_idx = Some(pi);
            match_idx = ti;
            pi += 1;
        } else if let Some(s_idx) = star_idx {
            pi = s_idx + 1;
            match_idx += 1;
            ti = match_idx;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}
