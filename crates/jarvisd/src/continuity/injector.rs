use crate::continuity::summarizer::estimate_tokens;
use crate::continuity::temporal::format_deadline_label;
use chrono::{DateTime, Utc};
use jarvis_core::{
    InjectionProfile, LiveOperationalSummary, RenderedContextInjection, ResolvedContext,
    ScoredMemory,
};

/// Render a `ResolvedContext` into a strictly token-budgeted prompt injection block tailored to
/// the requested `InjectionProfile`.
///
/// Guarantees:
/// - `token_estimate <= budget_tokens` (using `chars / 4` estimator)
/// - Returns an empty `prompt_block` (zero noise!) when there is no substantive continuity state
/// - Records ONLY the `memory_ids` and `snapshot_keys` actually emitted into `prompt_block`
pub fn render_injection(
    resolved: &ResolvedContext,
    profile: InjectionProfile,
    budget_tokens: usize,
    since_ts: Option<DateTime<Utc>>,
) -> RenderedContextInjection {
    if budget_tokens == 0 {
        return RenderedContextInjection {
            prompt_block: String::new(),
            token_estimate: 0,
            memory_ids: Vec::new(),
            snapshot_keys: Vec::new(),
            profile,
            latency_ms: resolved.resolution_ms,
            provenance_id: None,
        };
    }

    match profile {
        InjectionProfile::OrchestratorFull => {
            render_orchestrator_full(resolved, budget_tokens)
        }
        InjectionProfile::OrchestratorDelta => {
            render_orchestrator_delta(resolved, budget_tokens, since_ts)
        }
        InjectionProfile::SpecialistScoped => {
            render_specialist_scoped(resolved, budget_tokens)
        }
        InjectionProfile::SwarmWorkerMinimal => {
            render_swarm_worker_minimal(resolved, budget_tokens)
        }
        InjectionProfile::SpokenExecutive => {
            render_spoken_executive(resolved, budget_tokens)
        }
    }
}

struct BudgetBuilder {
    out: String,
    budget_tokens: usize,
    memory_ids: Vec<String>,
    snapshot_keys: Vec<String>,
}

impl BudgetBuilder {
    fn new(budget_tokens: usize) -> Self {
        Self {
            out: String::new(),
            budget_tokens,
            memory_ids: Vec::new(),
            snapshot_keys: Vec::new(),
        }
    }

    fn remaining_tokens(&self) -> usize {
        self.budget_tokens.saturating_sub(estimate_tokens(&self.out))
    }

    fn try_push_str(&mut self, chunk: &str) -> bool {
        if chunk.is_empty() {
            return true;
        }
        let next_chars = self.out.chars().count() + chunk.chars().count();
        let next_tokens = (next_chars + 3) / 4;
        if next_tokens <= self.budget_tokens {
            self.out.push_str(chunk);
            true
        } else {
            false
        }
    }

    fn push_truncated_if_room(&mut self, prefix: &str, body: &str, suffix: &str) -> bool {
        let full = format!("{prefix}{body}{suffix}");
        if self.try_push_str(&full) {
            return true;
        }
        let rem = self.remaining_tokens();
        let overhead_tokens = estimate_tokens(prefix) + estimate_tokens(suffix) + 2;
        if rem <= overhead_tokens + 6 {
            return false;
        }
        let max_body_chars = (rem - overhead_tokens) * 4;
        let truncated = truncate_at_boundary(body, max_body_chars);
        if truncated.is_empty() {
            return false;
        }
        let clipped = format!("{prefix}{truncated}…{suffix}");
        self.try_push_str(&clipped)
    }

    fn finish(mut self, profile: InjectionProfile, latency_ms: u64) -> RenderedContextInjection {
        let trimmed = self.out.trim_end().to_string();
        let clamped = if estimate_tokens(&trimmed) > self.budget_tokens {
            truncate_at_boundary(&trimmed, self.budget_tokens * 4)
        } else {
            trimmed
        };
        let token_estimate = estimate_tokens(&clamped);
        self.memory_ids.dedup();
        self.snapshot_keys.dedup();

        RenderedContextInjection {
            prompt_block: clamped,
            token_estimate,
            memory_ids: self.memory_ids,
            snapshot_keys: self.snapshot_keys,
            profile,
            latency_ms,
            provenance_id: None,
        }
    }
}

