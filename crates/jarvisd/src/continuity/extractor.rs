use crate::continuity::collector::{is_secret_only_text, sanitize_text, slugify_scope, NormalizedSignal};
use crate::continuity::ports::ContinuityLlmPort;
use crate::db::Database;
use anyhow::{anyhow, Result};
use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use jarvis_core::{ContinuityConfig, MemoryCategory, MemoryVisibility};
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashSet;
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct ExtractedMemoryCandidate {
    pub category: MemoryCategory,
    pub subtype: String,
    pub title: String,
    pub content: String,
    pub tags: Vec<String>,
    pub confidence: f32,
    pub salience: f32,
    pub visibility: Option<MemoryVisibility>,
    pub due_at: Option<DateTime<Utc>>,
    pub pinned: bool,
    pub supersedes_hint: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ExtractedEntityCandidate {
    pub slug: String,
    pub kind: String,
    pub name: String,
    pub aliases: Vec<String>,
    pub summary: String,
}

#[derive(Debug, Clone, Default)]
pub struct ExtractionBatch {
    pub memories: Vec<ExtractedMemoryCandidate>,
    pub entities: Vec<ExtractedEntityCandidate>,
    pub resolved_loop_titles: Vec<String>,
    pub used_llm: bool,
}

/// Hybrid extraction entry point: runs fast deterministic rules first, then optionally enriches
/// via `ContinuityLlmPort` when enabled and within rate limits.
pub async fn extract_with_optional_llm(
    db: &Arc<Database>,
    llm: Option<&dyn ContinuityLlmPort>,
    signal_id: Option<&str>,
    signal: &NormalizedSignal,
    cfg: &ContinuityConfig,
) -> ExtractionBatch {
    let mut batch = extract_deterministic(signal);

    if !cfg.llm_extraction_enabled || signal.text.trim().len() < 30 {
        return batch;
    }

    let Some(llm_port) = llm else {
        return batch;
    };
    if !llm_port.is_available() {
        return batch;
    }

    // Enforce hourly LLM extraction rate limit atomically (counting ONLY LLM-invoked signals)
    let since = Utc::now() - Duration::hours(1);
    let max_per_hour = cfg.max_extractions_per_hour as usize;
    let signal_id_owned = signal_id.map(str::to_string);
    match db
        .write_blocking(move |db| {
            db.try_reserve_continuity_llm_slot(signal_id_owned.as_deref(), since, max_per_hour)
        })
        .await
    {
        Ok(true) => {}
        Ok(false) => {
            tracing::debug!(
                limit = cfg.max_extractions_per_hour,
                "Continuity LLM extraction rate-limited; using deterministic extraction"
            );
            return batch;
        }
        Err(err) => {
            tracing::warn!(
                error = %err,
                "Continuity LLM rate-limit check failed; using deterministic extraction"
            );
            return batch;
        }
    }

    let system_prompt = "You extract structured cross-session continuity memories from Jarvis interactions.\n\
        Return ONLY valid JSON matching:\n\
        {\n\
          \"memories\": [{\"category\": \"identity|episodic|semantic|goal|procedural\", \"subtype\": \"preference|decision|fact|open_loop|waiting_on|workflow|mission_outcome\", \"title\": \"concise <= 90 chars\", \"content\": \"clear factual summary\", \"tags\": [\"...\"], \"confidence\": 0.85, \"salience\": 0.75, \"due_at\": null, \"supersedes_hint\": null}],\n\
          \"entities\": [{\"kind\": \"person|project|repo|ticket|pr|service|topic\", \"name\": \"...\", \"aliases\": [], \"summary\": \"...\"}],\n\
          \"resolved_loop_titles\": [\"short title of any open loop completed in this signal\"]\n\
        }\n\
        Rules:\n\
        - NEVER include passwords, API keys, bearer tokens, or credentials.\n\
        - Only extract durable preferences, decisions, facts, commitments/open loops, or procedures.\n\
        - Skip small talk, transient tool output, and empty acknowledgments.\n\
        - Return empty arrays when nothing durable is present.";

    let user_content = format!(
        "source_kind: {}\nzone: {}\nscope: {}\ntitle: {}\ntext:\n{}",
        signal.source_kind,
        signal.zone.as_str(),
        signal.scope,
        signal.title.as_deref().unwrap_or(""),
        truncate_chars(&signal.text, 3500)
    );

    let call = tokio::time::timeout(
        std::time::Duration::from_secs(12),
        llm_port.complete_utility(system_prompt, &user_content),
    )
    .await;

    match call {
        Ok(Ok(Some(raw_json))) => match parse_llm_extraction_json(&raw_json) {
            Ok(llm_batch) => {
                merge_extraction_batches(&mut batch, llm_batch);
                batch.used_llm = true;
            }
            Err(err) => {
                tracing::debug!(
                    error = %err,
                    "Continuity LLM extractor returned malformed JSON; kept deterministic extraction"
                );
            }
        },
        Ok(Ok(None)) => {}
        Ok(Err(err)) => {
            tracing::debug!(
                error = %err,
                "Continuity fast-utility LLM extraction failed; kept deterministic extraction"
            );
        }
        Err(_) => {
            tracing::debug!(
                "Continuity fast-utility LLM extraction timed out; kept deterministic extraction"
            );
        }
    }

    batch
}

/// Deterministic, zero-LLM rule-based extractor covering preferences, decisions, open loops,
/// waiting-on/blocked items, procedural rules, clarifications, approvals, missions, and entities.
pub fn extract_deterministic(signal: &NormalizedSignal) -> ExtractionBatch {
    let mut batch = ExtractionBatch::default();

    // Always extract entities from text + title + scope
    let combined_for_entities = match signal.title.as_deref() {
        Some(t) if !t.is_empty() => format!("{t}\n{}", signal.text),
        _ => signal.text.clone(),
    };
    batch.entities = extract_entities_from_text(&combined_for_entities, &signal.scope);

    if signal.text.trim().is_empty() || signal.blocked_as_secret_only {
        return batch;
    }

    let source_lower = signal.source_kind.to_ascii_lowercase();

    // 1. Structured high-signal sources
    if source_lower.starts_with("clarification") {
        extract_clarification_signal(signal, &mut batch);
        return batch;
    }
    if source_lower.starts_with("approval") {
        extract_approval_signal(signal, &mut batch);
        return batch;
    }
    if source_lower.starts_with("mission") {
        extract_mission_signal(signal, &mut batch);
    }
    if source_lower.starts_with("task") {
        extract_task_signal(signal, &mut batch);
    }

    // 2. Sentence/line-level rule-based extraction
    // Strip fenced code blocks so code comments/examples are never scraped as memories.
    // For `agent_run_completed`, only scan the `User:` segment so assistant prose never
    // pollutes user preferences, procedural rules, or open loops.
    let stripped_text = strip_fenced_code_blocks(&signal.text);
    let cue_text = if source_lower == "agent_run_completed" {
        extract_user_segment(&stripped_text)
    } else {
        stripped_text
    };
    let segments = split_into_segments(&cue_text);
    let mut seen_titles: HashSet<String> = batch
        .memories
        .iter()
        .map(|m| m.title.to_ascii_lowercase())
        .collect();

    for seg in segments {
        let trimmed = seg.trim();
        if trimmed.len() < 12 {
            continue;
        }
        let clean = sanitize_text(trimmed);
        if is_secret_only_text(trimmed, &clean) {
            continue;
        }
        let lower = clean.to_ascii_lowercase();

        // Check completion / resolution cues first
        if let Some(resolved_title) = match_resolution_cue(&clean, &lower) {
            if !batch
                .resolved_loop_titles
                .iter()
                .any(|t| t.eq_ignore_ascii_case(&resolved_title))
            {
                batch.resolved_loop_titles.push(resolved_title);
            }
        }

        // Open loops / waiting on / blocked on / follow-ups
        if let Some((subtype, body)) = match_open_loop_cue(&clean, &lower) {
            let due_at = extract_due_hint(&lower, signal.occurred_at);
            let title = make_concise_title(&body, 88);
            let key = title.to_ascii_lowercase();
            if !title.is_empty() && seen_titles.insert(key) {
                batch.memories.push(ExtractedMemoryCandidate {
                    category: MemoryCategory::Goal,
                    subtype: subtype.to_string(),
                    title,
                    content: clean.clone(),
                    tags: collect_segment_tags(&clean, &["open-loop", subtype]),
                    confidence: 0.82,
                    salience: if due_at.is_some() { 0.88 } else { 0.80 },
                    visibility: None,
                    due_at,
                    pinned: false,
                    supersedes_hint: None,
                });
            }
            continue;
        }

        // Decisions (including supersession detection)
        if let Some((body, supersedes_hint)) = match_decision_cue(&clean, &lower) {
            let title = make_concise_title(&body, 88);
            let key = title.to_ascii_lowercase();
            if !title.is_empty() && seen_titles.insert(key) {
                batch.memories.push(ExtractedMemoryCandidate {
                    category: MemoryCategory::Episodic,
                    subtype: "decision".to_string(),
                    title,
                    content: clean.clone(),
                    tags: collect_segment_tags(&clean, &["decision"]),
                    confidence: 0.86,
                    salience: 0.84,
                    visibility: Some(MemoryVisibility::Workforce),
                    due_at: None,
                    pinned: false,
                    supersedes_hint,
                });
            }
            continue;
        }

        // Explicit preferences & identity
        if let Some(body) = match_preference_cue(&clean, &lower) {
            let title = make_concise_title(&body, 88);
            let key = title.to_ascii_lowercase();
            if !title.is_empty() && seen_titles.insert(key) {
                let supersedes_hint = extract_supersedes_hint(&clean, &lower);
                batch.memories.push(ExtractedMemoryCandidate {
                    category: MemoryCategory::Identity,
                    subtype: "preference".to_string(),
                    title,
                    content: clean.clone(),
                    tags: collect_segment_tags(&clean, &["preference"]),
                    confidence: 0.88,
                    salience: 0.85,
                    visibility: Some(MemoryVisibility::Orchestrator),
                    due_at: None,
                    pinned: false,
                    supersedes_hint,
                });
            }
            continue;
        }

        // Procedural rules / conventions / workflows
        if let Some(body) = match_procedural_cue(&clean, &lower) {
            let title = make_concise_title(&body, 88);
            let key = title.to_ascii_lowercase();
            if !title.is_empty() && seen_titles.insert(key) {
                batch.memories.push(ExtractedMemoryCandidate {
                    category: MemoryCategory::Procedural,
                    subtype: "workflow".to_string(),
                    title,
                    content: clean.clone(),
                    tags: collect_segment_tags(&clean, &["procedural", "convention"]),
                    confidence: 0.82,
                    salience: 0.78,
                    visibility: Some(MemoryVisibility::Workforce),
                    due_at: None,
                    pinned: false,
                    supersedes_hint: extract_supersedes_hint(&clean, &lower),
                });
            }
            continue;
        }

        // Explicit "remember that ..." semantic facts
        if let Some(body) = strip_ci_prefix(&clean, &lower, &["remember that ", "note that ", "fyi: "]) {
            let title = make_concise_title(&body, 88);
            let key = title.to_ascii_lowercase();
            if !title.is_empty() && seen_titles.insert(key) {
                batch.memories.push(ExtractedMemoryCandidate {
                    category: MemoryCategory::Semantic,
                    subtype: "fact".to_string(),
                    title,
                    content: clean.clone(),
                    tags: collect_segment_tags(&clean, &["fact"]),
                    confidence: 0.84,
                    salience: 0.78,
                    visibility: Some(MemoryVisibility::Workforce),
                    due_at: None,
                    pinned: false,
                    supersedes_hint: extract_supersedes_hint(&clean, &lower),
                });
            }
        }
    }

    batch
}

/// Extract structured entity mentions (Jira keys, PRs, @handles, org/repo, and project scope)
/// using pure Rust scanners with zero regex overhead.
pub fn extract_entities_from_text(text: &str, scope: &str) -> Vec<ExtractedEntityCandidate> {
    let mut out: Vec<ExtractedEntityCandidate> = Vec::new();
    let mut seen_slugs: HashSet<String> = HashSet::new();

    // Project entity from scope (`project:<slug>`)
    if let Some(proj_slug) = scope.strip_prefix("project:").map(str::trim) {
        let slug = slugify_scope(proj_slug);
        if !slug.is_empty() && seen_slugs.insert(slug.clone()) {
            out.push(ExtractedEntityCandidate {
                slug: slug.clone(),
                kind: "project".to_string(),
                name: proj_slug.to_string(),
                aliases: vec![scope.to_string()],
                summary: format!("Project workspace `{proj_slug}`"),
            });
        }
    }

    let words: Vec<&str> = text.split_whitespace().collect();
    for (idx, raw_word) in words.iter().enumerate() {
        let token = raw_word.trim_matches(|c: char| {
            matches!(
                c,
                ',' | '.' | ';' | ':' | '!' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '"' | '\'' | '`'
            )
        });
        if token.len() < 2 {
            continue;
        }

        // 1. Jira-style ticket key: e.g. ABC-123, PROJ-42
        if is_jira_key(token) {
            let slug = token.to_ascii_lowercase();
            if seen_slugs.insert(slug.clone()) {
                out.push(ExtractedEntityCandidate {
                    slug,
                    kind: "ticket".to_string(),
                    name: token.to_string(),
                    aliases: vec![token.to_ascii_lowercase()],
                    summary: format!("Tracked issue {token}"),
                });
            }
            continue;
        }

        // 2. PR / issue number: `#42` (especially preceded by PR / pull / issue) or `PR#42`
        if let Some(pr_num) = parse_pr_number(token, idx.checked_sub(1).and_then(|i| words.get(i)).copied()) {
            let name = format!("PR #{pr_num}");
            let slug = format!("pr-{pr_num}");
            if seen_slugs.insert(slug.clone()) {
                out.push(ExtractedEntityCandidate {
                    slug,
                    kind: "pr".to_string(),
                    name,
                    aliases: vec![format!("#{pr_num}"), format!("pr#{pr_num}")],
                    summary: format!("Pull request / issue #{pr_num}"),
                });
            }
            continue;
        }

        // 3. `@handle` (must start with `@`, not an email address)
        if let Some(handle) = token.strip_prefix('@') {
            if is_valid_handle(handle) && !raw_word.contains("://") {
                let slug = format!("person-{}", slugify_scope(handle));
                if seen_slugs.insert(slug.clone()) {
                    out.push(ExtractedEntityCandidate {
                        slug,
                        kind: "person".to_string(),
                        name: format!("@{handle}"),
                        aliases: vec![handle.to_ascii_lowercase()],
                        summary: format!("Mentioned collaborator @{handle}"),
                    });
                }
                continue;
            }
        }

        // 4. `owner/repo` pattern (excluding URLs, dates, and common file paths)
        if is_repo_slug(token) {
            let slug = slugify_scope(token);
            if !slug.is_empty() && seen_slugs.insert(slug.clone()) {
                let repo_short = token.split('/').nth(1).unwrap_or(token).to_string();
                out.push(ExtractedEntityCandidate {
                    slug,
                    kind: "repo".to_string(),
                    name: token.to_string(),
                    aliases: vec![repo_short],
                    summary: format!("Repository {token}"),
                });
            }
        }
    }

    out
}

#[derive(Debug, Deserialize)]
struct LlmExtractionPayload {
    #[serde(default)]
    memories: Vec<LlmMemoryItem>,
    #[serde(default)]
    entities: Vec<LlmEntityItem>,
    #[serde(default)]
    resolved_loop_titles: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct LlmMemoryItem {
    #[serde(default)]
    category: String,
    #[serde(default)]
    subtype: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    content: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    confidence: Option<f32>,
    #[serde(default)]
    salience: Option<f32>,
    #[serde(default)]
    due_at: Option<String>,
    #[serde(default)]
    supersedes_hint: Option<String>,
}

#[derive(Debug, Deserialize)]
struct LlmEntityItem {
    #[serde(default)]
    kind: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    aliases: Vec<String>,
    #[serde(default)]
    summary: String,
}

/// Parse structured JSON returned by a fast utility LLM into a sanitized `ExtractionBatch`.
pub fn parse_llm_extraction_json(raw: &str) -> Result<ExtractionBatch> {
    let cleaned = strip_json_code_fences(raw);
    let json_slice = extract_json_object_slice(cleaned)
        .ok_or_else(|| anyhow!("no JSON object found in LLM extraction output"))?;

    let payload: LlmExtractionPayload = serde_json::from_str(json_slice)?;
    let mut batch = ExtractionBatch {
        used_llm: true,
        ..Default::default()
    };

    for item in payload.memories {
        let raw_title = item.title.trim();
        let raw_content = item.content.trim();
        if raw_title.is_empty() && raw_content.is_empty() {
            continue;
        }
        let clean_title = sanitize_text(if raw_title.is_empty() {
            raw_content
        } else {
            raw_title
        });
        let clean_content = sanitize_text(if raw_content.is_empty() {
            raw_title
        } else {
            raw_content
        });
        let combined_raw = format!("{raw_title} {raw_content}");
        let combined_clean = format!("{clean_title} {clean_content}");
        if is_secret_only_text(&combined_raw, &combined_clean) {
            continue;
        }

        let category = MemoryCategory::from_str_loose(&item.category);
        let subtype = if item.subtype.trim().is_empty() {
            default_subtype_for_category(category).to_string()
        } else {
            item.subtype.trim().to_ascii_lowercase()
        };
        let due_at = item
            .due_at
            .as_deref()
            .and_then(|s| DateTime::parse_from_rfc3339(s.trim()).ok())
            .map(|dt| dt.with_timezone(&Utc));

        batch.memories.push(ExtractedMemoryCandidate {
            category,
            subtype,
            title: make_concise_title(&clean_title, 96),
            content: clean_content.trim().to_string(),
            tags: item
                .tags
                .into_iter()
                .map(|t| sanitize_text(&t))
                .filter(|t| !t.trim().is_empty())
                .collect(),
            confidence: item.confidence.unwrap_or(0.8).clamp(0.1, 1.0),
            salience: item.salience.unwrap_or(0.72).clamp(0.1, 1.0),
            visibility: default_visibility_for_category(category),
            due_at,
            pinned: false,
            supersedes_hint: item
                .supersedes_hint
                .map(|s| sanitize_text(&s))
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
        });
    }

    for ent in payload.entities {
        let name = sanitize_text(&ent.name).trim().to_string();
        if name.is_empty() {
            continue;
        }
        let slug = slugify_scope(&name);
        if slug.is_empty() {
            continue;
        }
        let kind = if ent.kind.trim().is_empty() {
            "topic".to_string()
        } else {
            ent.kind.trim().to_ascii_lowercase()
        };
        batch.entities.push(ExtractedEntityCandidate {
            slug,
            kind,
            name,
            aliases: ent
                .aliases
                .into_iter()
                .map(|a| sanitize_text(&a).trim().to_string())
                .filter(|a| !a.is_empty())
                .collect(),
            summary: sanitize_text(&ent.summary).trim().to_string(),
        });
    }

    for title in payload.resolved_loop_titles {
        let clean = sanitize_text(&title).trim().to_string();
        if !clean.is_empty() {
            batch.resolved_loop_titles.push(clean);
        }
    }

    Ok(batch)
}

fn merge_extraction_batches(base: &mut ExtractionBatch, extra: ExtractionBatch) {
    let mut seen_mem_titles: HashSet<String> = base
        .memories
        .iter()
        .map(|m| m.title.to_ascii_lowercase())
        .collect();
    for mem in extra.memories {
        if seen_mem_titles.insert(mem.title.to_ascii_lowercase()) {
            base.memories.push(mem);
        }
    }

    let mut seen_ent_slugs: HashSet<String> =
        base.entities.iter().map(|e| e.slug.clone()).collect();
    for ent in extra.entities {
        if seen_ent_slugs.insert(ent.slug.clone()) {
            base.entities.push(ent);
        }
    }

    let mut seen_resolved: HashSet<String> = base
        .resolved_loop_titles
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();
    for title in extra.resolved_loop_titles {
        if seen_resolved.insert(title.to_ascii_lowercase()) {
            base.resolved_loop_titles.push(title);
        }
    }
}

fn extract_clarification_signal(signal: &NormalizedSignal, batch: &mut ExtractionBatch) {
    let remember_key = signal
        .metadata
        .get("memory_key")
        .and_then(Value::as_str)
        .or_else(|| signal.metadata.get("remember_key").and_then(Value::as_str))
        .map(str::trim)
        .unwrap_or("");
    let remember_key_lower = remember_key.to_ascii_lowercase();
    let category =
        if remember_key_lower.starts_with("user.") || remember_key_lower.starts_with("pref.") {
            MemoryCategory::Identity
        } else if remember_key_lower.starts_with("workflow.")
            || remember_key_lower.starts_with("rule.")
        {
            MemoryCategory::Procedural
        } else if remember_key_lower.starts_with("goal.") {
            MemoryCategory::Goal
        } else {
            MemoryCategory::Semantic
        };
    let title = signal
        .title
        .clone()
        .unwrap_or_else(|| make_concise_title(&signal.text, 88));
    let mut tags = vec!["clarification".to_string()];
    if !remember_key.is_empty() {
        tags.push(remember_key.to_string());
    }
    let pinned = signal
        .metadata
        .get("remember")
        .and_then(Value::as_bool)
        .or_else(|| signal.metadata.get("remembered").and_then(Value::as_bool))
        .unwrap_or(false);
    batch.memories.push(ExtractedMemoryCandidate {
        category,
        subtype: "clarification".to_string(),
        title,
        content: signal.text.clone(),
        tags,
        confidence: 0.95,
        salience: 0.88,
        visibility: Some(MemoryVisibility::Orchestrator),
        due_at: None,
        pinned,
        supersedes_hint: (!remember_key.is_empty()).then(|| remember_key.to_string()),
    });
}

fn extract_approval_signal(signal: &NormalizedSignal, batch: &mut ExtractionBatch) {
    let title = signal
        .title
        .clone()
        .unwrap_or_else(|| make_concise_title(&signal.text, 88));
    batch.memories.push(ExtractedMemoryCandidate {
        category: MemoryCategory::Procedural,
        subtype: "approval_decision".to_string(),
        title,
        content: signal.text.clone(),
        tags: vec!["approval".to_string(), "policy".to_string()],
        confidence: 0.90,
        salience: 0.80,
        visibility: Some(MemoryVisibility::Workforce),
        due_at: None,
        pinned: false,
        supersedes_hint: None,
    });
}

fn extract_mission_signal(signal: &NormalizedSignal, batch: &mut ExtractionBatch) {
    let status = signal
        .metadata
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    let title = signal
        .title
        .clone()
        .unwrap_or_else(|| make_concise_title(&signal.text, 88));
    if matches!(status.as_str(), "completed" | "done") {
        batch.resolved_loop_titles.push(title.clone());
    }
    batch.memories.push(ExtractedMemoryCandidate {
        category: MemoryCategory::Episodic,
        subtype: "mission_outcome".to_string(),
        title,
        content: truncate_chars(&signal.text, 900),
        tags: vec!["mission".to_string()],
        confidence: 0.88,
        salience: 0.82,
        visibility: Some(MemoryVisibility::Workforce),
        due_at: None,
        pinned: false,
        supersedes_hint: None,
    });
}

fn extract_task_signal(signal: &NormalizedSignal, batch: &mut ExtractionBatch) {
    let status = signal
        .metadata
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    let title = signal
        .title
        .clone()
        .unwrap_or_else(|| make_concise_title(&signal.text, 88));
    if matches!(status.as_str(), "done" | "completed" | "canceled") {
        batch.resolved_loop_titles.push(title);
        return;
    }
    let due_at = signal
        .metadata
        .get("due_at")
        .and_then(Value::as_str)
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.with_timezone(&Utc));
    batch.memories.push(ExtractedMemoryCandidate {
        category: MemoryCategory::Goal,
        subtype: "open_loop".to_string(),
        title,
        content: signal.text.clone(),
        tags: vec!["task".to_string(), "open-loop".to_string()],
        confidence: 0.90,
        salience: 0.82,
        visibility: Some(MemoryVisibility::Orchestrator),
        due_at,
        pinned: false,
        supersedes_hint: None,
    });
}

/// Removes Markdown fenced code blocks (`` ```...``` ``) so code snippets and comments
/// are never scraped as user preferences, procedural rules, or open loops.
fn strip_fenced_code_blocks(text: &str) -> String {
    if !text.contains("```") {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    while let Some(rel_start) = text[cursor..].find("```") {
        let start = cursor + rel_start;
        out.push_str(&text[cursor..start]);
        let after_open = start + 3;
        if let Some(rel_end) = text[after_open..].find("```") {
            cursor = after_open + rel_end + 3;
            out.push('\n');
        } else {
            // Unclosed fence (e.g. truncated turn output): drop trailing fenced code.
            return out;
        }
    }
    out.push_str(&text[cursor..]);
    out
}

/// Extracts only the `User:` segment(s) from an `agent_run_completed` transcript so
/// assistant prose is never misclassified as user preferences, rules, or open loops.
fn extract_user_segment(text: &str) -> String {
    let mut user_lines: Vec<&str> = Vec::new();
    let mut in_user = false;
    let mut saw_role_header = false;

    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed
            .get(..5)
            .is_some_and(|p| p.eq_ignore_ascii_case("user:"))
        {
            saw_role_header = true;
            in_user = true;
            let rest = trimmed[5..].trim_start();
            if !rest.is_empty() {
                user_lines.push(rest);
            }
        } else if trimmed
            .get(..10)
            .is_some_and(|p| p.eq_ignore_ascii_case("assistant:"))
        {
            saw_role_header = true;
            in_user = false;
        } else if in_user {
            user_lines.push(line);
        }
    }

    if saw_role_header {
        user_lines.join("\n")
    } else {
        text.to_string()
    }
}

fn split_into_segments(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line
            .trim()
            .trim_start_matches(['-', '*', '•'])
            .trim();
        if trimmed.is_empty() {
            continue;
        }
        // Further split long paragraphs into sentences on `. `, `! `, `? `
        let mut start = 0usize;
        let bytes = trimmed.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            let is_end = matches!(bytes[i], b'.' | b'!' | b'?')
                && (i + 1 == bytes.len() || bytes[i + 1] == b' ');
            if is_end {
                let seg = trimmed[start..=i].trim();
                if !seg.is_empty() {
                    out.push(seg.to_string());
                }
                start = i + 1;
            }
            i += 1;
        }
        if start < trimmed.len() {
            let seg = trimmed[start..].trim();
            if !seg.is_empty() {
                out.push(seg.to_string());
            }
        }
    }
    out
}

