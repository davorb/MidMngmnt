use crate::model::Card;
use crate::review::MergeReadiness;
use crate::worktree::WorktreeManager;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// Default per-command verification timeout (5 minutes).
pub const DEFAULT_VERIFY_TIMEOUT_SECS: u64 = 300;
/// Maximum captured stdout/stderr bytes retained per verification step (tail-preserved).
pub const MAX_VERIFY_OUTPUT_BYTES: usize = 16 * 1024;
/// Default automated pre-human reviewer persona/role.
pub const DEFAULT_PRE_REVIEW_ROLE: &str = "qa-breaker";
/// Default max automated pre-human bounce cycles before escalating to human review.
pub const DEFAULT_MAX_PRE_REVIEW_ROUNDS: u32 = 2;
/// Optional repository-local verification & pre-review configuration filename.
pub const REPO_FACTORY_CONFIG_FILE: &str = ".mid-factory.json";

const fn default_true() -> bool {
    true
}

const fn default_verify_timeout_secs() -> u64 {
    DEFAULT_VERIFY_TIMEOUT_SECS
}

fn default_reviewer_role() -> String {
    DEFAULT_PRE_REVIEW_ROLE.to_string()
}

const fn default_max_pre_review_rounds() -> u32 {
    DEFAULT_MAX_PRE_REVIEW_ROUNDS
}

/// A single shell verification command run before a card can enter `IN_REVIEW`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationCommand {
    pub name: String,
    pub command: String,
    #[serde(default = "default_verify_timeout_secs")]
    pub timeout_secs: u64,
}

impl VerificationCommand {
    pub fn new(name: impl Into<String>, command: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            command: command.into(),
            timeout_secs: DEFAULT_VERIFY_TIMEOUT_SECS,
        }
    }

    pub fn with_timeout(mut self, timeout_secs: u64) -> Self {
        self.timeout_secs = timeout_secs.max(1);
        self
    }

    /// Parse a CLI spec in `"name=command"` or plain `"command"` format.
    pub fn parse_spec(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Some((lhs, rhs)) = trimmed.split_once('=') {
            let name = lhs.trim();
            let cmd = rhs.trim();
            // Treat `lhs=rhs` as `name=command` only when `lhs` looks like an identifier/label
            // (no spaces or shell operators) and `rhs` is non-empty.
            if !name.is_empty()
                && !cmd.is_empty()
                && !name.contains(char::is_whitespace)
                && !name.contains('/')
            {
                return Some(Self::new(name, cmd));
            }
        }
        let derived_name = derive_command_name(trimmed);
        Some(Self::new(derived_name, trimmed))
    }
}

fn derive_command_name(cmd: &str) -> String {
    let parts: Vec<&str> = cmd.split_whitespace().take(2).collect();
    if parts.is_empty() {
        "check".to_string()
    } else {
        parts.join(" ")
    }
}

/// Configuration for the optional automated pre-human reviewer / QA / breaker stage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreReviewConfig {
    /// When `true`, cards passing automated verification are reviewed by an independent
    /// second-pass reviewer / QA / breaker agent before escalating to a human reviewer.
    #[serde(default)]
    pub enabled: bool,
    /// Optional harness override for the reviewer agent (inherits card harness when `None`).
    #[serde(default)]
    pub harness: Option<String>,
    /// Persona / role label for the automated reviewer (e.g. `qa-breaker`, `security-reviewer`).
    #[serde(default = "default_reviewer_role")]
    pub role: String,
    /// Optional extra instructions injected into the automated reviewer prompt.
    #[serde(default)]
    pub instructions: String,
    /// Maximum QA bounce-back rounds before escalating to human review with attention flag.
    #[serde(default = "default_max_pre_review_rounds")]
    pub max_rounds: u32,
}

impl Default for PreReviewConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            harness: None,
            role: default_reviewer_role(),
            instructions: String::new(),
            max_rounds: DEFAULT_MAX_PRE_REVIEW_ROUNDS,
        }
    }
}

