//! Isolated git worktree creation, cleanup, diff inspection, and cherry-pick merge.

use super::board::post_board_message_internal;
use super::normalize_worker_lookup;
use crate::state::AgentRuntime;
use anyhow::{anyhow, Result};
use jarvis_core::{
    MergeSwarmWorktreeRequest, MergeSwarmWorktreeResponse, SwarmRecord, SwarmWorkerRecord,
    SwarmWorktreeDiffResponse,
};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use tracing::{info, warn};

const MAX_WORKTREE_DIFF_CHARS: usize = 48_000;

pub(super) fn create_git_worktree(
    working_dir: &str,
    swarm_id: &str,
    roster_name: &str,
) -> Option<String> {
    let repo_dir = Path::new(working_dir);
    if !repo_dir.is_dir() {
        warn!(
            working_dir = %working_dir,
            roster_name = %roster_name,
            "Swarm worktree skipped: working directory does not exist; falling back to inherit"
        );
        return None;
    }

    let check = Command::new("git")
        .arg("-C")
        .arg(repo_dir)
        .args(["rev-parse", "--is-inside-work-tree"])
        .output();

    let is_git = match check {
        Ok(out) if out.status.success() => {
            String::from_utf8_lossy(&out.stdout).trim() == "true"
        }
        _ => false,
    };

    if !is_git {
        warn!(
            working_dir = %working_dir,
            roster_name = %roster_name,
            "Swarm worktree skipped: directory is not a git repository; falling back to inherit"
        );
        return None;
    }

    let swarm_short: String = swarm_id.chars().take(8).collect();
    let worktrees_root = repo_dir.join(".jarvis-worktrees");
    if let Err(err) = std::fs::create_dir_all(&worktrees_root) {
        warn!(
            path = %worktrees_root.display(),
            %err,
            "Failed to create .jarvis-worktrees directory; falling back to inherit"
        );
        return None;
    }

    let target: PathBuf = worktrees_root.join(format!("{swarm_short}-{roster_name}"));
    if target.exists() {
        return Some(target.to_string_lossy().to_string());
    }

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
            info!(
                swarm_id = %swarm_id,
                roster_name = %roster_name,
                worktree = %path_str,
                "Created isolated git worktree for swarm worker"
            );
            Some(path_str)
        }
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr);
            warn!(
                swarm_id = %swarm_id,
                roster_name = %roster_name,
                stderr = %stderr.trim(),
                "git worktree add failed; falling back to inherit workspace mode"
            );
            None
        }
        Err(err) => {
            warn!(
                swarm_id = %swarm_id,
                roster_name = %roster_name,
                %err,
                "Failed to spawn git for worktree creation; falling back to inherit"
            );
            None
        }
    }
}

pub(super) fn remove_git_worktree(working_dir: Option<&str>, worktree_path: &str, force: bool) {
    if !worktree_path.contains(".jarvis-worktrees") {
        return;
    }
    let wt = Path::new(worktree_path);
    if !wt.exists() {
        return;
    }

    let repo_dir = working_dir
        .map(PathBuf::from)
        .or_else(|| wt.parent().and_then(|p| p.parent()).map(PathBuf::from));
    let Some(repo) = repo_dir else {
        return;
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
        }
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr);
            warn!(
                worktree = %worktree_path,
                force,
                stderr = %stderr.trim(),
                "Skipped swarm worktree cleanup (worktree may have local changes)"
            );
        }
        Err(err) => {
            warn!(worktree = %worktree_path, %err, "Failed invoking git worktree remove");
        }
    }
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

pub fn get_worker_worktree_diff(
    rt: &AgentRuntime,
    swarm_id: &str,
    worker_id_or_roster: &str,
) -> Result<SwarmWorktreeDiffResponse> {
    let (swarm, worker, wt_path) = resolve_validated_worktree(rt, swarm_id, worker_id_or_roster)?;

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

    if let Some(repo_dir) = swarm
        .working_directory
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Ok(head_out) = Command::new("git")
            .arg("-C")
            .arg(repo_dir)
            .args(["rev-parse", "HEAD"])
            .output()
        {
            if head_out.status.success() {
                let main_head = String::from_utf8_lossy(&head_out.stdout).trim().to_string();
                if !main_head.is_empty() {
                    let range = format!("{main_head}..HEAD");
                    if let Ok(log_out) = Command::new("git")
                        .arg("-C")
                        .arg(&wt_path)
                        .args(["log", "--oneline", &range])
                        .output()
                    {
                        if log_out.status.success() {
                            let log_txt =
                                String::from_utf8_lossy(&log_out.stdout).trim().to_string();
                            if !log_txt.is_empty() {
                                has_commits_ahead = true;
                                diff_sections
                                    .push(format!("Commits ahead of main HEAD:\n{log_txt}"));

                                if let Ok(commit_stat_out) = Command::new("git")
                                    .arg("-C")
                                    .arg(&wt_path)
                                    .args(["diff", "--stat", &main_head])
                                    .output()
                                {
                                    if commit_stat_out.status.success() {
                                        let combined_stat =
                                            String::from_utf8_lossy(&commit_stat_out.stdout)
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
                                    .args(["diff", &main_head])
                                    .output()
                                {
                                    if commit_diff_out.status.success() {
                                        let combined =
                                            String::from_utf8_lossy(&commit_diff_out.stdout)
                                                .to_string();
                                        if !combined.trim().is_empty() {
                                            diff_sections.push(combined);
                                        }
                                    }
                                }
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
        swarm_id: swarm.id,
        worker_id: worker.id,
        roster_name: worker.roster_name,
        worktree_path: wt_path.to_string_lossy().to_string(),
        changed_files,
        stat,
        diff: combined_diff,
        has_changes,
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
        .ok_or_else(|| anyhow!("swarm `{swarm_id}` does not have a working directory"))?;
    let repo_dir = PathBuf::from(repo_dir_str);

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

        let commit_msg = req
            .commit_message
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("Swarm @{}: {}", worker.roster_name, swarm.title));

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

    // Collect commits to cherry-pick onto main workspace
    let rev_range = format!("{main_head}..HEAD");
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
        return Ok(MergeSwarmWorktreeResponse {
            merged: false,
            commit_sha: None,
            summary: "No new changes or commits to merge from this worktree.".to_string(),
            conflicts: Vec::new(),
        });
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
            return Ok(MergeSwarmWorktreeResponse {
                merged: false,
                commit_sha: None,
                summary,
                conflicts,
            });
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
        return Ok(MergeSwarmWorktreeResponse {
            merged: false,
            commit_sha: None,
            summary,
            conflicts,
        });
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

    if req.cleanup_worktree {
        let wt_str = wt_path.to_string_lossy().to_string();
        remove_git_worktree(swarm.working_directory.as_deref(), &wt_str, true);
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
            commits.len(),
            worker.roster_name,
            short_sha
        ),
        conflicts: Vec::new(),
    })
}
