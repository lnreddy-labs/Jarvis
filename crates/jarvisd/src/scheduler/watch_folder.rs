use crate::state::AgentRuntime;
use crate::scheduler::{
    claim_scheduler_slot, is_mission_guardrail_rejection, launch_scheduled_mission,
    watch_folder_idempotency_key,
};
use jarvis_core::{BusEvent, CorrelationContext, EventKind};
use serde_json::json;
use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::watch;
use tracing::{info, warn};

/// Returns `true` if `filename` should be processed by a `watch-folder` trigger with `patterns`.
/// Always ignores hidden dotfiles, Office lock files (`~$*`), partial downloads, and OS junk.
pub fn filename_matches_watch_patterns(filename: &str, patterns: &[String]) -> bool {
    let trimmed = filename.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with('.') || lower.starts_with("~$") {
        return false;
    }
    if lower == "thumbs.db"
        || lower == "desktop.ini"
        || lower.ends_with(".tmp")
        || lower.ends_with(".part")
        || lower.ends_with(".crdownload")
        || lower.ends_with(".download")
    {
        return false;
    }

    let active_patterns: Vec<String> = patterns
        .iter()
        .map(|p| p.trim().to_ascii_lowercase())
        .filter(|p| !p.is_empty())
        .collect();
    if active_patterns.is_empty() {
        return true;
    }

    active_patterns
        .iter()
        .any(|pat| simple_glob_match(pat, &lower))
}

fn simple_glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_idx: Option<usize> = None;
    let mut match_idx = 0usize;

    while ti < t.len() {
        if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_idx = Some(pi);
            match_idx = ti;
            pi += 1;
        } else if let Some(si) = star_idx {
            pi = si + 1;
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

fn scan_watch_directory(dir: &Path, patterns: &[String]) -> HashMap<PathBuf, (u64, SystemTime)> {
    let mut snapshot = HashMap::new();
    let Ok(rd) = fs::read_dir(dir) else {
        return snapshot;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if !filename_matches_watch_patterns(fname, patterns) {
            continue;
        }
        let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        snapshot.insert(path, (meta.len(), mtime));
    }
    snapshot
}

fn is_previewable_text_file(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "txt"
            | "md"
            | "markdown"
            | "csv"
            | "tsv"
            | "json"
            | "jsonl"
            | "yaml"
            | "yml"
            | "toml"
            | "xml"
            | "log"
            | "html"
            | "htm"
            | "rs"
            | "ts"
            | "tsx"
            | "js"
            | "jsx"
            | "py"
            | "sql"
            | "sh"
            | "ps1"
    )
}

fn read_utf8_preview(path: &Path, max_bytes: usize) -> Option<String> {
    if !is_previewable_text_file(path) {
        return None;
    }
    let file = fs::File::open(path).ok()?;
    let mut buf = Vec::with_capacity(max_bytes.min(8192));
    let n = file.take(max_bytes as u64).read_to_end(&mut buf).ok()?;
    if n == 0 || buf.contains(&0u8) {
        return None;
    }
    String::from_utf8(buf).ok()
}

/// Dispatches a watch-folder file trigger once via `MissionService` (single tracked run),
/// falling back to `trigger_agent_with_fresh_thread` ONLY on non-guardrail mission creation error.
pub(crate) async fn dispatch_watch_folder_trigger(
    rt: &Arc<AgentRuntime>,
    agent_id: &str,
    slot_key: &str,
    prompt: String,
    attachment: serde_json::Value,
    correlation: CorrelationContext,
) {
    let extra = json!({
        "attachment": attachment,
        "correlation_id": correlation.correlation_id,
        "hop_count": correlation.hop_count,
        "causation_event_id": correlation.causation_event_id,
    });
    match launch_scheduled_mission(
        rt,
        agent_id,
        "watch_folder",
        slot_key,
        prompt.clone(),
        None,
        Some(extra),
    )
    .await
    {
        Ok(_) => {}
        Err(err) => {
            if is_mission_guardrail_rejection(&err) {
                warn!(
                    agent_id = %agent_id,
                    idempotency_key = %slot_key,
                    %err,
                    "Watch-folder mission rejected by guardrail; skipping fallback trigger"
                );
                return;
            }
            warn!(
                agent_id = %agent_id,
                idempotency_key = %slot_key,
                %err,
                "Failed to create tracked Mission for watch-folder run; falling back to direct trigger"
            );
            if let Err(err) = rt
                .trigger_agent_with_fresh_thread(
                    agent_id,
                    Some(prompt),
                    None,
                    Some(true),
                    "watch_folder",
                    correlation,
                    false,
                    vec![attachment],
                )
                .await
            {
                warn!(agent_id = %agent_id, %err, "Watch-folder agent run skipped or failed");
            }
        }
    }
}