/// Complete verification gate & pre-human reviewer configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationConfig {
    /// Reject review submission if the card's git working tree has uncommitted or untracked changes.
    #[serde(default = "default_true")]
    pub require_clean_worktree: bool,
    /// Ordered shell verification commands executed in the card's effective workdir
    /// (e.g. `cargo test`, `cargo clippy --all-targets -- -D warnings`).
    #[serde(default)]
    pub commands: Vec<VerificationCommand>,
    /// Optional automated pre-human reviewer / QA / breaker stage.
    #[serde(default)]
    pub pre_review: PreReviewConfig,
}

impl Default for VerificationConfig {
    fn default() -> Self {
        Self {
            require_clean_worktree: true,
            commands: Vec::new(),
            pre_review: PreReviewConfig::default(),
        }
    }
}

/// Optional repo-local override file (`.mid-factory.json`) loaded from the card's working directory.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoVerificationOverride {
    #[serde(default)]
    pub require_clean_worktree: Option<bool>,
    #[serde(default)]
    pub commands: Option<Vec<VerificationCommand>>,
    #[serde(default)]
    pub pre_review: Option<PreReviewConfig>,
}

/// Outcome of a single verification gate step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationStepResult {
    pub name: String,
    pub command: String,
    pub passed: bool,
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub timed_out: bool,
    pub duration_ms: u64,
    #[serde(default)]
    pub stdout: String,
    #[serde(default)]
    pub stderr: String,
}

/// Structured report produced by the automated verification gate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationReport {
    pub passed: bool,
    pub workdir: String,
    #[serde(default)]
    pub head_commit: Option<String>,
    pub checked_at: i64,
    pub steps: Vec<VerificationStepResult>,
}

impl VerificationReport {
    pub fn failed_step(&self) -> Option<&VerificationStepResult> {
        self.steps.iter().find(|s| !s.passed)
    }

    pub fn passed_count(&self) -> usize {
        self.steps.iter().filter(|s| s.passed).count()
    }

    /// Format a clear, actionable diagnostic message with stderr/stdout suitable for bouncing
    /// directly back to the coding agent when verification fails.
    pub fn format_bounce_message(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "Verification gate FAILED ({}/{} step(s) passed) in {}:\n",
            self.passed_count(),
            self.steps.len(),
            self.workdir
        ));
        for step in &self.steps {
            let status = if step.passed {
                "PASS".to_string()
            } else if step.timed_out {
                "TIMEOUT".to_string()
            } else {
                format!(
                    "FAIL (exit={})",
                    step.exit_code
                        .map(|c| c.to_string())
                        .unwrap_or_else(|| "signal".to_string())
                )
            };
            out.push_str(&format!(
                "- [{}] {} (`{}`) — {} ms\n",
                status, step.name, step.command, step.duration_ms
            ));
            if !step.passed {
                if !step.stderr.trim().is_empty() {
                    out.push_str("  --- stderr ---\n");
                    for line in step.stderr.trim_end().lines() {
                        out.push_str("  ");
                        out.push_str(line);
                        out.push('\n');
                    }
                }
                if !step.stdout.trim().is_empty() {
                    out.push_str("  --- stdout ---\n");
                    for line in step.stdout.trim_end().lines() {
                        out.push_str("  ");
                        out.push_str(line);
                        out.push('\n');
                    }
                }
            }
        }
        out.push_str("Fix the failing check(s), commit your changes, and re-run `mid-factory board review`.\n");
        out
    }
}

/// Resolve the effective `VerificationConfig` for a card by layering:
/// 1. Board-level persisted/default `VerificationConfig`
/// 2. Optional repo-local `<workdir>/.mid-factory.json` overrides
/// 3. Optional per-card `verification_commands` override
pub fn resolve_verification_config(
    board_cfg: &VerificationConfig,
    workdir: &Path,
    card_override: Option<&[VerificationCommand]>,
) -> VerificationConfig {
    let mut cfg = board_cfg.clone();

    let repo_cfg_path = workdir.join(REPO_FACTORY_CONFIG_FILE);
    if repo_cfg_path.is_file()
        && let Ok(raw) = std::fs::read_to_string(&repo_cfg_path)
        && let Ok(repo_ov) = serde_json::from_str::<RepoVerificationOverride>(&raw)
    {
        if let Some(clean) = repo_ov.require_clean_worktree {
            cfg.require_clean_worktree = clean;
        }
        if let Some(cmds) = repo_ov.commands {
            cfg.commands = cmds;
        }
        if let Some(pre) = repo_ov.pre_review {
            cfg.pre_review = pre;
        }
    }

    if let Some(cmds) = card_override
        && !cmds.is_empty()
    {
        cfg.commands = cmds.to_vec();
    }

    cfg
}

