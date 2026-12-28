//! Isolated git worktree creation, cleanup, diff inspection, and cherry-pick merge.

use super::board::post_board_message_internal;
use super::{normalize_worker_lookup, swarm_correlation_context};
use crate::state::AgentRuntime;
use anyhow::{anyhow, Result};
use jarvis_core::{
    BusEvent, EventKind, MergeSwarmWorktreeRequest, MergeSwarmWorktreeResponse, SwarmRecord,
    SwarmWorkerRecord, SwarmWorktreeDiffResponse,
};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use tracing::{info, warn};

const MAX_WORKTREE_DIFF_CHARS: usize = 48_000;

fn ensure_worktrees_git_exclude(repo_dir: &Path) {
    let exclude_out = match Command::new("git")
        .arg("-C")
        .arg(repo_dir)
        .args(["rev-parse", "--git-path", "info/exclude"])
        .output()
    {
        Ok(out) if out.status.success() => out,
        _ => return,
    };
    let raw_path = String::from_utf8_lossy(&exclude_out.stdout)
        .trim()
        .to_string();
    if raw_path.is_empty() {
        return;
    }
    let exclude_path = {
        let p = PathBuf::from(&raw_path);
        if p.is_absolute() {
            p
        } else {
            repo_dir.join(p)
        }
    };
    if let Some(parent) = exclude_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let existing = std::fs::read_to_string(&exclude_path).unwrap_or_default();
    let already_excluded = existing.lines().any(|line| {
        let trimmed = line.trim();
        trimmed == ".jarvis-worktrees/" || trimmed == ".jarvis-worktrees"
    });
    if already_excluded {
        return;
    }
    let mut updated = existing;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(".jarvis-worktrees/\n");
    if let Err(err) = std::fs::write(&exclude_path, updated) {
        warn!(
            path = %exclude_path.display(),
            %err,
            "Failed to append .jarvis-worktrees/ to git info/exclude"
        );
    }
}

fn read_worktree_head_sha(wt_path: &Path) -> Result<String> {
    let head_out = Command::new("git")
        .arg("-C")
        .arg(wt_path)
        .args(["rev-parse", "HEAD"])
        .output()
        .map_err(|e| anyhow!("failed to resolve worktree HEAD: {e}"))?;
    if !head_out.status.success() {
        return Err(anyhow!(
            "failed to resolve worktree HEAD: {}",
            String::from_utf8_lossy(&head_out.stderr).trim()
        ));
    }
    let sha = String::from_utf8_lossy(&head_out.stdout).trim().to_string();
    if sha.is_empty() {
        return Err(anyhow!("worktree HEAD resolved to an empty commit SHA"));
    }
    Ok(sha)
}

pub(super) async fn create_git_worktree(
    working_dir: &str,
    swarm_id: &str,
    roster_name: &str,
) -> Result<(String, String)> {
    let working_dir = working_dir.to_string();
    let swarm_id = swarm_id.to_string();
    let roster_name = roster_name.to_string();

    tokio::task::spawn_blocking(move || {
        let repo_dir = Path::new(&working_dir);
        if !repo_dir.is_dir() {
            return Err(anyhow!(
                "working directory `{working_dir}` does not exist"
            ));
        }

        let check = Command::new("git")
            .arg("-C")
            .arg(repo_dir)
            .args(["rev-parse", "--is-inside-work-tree"])
            .output()
            .map_err(|err| anyhow!("failed to invoke git in `{working_dir}`: {err}"))?;

        let is_git = check.status.success()
            && String::from_utf8_lossy(&check.stdout).trim() == "true";

        if !is_git {
            return Err(anyhow!(
                "working directory `{working_dir}` is not a git repository"
            ));
        }

        ensure_worktrees_git_exclude(repo_dir);

        let swarm_short: String = swarm_id.chars().take(8).collect();
        let worktrees_root = repo_dir.join(".jarvis-worktrees");
        if let Err(err) = std::fs::create_dir_all(&worktrees_root) {
            return Err(anyhow!(
                "failed to create `.jarvis-worktrees` directory at `{}`: {err}",
                worktrees_root.display()
            ));
        }

        let target: PathBuf = worktrees_root.join(format!("{swarm_short}-{roster_name}"));
        if target.is_dir() {
            let base_sha = read_worktree_head_sha(&target)?;
            return Ok((target.to_string_lossy().to_string(), base_sha));
        }

        // Prune stale git worktree administrative metadata before adding so recreating
        // a previously removed worktree path never fails with "already registered".
        let _ = Command::new("git")
            .arg("-C")
            .arg(repo_dir)
            .args(["worktree", "prune"])
            .output();

        match Command::new("git")
            .arg("-C")
            .arg(repo_dir)
            .args(["worktree", "add", "--detach"])
            .arg(&target)
            .arg("HEAD")
            .output()
        {
            Ok(out) if out.status.success() => {
                let path_str = target.to_string_lossy().to_string();
                let base_sha = read_worktree_head_sha(&target)?;
                info!(
                    swarm_id = %swarm_id,
                    roster_name = %roster_name,
                    worktree = %path_str,
                    base_commit_sha = %base_sha,
                    "Created isolated git worktree for swarm worker"
                );
                Ok((path_str, base_sha))
            }
            Ok(out) => {
                let stderr = String::from_utf8_lossy(&out.stderr);
                Err(anyhow!(
                    "`git worktree add` failed for `@{roster_name}`: {}",
                    stderr.trim()
                ))
            }
            Err(err) => Err(anyhow!(
                "failed to spawn git for worktree creation: {err}"
            )),
        }
    })
    .await
    .map_err(|e| anyhow!("worktree creation task failed: {e}"))?
}

