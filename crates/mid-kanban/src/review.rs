use crate::model::{Card, CardEvent};
use crate::verify::{VerificationReport, is_git_worktree};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;
use std::process::{Command, Stdio};

const MAX_REVIEW_COMMITS: usize = 100;
const MAX_TOTAL_DIFF_LINES: usize = 3000;
const MAX_PER_FILE_DIFF_LINES: usize = 600;

/// Non-mutating dry-run prediction of what will happen when the human approves & merges the card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MergeReadiness {
    AlreadyMerged,
    FastForward,
    CleanMerge,
    Conflict { files: Vec<String>, detail: String },
    DirtyWorktree { files: Vec<String> },
    Unknown { reason: String },
}

impl MergeReadiness {
    pub fn short_label(&self) -> &'static str {
        match self {
            MergeReadiness::AlreadyMerged => "ALREADY MERGED",
            MergeReadiness::FastForward => "FAST-FORWARD",
            MergeReadiness::CleanMerge => "CLEAN MERGE",
            MergeReadiness::Conflict { .. } => "MERGE CONFLICT",
            MergeReadiness::DirtyWorktree { .. } => "DIRTY WORKTREE",
            MergeReadiness::Unknown { .. } => "UNCHECKED",
        }
    }

    pub fn is_conflict_or_dirty(&self) -> bool {
        matches!(
            self,
            MergeReadiness::Conflict { .. } | MergeReadiness::DirtyWorktree { .. }
        )
    }
}

/// Single commit summary on a card's branch (`base_branch..head`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewCommit {
    pub sha: String,
    pub short_sha: String,
    pub author: String,
    pub timestamp: i64,
    pub subject: String,
    pub body: String,
}

/// Per-file change summary (`--name-status` + `--numstat`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewFileStat {
    pub path: String,
    pub status: String,
    pub additions: usize,
    pub deletions: usize,
    pub is_binary: bool,
}

/// Parsed per-file unified diff section for interactive review rendering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewFileDiff {
    pub path: String,
    pub status: String,
    pub additions: usize,
    pub deletions: usize,
    pub is_binary: bool,
    pub lines: Vec<String>,
    pub truncated: bool,
}

/// Complete, self-contained code review snapshot for a Kanban card (git commits, file stats,
/// unified diff hunks, dry-run merge readiness, agent submission summary, verification gate
/// results, and pre-human QA/breaker verdict).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewPreview {
    pub card_id: String,
    pub workdir: String,
    pub base_branch: String,
    pub branch_name: Option<String>,
    pub head_sha: Option<String>,
    pub ahead_count: usize,
    pub behind_count: usize,
    pub is_dirty: bool,
    pub dirty_files: Vec<String>,
    pub merge_readiness: MergeReadiness,
    pub commits: Vec<ReviewCommit>,
    pub files: Vec<ReviewFileStat>,
    pub total_additions: usize,
    pub total_deletions: usize,
    pub diff_files: Vec<ReviewFileDiff>,
    pub diff_truncated: bool,
    pub showing_uncommitted_diff: bool,
    pub selected_commit: Option<String>,
    pub latest_submission_summary: Option<String>,
    pub latest_diff_ref: Option<String>,
    pub latest_verification: Option<VerificationReport>,
    pub latest_pre_review_summary: Option<String>,
    pub generated_at: i64,
    pub error: Option<String>,
}