/// Check only whether `workdir` has a clean git working tree (when inside a git work tree).
/// Returns `Ok(None)` when clean or not a git repository, or `Ok(Some(step))` with a failed step
/// listing uncommitted/untracked files.
pub fn check_clean_worktree_step(workdir: &Path) -> Option<VerificationStepResult> {
    if !is_git_worktree(workdir) {
        return None;
    }

    let started = Instant::now();
    let output = Command::new("git")
        .arg("-C")
        .arg(workdir)
        .args(["status", "--porcelain"])
        .output();
    let duration_ms = started.elapsed().as_millis() as u64;

    match output {
        Ok(out) if out.status.success() => {
            let stdout = String::from_utf8_lossy(&out.stdout).trim_end().to_string();
            if stdout.is_empty() {
                Some(VerificationStepResult {
                    name: "clean-worktree".to_string(),
                    command: "git status --porcelain".to_string(),
                    passed: true,
                    exit_code: Some(0),
                    timed_out: false,
                    duration_ms,
                    stdout: String::new(),
                    stderr: String::new(),
                })
            } else {
                let stderr = format!(
                    "Working tree has uncommitted or untracked changes. Commit or clean all files before submitting for review:\n{stdout}"
                );
                Some(VerificationStepResult {
                    name: "clean-worktree".to_string(),
                    command: "git status --porcelain".to_string(),
                    passed: false,
                    exit_code: Some(1),
                    timed_out: false,
                    duration_ms,
                    stdout: truncate_tail(&stdout, MAX_VERIFY_OUTPUT_BYTES),
                    stderr: truncate_tail(&stderr, MAX_VERIFY_OUTPUT_BYTES),
                })
            }
        }
        Ok(out) => Some(VerificationStepResult {
            name: "clean-worktree".to_string(),
            command: "git status --porcelain".to_string(),
            passed: false,
            exit_code: out.status.code(),
            timed_out: false,
            duration_ms,
            stdout: truncate_tail(&String::from_utf8_lossy(&out.stdout), MAX_VERIFY_OUTPUT_BYTES),
            stderr: truncate_tail(&String::from_utf8_lossy(&out.stderr), MAX_VERIFY_OUTPUT_BYTES),
        }),
        Err(e) => Some(VerificationStepResult {
            name: "clean-worktree".to_string(),
            command: "git status --porcelain".to_string(),
            passed: false,
            exit_code: None,
            timed_out: false,
            duration_ms,
            stdout: String::new(),
            stderr: format!("failed to execute git status: {e}"),
        }),
    }
}