fn has_live_items(live: &LiveOperationalSummary) -> bool {
    live.open_tasks_count > 0
        || !live.overdue_tasks.is_empty()
        || !live.due_soon_tasks.is_empty()
        || !live.active_missions.is_empty()
        || live.pending_approvals_count > 0
        || live.pending_clarifications_count > 0
}

fn has_urgent_live_items(live: &LiveOperationalSummary) -> bool {
    !live.overdue_tasks.is_empty()
        || live.pending_approvals_count > 0
        || live.pending_clarifications_count > 0
}

fn render_orchestrator_full(
    resolved: &ResolvedContext,
    budget_tokens: usize,
) -> RenderedContextInjection {
    let has_content = !resolved.snapshots.is_empty()
        || !resolved.open_loops.is_empty()
        || !resolved.memories.is_empty()
        || !resolved.entities.is_empty()
        || has_live_items(&resolved.live_overlay);

    if !has_content {
        return empty_rendered(InjectionProfile::OrchestratorFull, resolved.resolution_ms);
    }

    let now = Utc::now();
    let mut b = BudgetBuilder::new(budget_tokens);
    let _ = b.try_push_str(&format!(
        "## Continuity Context (zone: {})\n",
        resolved.zone.as_str()
    ));

    // Temporal cue line
    let mut temporal_parts = vec![format!("Local time: {}", resolved.temporal.local_time_label)];
    if let Some(hrs) = resolved.temporal.hours_since_last_interaction {
        if hrs >= 0.5 {
            temporal_parts.push(format!("{hrs:.1}h since last turn"));
        }
    }
    if resolved.temporal.stale_open_loops_count > 0 {
        temporal_parts.push(format!(
            "{} stale open loop(s)",
            resolved.temporal.stale_open_loops_count
        ));
    }
    if resolved.temporal.upcoming_deadlines_count > 0 {
        temporal_parts.push(format!(
            "{} upcoming/overdue deadline(s)",
            resolved.temporal.upcoming_deadlines_count
        ));
    }
    let _ = b.push_truncated_if_room("_", &temporal_parts.join(" · "), "_\n");

    // Live operational overlay
    if has_live_items(&resolved.live_overlay) {
        let mut live_lines = Vec::new();
        if resolved.live_overlay.open_tasks_count > 0 {
            live_lines.push(format!(
                "- Open tasks: {}",
                resolved.live_overlay.open_tasks_count
            ));
        }
        if !resolved.live_overlay.overdue_tasks.is_empty() {
            live_lines.push(format!(
                "- Overdue tasks: {}",
                resolved.live_overlay.overdue_tasks.join("; ")
            ));
        }
        if !resolved.live_overlay.due_soon_tasks.is_empty() {
            live_lines.push(format!(
                "- Due soon: {}",
                resolved.live_overlay.due_soon_tasks.join("; ")
            ));
        }
        if !resolved.live_overlay.active_missions.is_empty() {
            live_lines.push(format!(
                "- Active missions: {}",
                resolved.live_overlay.active_missions.join("; ")
            ));
        }
        if resolved.live_overlay.pending_approvals_count > 0 {
            live_lines.push(format!(
                "- Pending approvals: {}",
                resolved.live_overlay.pending_approvals_count
            ));
        }
        if resolved.live_overlay.pending_clarifications_count > 0 {
            live_lines.push(format!(
                "- Pending clarifications: {}",
                resolved.live_overlay.pending_clarifications_count
            ));
        }
        if !live_lines.is_empty() && b.try_push_str("\n### Live State\n") {
            for line in live_lines {
                if !b.push_truncated_if_room("", &line, "\n") {
                    break;
                }
            }
        }
    }

    // Open Loops & Commitments (prioritized high so deadlines are never truncated first)
    if !resolved.open_loops.is_empty() && b.try_push_str("\n### Open Loops & Commitments\n") {
        for item in &resolved.open_loops {
            let line = format_open_loop_line(item, now);
            if b.push_truncated_if_room("- ", &line, "\n") {
                b.memory_ids.push(item.memory.id.clone());
            } else {
                break;
            }
        }
    }

    // Materialized Rolling Snapshots
    if !resolved.snapshots.is_empty() && b.remaining_tokens() > 30 {
        if b.try_push_str("\n### Continuity Snapshots\n") {
            for snap in &resolved.snapshots {
                let header = format!("**{}**: ", snap.snapshot_key);
                let compact = snap.content_md.trim();
                if b.push_truncated_if_room(&header, compact, "\n") {
                    b.snapshot_keys.push(snap.snapshot_key.clone());
                } else {
                    break;
                }
            }
        }
    }

    // Relevant Memories & Decisions
    if !resolved.memories.is_empty() && b.remaining_tokens() > 24 {
        if b.try_push_str("\n### Relevant Memories & Decisions\n") {
            for item in &resolved.memories {
                let line = format_memory_line(item);
                if b.push_truncated_if_room("- ", &line, "\n") {
                    b.memory_ids.push(item.memory.id.clone());
                } else {
                    break;
                }
            }
        }
    }

    // Matched Entities
    if !resolved.entities.is_empty() && b.remaining_tokens() > 16 {
        let names: Vec<String> = resolved
            .entities
            .iter()
            .take(8)
            .map(|e| format!("{} ({})", e.name, e.kind))
            .collect();
        let _ = b.push_truncated_if_room("\n### Referenced Entities\n", &names.join(", "), "\n");
    }

    b.finish(InjectionProfile::OrchestratorFull, resolved.resolution_ms)
}