/// Build a rich `ReviewPreview` for `card` using read-only git inspection and `card_events`.
pub fn collect_review_preview(
    card: &Card,
    events: &[CardEvent],
    selected_commit: Option<&str>,
) -> ReviewPreview {
    let generated_at = Utc::now().timestamp();
    let (latest_submission_summary, latest_diff_ref, latest_verification, latest_pre_review_summary) =
        extract_event_review_context(card, events);

    let effective_dir = resolve_git_inspect_dir(card);
    let base_branch = if card.base_branch.trim().is_empty() {
        "main".to_string()
    } else {
        card.base_branch.trim().to_string()
    };

    let mut preview = ReviewPreview {
        card_id: card.id.clone(),
        workdir: effective_dir.clone(),
        base_branch: base_branch.clone(),
        branch_name: card.branch_name.clone(),
        head_sha: None,
        ahead_count: 0,
        behind_count: 0,
        is_dirty: false,
        dirty_files: Vec::new(),
        merge_readiness: MergeReadiness::Unknown {
            reason: "No git diff inspected".to_string(),
        },
        commits: Vec::new(),
        files: Vec::new(),
        total_additions: 0,
        total_deletions: 0,
        diff_files: Vec::new(),
        diff_truncated: false,
        showing_uncommitted_diff: false,
        selected_commit: selected_commit
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        latest_submission_summary,
        latest_diff_ref,
        latest_verification,
        latest_pre_review_summary,
        generated_at,
        error: None,
    };

    let dir_path = Path::new(&effective_dir);
    if !dir_path.exists() || !is_git_worktree(dir_path) {
        preview.error = Some(format!(
            "No git repository/worktree found at {}",
            dir_path.display()
        ));
        return preview;
    }

    // Determine target ref to compare against `base_branch`.
    let using_worktree = card
        .worktree_path
        .as_deref()
        .is_some_and(|wt| !wt.trim().is_empty() && Path::new(wt).exists());
    let target_ref = if using_worktree {
        "HEAD".to_string()
    } else if let Some(br) = card
        .branch_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if git_ref_exists(dir_path, &format!("refs/heads/{br}")) {
            br.to_string()
        } else {
            "HEAD".to_string()
        }
    } else {
        "HEAD".to_string()
    };

    preview.head_sha = run_git_opt(dir_path, &["rev-parse", "--short", &target_ref])
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    // Check working tree cleanliness (only meaningful when inspecting the active worktree or in-place repo).
    if (using_worktree || !card.use_worktree)
        && let Some(porcelain) = run_git_opt(dir_path, &["status", "--porcelain"])
    {
        let dirty: Vec<String> = porcelain
            .lines()
            .map(str::trim_end)
            .filter(|l| !l.trim().is_empty())
            .map(str::to_string)
            .collect();
        preview.is_dirty = !dirty.is_empty();
        preview.dirty_files = dirty;
    }

    let base_ref = resolve_base_ref(dir_path, &base_branch);
    let Some(base_ref) = base_ref else {
        preview.error = Some(format!("Base branch '{base_branch}' not found in git repo"));
        return preview;
    };

    // Ahead / behind counts (`base...target`).
    let rev_range_dots = format!("{base_ref}...{target_ref}");
    if let Some(counts) = run_git_opt(dir_path, &["rev-list", "--left-right", "--count", &rev_range_dots]) {
        let mut parts = counts.split_whitespace();
        preview.behind_count = parts
            .next()
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(0);
        preview.ahead_count = parts
            .next()
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(0);
    }

    // Dry-run merge readiness.
    preview.merge_readiness = compute_merge_readiness(
        dir_path,
        &base_ref,
        &target_ref,
        &preview.dirty_files,
    );

    // Commits on branch (`base..target`).
    let rev_range_two = format!("{base_ref}..{target_ref}");
    preview.commits = read_commits(dir_path, &rev_range_two, MAX_REVIEW_COMMITS);

    // Diff selection: specific commit, full branch diff, or uncommitted working tree diff.
    let (status_map, numstat_list, raw_diff) = if let Some(ref commit_sha) = preview.selected_commit {
        let status_out = run_git_opt(
            dir_path,
            &["diff-tree", "--no-commit-id", "--name-status", "-r", "--root", commit_sha],
        )
        .unwrap_or_default();
        let numstat_out = run_git_opt(
            dir_path,
            &["diff-tree", "--no-commit-id", "--numstat", "-r", "--root", commit_sha],
        )
        .unwrap_or_default();
        let diff_out = run_git_opt(
            dir_path,
            &["show", "--no-color", "--format=", "-U3", commit_sha],
        )
        .unwrap_or_default();
        (
            parse_name_status(&status_out),
            parse_numstat(&numstat_out),
            diff_out,
        )
    } else if preview.ahead_count > 0 {
        let status_out = run_git_opt(dir_path, &["diff", "--name-status", &rev_range_dots])
            .unwrap_or_default();
        let numstat_out = run_git_opt(dir_path, &["diff", "--numstat", &rev_range_dots])
            .unwrap_or_default();
        let diff_out = run_git_opt(dir_path, &["diff", "--no-color", "-U3", &rev_range_dots])
            .unwrap_or_default();
        (
            parse_name_status(&status_out),
            parse_numstat(&numstat_out),
            diff_out,
        )
    } else if preview.is_dirty {
        preview.showing_uncommitted_diff = true;
        let status_out =
            run_git_opt(dir_path, &["diff", "--name-status", "HEAD"]).unwrap_or_default();
        let numstat_out =
            run_git_opt(dir_path, &["diff", "--numstat", "HEAD"]).unwrap_or_default();
        let diff_out =
            run_git_opt(dir_path, &["diff", "--no-color", "-U3", "HEAD"]).unwrap_or_default();
        (
            parse_name_status(&status_out),
            parse_numstat(&numstat_out),
            diff_out,
        )
    } else {
        (HashMap::new(), Vec::new(), String::new())
    };

    let mut files = Vec::with_capacity(numstat_list.len());
    let mut stats_by_path: HashMap<String, (String, usize, usize, bool)> = HashMap::new();
    for (path, additions, deletions, is_binary) in numstat_list {
        let status = status_map
            .get(&path)
            .cloned()
            .unwrap_or_else(|| "M".to_string());
        preview.total_additions = preview.total_additions.saturating_add(additions);
        preview.total_deletions = preview.total_deletions.saturating_add(deletions);
        stats_by_path.insert(path.clone(), (status.clone(), additions, deletions, is_binary));
        files.push(ReviewFileStat {
            path,
            status,
            additions,
            deletions,
            is_binary,
        });
    }
    preview.files = files;

    let (diff_files, diff_truncated) = parse_unified_diff(&raw_diff, &stats_by_path);
    preview.diff_files = diff_files;
    preview.diff_truncated = diff_truncated;
    preview
}

