use crate::model::KanbanError;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Result of preparing a card's git worktree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeInfo {
    pub worktree_path: PathBuf,
    pub branch_name: String,
    pub reused: bool,
}

/// Result of merging a card's worktree/branch into its base branch before closing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeOutcome {
    pub branch_name: String,
    pub base_branch: String,
    /// True if uncommitted changes in the worktree were auto-committed prior to merging.
    pub auto_committed: bool,
    /// True if commits were merged into `base_branch` (false when already up-to-date).
    pub merged: bool,
    /// True when the merge completed as a fast-forward.
    pub fast_forward: bool,
    /// Resulting commit SHA on `base_branch`.
    pub merged_sha: Option<String>,
}

/// Manages per-card isolated git worktrees (`factory/<card_id>`).
#[derive(Debug, Clone, Default)]
pub struct WorktreeManager;

impl WorktreeManager {
    pub fn branch_name_for(card_id: &str) -> String {
        format!("factory/{}", sanitize_card_slug(card_id))
    }

    pub fn worktree_path_for(worktrees_dir: &Path, card_id: &str) -> PathBuf {
        worktrees_dir.join(sanitize_card_slug(card_id))
    }

    /// Create or idempotently reuse `git worktree add -b factory/<card_id> <worktree_path> <base_branch>`.
    pub fn prepare_worktree(
        repo_path: &Path,
        base_branch: &str,
        card_id: &str,
        worktrees_dir: &Path,
    ) -> Result<WorktreeInfo, KanbanError> {
        if !repo_path.exists() {
            return Err(KanbanError::Worktree(format!(
                "repository path does not exist: {}",
                repo_path.display()
            )));
        }

        std::fs::create_dir_all(worktrees_dir)?;
        let branch_name = Self::branch_name_for(card_id);
        let worktree_path = Self::worktree_path_for(worktrees_dir, card_id);

        // Idempotent reuse when the worktree directory already exists and is a valid git worktree.
        if worktree_path.exists() && worktree_path.join(".git").exists() {
            return Ok(WorktreeInfo {
                worktree_path,
                branch_name,
                reused: true,
            });
        }

        // Clean up any stale worktree admin metadata before adding.
        let _ = run_git(repo_path, &["worktree", "prune"]);

        let branch_ref = format!("refs/heads/{branch_name}");
        let branch_exists = Command::new("git")
            .arg("-C")
            .arg(repo_path)
            .args(["show-ref", "--verify", "--quiet", &branch_ref])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);

        let wt_str = worktree_path.to_string_lossy().to_string();
        if branch_exists {
            run_git(repo_path, &["worktree", "add", &wt_str, &branch_name])?;
            return Ok(WorktreeInfo {
                worktree_path,
                branch_name,
                reused: true,
            });
        }

        let base = if base_branch.trim().is_empty() {
            "HEAD"
        } else {
            base_branch.trim()
        };

        run_git(
            repo_path,
            &["worktree", "add", "-b", &branch_name, &wt_str, base],
        )?;