/// Removes an isolated git worktree under `.jarvis-worktrees`.
/// Returns `true` when the worktree directory no longer exists on disk (removed or already absent),
/// and `false` if removal was refused or skipped (e.g., uncommitted local changes with `force=false`).
pub(super) async fn remove_git_worktree(
    working_dir: Option<&str>,
    worktree_path: &str,
    force: bool,
) -> bool {
    if !worktree_path.contains(".jarvis-worktrees") {
        return false;
    }
    let working_dir = working_dir.map(str::to_string);
    let worktree_path = worktree_path.to_string();

    tokio::task::spawn_blocking(move || {
        let wt = Path::new(&worktree_path);
        let repo_dir = working_dir
            .as_deref()
            .map(PathBuf::from)
            .or_else(|| wt.parent().and_then(|p| p.parent()).map(PathBuf::from));

        if !wt.exists() {
            if let Some(ref repo) = repo_dir {
                let _ = Command::new("git")
                    .arg("-C")
                    .arg(repo)
                    .args(["worktree", "prune"])
                    .output();
            }
            return true;
        }

        let Some(repo) = repo_dir else {
            return false;
        };

        let mut cmd = Command::new("git");
        cmd.arg("-C").arg(&repo).args(["worktree", "remove"]);
        if force {
            cmd.arg("--force");
        }
        cmd.arg(wt);

        match cmd.output() {
            Ok(out) if out.status.success() => {
                info!(worktree = %worktree_path, force, "Cleaned up swarm worker git worktree");
                !wt.exists()
            }
            Ok(out) => {
                let stderr = String::from_utf8_lossy(&out.stderr);
                warn!(
                    worktree = %worktree_path,
                    force,
                    stderr = %stderr.trim(),
                    "Skipped swarm worktree cleanup (worktree may have local changes)"
                );
                !wt.exists()
            }
            Err(err) => {
                warn!(worktree = %worktree_path, %err, "Failed invoking git worktree remove");
                !wt.exists()
            }
        }
    })
    .await
    .unwrap_or(false)
}