/// Dry-run check that the card's branch merges cleanly into `card.base_branch` without conflicts.
/// Returns `None` when not inside a git worktree, when working directly on `base_branch`, or
/// when `git merge-tree` is unavailable.
pub fn check_merge_conflicts_step(card: &Card, workdir: &Path) -> Option<VerificationStepResult> {
    if !is_git_worktree(workdir) {
        return None;
    }

    let base_branch = {
        let b = card.base_branch.trim();
        if b.is_empty() { "main" } else { b }
    };

    let current_branch = read_head_branch(workdir);
    let effective_branch = card
        .branch_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(current_branch.as_deref());
    if effective_branch.is_none_or(|b| b == base_branch) {
        return None;
    }

    let base_ref = WorktreeManager::resolve_base_ref(workdir, base_branch)?;
    let started = Instant::now();
    let readiness = WorktreeManager::check_merge_readiness(workdir, &base_ref, "HEAD", &[]);
    let duration_ms = started.elapsed().as_millis() as u64;
    let cmd_label = format!("git merge-tree --write-tree --name-only {base_ref} HEAD");

    match readiness {
        MergeReadiness::FastForward | MergeReadiness::CleanMerge | MergeReadiness::AlreadyMerged => {
            Some(VerificationStepResult {
                name: "merge-readiness".to_string(),
                command: cmd_label,
                passed: true,
                exit_code: Some(0),
                timed_out: false,
                duration_ms,
                stdout: readiness.short_label().to_string(),
                stderr: String::new(),
            })
        }
        MergeReadiness::Conflict { files, detail } => {
            let branch_label = effective_branch.unwrap_or("HEAD");
            let file_list = if files.is_empty() {
                format!("  ({detail})")
            } else {
                files
                    .iter()
                    .map(|f| format!("  - {f}"))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            let stderr = format!(
                "Merge conflict detected between '{branch_label}' and '{base_branch}':\n{file_list}\n\
                 Run `git merge {base_branch}` in this worktree ({}), resolve all conflicts (preserving both '{base_branch}' and your changes), \
                 re-run build/test checks, commit the merge resolution, and re-run `mid-factory board review`.",
                workdir.display()
            );
            Some(VerificationStepResult {
                name: "merge-readiness".to_string(),
                command: cmd_label,
                passed: false,
                exit_code: Some(1),
                timed_out: false,
                duration_ms,
                stdout: files.join("\n"),
                stderr: truncate_tail(&stderr, MAX_VERIFY_OUTPUT_BYTES),
            })
        }
        MergeReadiness::DirtyWorktree { .. } | MergeReadiness::Unknown { .. } => None,
    }
}

/// Execute the full automated verification gate for `card` in `workdir`.
/// Runs clean-worktree check first (if enabled and inside a git repo), followed by a non-mutating
/// merge-conflict check against `base_branch`, then every configured shell verification command
/// sequentially (fail-fast on first failing step).
pub fn run_verification(
    card: &Card,
    workdir: &Path,
    cfg: &VerificationConfig,
) -> VerificationReport {
    let checked_at = Utc::now().timestamp();
    let head_commit = read_head_short_sha(workdir);
    let mut steps = Vec::new();
    let mut all_passed = true;

    if !workdir.exists() {
        steps.push(VerificationStepResult {
            name: "workdir".to_string(),
            command: format!("test -d {}", workdir.display()),
            passed: false,
            exit_code: Some(1),
            timed_out: false,
            duration_ms: 0,
            stdout: String::new(),
            stderr: format!("Working directory does not exist: {}", workdir.display()),
        });
        return VerificationReport {
            passed: false,
            workdir: workdir.to_string_lossy().to_string(),
            head_commit,
            checked_at,
            steps,
        };
    }

    if cfg.require_clean_worktree
        && let Some(clean_step) = check_clean_worktree_step(workdir)
    {
        let ok = clean_step.passed;
        steps.push(clean_step);
        if !ok {
            return VerificationReport {
                passed: false,
                workdir: workdir.to_string_lossy().to_string(),
                head_commit,
                checked_at,
                steps,
            };
        }
    }

    if let Some(merge_step) = check_merge_conflicts_step(card, workdir) {
        let ok = merge_step.passed;
        steps.push(merge_step);
        if !ok {
            return VerificationReport {
                passed: false,
                workdir: workdir.to_string_lossy().to_string(),
                head_commit,
                checked_at,
                steps,
            };
        }
    }

    for cmd in &cfg.commands {
        let trimmed = cmd.command.trim();
        if trimmed.is_empty() {
            continue;
        }
        let step = run_shell_verification_command(card, workdir, cmd);
        let ok = step.passed;
        steps.push(step);
        if !ok {
            all_passed = false;
            break;
        }
    }

    VerificationReport {
        passed: all_passed,
        workdir: workdir.to_string_lossy().to_string(),
        head_commit,
        checked_at,
        steps,
    }
}

fn run_shell_verification_command(
    card: &Card,
    workdir: &Path,
    cmd: &VerificationCommand,
) -> VerificationStepResult {
    let started = Instant::now();
    let timeout = Duration::from_secs(cmd.timeout_secs.max(1));
    let name = if cmd.name.trim().is_empty() {
        derive_command_name(&cmd.command)
    } else {
        cmd.name.trim().to_string()
    };

    let mut proc_cmd = Command::new("sh");
    proc_cmd
        .arg("-c")
        .arg(&cmd.command)
        .current_dir(workdir)
        .env("MID_CARD_ID", &card.id)
        .env("MID_HOST_ID", &card.host_id)
        .env("MID_REPO_PATH", &card.repo_path)
        .env("MID_WORKDIR", workdir.to_string_lossy().as_ref())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = match proc_cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return VerificationStepResult {
                name,
                command: cmd.command.clone(),
                passed: false,
                exit_code: None,
                timed_out: false,
                duration_ms: started.elapsed().as_millis() as u64,
                stdout: String::new(),
                stderr: format!("failed to spawn verification command: {e}"),
            };
        }
    };

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let stdout_reader = thread::spawn(move || read_pipe_bounded(stdout_pipe));
    let stderr_reader = thread::spawn(move || read_pipe_bounded(stderr_pipe));

    let mut timed_out = false;
    let exit_status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if started.elapsed() >= timeout {
                    timed_out = true;
                    let _ = child.kill();
                    let status = child.wait().ok();
                    break status;
                }
                thread::sleep(Duration::from_millis(25));
            }
            Err(_) => {
                let _ = child.kill();
                break child.wait().ok();
            }
        }
    };

    let stdout_raw = stdout_reader.join().unwrap_or_default();
    let mut stderr_raw = stderr_reader.join().unwrap_or_default();
    if timed_out {
        if !stderr_raw.is_empty() && !stderr_raw.ends_with('\n') {
            stderr_raw.push('\n');
        }
        stderr_raw.push_str(&format!(
            "Verification command timed out after {}s and was terminated.",
            cmd.timeout_secs.max(1)
        ));
    }

    let exit_code = exit_status.and_then(|s| s.code());
    let passed = !timed_out && exit_status.is_some_and(|s| s.success());

    VerificationStepResult {
        name,
        command: cmd.command.clone(),
        passed,
        exit_code,
        timed_out,
        duration_ms: started.elapsed().as_millis() as u64,
        stdout: truncate_tail(&stdout_raw, MAX_VERIFY_OUTPUT_BYTES),
        stderr: truncate_tail(&stderr_raw, MAX_VERIFY_OUTPUT_BYTES),
    }
}

