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