pub(crate) fn spawn_watch_folder_trigger(
    agent_id: String,
    raw_path: String,
    patterns: Vec<String>,
    debounce_secs: Option<u64>,
    runtime: Arc<AgentRuntime>,
    mut shutdown_rx: watch::Receiver<bool>,
    mut gen_rx: watch::Receiver<bool>,
) {
    let watch_path = PathBuf::from(raw_path.trim());
    let debounce = Duration::from_secs(debounce_secs.unwrap_or(5).clamp(2, 300));

    tokio::spawn(async move {
        // Baseline snapshot on startup so pre-existing files never fire a burst.
        let mut baseline = scan_watch_directory(&watch_path, &patterns);
        let mut pending: HashMap<PathBuf, (u64, SystemTime, Instant)> = HashMap::new();
        info!(
            agent_id = %agent_id,
            path = %watch_path.display(),
            debounce_secs = debounce.as_secs(),
            baseline_files = baseline.len(),
            "Watch-folder trigger active"
        );

        loop {
            if *shutdown_rx.borrow() || *gen_rx.borrow() {
                break;
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(2)) => {
                    if *shutdown_rx.borrow() || *gen_rx.borrow() {
                        break;
                    }
                    let current = scan_watch_directory(&watch_path, &patterns);
                    // Drop removed files from pending & baseline so re-dropped files can fire later.
                    pending.retain(|p, _| current.contains_key(p));
                    baseline.retain(|p, _| current.contains_key(p));

                    let now = Instant::now();
                    let mut ready: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
                    for (file_path, (len, mtime)) in current {
                        if baseline.get(&file_path) == Some(&(len, mtime)) {
                            continue;
                        }
                        match pending.get(&file_path) {
                            Some(&(p_len, p_mtime, first_seen)) if p_len == len && p_mtime == mtime => {
                                if now.duration_since(first_seen) >= debounce {
                                    ready.push((file_path, len, mtime));
                                }
                            }
                            _ => {
                                pending.insert(file_path, (len, mtime, now));
                            }
                        }
                    }

                    for (file_path, size_bytes, mtime) in ready {
                        pending.remove(&file_path);
                        baseline.insert(file_path.clone(), (size_bytes, mtime));

                        let filename = file_path
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("file")
                            .to_string();
                        let abs_path = fs::canonicalize(&file_path).unwrap_or_else(|_| file_path.clone());
                        let abs_str = abs_path
                            .to_string_lossy()
                            .trim_start_matches(r"\\?\")
                            .to_string();

                        let slot_key = watch_folder_idempotency_key(
                            &agent_id,
                            &abs_str,
                            size_bytes,
                            mtime,
                        );
                        if !claim_scheduler_slot(&runtime, &slot_key, &agent_id, "watch_folder") {
                            continue;
                        }

                        let watch_corr = CorrelationContext::root();
                        let watch_event = BusEvent::new(
                            format!("watch.{agent_id}"),
                            EventKind::InboxEventReceived,
                            None,
                            None,
                            None,
                            watch_corr.clone(),
                            json!({
                                "path": abs_str,
                                "filename": filename,
                                "size_bytes": size_bytes,
                                "idempotency_key": slot_key,
                            }),
                        );
                        let watch_event_id = watch_event.id.clone();
                        let _ = runtime.bus.publish(watch_event);
                        let child_corr = watch_corr.next_hop(&watch_event_id);

                        let preview_section = match read_utf8_preview(&file_path, 24_000) {
                            Some(text) if !text.trim().is_empty() => {
                                let truncated = if size_bytes > 24_000 {
                                    "\n...[preview truncated at 24,000 bytes]"
                                } else {
                                    ""
                                };
                                format!("\n\n### File Preview\n```\n{text}{truncated}\n```")
                            }
                            _ => String::new(),
                        };

                        let prompt = format!(
                            "Watch-folder trigger detected new or updated file `{filename}` ({size_bytes} bytes).\n- Path: `{abs_str}`{preview_section}\n\nFollow your AGENT.md runbook to process this file."
                        );
                        let attachment = json!({
                            "kind": "file",
                            "name": filename,
                            "path": abs_str,
                            "size_bytes": size_bytes,
                            "source": "watch_folder",
                        });

                        let rt = runtime.clone();
                        let id = agent_id.clone();
                        tokio::spawn(async move {
                            dispatch_watch_folder_trigger(
                                &rt,
                                &id,
                                &slot_key,
                                prompt,
                                attachment,
                                child_corr,
                            )
                            .await;
                        });
                    }
                }
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
                _ = gen_rx.changed() => {
                    if *gen_rx.borrow() {
                        break;
                    }
                }
            }
        }
    });
}