fn render_orchestrator_delta(
    resolved: &ResolvedContext,
    budget_tokens: usize,
    since_ts: Option<DateTime<Utc>>,
) -> RenderedContextInjection {
    let now = Utc::now();

    let delta_snapshots: Vec<_> = resolved
        .snapshots
        .iter()
        .filter(|s| since_ts.map_or(true, |ts| s.updated_at >= ts))
        .collect();

    let delta_loops: Vec<&ScoredMemory> = resolved
        .open_loops
        .iter()
        .filter(|s| {
            since_ts.map_or(true, |ts| {
                s.memory.updated_at >= ts || s.urgency_score >= 0.75
            })
        })
        .collect();

    let delta_memories: Vec<&ScoredMemory> = resolved
        .memories
        .iter()
        .filter(|s| {
            since_ts.map_or(true, |ts| {
                s.memory.updated_at >= ts
                    || s.memory.observed_at >= ts
                    || s.fts_score >= 0.35
                    || s.entity_score >= 0.5
            })
        })
        .collect();

    let has_urgent_live = has_urgent_live_items(&resolved.live_overlay);

    if delta_snapshots.is_empty()
        && delta_loops.is_empty()
        && delta_memories.is_empty()
        && !has_urgent_live
    {
        return empty_rendered(InjectionProfile::OrchestratorDelta, resolved.resolution_ms);
    }

    let mut b = BudgetBuilder::new(budget_tokens);
    let _ = b.try_push_str(&format!(
        "## Continuity Delta (zone: {})\n",
        resolved.zone.as_str()
    ));

    if has_urgent_live {
        let mut alerts = Vec::new();
        if !resolved.live_overlay.overdue_tasks.is_empty() {
            alerts.push(format!(
                "Overdue: {}",
                resolved.live_overlay.overdue_tasks.join("; ")
            ));
        }
        if resolved.live_overlay.pending_approvals_count > 0 {
            alerts.push(format!(
                "{} pending approval(s)",
                resolved.live_overlay.pending_approvals_count
            ));
        }
        if resolved.live_overlay.pending_clarifications_count > 0 {
            alerts.push(format!(
                "{} pending clarification(s)",
                resolved.live_overlay.pending_clarifications_count
            ));
        }
        let _ = b.push_truncated_if_room("- **Live alerts**: ", &alerts.join(" · "), "\n");
    }

    for item in delta_loops.into_iter().take(5) {
        let line = format_open_loop_line(item, now);
        if b.push_truncated_if_room("- [open_loop] ", &line, "\n") {
            b.memory_ids.push(item.memory.id.clone());
        } else {
            break;
        }
    }

    for item in delta_memories.into_iter().take(8) {
        let line = format_memory_line(item);
        if b.push_truncated_if_room("- ", &line, "\n") {
            b.memory_ids.push(item.memory.id.clone());
        } else {
            break;
        }
    }

    for snap in delta_snapshots.into_iter().take(2) {
        let prefix = format!("- [snapshot:{}] ", snap.snapshot_key);
        if b.push_truncated_if_room(&prefix, &compact_inline(&snap.content_md), "\n") {
            b.snapshot_keys.push(snap.snapshot_key.clone());
        } else {
            break;
        }
    }

    b.finish(InjectionProfile::OrchestratorDelta, resolved.resolution_ms)
}