fn match_open_loop_cue(clean: &str, lower: &str) -> Option<(&'static str, String)> {
    const WAITING_CUES: &[&str] = &[
        "waiting on ",
        "waiting for ",
        "blocked on ",
        "blocked by ",
        "pending review",
        "pending approval",
    ];
    for cue in WAITING_CUES {
        if let Some(pos) = lower.find(cue) {
            return Some(("waiting_on", clean[pos..].trim().to_string()));
        }
    }

    const OPEN_LOOP_CUES: &[&str] = &[
        "need to follow up",
        "follow up on ",
        "follow up with ",
        "todo:",
        "action item:",
        "still need to ",
        "we need to ",
        "i need to ",
        "don't forget to ",
        "remind me to ",
        "will revisit ",
        "open loop:",
    ];
    for cue in OPEN_LOOP_CUES {
        if let Some(pos) = lower.find(cue) {
            let body = clean[pos..].trim();
            let stripped = strip_ci_prefix(body, &body.to_ascii_lowercase(), &["todo:", "action item:", "open loop:"])
                .unwrap_or_else(|| body.to_string());
            return Some(("open_loop", stripped));
        }
    }
    None
}

fn match_decision_cue(clean: &str, lower: &str) -> Option<(String, Option<String>)> {
    const DECISION_CUES: &[&str] = &[
        "decision:",
        "we decided to ",
        "we decided ",
        "decided to ",
        "let's go with ",
        "we're going with ",
        "we will use ",
        "we'll use ",
        "switched from ",
        "switching from ",
        "migrated from ",
        "migrating from ",
        "moving from ",
        "replacing ",
        "standardized on ",
    ];
    for cue in DECISION_CUES {
        if let Some(pos) = lower.find(cue) {
            let body = clean[pos..].trim();
            let stripped = strip_ci_prefix(body, &body.to_ascii_lowercase(), &["decision:"])
                .unwrap_or_else(|| body.to_string());
            let hint = extract_supersedes_hint(clean, lower);
            return Some((stripped, hint));
        }
    }
    None
}