fn read_pipe_bounded<R: Read>(pipe: Option<R>) -> String {
    let Some(mut reader) = pipe else {
        return String::new();
    };
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let hard_cap = MAX_VERIFY_OUTPUT_BYTES * 8;
    let mut dropped = 0usize;
    while let Ok(n) = reader.read(&mut chunk) {
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.len() > hard_cap {
            let excess = buf.len() - MAX_VERIFY_OUTPUT_BYTES * 2;
            buf.drain(..excess);
            dropped = dropped.saturating_add(excess);
        }
    }
    let text = String::from_utf8_lossy(&buf).into_owned();
    if dropped > 0 {
        format!("[... truncated {dropped} earlier bytes ...]\n{text}")
    } else {
        text
    }
}

fn truncate_tail(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut start = s.len() - max_bytes;
    while start < s.len() && !s.is_char_boundary(start) {
        start += 1;
    }
    format!(
        "[... truncated {} bytes ...]\n{}",
        start,
        &s[start..]
    )
}

pub(crate) fn is_git_worktree(dir: &Path) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--is-inside-work-tree"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .is_ok_and(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "true")
}

pub(crate) fn read_head_short_sha(dir: &Path) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--short", "HEAD"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!sha.is_empty()).then_some(sha)
}

fn read_head_branch(dir: &Path) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["symbolic-ref", "--quiet", "--short", "HEAD"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let branch = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!branch.is_empty()).then_some(branch)
}
