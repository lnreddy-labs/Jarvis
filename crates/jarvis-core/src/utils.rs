//! Pure string parsing and URL construction helpers shared across `jarvisd` layers.

/// Constructs a UI deep-link URL such as `{ui_base_url}/?thread={thread_id}&tab={tab}`.
pub fn build_action_url(
    ui_base_url: &str,
    thread_id: Option<&str>,
    tab: Option<&str>,
) -> String {
    let base = ui_base_url.trim().trim_end_matches('/');
    let thread = thread_id.map(str::trim).filter(|s| !s.is_empty());
    let tab = tab.map(str::trim).filter(|s| !s.is_empty());

    let mut params: Vec<String> = Vec::new();
    if let Some(tid) = thread {
        params.push(format!("thread={tid}"));
    }
    if let Some(t) = tab {
        params.push(format!("tab={t}"));
    }

    if params.is_empty() {
        format!("{base}/")
    } else {
        format!("{base}/?{}", params.join("&"))
    }
}

/// Parses a leading `@<agent-id>` prefix against the loaded agent IDs (case-insensitive).
/// Returns `(canonical_agent_id, remaining_prompt)` only when the token immediately after `@`
/// exactly matches a loaded agent ID and is followed by whitespace, `:`, `,`, or end-of-string
/// (never mistaking `@file/path` or `@Cargo.toml` for an agent).
pub fn parse_leading_agent_mention<'a>(
    content: &'a str,
    loaded_agent_ids: &[String],
) -> Option<(String, &'a str)> {
    let trimmed = content.trim_start();
    let after_at = trimmed.strip_prefix('@')?;
    let mut end = 0;
    for (idx, ch) in after_at.char_indices() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            end = idx + ch.len_utf8();
        } else {
            break;
        }
    }
    if end == 0 {
        return None;
    }
    let token = &after_at[..end];
    let rest = &after_at[end..];
    // Reject file/path references like `@crates/foo` or `@foo.rs`
    if let Some(next_ch) = rest.chars().next() {
        if !next_ch.is_whitespace() && next_ch != ':' && next_ch != ',' {
            return None;
        }
    }
    let matched = loaded_agent_ids
        .iter()
        .find(|id| id.eq_ignore_ascii_case(token))?
        .clone();
    let cleaned_rest = rest
        .trim_start_matches(|c: char| c == ':' || c == ',')
        .trim_start();
    Some((matched, cleaned_rest))
}

/// Parses a leading `/swarm <goal>` chat command (case-insensitive).
/// Returns `Some(goal)` when a non-empty goal is provided after `/swarm`.
pub fn parse_swarm_slash_command(content: &str) -> Option<String> {
    let trimmed = content.trim();
    if trimmed.len() < 7 {
        return None;
    }
    let prefix = trimmed.get(..6)?;
    if !prefix.eq_ignore_ascii_case("/swarm") {
        return None;
    }
    let rest = &trimmed[6..];
    let first = rest.chars().next()?;
    if !first.is_whitespace() {
        return None;
    }
    let goal = rest.trim();
    if goal.is_empty() {
        None
    } else {
        Some(goal.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_action_url_formats_deep_links_cleanly() {
        assert_eq!(
            build_action_url("http://127.0.0.1:5173/", Some("thread-42"), Some("approvals")),
            "http://127.0.0.1:5173/?thread=thread-42&tab=approvals"
        );
        assert_eq!(
            build_action_url("http://127.0.0.1:5173", Some("thread-42"), Some("browser")),
            "http://127.0.0.1:5173/?thread=thread-42&tab=browser"
        );
        assert_eq!(
            build_action_url("http://127.0.0.1:5173", None, Some("approvals")),
            "http://127.0.0.1:5173/?tab=approvals"
        );
        assert_eq!(
            build_action_url("http://127.0.0.1:5173/", None, None),
            "http://127.0.0.1:5173/"
        );
    }

    #[test]
    fn parse_leading_agent_mention_matches_loaded_agents_and_ignores_paths() {
        let agents = vec![
            "jarvis".to_string(),
            "github-reviewer".to_string(),
            "vuln-triage".to_string(),
        ];
        assert_eq!(
            parse_leading_agent_mention("@github-reviewer check PR #42", &agents),
            Some(("github-reviewer".to_string(), "check PR #42"))
        );
        assert_eq!(
            parse_leading_agent_mention("  @GITHUB-REVIEWER: inspect diff", &agents),
            Some(("github-reviewer".to_string(), "inspect diff"))
        );
        assert_eq!(
            parse_leading_agent_mention("@vuln-triage", &agents),
            Some(("vuln-triage".to_string(), ""))
        );
        assert_eq!(
            parse_leading_agent_mention("@github-reviewer/README.md check this", &agents),
            None
        );
        assert_eq!(
            parse_leading_agent_mention("@jarvis.toml check config", &agents),
            None
        );
        assert_eq!(
            parse_leading_agent_mention("@unknown-agent hello", &agents),
            None
        );
    }

    #[test]
    fn parse_swarm_slash_command_parses_goal_cleanly() {
        assert_eq!(
            parse_swarm_slash_command("/swarm Build auth and tests"),
            Some("Build auth and tests".to_string())
        );
        assert_eq!(
            parse_swarm_slash_command("  /SWARM\nShip v2  "),
            Some("Ship v2".to_string())
        );
        assert_eq!(parse_swarm_slash_command("/swarm"), None);
        assert_eq!(parse_swarm_slash_command("/swarm   "), None);
        assert_eq!(parse_swarm_slash_command("/swarming hello"), None);
    }
}