fn render_specialist_scoped(
    resolved: &ResolvedContext,
    budget_tokens: usize,
) -> RenderedContextInjection {
    let has_content = !resolved.snapshots.is_empty()
        || !resolved.open_loops.is_empty()
        || !resolved.memories.is_empty()
        || !resolved.entities.is_empty();

    if !has_content {
        return empty_rendered(InjectionProfile::SpecialistScoped, resolved.resolution_ms);
    }

    let now = Utc::now();
    let mut b = BudgetBuilder::new(budget_tokens);
    let _ = b.try_push_str(&format!(
        "## Scoped Continuity Context (zone: {})\n",
        resolved.zone.as_str()
    ));

    if !resolved.snapshots.is_empty() && b.try_push_str("\n### Domain & Project Snapshots\n") {
        for snap in &resolved.snapshots {
            let prefix = format!("**{}**: ", snap.snapshot_key);
            if b.push_truncated_if_room(&prefix, snap.content_md.trim(), "\n") {
                b.snapshot_keys.push(snap.snapshot_key.clone());
            } else {
                break;
            }
        }
    }

    if !resolved.memories.is_empty() && b.try_push_str("\n### Relevant Facts, Decisions & Conventions\n") {
        for item in &resolved.memories {
            let line = format_memory_line(item);
            if b.push_truncated_if_room("- ", &line, "\n") {
                b.memory_ids.push(item.memory.id.clone());
            } else {
                break;
            }
        }
    }

    if !resolved.open_loops.is_empty() && b.try_push_str("\n### Open Loops in Scope\n") {
        for item in &resolved.open_loops {
            let line = format_open_loop_line(item, now);
            if b.push_truncated_if_room("- ", &line, "\n") {
                b.memory_ids.push(item.memory.id.clone());
            } else {
                break;
            }
        }
    }

    if !resolved.entities.is_empty() && b.remaining_tokens() > 16 {
        let names: Vec<String> = resolved
            .entities
            .iter()
            .take(6)
            .map(|e| format!("{} ({})", e.name, e.kind))
            .collect();
        let _ = b.push_truncated_if_room("\n### Entities\n", &names.join(", "), "\n");
    }

    b.finish(InjectionProfile::SpecialistScoped, resolved.resolution_ms)
}

fn render_swarm_worker_minimal(
    resolved: &ResolvedContext,
    budget_tokens: usize,
) -> RenderedContextInjection {
    // Defense-in-depth: double-filter to Workforce visibility + non-Personal + Semantic/Procedural
    let safe_memories: Vec<&ScoredMemory> = resolved
        .memories
        .iter()
        .filter(|s| {
            s.memory.zone != jarvis_core::ContextZone::Personal
                && s.memory.visibility == jarvis_core::MemoryVisibility::Workforce
                && matches!(
                    s.memory.category,
                    jarvis_core::MemoryCategory::Semantic | jarvis_core::MemoryCategory::Procedural
                )
        })
        .collect();

    let safe_snapshots: Vec<_> = resolved
        .snapshots
        .iter()
        .filter(|s| {
            s.zone != jarvis_core::ContextZone::Personal && s.snapshot_key.starts_with("project:")
        })
        .collect();

    if safe_memories.is_empty() && safe_snapshots.is_empty() {
        return empty_rendered(InjectionProfile::SwarmWorkerMinimal, resolved.resolution_ms);
    }

    let mut b = BudgetBuilder::new(budget_tokens);
    let _ = b.try_push_str("## Shared Project Conventions & Context\n");

    for snap in safe_snapshots.into_iter().take(1) {
        let prefix = format!("**{}**: ", snap.snapshot_key);
        if b.push_truncated_if_room(&prefix, &compact_inline(&snap.content_md), "\n") {
            b.snapshot_keys.push(snap.snapshot_key.clone());
        }
    }

    for item in safe_memories.into_iter().take(10) {
        let line = format!(
            "[{}] {}: {}",
            item.memory.category.as_str(),
            item.memory.title,
            compact_inline(&item.memory.content)
        );
        if b.push_truncated_if_room("- ", &line, "\n") {
            b.memory_ids.push(item.memory.id.clone());
        } else {
            break;
        }
    }

    b.finish(InjectionProfile::SwarmWorkerMinimal, resolved.resolution_ms)
}