fn resolve_validated_worktree(
    rt: &AgentRuntime,
    swarm_id: &str,
    worker_id_or_roster: &str,
) -> Result<(SwarmRecord, SwarmWorkerRecord, PathBuf)> {
    let swarm = rt
        .db
        .get_swarm(swarm_id)?
        .ok_or_else(|| anyhow!("swarm `{swarm_id}` not found"))?;
    let worker_key = normalize_worker_lookup(worker_id_or_roster);
    let worker = rt
        .db
        .find_swarm_worker(swarm_id, worker_key)?
        .ok_or_else(|| {
            anyhow!("worker `{worker_id_or_roster}` not found in swarm `{swarm_id}`")
        })?;

    if worker.workspace_mode != "worktree" {
        return Err(anyhow!(
            "worker `@{}` is running in `{}` mode (no isolated git worktree)",
            worker.roster_name,
            worker.workspace_mode
        ));
    }

    let wt_str = worker
        .worktree_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            anyhow!("worker `@{}` does not have a worktree path", worker.roster_name)
        })?;

    if !wt_str.contains(".jarvis-worktrees") {
        return Err(anyhow!(
            "refusing to operate on worktree path outside `.jarvis-worktrees`"
        ));
    }

    let wt_path = PathBuf::from(wt_str);
    if !wt_path.is_dir() {
        return Err(anyhow!(
            "worktree directory `{wt_str}` does not exist on disk"
        ));
    }

    Ok((swarm, worker, wt_path))
}

fn parse_porcelain_changed_files(porcelain: &str) -> Vec<String> {
    let mut files = Vec::new();
    for line in porcelain.lines() {
        let stripped = line.trim_end_matches('\r');
        if stripped.len() < 3 {
            continue;
        }
        let path_part = stripped[3..].trim();
        if !path_part.is_empty() {
            files.push(path_part.trim_matches('"').to_string());
        }
    }
    files
}

fn truncate_diff_chars(raw: &str, max_chars: usize) -> String {
    if raw.chars().count() <= max_chars {
        return raw.to_string();
    }
    let head: String = raw.chars().take(max_chars).collect();
    format!("{head}\n\n... [diff truncated at {max_chars} characters]")
}

fn is_git_identity_error(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("author identity unknown")
        || lower.contains("please tell me who you are")
        || lower.contains("unable to auto-detect email address")
        || lower.contains("user.name")
        || lower.contains("user.email")
}

fn resolve_worktree_base_ref(
    wt_path: &Path,
    base_commit_sha: Option<&str>,
    main_head: Option<&str>,
) -> Option<String> {
    if let Some(sha) = base_commit_sha.map(str::trim).filter(|s| !s.is_empty()) {
        let verify = Command::new("git")
            .arg("-C")
            .arg(wt_path)
            .args(["rev-parse", "--verify", "--quiet", &format!("{sha}^{{commit}}")])
            .output();
        if let Ok(out) = verify {
            if out.status.success() {
                return Some(sha.to_string());
            }
        }
    }
    if let Some(mh) = main_head.map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(mb_out) = Command::new("git")
            .arg("-C")
            .arg(wt_path)
            .args(["merge-base", mh, "HEAD"])
            .output()
        {
            if mb_out.status.success() {
                let mb = String::from_utf8_lossy(&mb_out.stdout).trim().to_string();
                if !mb.is_empty() {
                    return Some(mb);
                }
            }
        }
        return Some(mh.to_string());
    }
    None
}