fn match_preference_cue(clean: &str, lower: &str) -> Option<String> {
    const PREF_CUES: &[&str] = &[
        "i prefer ",
        "my preference is ",
        "please always ",
        "please never ",
        "always use ",
        "never use ",
        "call me ",
        "my timezone is ",
        "my role is ",
        "i work on ",
        "preference:",
    ];
    for cue in PREF_CUES {
        if let Some(pos) = lower.find(cue) {
            let body = clean[pos..].trim();
            let stripped = strip_ci_prefix(body, &body.to_ascii_lowercase(), &["preference:"])
                .unwrap_or_else(|| body.to_string());
            return Some(stripped);
        }
    }
    None
}

fn match_procedural_cue(clean: &str, lower: &str) -> Option<String> {
    const PROC_CUES: &[&str] = &[
        "workflow:",
        "convention:",
        "rule:",
        "playbook:",
        "before merging",
        "when deploying",
        "always run ",
        "never commit ",
        "must pass ",
    ];
    for cue in PROC_CUES {
        if let Some(pos) = lower.find(cue) {
            let body = clean[pos..].trim();
            let stripped = strip_ci_prefix(
                body,
                &body.to_ascii_lowercase(),
                &["workflow:", "convention:", "rule:", "playbook:"],
            )
            .unwrap_or_else(|| body.to_string());
            return Some(stripped);
        }
    }
    None
}