        Ok(WorktreeInfo {
            worktree_path,
            branch_name,
            reused: false,
        })
    }

    /// Explicitly remove a card's git worktree (never deletes the repo or branch automatically).
    pub fn remove_worktree(repo_path: &Path, worktree_path: &Path) -> Result<bool, KanbanError> {
        if !worktree_path.exists() {
            let _ = run_git(repo_path, &["worktree", "prune"]);
            return Ok(false);
        }

        let wt_str = worktree_path.to_string_lossy().to_string();
        run_git(repo_path, &["worktree", "remove", "--force", &wt_str])?;
        let _ = run_git(repo_path, &["worktree", "prune"]);
        Ok(true)
    }

    /// Commit any uncommitted changes in the card's worktree (if present) and merge its branch
    /// into `base_branch` (e.g. `main`).
    ///
    /// Leaves the repository clean (`git merge --abort`) and returns `Err(KanbanError::Worktree)`
    /// if the merge conflicts or the base branch's working tree has uncommitted tracked changes.
    pub fn merge_into_base(
        repo_path: &Path,
        base_branch: &str,
        branch_name: &str,
        worktree_path: Option<&Path>,
        card_id: &str,
        card_title: &str,
    ) -> Result<Option<MergeOutcome>, KanbanError> {
        if !repo_path.exists() {
            return Err(KanbanError::Worktree(format!(
                "repository path does not exist: {}",
                repo_path.display()
            )));
        }

        let base = resolve_base_branch(repo_path, base_branch)?;

        // 1. If the worktree exists, stage & commit any uncommitted work so nothing is lost.
        let mut auto_committed = false;
        let merge_source = if let Some(wt) = worktree_path
            && wt.exists()
            && wt.join(".git").exists()
        {
            let status = run_git(wt, &["status", "--porcelain"])?;
            if !status.is_empty() {
                run_git(wt, &["add", "-A"])?;
                if git_has_staged_changes(wt) {
                    let commit_msg = format!("factory({card_id}): {}", card_title.trim());
                    run_git_with_identity(wt, &["commit", "-m", &commit_msg])?;
                    auto_committed = true;
                }
            }
            let head_ref = run_git(wt, &["rev-parse", "--abbrev-ref", "HEAD"])?;
            if head_ref == "HEAD" {
                run_git(wt, &["rev-parse", "HEAD"])?
            } else {
                head_ref
            }
        } else {
            let branch_ref = format!("refs/heads/{branch_name}");
            if !git_ref_exists(repo_path, &branch_ref) {
                return Ok(None);
            }
            branch_name.to_string()
        };

        if merge_source == base {
            let sha = run_git(repo_path, &["rev-parse", &format!("refs/heads/{base}")]).ok();
            return Ok(Some(MergeOutcome {
                branch_name: merge_source,
                base_branch: base,
                auto_committed,
                merged: false,
                fast_forward: true,
                merged_sha: sha,
            }));
        }

        // 2. Check if there are commits on `merge_source` not yet reachable from `base`.
        let ahead_str = run_git(
            repo_path,
            &["rev-list", "--count", &format!("{base}..{merge_source}")],
        )?;
        let ahead: usize = ahead_str.trim().parse().unwrap_or(0);
        if ahead == 0 {
            let sha = run_git(repo_path, &["rev-parse", &format!("refs/heads/{base}")]).ok();
            return Ok(Some(MergeOutcome {
                branch_name: merge_source,
                base_branch: base,
                auto_committed,
                merged: false,
                fast_forward: true,
                merged_sha: sha,
            }));
        }

        // 3. Merge into `base`.
        let base_ref = format!("refs/heads/{base}");
        let is_ff = git_is_ancestor(repo_path, &base_ref, &merge_source);
        let checked_out_wt = find_worktree_for_branch(repo_path, &base_ref)?;

        if let Some(target_wt) = checked_out_wt {
            ensure_clean_tracked_worktree(&target_wt, &base, &merge_source)?;
            let (fast_forward, merged_sha) =
                merge_in_checked_out_dir(&target_wt, &base, &merge_source, is_ff)?;
            return Ok(Some(MergeOutcome {
                branch_name: merge_source,
                base_branch: base,
                auto_committed,
                merged: true,
                fast_forward,
                merged_sha: Some(merged_sha),
            }));
        }

        // Base branch is not checked out in any worktree.
        if is_ff {
            let old_base_sha = run_git(repo_path, &["rev-parse", &base_ref])?;
            let source_sha = run_git(repo_path, &["rev-parse", &merge_source])?;
            run_git(
                repo_path,
                &["update-ref", &base_ref, &source_sha, &old_base_sha],
            )?;
            return Ok(Some(MergeOutcome {
                branch_name: merge_source,
                base_branch: base,
                auto_committed,
                merged: true,
                fast_forward: true,
                merged_sha: Some(source_sha),
            }));
        }

        // Non-fast-forward merge when `base` is not currently checked out:
        // temporarily switch `repo_path` (only if tracked state is clean), merge, and restore.
        ensure_clean_tracked_worktree(repo_path, &base, &merge_source)?;
        let prev_ref = run_git(repo_path, &["rev-parse", "--abbrev-ref", "HEAD"])?;
        let restore_target = if prev_ref == "HEAD" {
            run_git(repo_path, &["rev-parse", "HEAD"])?
        } else {
            prev_ref
        };

        run_git(repo_path, &["checkout", &base])?;
        let merge_res = merge_in_checked_out_dir(repo_path, &base, &merge_source, false);
        let restore_res = run_git(repo_path, &["checkout", &restore_target]);

        match (merge_res, restore_res) {
            (Ok((fast_forward, merged_sha)), Ok(_)) => Ok(Some(MergeOutcome {
                branch_name: merge_source,
                base_branch: base,
                auto_committed,
                merged: true,
                fast_forward,
                merged_sha: Some(merged_sha),
            })),
            (Err(merge_err), _) => Err(merge_err),
            (Ok(_), Err(restore_err)) => Err(restore_err),
        }
    }
}

