use crate::db::Database;
use jarvis_core::{ActionCategory, RiskLevel, StandingRuleRecord};

/// Case-insensitive glob matcher supporting `*` (0+ chars) and `?` (1 char).
pub fn glob_matches(pattern: &str, text: &str) -> bool {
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

/// Searches active, non-expired SQLite `standing_rules` for a matching rule.
/// Increments `match_count` and `last_matched_at` when a rule matches.
pub fn find_matching_standing_rule(
    db: &Database,
    agent_id: &str,
    tool_name: &str,
    category: ActionCategory,
    risk: RiskLevel,
    target_resource: Option<&str>,
) -> Option<StandingRuleRecord> {
    let rules = db.list_standing_rules(Some(agent_id), true).ok()?;
    for rule in rules {
        if risk > rule.max_risk {
            continue;
        }
        if let Some(cat) = rule.category {
            if cat != category {
                continue;
            }
        }
        if !glob_matches(&rule.tool_pattern, tool_name) {
            continue;
        }
        if let Some(ref res_pat) = rule.resource_pattern {
            let Some(res) = target_resource else {
                continue;
            };
            if !glob_matches(res_pat, res) {
                continue;
            }
        }
        let _ = db.record_standing_rule_match(&rule.id);
        return Some(rule);
    }
    None
}