fn match_resolution_cue(clean: &str, lower: &str) -> Option<String> {
    const RESOLVE_CUES: &[&str] = &[
        "resolved:",
        "completed:",
        "closed loop:",
        "finished ",
        "no longer blocked on ",
        "unblocked ",
        "got approval from ",
        "got approval for ",
        "merged pr ",
        "done with ",
        "closed ",
    ];
    for cue in RESOLVE_CUES {
        if let Some(pos) = lower.find(cue) {
            let rest = clean[pos + cue.len()..].trim();
            if rest.len() >= 3 {
                return Some(make_concise_title(rest, 88));
            }
        }
    }
    None
}

fn extract_supersedes_hint(clean: &str, lower: &str) -> Option<String> {
    const MARKERS: &[&str] = &[
        "instead of ",
        "replacing ",
        "switched from ",
        "switching from ",
        "migrated from ",
        "migrating from ",
        "moved from ",
        "moving from ",
        "dropped ",
        "no longer using ",
    ];
    for marker in MARKERS {
        if let Some(pos) = lower.find(marker) {
            let tail = clean[pos + marker.len()..].trim();
            let phrase: String = tail
                .split([',', ';', '.', ')', '\n'])
                .next()
                .unwrap_or(tail)
                .split(" to ")
                .next()
                .unwrap_or(tail)
                .trim()
                .to_string();
            if phrase.len() >= 2 {
                return Some(phrase);
            }
        }
    }
    None
}

