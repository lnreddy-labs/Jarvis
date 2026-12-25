use chrono::{DateTime, Duration, Local, Utc};
use jarvis_core::{ContinuityMemory, MemoryCategory, MemoryStatus, TemporalCue};

/// Compute category-specific exponential decay recency score in `[0.0, 1.0]`.
///
/// - Pinned memories never decay (`1.0`).
/// - `Identity` and `Procedural` decay near-zero (multi-year / 1-year half-lives).
/// - `Semantic` decays slowly (90-day half-life).
/// - `Episodic` decays moderately (21-day half-life).
/// - Active `Goal` items stay high-recency so open loops never fade silently.
pub fn recency_score(memory: &ContinuityMemory, now: DateTime<Utc>) -> f32 {
    if memory.pinned {
        return 1.0;
    }

    let ref_ts = match memory.last_accessed_at {
        Some(accessed) if accessed > memory.observed_at => accessed,
        _ => memory.observed_at.max(memory.updated_at),
    };
    let age_secs = (now - ref_ts).num_seconds().max(0) as f32;
    let age_days = age_secs / 86_400.0;

    let (half_life_days, floor) = match memory.category {
        MemoryCategory::Identity => (3650.0_f32, 0.85_f32),
        MemoryCategory::Procedural => (365.0_f32, 0.70_f32),
        MemoryCategory::Semantic => (90.0_f32, 0.25_f32),
        MemoryCategory::Episodic => (21.0_f32, 0.15_f32),
        MemoryCategory::Goal => (180.0_f32, 0.50_f32),
    };

    let decayed = 0.5_f32.powf(age_days / half_life_days);
    decayed.clamp(floor, 1.0)
}

/// Compute inverse urgency boost in `[0.0, 1.0]` for active goals / open loops / waiting-on items.
///
/// Score rises as `due_at` approaches (peaking at `1.0` when overdue) OR when an untouched open
/// loop ages past `open_loop_stale_days`.
pub fn urgency_score(
    memory: &ContinuityMemory,
    now: DateTime<Utc>,
    open_loop_stale_days: u32,
) -> f32 {
    if memory.status != MemoryStatus::Active {
        return 0.0;
    }

    let is_loop = memory.category == MemoryCategory::Goal
        || matches!(
            memory.subtype.trim().to_ascii_lowercase().as_str(),
            "open_loop" | "waiting_on" | "commitment" | "deadline"
        );
    if !is_loop {
        return 0.0;
    }

    let deadline_urgency = match memory.due_at {
        Some(due) => {
            let secs_until = (due - now).num_seconds();
            if secs_until <= 0 {
                1.0
            } else {
                let hours_until = secs_until as f32 / 3600.0;
                if hours_until <= 24.0 {
                    0.92
                } else if hours_until <= 72.0 {
                    0.76
                } else if hours_until <= 168.0 {
                    0.56
                } else {
                    let days_until = hours_until / 24.0;
                    (0.35 / (1.0 + days_until / 14.0)).clamp(0.10, 0.35)
                }
            }
        }
        None => 0.0,
    };

    let age_days = ((now - memory.updated_at).num_seconds().max(0) as f32) / 86_400.0;
    let stale_threshold = open_loop_stale_days.max(1) as f32;
    let stale_urgency = if age_days >= stale_threshold {
        let extra_ratio = (age_days - stale_threshold) / stale_threshold;
        (0.60 + 0.15 * extra_ratio).clamp(0.60, 0.94)
    } else {
        0.22
    };

    deadline_urgency.max(stale_urgency).clamp(0.0, 1.0)
}

/// Build the per-turn `TemporalCue` summarizing local time, gap since last interaction,
/// stale open loops, and upcoming/overdue deadlines.
pub fn build_temporal_cue(
    now: DateTime<Utc>,
    last_interaction_ts: Option<DateTime<Utc>>,
    open_loops: &[ContinuityMemory],
    open_loop_stale_days: u32,
) -> TemporalCue {
    let local_now = now.with_timezone(&Local);
    let local_time_label = local_now.format("%A, %Y-%m-%d %H:%M").to_string();

    let hours_since_last_interaction = last_interaction_ts.map(|ts| {
        let secs = (now - ts).num_seconds().max(0) as f32;
        ((secs / 3600.0) * 10.0).round() / 10.0
    });

    let stale_cutoff = now - Duration::days(open_loop_stale_days.max(1) as i64);
    let deadline_horizon = now + Duration::days(3);

    let mut stale_open_loops_count = 0usize;
    let mut upcoming_deadlines_count = 0usize;

    for loop_mem in open_loops {
        if loop_mem.status != MemoryStatus::Active {
            continue;
        }
        if loop_mem.updated_at <= stale_cutoff {
            stale_open_loops_count += 1;
        }
        if let Some(due) = loop_mem.due_at {
            if due <= deadline_horizon {
                upcoming_deadlines_count += 1;
            }
        }
    }

    TemporalCue {
        local_time_label,
        hours_since_last_interaction,
        stale_open_loops_count,
        upcoming_deadlines_count,
    }
}

/// Format a concise human-readable relative deadline tag (e.g. `"OVERDUE"`, `"due in 5h"`, `"due 2026-05-01"`).
pub fn format_deadline_label(due_at: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let diff = due_at - now;
    if diff.num_seconds() <= 0 {
        let overdue_hours = (-diff.num_seconds()) / 3600;
        if overdue_hours < 24 {
            format!("OVERDUE ({}h)", overdue_hours.max(1))
        } else {
            format!("OVERDUE ({}d)", overdue_hours / 24)
        }
    } else if diff.num_hours() < 24 {
        format!("due in {}h", diff.num_hours().max(1))
    } else if diff.num_days() <= 7 {
        format!("due in {}d", diff.num_days())
    } else {
        format!("due {}", due_at.format("%Y-%m-%d"))
    }
}