/// Produce a compact Markdown diff & commit summary for injecting into an automated
/// pre-human reviewer / QA / breaker prompt.
pub fn format_review_summary_for_prompt(preview: &ReviewPreview) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "- **Branch:** `{}` -> `{}` (HEAD `{}` | +{} commit(s), {} behind)\n",
        preview.branch_name.as_deref().unwrap_or("HEAD"),
        preview.base_branch,
        preview.head_sha.as_deref().unwrap_or("unknown"),
        preview.ahead_count,
        preview.behind_count,
    ));
    out.push_str(&format!(
        "- **Merge Readiness:** `{}`\n",
        preview.merge_readiness.short_label()
    ));
    out.push_str(&format!(
        "- **Diff Stats:** {} file(s) changed, +{} insertions, -{} deletions\n",
        preview.files.len(),
        preview.total_additions,
        preview.total_deletions,
    ));

    if !preview.commits.is_empty() {
        out.push_str("\n### Commits\n");
        for c in preview.commits.iter().take(20) {
            out.push_str(&format!("- `{}` {} ({})\n", c.short_sha, c.subject, c.author));
        }
    }

    if !preview.files.is_empty() {
        out.push_str("\n### Changed Files\n");
        for f in preview.files.iter().take(40) {
            if f.is_binary {
                out.push_str(&format!("- `[{}]` `{}` (binary)\n", f.status, f.path));
            } else {
                out.push_str(&format!(
                    "- `[{}]` `{}` (+{} / -{})\n",
                    f.status, f.path, f.additions, f.deletions
                ));
            }
        }
    }

    out
}

fn resolve_git_inspect_dir(card: &Card) -> String {
    if let Some(wt) = card
        .worktree_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && Path::new(wt).exists()
    {
        return wt.to_string();
    }
    card.repo_path.clone()
}

fn resolve_base_ref(dir: &Path, base_branch: &str) -> Option<String> {
    if git_ref_exists(dir, &format!("refs/heads/{base_branch}")) {
        return Some(base_branch.to_string());
    }
    if git_ref_exists(dir, &format!("refs/remotes/origin/{base_branch}")) {
        return Some(format!("origin/{base_branch}"));
    }
    if git_ref_exists(dir, base_branch) {
        return Some(base_branch.to_string());
    }
    None
}

fn compute_merge_readiness(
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

    if target_ref == base_ref || git_ok(dir, &["merge-base", "--is-ancestor", target_ref, base_ref])
    {
        return MergeReadiness::AlreadyMerged;
    }

    if git_ok(dir, &["merge-base", "--is-ancestor", base_ref, target_ref]) {
        return MergeReadiness::FastForward;
    }

    // Dry-run 3-way merge without touching index or working tree (`git merge-tree --write-tree`).
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["merge-tree", "--write-tree", "--name-only", base_ref, target_ref])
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

fn read_commits(dir: &Path, range: &str, max_count: usize) -> Vec<ReviewCommit> {
    let limit = format!("-n{max_count}");
    let Some(raw) = run_git_opt(
        dir,
        &[
            "log",
            &limit,
            "--format=%H%x1f%h%x1f%an%x1f%at%x1f%s%x1f%b%x1e",
            range,
        ],
    ) else {
        return Vec::new();
    };

    let mut commits = Vec::new();
    for rec in raw.split('\x1e') {
        let trimmed = rec.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut fields = trimmed.split('\x1f');
        let Some(sha) = fields.next().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let short_sha = fields
            .next()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&sha[..sha.len().min(7)]);
        let author = fields.next().unwrap_or("").trim();
        let timestamp = fields
            .next()
            .and_then(|s| s.trim().parse::<i64>().ok())
            .unwrap_or(0);
        let subject = fields.next().unwrap_or("").trim();
        let body = fields.next().unwrap_or("").trim();

        commits.push(ReviewCommit {
            sha: sha.to_string(),
            short_sha: short_sha.to_string(),
            author: author.to_string(),
            timestamp,
            subject: subject.to_string(),
            body: body.to_string(),
        });
    }
    commits
}