fn extract_due_hint(lower: &str, reference: DateTime<Utc>) -> Option<DateTime<Utc>> {
    if lower.contains("due today") || lower.contains("by today") || lower.contains("by eod") {
        return Some(reference + Duration::hours(8));
    }
    if lower.contains("due tomorrow") || lower.contains("by tomorrow") {
        return Some(reference + Duration::days(1));
    }
    if lower.contains("next week") {
        return Some(reference + Duration::days(7));
    }

    // Look for `YYYY-MM-DD` date tokens
    for word in lower.split_whitespace() {
        let trimmed = word.trim_matches(|c: char| !c.is_ascii_digit() && c != '-');
        if trimmed.len() == 10 && trimmed.as_bytes()[4] == b'-' && trimmed.as_bytes()[7] == b'-' {
            if let Ok(date) = NaiveDate::parse_from_str(trimmed, "%Y-%m-%d") {
                if let Some(naive_dt) = date.and_hms_opt(17, 0, 0) {
                    return Some(Utc.from_utc_datetime(&naive_dt));
                }
            }
        }
    }
    None
}

fn strip_ci_prefix(clean: &str, lower: &str, prefixes: &[&str]) -> Option<String> {
    for prefix in prefixes {
        if lower.starts_with(prefix) {
            let rest = clean[prefix.len()..].trim();
            if !rest.is_empty() {
                return Some(rest.to_string());
            }
        }
    }
    None
}