fn render_spoken_executive(
    resolved: &ResolvedContext,
    budget_tokens: usize,
) -> RenderedContextInjection {
    let has_content = !resolved.open_loops.is_empty()
        || !resolved.memories.is_empty()
        || !resolved.snapshots.is_empty()
        || has_live_items(&resolved.live_overlay);

    if !has_content {
        return empty_rendered(InjectionProfile::SpokenExecutive, resolved.resolution_ms);
    }

    let now = Utc::now();
    let mut b = BudgetBuilder::new(budget_tokens);
    let _ = b.try_push_str("## Spoken Continuity Brief\n");
    let _ = b.push_truncated_if_room(
        "Current local time is ",
        &resolved.temporal.local_time_label,
        ".\n",
    );

    if has_live_items(&resolved.live_overlay) {
        let mut live_bits = Vec::new();
        if !resolved.live_overlay.overdue_tasks.is_empty() {
            live_bits.push(format!(
                "overdue tasks: {}",
                resolved.live_overlay.overdue_tasks.join(", ")
            ));
        }
        if resolved.live_overlay.pending_approvals_count > 0 {
            live_bits.push(format!(
                "{} approvals waiting",
                resolved.live_overlay.pending_approvals_count
            ));
        }
        if resolved.live_overlay.pending_clarifications_count > 0 {
            live_bits.push(format!(
                "{} clarifications waiting",
                resolved.live_overlay.pending_clarifications_count
            ));
        }
        if !resolved.live_overlay.active_missions.is_empty() {
            live_bits.push(format!(
                "active missions: {}",
                resolved.live_overlay.active_missions.join(", ")
            ));
        }
        if !live_bits.is_empty() {
            let _ = b.push_truncated_if_room("- Right now: ", &live_bits.join("; "), ".\n");
        }
    }

    for item in resolved.open_loops.iter().take(3) {
        let due = item
            .memory
            .due_at
            .map(|d| format!(" ({})", format_deadline_label(d, now)))
            .unwrap_or_default();
        let line = format!("{}{}", item.memory.title, due);
        if b.push_truncated_if_room("- Open loop: ", &line, "\n") {
            b.memory_ids.push(item.memory.id.clone());
        } else {
            break;
        }
    }

    for item in resolved.memories.iter().take(4) {
        let line = format!(
            "{}: {}",
            item.memory.title,
            compact_inline(&item.memory.content)
        );
        if b.push_truncated_if_room("- ", &line, "\n") {
            b.memory_ids.push(item.memory.id.clone());
        } else {
            break;
        }
    }

    b.finish(InjectionProfile::SpokenExecutive, resolved.resolution_ms)
}

fn empty_rendered(profile: InjectionProfile, latency_ms: u64) -> RenderedContextInjection {
    RenderedContextInjection {
        prompt_block: String::new(),
        token_estimate: 0,
        memory_ids: Vec::new(),
        snapshot_keys: Vec::new(),
        profile,
        latency_ms,
        provenance_id: None,
    }
}

fn format_open_loop_line(item: &ScoredMemory, now: DateTime<Utc>) -> String {
    let due_str = item
        .memory
        .due_at
        .map(|d| format!(" [{}]", format_deadline_label(d, now)))
        .unwrap_or_default();
    let scope_str = if item.memory.scope != "global" {
        format!(" ({})", item.memory.scope)
    } else {
        String::new()
    };
    format!(
        "{}{}{}: {}",
        item.memory.title,
        due_str,
        scope_str,
        compact_inline(&item.memory.content)
    )
}

fn format_memory_line(item: &ScoredMemory) -> String {
    let scope_part = if item.memory.scope != "global" {
        format!(" · {}", item.memory.scope)
    } else {
        String::new()
    };
    let pin_mark = if item.memory.pinned { "★ " } else { "" };
    format!(
        "{}[{}{}] {}: {}",
        pin_mark,
        item.memory.category.as_str(),
        scope_part,
        item.memory.title,
        compact_inline(&item.memory.content)
    )
}

fn compact_inline(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate_at_boundary(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max_chars).collect();
    if let Some(pos) = out.rfind(|c: char| c.is_whitespace()) {
        if pos > max_chars / 2 {
            out.truncate(pos);
        }
    }
    out.trim_end().to_string()
}