fn compute_worker_worktree_diff(
    swarm_id: String,
    worker_id: String,
    roster_name: String,
    wt_path: PathBuf,
    repo_dir_opt: Option<String>,
    base_commit_sha: Option<String>,
) -> Result<SwarmWorktreeDiffResponse> {
    let status_out = Command::new("git")
        .arg("-C")
        .arg(&wt_path)
        .args(["status", "--porcelain"])
        .output()
        .map_err(|e| anyhow!("failed to run `git status --porcelain`: {e}"))?;
    if !status_out.status.success() {
        return Err(anyhow!(
            "git status failed in worktree: {}",
            String::from_utf8_lossy(&status_out.stderr).trim()
        ));
    }
    let porcelain = String::from_utf8_lossy(&status_out.stdout).to_string();
    let changed_files = parse_porcelain_changed_files(&porcelain);

    let stat_out = Command::new("git")
        .arg("-C")
        .arg(&wt_path)
        .args(["diff", "--stat", "HEAD"])
        .output()
        .map_err(|e| anyhow!("failed to run `git diff --stat HEAD`: {e}"))?;
    let mut stat = String::from_utf8_lossy(&stat_out.stdout).trim().to_string();

    let diff_out = Command::new("git")
        .arg("-C")
        .arg(&wt_path)
        .args(["diff", "HEAD"])
        .output()
        .map_err(|e| anyhow!("failed to run `git diff HEAD`: {e}"))?;
    let uncommitted_diff = String::from_utf8_lossy(&diff_out.stdout).to_string();

    let mut has_commits_ahead = false;
    let mut diff_sections: Vec<String> = Vec::new();

    let main_head: Option<String> = repo_dir_opt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|repo_dir| {
            Command::new("git")
                .arg("-C")
                .arg(repo_dir)
                .args(["rev-parse", "HEAD"])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .filter(|s| !s.is_empty())
        });

    if let Some(base_ref) =
        resolve_worktree_base_ref(&wt_path, base_commit_sha.as_deref(), main_head.as_deref())
    {
        let range = format!("{base_ref}..HEAD");
        if let Ok(log_out) = Command::new("git")
            .arg("-C")
            .arg(&wt_path)
            .args(["log", "--oneline", &range])
            .output()
        {
            if log_out.status.success() {
                let log_txt = String::from_utf8_lossy(&log_out.stdout).trim().to_string();
                if !log_txt.is_empty() {
                    has_commits_ahead = true;
                    diff_sections.push(format!("Commits ahead of base:\n{log_txt}"));

                    if let Ok(commit_stat_out) = Command::new("git")
                        .arg("-C")
                        .arg(&wt_path)
                        .args(["diff", "--stat", &base_ref])
                        .output()
                    {
                        if commit_stat_out.status.success() {
                            let combined_stat = String::from_utf8_lossy(&commit_stat_out.stdout)
                                .trim()
                                .to_string();
                            if !combined_stat.is_empty() {
                                stat = combined_stat;
                            }
                        }
                    }

                    if let Ok(commit_diff_out) = Command::new("git")
                        .arg("-C")
                        .arg(&wt_path)
                        .args(["diff", &base_ref])
                        .output()
                    {
                        if commit_diff_out.status.success() {
                            let combined =
                                String::from_utf8_lossy(&commit_diff_out.stdout).to_string();
                            if !combined.trim().is_empty() {
                                diff_sections.push(combined);
                            }
                        }
                    }
                }
            }
        }
    }

    if !has_commits_ahead && !uncommitted_diff.trim().is_empty() {
        diff_sections.push(uncommitted_diff);
    }

    let untracked: Vec<String> = porcelain
        .lines()
        .filter_map(|line| {
            let s = line.trim_end_matches('\r');
            s.strip_prefix("?? ")
                .map(|p| p.trim().trim_matches('"').to_string())
        })
        .collect();
    if !untracked.is_empty() {
        diff_sections.push(format!("Untracked files:\n{}", untracked.join("\n")));
    }

    let combined_diff = truncate_diff_chars(&diff_sections.join("\n\n"), MAX_WORKTREE_DIFF_CHARS);
    let has_changes =
        !changed_files.is_empty() || !combined_diff.trim().is_empty() || has_commits_ahead;

    Ok(SwarmWorktreeDiffResponse {
        swarm_id,
        worker_id,
        roster_name,
        worktree_path: wt_path.to_string_lossy().to_string(),
        changed_files,
        stat,
        diff: combined_diff,
        has_changes,
    })
}

pub fn get_worker_worktree_diff(
    rt: &AgentRuntime,
    swarm_id: &str,
    worker_id_or_roster: &str,
) -> Result<SwarmWorktreeDiffResponse> {
    let (swarm, worker, wt_path) = resolve_validated_worktree(rt, swarm_id, worker_id_or_roster)?;
    let run_diff = move || {
        compute_worker_worktree_diff(
            swarm.id,
            worker.id,
            worker.roster_name,
            wt_path,
            swarm.working_directory,
            worker.base_commit_sha,
        )
    };
    match tokio::runtime::Handle::try_current() {
        Ok(handle) if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(run_diff)
        }
        _ => run_diff(),
    }
}

enum MergeGitOutcome {
    EarlyReturn(MergeSwarmWorktreeResponse),
    Merged {
        new_sha: String,
        short_sha: String,
        commit_count: usize,
    },
}