fn collect_segment_tags(segment: &str, base_tags: &[&str]) -> Vec<String> {
    let mut tags: Vec<String> = base_tags.iter().map(|s| s.to_string()).collect();
    for word in segment.split_whitespace() {
        let token = word.trim_matches(|c: char| !c.is_alphanumeric() && c != '-' && c != '#');
        if is_jira_key(token) {
            tags.push(token.to_ascii_lowercase());
        }
    }
    tags
}

fn make_concise_title(raw: &str, max_chars: usize) -> String {
    let collapsed = raw
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_end_matches(['.', ';', ':'])
        .to_string();
    if collapsed.chars().count() <= max_chars {
        collapsed
    } else {
        let mut truncated: String = collapsed.chars().take(max_chars.saturating_sub(1)).collect();
        if let Some(last_space) = truncated.rfind(' ') {
            if last_space > max_chars / 2 {
                truncated.truncate(last_space);
            }
        }
        truncated.push('…');
        truncated
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        s.chars().take(max_chars).collect()
    }
}

fn is_jira_key(token: &str) -> bool {
    let Some((prefix, num)) = token.split_once('-') else {
        return false;
    };
    (2..=10).contains(&prefix.len())
        && prefix.bytes().all(|b| b.is_ascii_uppercase())
        && (1..=6).contains(&num.len())
        && num.bytes().all(|b| b.is_ascii_digit())
}