fn parse_name_status(raw: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parts: Vec<&str> = trimmed.split('\t').collect();
        if parts.len() >= 2 {
            let code = parts[0]
                .chars()
                .next()
                .map(|c| c.to_ascii_uppercase().to_string())
                .unwrap_or_else(|| "M".to_string());
            let path = parts.last().copied().unwrap_or(parts[1]).to_string();
            map.insert(path, code);
        }
    }
    map
}

fn parse_numstat(raw: &str) -> Vec<(String, usize, usize, bool)> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parts: Vec<&str> = trimmed.split('\t').collect();
        if parts.len() < 3 {
            continue;
        }
        let is_binary = parts[0] == "-" || parts[1] == "-";
        let additions = parts[0].parse::<usize>().unwrap_or(0);
        let deletions = parts[1].parse::<usize>().unwrap_or(0);
        // Handle rename syntax `old => new` or `{prefix/old => new}` gracefully.
        let path = parts[2..].join("\t");
        out.push((path, additions, deletions, is_binary));
    }
    out
}

fn parse_unified_diff(
    raw: &str,
    stats: &HashMap<String, (String, usize, usize, bool)>,
) -> (Vec<ReviewFileDiff>, bool) {
    let mut files: Vec<ReviewFileDiff> = Vec::new();
    let mut total_lines = 0usize;
    let mut global_truncated = false;

    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            if total_lines >= MAX_TOTAL_DIFF_LINES {
                global_truncated = true;
                break;
            }
            let path = extract_diff_header_path(rest);
            let (status, additions, deletions, is_binary) = stats
                .get(&path)
                .cloned()
                .unwrap_or_else(|| ("M".to_string(), 0, 0, false));
            files.push(ReviewFileDiff {
                path,
                status,
                additions,
                deletions,
                is_binary,
                lines: vec![line.to_string()],
                truncated: false,
            });
            total_lines += 1;
            continue;
        }

        if let Some(cur) = files.last_mut() {
            if total_lines >= MAX_TOTAL_DIFF_LINES {
                cur.truncated = true;
                global_truncated = true;
                break;
            }
            if cur.lines.len() >= MAX_PER_FILE_DIFF_LINES {
                cur.truncated = true;
                continue;
            }
            cur.lines.push(line.to_string());
            total_lines += 1;
        }
    }

    (files, global_truncated)
}

fn extract_diff_header_path(rest: &str) -> String {
    if let Some((_, b_side)) = rest.rsplit_once(" b/") {
        return b_side.trim().trim_matches('"').to_string();
    }
    rest.split_whitespace()
        .last()
        .unwrap_or(rest)
        .trim_start_matches("b/")
        .trim_matches('"')
        .to_string()
}

fn extract_event_review_context(
    card: &Card,
    events: &[CardEvent],
) -> (
    Option<String>,
    Option<String>,
    Option<VerificationReport>,
    Option<String>,
) {
    let mut latest_summary = card.pending_review_summary.clone();
    let mut latest_diff_ref = card.pending_review_diff_ref.clone();
    let mut latest_verification: Option<VerificationReport> = None;
    let mut latest_pre_review = card.pre_review_summary.clone();

    for ev in events.iter().rev() {
        let Ok(val) = serde_json::from_str::<Value>(&ev.payload_json) else {
            continue;
        };

        if latest_summary.is_none()
            && matches!(
                ev.event_type.as_str(),
                "submitted_for_review" | "pre_review_queued"
            )
        {
            latest_summary = val
                .get("summary")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            if latest_diff_ref.is_none() {
                latest_diff_ref = val
                    .get("diff_ref")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
            }
        }

        if latest_verification.is_none()
            && matches!(
                ev.event_type.as_str(),
                "verification_passed" | "verification_failed"
            )
            && let Some(rep_val) = val.get("report")
            && let Ok(rep) = serde_json::from_value::<VerificationReport>(rep_val.clone())
        {
            latest_verification = Some(rep);
        }

        if latest_pre_review.is_none()
            && matches!(
                ev.event_type.as_str(),
                "pre_review_passed" | "pre_review_rejected" | "pre_review_escalated" | "pre_review_failed"
            )
        {
            latest_pre_review = val
                .get("summary")
                .or_else(|| val.get("findings"))
                .or_else(|| val.get("reason"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
        }
    }

    (
        latest_summary,
        latest_diff_ref,
        latest_verification,
        latest_pre_review,
    )
}

fn git_ref_exists(dir: &Path, reference: &str) -> bool {
    git_ok(dir, &["rev-parse", "--verify", "--quiet", reference])
}

fn git_ok(dir: &Path, args: &[&str]) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn run_git_opt(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}