fn resolve_base_branch(repo_path: &Path, requested: &str) -> Result<String, KanbanError> {
    let trimmed = requested.trim();
    if !trimmed.is_empty() {
        let r = format!("refs/heads/{trimmed}");
        if git_ref_exists(repo_path, &r) {
            return Ok(trimmed.to_string());
        }
        return Err(KanbanError::Worktree(format!(
            "base branch '{trimmed}' does not exist in {}",
            repo_path.display()
        )));
    }
    for cand in ["main", "master"] {
        if git_ref_exists(repo_path, &format!("refs/heads/{cand}")) {
            return Ok(cand.to_string());
        }
    }
    let current = run_git(repo_path, &["rev-parse", "--abbrev-ref", "HEAD"])?;
    if current != "HEAD" && !current.is_empty() {
        return Ok(current);
    }
    Err(KanbanError::Worktree(format!(
        "could not determine base branch in {}",
        repo_path.display()
    )))
}

fn git_ref_exists(repo_path: &Path, full_ref: &str) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(repo_path)
        .args(["show-ref", "--verify", "--quiet", full_ref])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn git_is_ancestor(repo_path: &Path, ancestor: &str, descendant: &str) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(repo_path)
        .args(["merge-base", "--is-ancestor", ancestor, descendant])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn git_has_staged_changes(repo_path: &Path) -> bool {
    // `git diff --cached --quiet` exits 1 when there are staged changes, 0 when empty.
    Command::new("git")
        .arg("-C")
        .arg(repo_path)
        .args(["diff", "--cached", "--quiet"])
        .status()
        .map(|s| !s.success())
        .unwrap_or(false)
}

fn find_worktree_for_branch(
    repo_path: &Path,
    branch_ref: &str,
) -> Result<Option<PathBuf>, KanbanError> {
    let out = run_git(repo_path, &["worktree", "list", "--porcelain"])?;
    let mut current_wt: Option<PathBuf> = None;
    for line in out.lines() {
        let trimmed = line.trim();
        if let Some(path) = trimmed.strip_prefix("worktree ") {
            current_wt = Some(PathBuf::from(path));
        } else if let Some(branch) = trimmed.strip_prefix("branch ") {
            if branch == branch_ref {
                return Ok(current_wt);
            }
        } else if trimmed.is_empty() {
            current_wt = None;
        }
    }
    Ok(None)
}

fn ensure_clean_tracked_worktree(
    dir: &Path,
    base_branch: &str,
    merge_source: &str,
) -> Result<(), KanbanError> {
    let dirty = run_git(dir, &["status", "--porcelain", "--untracked-files=no"])?;
    if !dirty.is_empty() {
        return Err(KanbanError::Worktree(format!(
            "cannot merge '{merge_source}' into '{base_branch}': {} has uncommitted changes; commit or stash them first",
            dir.display()
        )));
    }
    Ok(())
}

fn merge_in_checked_out_dir(
    target_dir: &Path,
    base_branch: &str,
    merge_source: &str,
    prefer_ff: bool,
) -> Result<(bool, String), KanbanError> {
    if prefer_ff && run_git(target_dir, &["merge", "--ff-only", merge_source]).is_ok() {
        let sha = run_git(target_dir, &["rev-parse", "HEAD"])?;
        return Ok((true, sha));
    }

    let msg = format!("Merge branch '{merge_source}' into {base_branch}");
    match run_git_with_identity(
        target_dir,
        &["merge", "--no-ff", "--no-edit", "-m", &msg, merge_source],
    ) {
        Ok(_) => {
            let sha = run_git(target_dir, &["rev-parse", "HEAD"])?;
            Ok((false, sha))
        }
        Err(e) => {
            // Always abort a conflicted/failed merge so the base branch worktree stays clean.
            let _ = run_git(target_dir, &["merge", "--abort"]);
            Err(e)
        }
    }
}

fn run_git_with_identity(repo_path: &Path, args: &[&str]) -> Result<String, KanbanError> {
    let has_name = run_git(repo_path, &["config", "--get", "user.name"])
        .map(|s| !s.is_empty())
        .unwrap_or(false);
    let has_email = run_git(repo_path, &["config", "--get", "user.email"])
        .map(|s| !s.is_empty())
        .unwrap_or(false);

    let mut full_args: Vec<&str> = Vec::with_capacity(args.len() + 4);
    if !has_name {
        full_args.push("-c");
        full_args.push("user.name=MidMngmnt Factory");
    }
    if !has_email {
        full_args.push("-c");
        full_args.push("user.email=factory@midmngmnt.local");
    }
    full_args.extend_from_slice(args);
    run_git(repo_path, &full_args)
}

fn run_git(repo_path: &Path, args: &[&str]) -> Result<String, KanbanError> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo_path)
        .args(args)
        .output()
        .map_err(|e| KanbanError::Worktree(format!("failed to execute git {:?}: {e}", args)))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        return Err(KanbanError::Worktree(format!(
            "git {} failed in {}: {}",
            args.join(" "),
            repo_path.display(),
            detail
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn sanitize_card_slug(card_id: &str) -> String {
    card_id
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect()
}