fn parse_pr_number(token: &str, prev_word: Option<&str>) -> Option<String> {
    let lower = token.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("pr#") {
        if !rest.is_empty() && rest.len() <= 6 && rest.bytes().all(|b| b.is_ascii_digit()) {
            return Some(rest.to_string());
        }
    }
    if let Some(rest) = lower.strip_prefix('#') {
        if !rest.is_empty() && rest.len() <= 6 && rest.bytes().all(|b| b.is_ascii_digit()) {
            let prev_l = prev_word.unwrap_or("").to_ascii_lowercase();
            let prev_clean = prev_l.trim_matches(|c: char| !c.is_ascii_alphabetic());
            if matches!(prev_clean, "pr" | "pull" | "request" | "issue" | "mr" | "merge" | "review" | "on" | "merged" | "closed") {
                return Some(rest.to_string());
            }
        }
    }
    None
}

fn is_valid_handle(handle: &str) -> bool {
    (2..=32).contains(&handle.len())
        && handle.as_bytes()[0].is_ascii_alphabetic()
        && handle
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        && !handle.ends_with('.')
}

fn is_repo_slug(token: &str) -> bool {
    if token.contains("://") || token.starts_with('/') || token.ends_with('/') {
        return false;
    }
    let parts: Vec<&str> = token.split('/').collect();
    if parts.len() != 2 {
        return false;
    }
    let (owner, repo) = (parts[0], parts[1]);
    if !(2..=39).contains(&owner.len()) || !(2..=60).contains(&repo.len()) {
        return false;
    }
    // Exclude common relative file paths and dates
    let owner_l = owner.to_ascii_lowercase();
    if matches!(
        owner_l.as_str(),
        "src" | "crates" | "apps" | "docs" | "wiki" | "raw" | "api" | "http" | "https" | "data" | "tests" | "dist"
    ) || repo.contains('.')
    {
        return false;
    }
    let valid_part = |s: &str| {
        s.as_bytes()[0].is_ascii_alphanumeric()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    };
    valid_part(owner) && valid_part(repo)
}

