use crate::model::KanbanError;
use crate::review::MergeReadiness;
use serde::{Deserialize, Serialize};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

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

    /// Resolve `base_branch` to a valid git ref (`<base>`, `origin/<base>`, or exact ref).
    pub fn resolve_base_ref(dir: &Path, base_branch: &str) -> Option<String> {
        let base = base_branch.trim();
        if base.is_empty() {
            return None;
        }
        if git_ref_exists(dir, &format!("refs/heads/{base}")) {
            return Some(base.to_string());
        }
        if git_ref_exists(dir, &format!("refs/remotes/origin/{base}")) {
            return Some(format!("origin/{base}"));
        }
        if git_ref_exists(dir, base) {
            return Some(base.to_string());
        }
        None
    }

    /// Non-mutating dry-run check of whether `target_ref` can merge cleanly into `base_ref`
    /// using `git merge-tree --write-tree --name-only` (never touches working tree or index).
    pub fn check_merge_readiness(
        dir: &Path,
        base_ref: &str,
        target_ref: &str,
        dirty_files: &[String],
    ) -> MergeReadiness {
        if !dirty_files.is_empty() {
            return MergeReadiness::DirtyWorktree {
                files: dirty_files.to_vec(),
            };
        }

        if target_ref == base_ref
            || git_status_ok(dir, &["merge-base", "--is-ancestor", target_ref, base_ref])
        {
            return MergeReadiness::AlreadyMerged;
        }

        if git_status_ok(dir, &["merge-base", "--is-ancestor", base_ref, target_ref]) {
            return MergeReadiness::FastForward;
        }

        let output = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "merge-tree",
                "--write-tree",
                "--name-only",
                base_ref,
                target_ref,
            ])
            .output();

        match output {
            Ok(out) if out.status.success() => MergeReadiness::CleanMerge,
            Ok(out) if out.status.code() == Some(1) => {
                let stdout = String::from_utf8_lossy(&out.stdout);
                let mut conflict_files = Vec::new();
                let mut detail_lines = Vec::new();
                let mut lines = stdout.lines();
                // First line is the tree OID; subsequent non-empty lines before blank line are conflicted paths.
                let _tree_oid = lines.next();
                let mut in_files = true;
                for line in lines {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        in_files = false;
                        continue;
                    }
                    if in_files {
                        conflict_files.push(trimmed.to_string());
                    } else {
                        detail_lines.push(trimmed.to_string());
                    }
                }
                let detail = if detail_lines.is_empty() {
                    format!(
                        "Conflicting merge between '{}' and '{}'",
                        target_ref, base_ref
                    )
                } else {
                    detail_lines.join("; ")
                };
                MergeReadiness::Conflict {
                    files: conflict_files,
                    detail,
                }
            }
            Ok(out) => MergeReadiness::Unknown {
                reason: String::from_utf8_lossy(&out.stderr).trim().to_string(),
            },
            Err(e) => MergeReadiness::Unknown {
                reason: format!("git merge-tree unavailable: {e}"),
            },
        }
    }

    /// Merge `branch_name` into `base_branch` in `repo_path` as part of moving a card to `DONE`.
    ///
    /// Serializes concurrent merges against the same repository via an exclusive lock file in
    /// the repo's common `.git` directory. Fails cleanly without leaving partial merge state if:
    /// - the card's worktree has uncommitted changes,
    /// - the repository has uncommitted changes when a checkout/merge is needed, or
    /// - the merge conflicts (aborts the merge, restores the prior branch, and returns
    ///   `KanbanError::MergeConflict` with the conflicting file paths).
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

        let _merge_lock = RepoMergeLock::acquire(repo_path)?;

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
                let conflict_files = read_unmerged_files(repo_path);
                let _ = run_git(repo_path, &["merge", "--abort"]);
                return Err(classify_merge_failure(branch, base, conflict_files, e));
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
            let conflict_files = read_unmerged_files(repo_path);
            let _ = run_git(repo_path, &["merge", "--abort"]);
            let _ = run_git(repo_path, &["checkout", &prev_ref]);
            return Err(classify_merge_failure(branch, base, conflict_files, e));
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

struct RepoMergeLock {
    path: Option<PathBuf>,
}

impl RepoMergeLock {
    fn acquire(repo_path: &Path) -> Result<Self, KanbanError> {
        let Ok(common_raw) = run_git(repo_path, &["rev-parse", "--git-common-dir"]) else {
            return Ok(Self { path: None });
        };
        let common_dir = {
            let p = PathBuf::from(common_raw.trim());
            if p.is_absolute() {
                p
            } else {
                repo_path.join(p)
            }
        };
        if !common_dir.exists() {
            return Ok(Self { path: None });
        }

        let lock_path = common_dir.join("mid-factory-merge.lock");
        let deadline = Instant::now() + Duration::from_secs(15);
        let stale_after = Duration::from_secs(60);

        loop {
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&lock_path)
            {
                Ok(mut file) => {
                    let _ = writeln!(file, "pid={}", std::process::id());
                    return Ok(Self {
                        path: Some(lock_path),
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    if let Ok(meta) = std::fs::metadata(&lock_path)
                        && let Ok(modified) = meta.modified()
                        && SystemTime::now()
                            .duration_since(modified)
                            .is_ok_and(|age| age > stale_after)
                    {
                        let _ = std::fs::remove_file(&lock_path);
                        continue;
                    }
                    if Instant::now() >= deadline {
                        return Err(KanbanError::Worktree(format!(
                            "timed out waiting for repository merge lock at {}",
                            lock_path.display()
                        )));
                    }
                    thread::sleep(Duration::from_millis(25));
                }
                Err(_) => return Ok(Self { path: None }),
            }
        }
    }
}

impl Drop for RepoMergeLock {
    fn drop(&mut self) {
        if let Some(ref p) = self.path {
            let _ = std::fs::remove_file(p);
        }
    }
}

fn read_unmerged_files(repo_path: &Path) -> Vec<String> {
    run_git(repo_path, &["diff", "--name-only", "--diff-filter=U"])
        .map(|out| {
            out.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn classify_merge_failure(
    branch: &str,
    base: &str,
    conflict_files: Vec<String>,
    err: KanbanError,
) -> KanbanError {
    let detail = err.to_string();
    let is_conflict = !conflict_files.is_empty()
        || detail.contains("CONFLICT")
        || detail.contains("Automatic merge failed")
        || detail.contains("fix conflicts and then commit");
    if is_conflict {
        KanbanError::MergeConflict {
            branch_name: branch.to_string(),
            base_branch: base.to_string(),
            files: conflict_files,
            detail,
        }
    } else {
        KanbanError::Worktree(format!("failed to merge '{branch}' into '{base}': {detail}"))
    }
}

fn git_ref_exists(repo_path: &Path, reference: &str) -> bool {
    git_status_ok(repo_path, &["rev-parse", "--verify", "--quiet", reference])
}

fn git_status_ok(repo_path: &Path, args: &[&str]) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(repo_path)
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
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