fn execute_worktree_merge_blocking(
    repo_dir: PathBuf,
    repo_dir_str: String,
    wt_path: PathBuf,
    roster_name: String,
    swarm_title: String,
    commit_message: Option<String>,
    base_commit_sha: Option<String>,
) -> Result<MergeGitOutcome> {
    if !wt_path.is_dir() {
        return Err(anyhow!(
            "worktree directory `{}` does not exist on disk",
            wt_path.display()
        ));
    }

    let git_check = Command::new("git")
        .arg("-C")
        .arg(&repo_dir)
        .args(["rev-parse", "--is-inside-work-tree"])
        .output()
        .map_err(|e| anyhow!("failed to invoke git on main workspace: {e}"))?;
    if !git_check.status.success()
        || String::from_utf8_lossy(&git_check.stdout).trim() != "true"
    {
        return Err(anyhow!(
            "swarm working directory `{repo_dir_str}` is not a git repository"
        ));
    }

    let main_head_out = Command::new("git")
        .arg("-C")
        .arg(&repo_dir)
        .args(["rev-parse", "HEAD"])
        .output()
        .map_err(|e| anyhow!("failed to resolve main HEAD: {e}"))?;
    if !main_head_out.status.success() {
        return Err(anyhow!(
            "failed to resolve main repo HEAD: {}",
            String::from_utf8_lossy(&main_head_out.stderr).trim()
        ));
    }
    let main_head = String::from_utf8_lossy(&main_head_out.stdout)
        .trim()
        .to_string();

    // Ensure main workspace is clean before cherry-picking so uncommitted changes are never clobbered.
    let main_status = Command::new("git")
        .arg("-C")
        .arg(&repo_dir)
        .args(["status", "--porcelain"])
        .output()
        .map_err(|e| anyhow!("failed to check main workspace status: {e}"))?;
    if !main_status.status.success() {
        return Err(anyhow!(
            "git status failed in main workspace: {}",
            String::from_utf8_lossy(&main_status.stderr).trim()
        ));
    }
    if !String::from_utf8_lossy(&main_status.stdout).trim().is_empty() {
        return Ok(MergeGitOutcome::EarlyReturn(MergeSwarmWorktreeResponse {
            merged: false,
            commit_sha: None,
            summary: "Main workspace has uncommitted changes. Please commit or stash your main workspace changes first before merging this worktree.".to_string(),
            conflicts: Vec::new(),
        }));
    }

    // Auto-stage and commit any uncommitted changes inside the worker's worktree
    let wt_status = Command::new("git")
        .arg("-C")
        .arg(&wt_path)
        .args(["status", "--porcelain"])
        .output()
        .map_err(|e| anyhow!("failed to check worktree status: {e}"))?;
    if !wt_status.status.success() {
        return Err(anyhow!(
            "git status failed in worktree: {}",
            String::from_utf8_lossy(&wt_status.stderr).trim()
        ));
    }
    if !String::from_utf8_lossy(&wt_status.stdout).trim().is_empty() {
        let add_out = Command::new("git")
            .arg("-C")
            .arg(&wt_path)
            .args(["add", "-A"])
            .output()
            .map_err(|e| anyhow!("failed to stage worktree changes: {e}"))?;
        if !add_out.status.success() {
            return Err(anyhow!(
                "git add -A failed in worktree: {}",
                String::from_utf8_lossy(&add_out.stderr).trim()
            ));
        }

        let commit_msg = commit_message
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("Swarm @{roster_name}: {swarm_title}"));

        let commit_out = Command::new("git")
            .arg("-C")
            .arg(&wt_path)
            .args(["commit", "-m", &commit_msg])
            .output()
            .map_err(|e| anyhow!("failed to commit worktree changes: {e}"))?;

        if !commit_out.status.success() {
            let stderr = String::from_utf8_lossy(&commit_out.stderr).to_string();
            if is_git_identity_error(&stderr) {
                let fallback_out = Command::new("git")
                    .arg("-C")
                    .arg(&wt_path)
                    .args([
                        "-c",
                        "user.name=Jarvis",
                        "-c",
                        "user.email=jarvis@local",
                        "commit",
                        "-m",
                        &commit_msg,
                    ])
                    .output()
                    .map_err(|e| anyhow!("failed to commit worktree changes (fallback): {e}"))?;
                if !fallback_out.status.success() {
                    return Err(anyhow!(
                        "git commit failed in worktree: {}",
                        String::from_utf8_lossy(&fallback_out.stderr).trim()
                    ));
                }
            } else {
                return Err(anyhow!("git commit failed in worktree: {}", stderr.trim()));
            }
        }
    }

    // Collect commits to cherry-pick onto main workspace using recorded base_commit_sha
    // (falling back to merge-base, then main_head) so Worker B stays accurate after Worker A merges.
    let base_ref =
        resolve_worktree_base_ref(&wt_path, base_commit_sha.as_deref(), Some(&main_head))
            .unwrap_or_else(|| main_head.clone());
    let rev_range = format!("{base_ref}..HEAD");
    let rev_list_out = Command::new("git")
        .arg("-C")
        .arg(&wt_path)
        .args(["rev-list", "--reverse", &rev_range])
        .output()
        .map_err(|e| anyhow!("failed to list worktree commits: {e}"))?;
    if !rev_list_out.status.success() {
        return Err(anyhow!(
            "git rev-list failed in worktree: {}",
            String::from_utf8_lossy(&rev_list_out.stderr).trim()
        ));
    }

    let commits: Vec<String> = String::from_utf8_lossy(&rev_list_out.stdout)
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect();

    if commits.is_empty() {
        return Ok(MergeGitOutcome::EarlyReturn(MergeSwarmWorktreeResponse {
            merged: false,
            commit_sha: None,
            summary: "No new changes or commits to merge from this worktree.".to_string(),
            conflicts: Vec::new(),
        }));
    }

    let mut cp_cmd = Command::new("git");
    cp_cmd.arg("-C").arg(&repo_dir).arg("cherry-pick");
    for sha in &commits {
        cp_cmd.arg(sha);
    }
    let mut cp_out = cp_cmd
        .output()
        .map_err(|e| anyhow!("failed to run git cherry-pick: {e}"))?;

    if !cp_out.status.success() {
        let stderr = String::from_utf8_lossy(&cp_out.stderr).to_string();
        let conflict_out = Command::new("git")
            .arg("-C")
            .arg(&repo_dir)
            .args(["diff", "--name-only", "--diff-filter=U"])
            .output();
        let conflicts: Vec<String> = conflict_out
            .ok()
            .filter(|o| o.status.success())
            .map(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default();

        if conflicts.is_empty() && is_git_identity_error(&stderr) {
            let _ = Command::new("git")
                .arg("-C")
                .arg(&repo_dir)
                .args(["cherry-pick", "--abort"])
                .output();
            let mut retry_cmd = Command::new("git");
            retry_cmd.arg("-C").arg(&repo_dir).args([
                "-c",
                "user.name=Jarvis",
                "-c",
                "user.email=jarvis@local",
                "cherry-pick",
            ]);
            for sha in &commits {
                retry_cmd.arg(sha);
            }
            cp_out = retry_cmd
                .output()
                .map_err(|e| anyhow!("failed to retry git cherry-pick: {e}"))?;
        } else {
            let _ = Command::new("git")
                .arg("-C")
                .arg(&repo_dir)
                .args(["cherry-pick", "--abort"])
                .output();
            let summary = if conflicts.is_empty() {
                format!("Merge aborted: {}", stderr.trim())
            } else {
                format!(
                    "Merge aborted due to {} conflicting file(s): {}",
                    conflicts.len(),
                    conflicts.join(", ")
                )
            };
            return Ok(MergeGitOutcome::EarlyReturn(MergeSwarmWorktreeResponse {
                merged: false,
                commit_sha: None,
                summary,
                conflicts,
            }));
        }
    }

    if !cp_out.status.success() {
        let stderr = String::from_utf8_lossy(&cp_out.stderr).to_string();
        let conflicts: Vec<String> = Command::new("git")
            .arg("-C")
            .arg(&repo_dir)
            .args(["diff", "--name-only", "--diff-filter=U"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let _ = Command::new("git")
            .arg("-C")
            .arg(&repo_dir)
            .args(["cherry-pick", "--abort"])
            .output();
        let summary = if conflicts.is_empty() {
            format!("Merge aborted: {}", stderr.trim())
        } else {
            format!(
                "Merge aborted due to {} conflicting file(s): {}",
                conflicts.len(),
                conflicts.join(", ")
            )
        };
        return Ok(MergeGitOutcome::EarlyReturn(MergeSwarmWorktreeResponse {
            merged: false,
            commit_sha: None,
            summary,
            conflicts,
        }));
    }

    let new_head_out = Command::new("git")
        .arg("-C")
        .arg(&repo_dir)
        .args(["rev-parse", "HEAD"])
        .output()
        .map_err(|e| anyhow!("failed to read new main HEAD: {e}"))?;
    let new_sha = String::from_utf8_lossy(&new_head_out.stdout)
        .trim()
        .to_string();
    let short_sha: String = new_sha.chars().take(7).collect();

    Ok(MergeGitOutcome::Merged {
        new_sha,
        short_sha,
        commit_count: commits.len(),
    })
}

pub async fn merge_worker_worktree(
    rt: &Arc<AgentRuntime>,
    swarm_id: &str,
    worker_id_or_roster: &str,
    req: MergeSwarmWorktreeRequest,
) -> Result<MergeSwarmWorktreeResponse> {
    let (swarm, worker, wt_path) = resolve_validated_worktree(rt, swarm_id, worker_id_or_roster)?;

    let repo_dir_str = swarm
        .working_directory
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("swarm `{swarm_id}` does not have a working directory"))?
        .to_string();
    let repo_dir = PathBuf::from(&repo_dir_str);

    // Serialize concurrent merges targeting the same git repository so `.git/index.lock`
    // and `HEAD` updates never race across parallel worker merges.
    let merge_guard = rt.acquire_worktree_merge_lock(&repo_dir).await;

    let repo_dir_for_git = repo_dir.clone();
    let repo_dir_str_for_git = repo_dir_str.clone();
    let wt_path_for_git = wt_path.clone();
    let roster_for_git = worker.roster_name.clone();
    let title_for_git = swarm.title.clone();
    let commit_message = req.commit_message.clone();
    let base_commit_sha = worker.base_commit_sha.clone();

    let outcome = tokio::task::spawn_blocking(move || {
        execute_worktree_merge_blocking(
            repo_dir_for_git,
            repo_dir_str_for_git,
            wt_path_for_git,
            roster_for_git,
            title_for_git,
            commit_message,
            base_commit_sha,
        )
    })
    .await
    .map_err(|e| anyhow!("worktree merge task failed: {e}"))??;

    let (new_sha, short_sha, commit_count) = match outcome {
        MergeGitOutcome::EarlyReturn(resp) => {
            drop(merge_guard);
            return Ok(resp);
        }
        MergeGitOutcome::Merged {
            new_sha,
            short_sha,
            commit_count,
        } => (new_sha, short_sha, commit_count),
    };

    let cleaned_up = if req.cleanup_worktree {
        let wt_str = wt_path.to_string_lossy().to_string();
        remove_git_worktree(Some(&repo_dir_str), &wt_str, true).await
    } else {
        false
    };

    drop(merge_guard);

    if cleaned_up {
        if let Ok(Some(updated_worker)) = rt.db.update_swarm_worker_worktree(
            &worker.id,
            None,
            Some(&repo_dir_str),
        ) {
            let corr = swarm_correlation_context(rt, swarm.mission_id.as_deref());
            let _ = rt.bus.publish(
                BusEvent::new(
                    format!("swarm.{swarm_id}.worker"),
                    EventKind::SwarmWorkerUpdated,
                    Some(updated_worker.agent_id.clone()),
                    Some(updated_worker.thread_id.clone()),
                    None,
                    corr,
                    json!({ "swarm_id": swarm_id, "worker": updated_worker }),
                )
                .with_mission_id(swarm.mission_id.clone()),
            );
        }
    }

    let board_note = format!(
        "[merge] Merged @{} worktree ({}) into main workspace.",
        worker.roster_name, short_sha
    );
    let _ = post_board_message_internal(
        rt,
        swarm_id,
        "coordinator",
        &board_note,
        "update",
        false,
        false,
    )
    .await;

    Ok(MergeSwarmWorktreeResponse {
        merged: true,
        commit_sha: Some(new_sha),
        summary: format!(
            "Merged {} commit(s) from @{} ({}) into main workspace.",
            commit_count, worker.roster_name, short_sha
        ),
        conflicts: Vec::new(),
    })
}