fn default_subtype_for_category(cat: MemoryCategory) -> &'static str {
    match cat {
        MemoryCategory::Identity => "preference",
        MemoryCategory::Episodic => "decision",
        MemoryCategory::Semantic => "fact",
        MemoryCategory::Goal => "open_loop",
        MemoryCategory::Procedural => "workflow",
    }
}

fn default_visibility_for_category(cat: MemoryCategory) -> Option<MemoryVisibility> {
    match cat {
        MemoryCategory::Identity | MemoryCategory::Goal => Some(MemoryVisibility::Orchestrator),
        MemoryCategory::Semantic | MemoryCategory::Procedural | MemoryCategory::Episodic => {
            Some(MemoryVisibility::Workforce)
        }
    }
}

fn strip_json_code_fences(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(after_open) = trimmed.strip_prefix("```") {
        let after_lang = match after_open.find('\n') {
            Some(nl) => &after_open[nl + 1..],
            None => after_open,
        };
        return after_lang
            .trim_end()
            .strip_suffix("```")
            .unwrap_or(after_lang)
            .trim();
    }
    trimmed
}

fn extract_json_object_slice(s: &str) -> Option<&str> {
    let start = s.find('{')?;
    let end = s.rfind('}')?;
    if end >= start {
        Some(&s[start..=end])
    } else {
        None
    }
}
