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

/// Result of merging a card's branch into its target `base_branch` on approval (`DONE`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeResult {
    pub branch_name: String,
    pub base_branch: String,
    pub target_commit: String,
    pub already_merged: bool,
    pub fast_forward: bool,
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
        if let Err(first_err) = run_git(repo_path, &["worktree", "remove", "--force", &wt_str]) {
            // Double `--force` handles dirty worktrees containing nested submodules/repos.
            if run_git(
                repo_path,
                &["worktree", "remove", "--force", "--force", &wt_str],
            )
            .is_err()
            {
                return Err(first_err);
            }
        }
        let _ = run_git(repo_path, &["worktree", "prune"]);
        Ok(true)
    }

    /// Delete a factory-owned local git branch (`factory/<slug>`), refusing to delete
    /// non-factory branches or a branch currently checked out in `repo_path`.
    /// Returns `Ok(true)` if the branch existed and was deleted, or `Ok(false)` if it did not exist.
    pub fn delete_branch(repo_path: &Path, branch_name: &str) -> Result<bool, KanbanError> {
        let branch = branch_name.trim();
        if branch.is_empty() || !branch.starts_with("factory/") || !repo_path.exists() {
            return Ok(false);
        }

        let branch_ref = format!("refs/heads/{branch}");
        if !git_status_ok(repo_path, &["show-ref", "--verify", "--quiet", &branch_ref]) {
            return Ok(false);
        }

        let current_branch = run_git(repo_path, &["symbolic-ref", "--quiet", "--short", "HEAD"])
            .ok()
            .filter(|s| !s.is_empty());
        if current_branch.as_deref() == Some(branch) {
            return Err(KanbanError::Worktree(format!(
                "cannot delete branch '{branch}' because it is currently checked out in {}",
                repo_path.display()
            )));
        }

        run_git(repo_path, &["branch", "-D", branch])?;
        Ok(true)
    }

    /// Merge `branch_name` into `base_branch` in `repo_path` as part of moving a card to `DONE`.
    ///
    /// Fails cleanly without leaving partial merge state if:
    /// - the card's worktree has uncommitted changes,
    /// - the repository has uncommitted changes when a checkout/merge is needed, or
    /// - the merge conflicts (aborts the merge and restores the prior branch).
    pub fn merge_into_base(
        repo_path: &Path,
        worktree_path: Option<&Path>,
        branch_name: &str,
        base_branch: &str,
    ) -> Result<MergeResult, KanbanError> {
        if !repo_path.exists() {
            return Err(KanbanError::Worktree(format!(
                "repository path does not exist: {}",
                repo_path.display()
            )));
        }

        let branch = branch_name.trim();
        let base = {
            let b = base_branch.trim();
            if b.is_empty() { "main" } else { b }
        };

        let branch_ref = format!("refs/heads/{branch}");
        let base_ref = format!("refs/heads/{base}");

        if !git_status_ok(repo_path, &["show-ref", "--verify", "--quiet", &branch_ref]) {
            return Err(KanbanError::Worktree(format!(
                "card branch '{branch}' does not exist in {}",
                repo_path.display()
            )));
        }
        if !git_status_ok(repo_path, &["show-ref", "--verify", "--quiet", &base_ref]) {
            return Err(KanbanError::Worktree(format!(
                "base branch '{base}' does not exist in {}",
                repo_path.display()
            )));
        }

        if let Some(wt) = worktree_path
            && wt.exists()
        {
            let wt_status = run_git(wt, &["status", "--porcelain"])?;
            if !wt_status.is_empty() {
                return Err(KanbanError::Worktree(format!(
                    "worktree {} has uncommitted changes; commit or discard them before moving card to DONE",
                    wt.display()
                )));
            }
        }

        if branch == base
            || git_status_ok(
                repo_path,
                &["merge-base", "--is-ancestor", &branch_ref, &base_ref],
            )
        {
            let target_commit = run_git(repo_path, &["rev-parse", &base_ref])?;
            return Ok(MergeResult {
                branch_name: branch.to_string(),
                base_branch: base.to_string(),
                target_commit,
                already_merged: true,
                fast_forward: false,
            });
        }

        let is_ff = git_status_ok(
            repo_path,
            &["merge-base", "--is-ancestor", &base_ref, &branch_ref],
        );
        let current_branch = run_git(repo_path, &["symbolic-ref", "--quiet", "--short", "HEAD"])
            .ok()
            .filter(|s| !s.is_empty());

        if current_branch.as_deref() == Some(base) {
            let repo_status = run_git(repo_path, &["status", "--porcelain"])?;
            if !repo_status.is_empty() {
                return Err(KanbanError::Worktree(format!(
                    "repository {} has uncommitted changes on '{base}'; commit or stash them before approving",
                    repo_path.display()
                )));
            }

            if let Err(e) = run_git_with_identity(repo_path, &["merge", "--no-edit", branch]) {
                let _ = run_git(repo_path, &["merge", "--abort"]);
                return Err(KanbanError::Worktree(format!(
                    "failed to merge '{branch}' into '{base}': {e}"
                )));
            }

            let target_commit = run_git(repo_path, &["rev-parse", &base_ref])?;
            return Ok(MergeResult {
                branch_name: branch.to_string(),
                base_branch: base.to_string(),
                target_commit,
                already_merged: false,
                fast_forward: is_ff,
            });
        }

        // Fast-forward base branch ref directly when not checked out in repo_path.
        if is_ff {
            let refspec = format!("{branch_ref}:{base_ref}");
            if run_git(repo_path, &["fetch", ".", &refspec]).is_ok() {
                let target_commit = run_git(repo_path, &["rev-parse", &base_ref])?;
                return Ok(MergeResult {
                    branch_name: branch.to_string(),
                    base_branch: base.to_string(),
                    target_commit,
                    already_merged: false,
                    fast_forward: true,
                });
            }
        }

        // Non-FF merge while repo_path is on another branch: require clean tree, switch, merge, restore.
        let repo_status = run_git(repo_path, &["status", "--porcelain"])?;
        if !repo_status.is_empty() {
            return Err(KanbanError::Worktree(format!(
                "repository {} is on '{}' with uncommitted changes; cannot switch to '{base}' to merge '{branch}'",
                repo_path.display(),
                current_branch.as_deref().unwrap_or("detached HEAD")
            )));
        }

        let prev_ref = match current_branch {
            Some(b) => b,
            None => run_git(repo_path, &["rev-parse", "HEAD"])?,
        };
        run_git(repo_path, &["checkout", base])?;
        if let Err(e) = run_git_with_identity(repo_path, &["merge", "--no-edit", branch]) {
            let _ = run_git(repo_path, &["merge", "--abort"]);
            let _ = run_git(repo_path, &["checkout", &prev_ref]);
            return Err(KanbanError::Worktree(format!(
                "failed to merge '{branch}' into '{base}': {e}"
            )));
        }
        let target_commit = run_git(repo_path, &["rev-parse", &base_ref])?;
        let _ = run_git(repo_path, &["checkout", &prev_ref]);

        Ok(MergeResult {
            branch_name: branch.to_string(),
            base_branch: base.to_string(),
            target_commit,
            already_merged: false,
            fast_forward: is_ff,
        })
    }
}

fn git_status_ok(repo_path: &Path, args: &[&str]) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(repo_path)
        .args(args)
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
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
