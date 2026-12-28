use crate::model::Card;
use crate::review::MergeReadiness;
use crate::worktree::WorktreeManager;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// Default per-command verification timeout (5 minutes).
pub const DEFAULT_VERIFY_TIMEOUT_SECS: u64 = 300;
/// Default worktree teardown hook timeout (60 seconds).
pub const DEFAULT_TEARDOWN_TIMEOUT_SECS: u64 = 60;
/// Maximum captured stdout/stderr bytes retained per verification step (tail-preserved).
pub const MAX_VERIFY_OUTPUT_BYTES: usize = 16 * 1024;
/// Default automated pre-human reviewer persona/role.
pub const DEFAULT_PRE_REVIEW_ROLE: &str = "qa-breaker";
/// Default max automated pre-human bounce cycles before escalating to human review.
pub const DEFAULT_MAX_PRE_REVIEW_ROUNDS: u32 = 2;
/// Optional repository-local verification, worktree bootstrap, & pre-review configuration filename.
pub const REPO_FACTORY_CONFIG_FILE: &str = ".mid-factory.json";

const fn default_true() -> bool {
    true
}

const fn default_verify_timeout_secs() -> u64 {
    DEFAULT_VERIFY_TIMEOUT_SECS
}

const fn default_teardown_timeout_secs() -> u64 {
    DEFAULT_TEARDOWN_TIMEOUT_SECS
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

/// Worktree bootstrapping, shared cache environment, and teardown hooks declared in `.mid-factory.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeBootstrapConfig {
    /// Optional shell command executed inside a freshly created worktree (skipped on reuse).
    #[serde(default)]
    pub setup_cmd: Option<String>,
    /// Timeout in seconds for `setup_cmd` (default: 300s).
    #[serde(default = "default_verify_timeout_secs")]
    pub setup_timeout_secs: u64,
    /// Optional best-effort shell command executed before removing a card's worktree.
    #[serde(default)]
    pub teardown_cmd: Option<String>,
    /// Timeout in seconds for `teardown_cmd` (default: 60s).
    #[serde(default = "default_teardown_timeout_secs")]
    pub teardown_timeout_secs: u64,
    /// Repo-relative paths (e.g. `.env`, `.env.local`, `node_modules`) to symlink from `repo_path`
    /// into the newly created worktree when present in `repo_path` and absent in the worktree.
    #[serde(default)]
    pub symlink_paths: Vec<String>,
    /// Extra environment variables injected into `setup_cmd`, `teardown_cmd`, verification commands,
    /// and launched coding-agent harnesses. Supports `{repo_path}`, `{workdir}`, `{state_dir}`,
    /// `{cache_dir}`, `{card_id}`, `{host_id}`, `{branch}`, and `{base_branch}` placeholders.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Convenience toggle: when `true` (and `CARGO_TARGET_DIR` is not explicitly set in `env`),
    /// shares `<repo_path>/target` as `CARGO_TARGET_DIR` for Cargo repositories.
    #[serde(default)]
    pub share_cargo_target: bool,
}

impl Default for WorktreeBootstrapConfig {
    fn default() -> Self {
        Self {
            setup_cmd: None,
            setup_timeout_secs: DEFAULT_VERIFY_TIMEOUT_SECS,
            teardown_cmd: None,
            teardown_timeout_secs: DEFAULT_TEARDOWN_TIMEOUT_SECS,
            symlink_paths: Vec::new(),
            env: BTreeMap::new(),
            share_cargo_target: false,
        }
    }
}

impl WorktreeBootstrapConfig {
    pub fn is_empty(&self) -> bool {
        self.setup_cmd
            .as_deref()
            .map(str::trim)
            .is_none_or(str::is_empty)
            && self
                .teardown_cmd
                .as_deref()
                .map(str::trim)
                .is_none_or(str::is_empty)
            && self.symlink_paths.is_empty()
            && self.env.is_empty()
            && !self.share_cargo_target
    }
}

/// Optional repo-local factory configuration (`.mid-factory.json`), loaded securely from
/// `base_branch` so an agent cannot tamper with its own verification gates or hooks.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoVerificationOverride {
    #[serde(default)]
    pub require_clean_worktree: Option<bool>,
    #[serde(default)]
    pub commands: Option<Vec<VerificationCommand>>,
    #[serde(default)]
    pub pre_review: Option<PreReviewConfig>,
    /// Additional repo-relative paths or directory prefixes (trailing `/`) flagged when modified
    /// by a card (`.mid-factory.json` is always monitored automatically).
    #[serde(default)]
    pub protected_paths: Vec<String>,
    /// When `true`, touching `.mid-factory.json` or any configured `protected_paths` fails the
    /// automated verification gate directly instead of emitting an audit/review warning.
    #[serde(default)]
    pub block_protected_paths: bool,
    /// Structured worktree bootstrapping, shared cache env, and teardown configuration.
    #[serde(default)]
    pub worktree: Option<WorktreeBootstrapConfig>,
    /// Top-level convenience alias for `worktree.setup_cmd`.
    #[serde(default)]
    pub setup_cmd: Option<String>,
    /// Top-level convenience alias for `worktree.setup_timeout_secs`.
    #[serde(default)]
    pub setup_timeout_secs: Option<u64>,
    /// Top-level convenience alias for `worktree.teardown_cmd`.
    #[serde(default)]
    pub teardown_cmd: Option<String>,
    /// Top-level convenience alias for `worktree.teardown_timeout_secs`.
    #[serde(default)]
    pub teardown_timeout_secs: Option<u64>,
    /// Top-level convenience alias for `worktree.symlink_paths`.
    #[serde(default)]
    pub symlink_paths: Vec<String>,
    /// Top-level convenience alias for `worktree.env`.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Top-level convenience alias for `worktree.share_cargo_target`.
    #[serde(default)]
    pub share_cargo_target: Option<bool>,
}

/// Ergonomic alias for `.mid-factory.json` repository factory configuration.
pub type RepoFactoryConfig = RepoVerificationOverride;

impl RepoVerificationOverride {
    /// Merge top-level convenience fields and the nested `worktree` block into a single
    /// effective `WorktreeBootstrapConfig` (`worktree.*` takes precedence over top-level aliases).
    pub fn effective_worktree_config(&self) -> WorktreeBootstrapConfig {
        let mut out = WorktreeBootstrapConfig {
            setup_cmd: self.setup_cmd.clone(),
            setup_timeout_secs: self
                .setup_timeout_secs
                .unwrap_or(DEFAULT_VERIFY_TIMEOUT_SECS)
                .max(1),
            teardown_cmd: self.teardown_cmd.clone(),
            teardown_timeout_secs: self
                .teardown_timeout_secs
                .unwrap_or(DEFAULT_TEARDOWN_TIMEOUT_SECS)
                .max(1),
            symlink_paths: self.symlink_paths.clone(),
            env: self.env.clone(),
            share_cargo_target: self.share_cargo_target.unwrap_or(false),
        };

        if let Some(ref wt) = self.worktree {
            if wt.setup_cmd.as_deref().is_some_and(|s| !s.trim().is_empty()) {
                out.setup_cmd = wt.setup_cmd.clone();
            }
            if wt.setup_timeout_secs != DEFAULT_VERIFY_TIMEOUT_SECS
                || self.setup_timeout_secs.is_none()
            {
                out.setup_timeout_secs = wt.setup_timeout_secs.max(1);
            }
            if wt
                .teardown_cmd
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            {
                out.teardown_cmd = wt.teardown_cmd.clone();
            }
            if wt.teardown_timeout_secs != DEFAULT_TEARDOWN_TIMEOUT_SECS
                || self.teardown_timeout_secs.is_none()
            {
                out.teardown_timeout_secs = wt.teardown_timeout_secs.max(1);
            }
            for p in &wt.symlink_paths {
                if !out.symlink_paths.contains(p) {
                    out.symlink_paths.push(p.clone());
                }
            }
            for (k, v) in &wt.env {
                out.env.insert(k.clone(), v.clone());
            }
            if wt.share_cargo_target {
                out.share_cargo_target = true;
            }
        }

        out
    }
}

/// Trusted origin from which `.mid-factory.json` was loaded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "ref", rename_all = "snake_case")]
pub enum RepoConfigSource {
    /// Committed git blob read directly from `<base_ref>:.mid-factory.json` (tamper-proof).
    BaseBranch(String),
    /// Local file at `<repo_path>/.mid-factory.json` (used only for non-git dirs or when not in
    /// `base_branch` and the agent runs in an isolated worktree separate from `repo_path`).
    RepoLocalFile(PathBuf),
}

/// Result of securely loading `.mid-factory.json` for a repository.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrustedRepoConfig {
    pub config: Option<RepoVerificationOverride>,
    pub source: Option<RepoConfigSource>,
    pub parse_error: Option<String>,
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
    /// Protected paths (always including `.mid-factory.json` plus repo-configured `protected_paths`)
    /// modified on this card's branch relative to `base_branch`.
    #[serde(default)]
    pub protected_paths_touched: Vec<String>,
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

/// Securely load `.mid-factory.json` for `repo_path` + `base_branch`, never trusting the
/// agent-writable card worktree:
///
/// 1. When `repo_path` is a git repository and `base_branch` resolves to a git ref:
///    - Read `<base_ref>:.mid-factory.json` directly via `git show` (immutable to card branches).
///    - If `.mid-factory.json` is committed on `base_ref`, use it exclusively (even if parsing
///      fails, never fall back to an untrusted worktree copy).
///    - If `.mid-factory.json` is NOT committed on `base_ref`, fall back to `<repo_path>/.mid-factory.json`
///      ONLY when `workdir` is a separate isolated worktree (`workdir != repo_path`) so an in-place
///      agent cannot create an untracked `.mid-factory.json` to override board-level gates.
/// 2. When `repo_path` is not a git repository (or has no resolvable `base_ref`), fall back to
///    `<repo_path>/.mid-factory.json`.
pub fn load_trusted_repo_config(
    repo_path: &Path,
    base_branch: &str,
    workdir: Option<&Path>,
) -> TrustedRepoConfig {
    let base = {
        let b = base_branch.trim();
        if b.is_empty() { "main" } else { b }
    };

    if repo_path.exists()
        && is_git_worktree(repo_path)
        && let Some(base_ref) = WorktreeManager::resolve_base_ref(repo_path, base)
    {
        let spec = format!("{base_ref}:{REPO_FACTORY_CONFIG_FILE}");
        let exists_in_base = Command::new("git")
            .arg("-C")
            .arg(repo_path)
            .args(["cat-file", "-e", &spec])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());

        if exists_in_base {
            match Command::new("git")
                .arg("-C")
                .arg(repo_path)
                .args(["show", &spec])
                .output()
            {
                Ok(out) if out.status.success() => {
                    let raw = String::from_utf8_lossy(&out.stdout);
                    return match serde_json::from_str::<RepoVerificationOverride>(&raw) {
                        Ok(cfg) => TrustedRepoConfig {
                            config: Some(cfg),
                            source: Some(RepoConfigSource::BaseBranch(base_ref)),
                            parse_error: None,
                        },
                        Err(e) => TrustedRepoConfig {
                            config: None,
                            source: Some(RepoConfigSource::BaseBranch(base_ref)),
                            parse_error: Some(format!("failed parsing {spec}: {e}")),
                        },
                    };
                }
                Ok(out) => {
                    return TrustedRepoConfig {
                        config: None,
                        source: Some(RepoConfigSource::BaseBranch(base_ref)),
                        parse_error: Some(format!(
                            "failed reading {spec}: {}",
                            String::from_utf8_lossy(&out.stderr).trim()
                        )),
                    };
                }
                Err(e) => {
                    return TrustedRepoConfig {
                        config: None,
                        source: Some(RepoConfigSource::BaseBranch(base_ref)),
                        parse_error: Some(format!("failed executing git show {spec}: {e}")),
                    };
                }
            }
        }

        // Not committed on `base_ref`: only trust an untracked `<repo_path>/.mid-factory.json`
        // if the agent is isolated in a separate worktree and cannot write into `repo_path`.
        let isolated_from_repo = workdir.is_some_and(|w| !same_path_canonical(repo_path, w));
        if !isolated_from_repo {
            return TrustedRepoConfig::default();
        }
    }

    let local_path = repo_path.join(REPO_FACTORY_CONFIG_FILE);
    if local_path.is_file() {
        match std::fs::read_to_string(&local_path) {
            Ok(raw) => match serde_json::from_str::<RepoVerificationOverride>(&raw) {
                Ok(cfg) => TrustedRepoConfig {
                    config: Some(cfg),
                    source: Some(RepoConfigSource::RepoLocalFile(local_path)),
                    parse_error: None,
                },
                Err(e) => TrustedRepoConfig {
                    config: None,
                    source: Some(RepoConfigSource::RepoLocalFile(local_path)),
                    parse_error: Some(format!("failed parsing {}: {e}", REPO_FACTORY_CONFIG_FILE)),
                },
            },
            Err(e) => TrustedRepoConfig {
                config: None,
                source: Some(RepoConfigSource::RepoLocalFile(local_path)),
                parse_error: Some(format!("failed reading {}: {e}", REPO_FACTORY_CONFIG_FILE)),
            },
        }
    } else {
        TrustedRepoConfig::default()
    }
}

/// Resolve the effective `VerificationConfig` for a card using the tamper-proof trusted
/// `.mid-factory.json` from `repo_path` + `base_branch`:
/// 1. Board-level persisted/default `VerificationConfig`
/// 2. Trusted `.mid-factory.json` loaded from `base_branch` (never the agent worktree)
/// 3. Optional per-card `verification_commands` override
pub fn resolve_verification_config_for_repo(
    board_cfg: &VerificationConfig,
    repo_path: &Path,
    base_branch: &str,
    workdir: Option<&Path>,
    card_override: Option<&[VerificationCommand]>,
) -> VerificationConfig {
    let mut cfg = board_cfg.clone();

    let trusted = load_trusted_repo_config(repo_path, base_branch, workdir);
    if let Some(repo_ov) = trusted.config {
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

/// Resolve the effective `VerificationConfig` for a directory (backwards-compatible wrapper).
/// For git repositories, prefer [`resolve_verification_config_for_repo`] so `.mid-factory.json`
/// is loaded from `base_branch` rather than the agent worktree.
pub fn resolve_verification_config(
    board_cfg: &VerificationConfig,
    workdir: &Path,
    card_override: Option<&[VerificationCommand]>,
) -> VerificationConfig {
    resolve_verification_config_for_repo(board_cfg, workdir, "main", None, card_override)
}

/// Deterministic cache directory for a repository under `<state_dir>/cache/<slug>-<hash>`.
pub fn repo_cache_dir(state_dir: &Path, repo_path: &str) -> PathBuf {
    let trimmed = repo_path.trim();
    let canonical = std::fs::canonicalize(trimmed)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| trimmed.to_string());
    let base_name = Path::new(&canonical)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("repo");
    let slug: String = base_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let slug = slug.trim_matches('-');
    let slug = if slug.is_empty() { "repo" } else { slug };
    // FNV-1a 64-bit hash to keep different repos with identical folder names isolated.
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in canonical.as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    state_dir
        .join("cache")
        .join(format!("{slug}-{:012x}", hash & 0x0000_ffff_ffff_ffff))
}

/// Expand supported `.mid-factory.json` placeholders in an environment value or hook command.
pub fn expand_factory_template(
    raw: &str,
    card: &Card,
    workdir: &Path,
    state_dir: &Path,
    cache_dir: &Path,
) -> String {
    let branch = card
        .branch_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(card.base_branch.as_str());
    let base_branch = {
        let b = card.base_branch.trim();
        if b.is_empty() { "main" } else { b }
    };
    raw.replace("{repo_path}", card.repo_path.trim())
        .replace("{workdir}", workdir.to_string_lossy().as_ref())
        .replace("{state_dir}", state_dir.to_string_lossy().as_ref())
        .replace("{cache_dir}", cache_dir.to_string_lossy().as_ref())
        .replace("{card_id}", &card.id)
        .replace("{host_id}", &card.host_id)
        .replace("{branch}", branch)
        .replace("{base_branch}", base_branch)
}

/// Environment variable names reserved by MidMngmnt that repo config may never spoof.
const RESERVED_FACTORY_ENV_KEYS: &[&str] = &[
    "MID_CARD_ID",
    "MID_HOST_ID",
    "MID_HARNESS",
    "MID_REPO_PATH",
    "MID_WORKDIR",
    "MID_PROMPT_FILE",
    "MID_STDIN_FILE",
    "MID_REVIEWER_ROLE",
    "MID_REVIEW_ROUND",
];

/// Compute resolved extra environment variables for a card from trusted `.mid-factory.json`
/// worktree settings (expanding placeholders, creating `{cache_dir}` if referenced, and applying
/// `share_cargo_target` for Cargo repos).
pub fn resolve_repo_env(
    card: &Card,
    workdir: &Path,
    state_dir: &Path,
    wt_cfg: &WorktreeBootstrapConfig,
) -> BTreeMap<String, String> {
    let cache_dir = repo_cache_dir(state_dir, &card.repo_path);
    let mut needs_cache_dir = wt_cfg
        .setup_cmd
        .as_deref()
        .is_some_and(|s| s.contains("{cache_dir}"))
        || wt_cfg
            .teardown_cmd
            .as_deref()
            .is_some_and(|s| s.contains("{cache_dir}"));

    let mut env = BTreeMap::new();
    for (k, v) in &wt_cfg.env {
        let key = k.trim();
        if key.is_empty() || RESERVED_FACTORY_ENV_KEYS.contains(&key) {
            continue;
        }
        if v.contains("{cache_dir}") {
            needs_cache_dir = true;
        }
        let expanded = expand_factory_template(v, card, workdir, state_dir, &cache_dir);
        env.insert(key.to_string(), expanded);
    }

    if needs_cache_dir {
        let _ = std::fs::create_dir_all(&cache_dir);
    }

    if wt_cfg.share_cargo_target && !env.contains_key("CARGO_TARGET_DIR") {
        let repo_path = Path::new(&card.repo_path);
        if repo_path.join("Cargo.toml").is_file() {
            env.insert(
                "CARGO_TARGET_DIR".to_string(),
                repo_path.join("target").to_string_lossy().into_owned(),
            );
        }
    }

    env
}

/// Detect whether the card's branch (or dirty worktree) modified `.mid-factory.json` or any
/// configured `protected_paths` relative to `card.base_branch`.
pub fn detect_touched_protected_paths(
    card: &Card,
    workdir: &Path,
    extra_protected_paths: &[String],
) -> Vec<String> {
    if !workdir.exists() || !is_git_worktree(workdir) {
        return Vec::new();
    }

    let base_branch = {
        let b = card.base_branch.trim();
        if b.is_empty() { "main" } else { b }
    };

    let mut changed: Vec<String> = Vec::new();

    if let Some(base_ref) = WorktreeManager::resolve_base_ref(workdir, base_branch) {
        let range = format!("{base_ref}...HEAD");
        if let Ok(out) = Command::new("git")
            .arg("-C")
            .arg(workdir)
            .args(["diff", "--name-only", &range])
            .output()
            && out.status.success()
        {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let p = line.trim();
                if !p.is_empty() && !changed.iter().any(|x| x == p) {
                    changed.push(p.to_string());
                }
            }
        }
    }

    // Also include uncommitted/untracked working tree changes so tampering is caught before commit.
    if let Ok(out) = Command::new("git")
        .arg("-C")
        .arg(workdir)
        .args(["status", "--porcelain"])
        .output()
        && out.status.success()
    {
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            if line.len() > 3 {
                let raw_path = line[3..].trim();
                let path = raw_path
                    .rsplit_once(" -> ")
                    .map(|(_, dst)| dst.trim())
                    .unwrap_or(raw_path)
                    .trim_matches('"');
                if !path.is_empty() && !changed.iter().any(|x| x == path) {
                    changed.push(path.to_string());
                }
            }
        }
    }

    let mut rules: Vec<String> = vec![REPO_FACTORY_CONFIG_FILE.to_string()];
    for rule in extra_protected_paths {
        let norm = normalize_protected_rule(rule);
        if !norm.is_empty() && !rules.contains(&norm) {
            rules.push(norm);
        }
    }

    let mut touched = Vec::new();
    for path in changed {
        let norm_path = path.trim_start_matches("./");
        if rules.iter().any(|rule| path_matches_protected_rule(norm_path, rule)) {
            touched.push(norm_path.to_string());
        }
    }
    touched.sort();
    touched.dedup();
    touched
}

fn normalize_protected_rule(raw: &str) -> String {
    let trimmed = raw.trim().replace('\\', "/");
    let stripped = trimmed.trim_start_matches("./").trim_start_matches('/');
    stripped.to_string()
}

fn path_matches_protected_rule(path: &str, rule: &str) -> bool {
    let norm_path = path.replace('\\', "/");
    if let Some(dir_prefix) = rule.strip_suffix('/') {
        norm_path == dir_prefix || norm_path.starts_with(rule)
    } else {
        norm_path == rule || norm_path.starts_with(&format!("{rule}/"))
    }
}

fn same_path_canonical(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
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

/// Dry-run check that the card's dedicated branch merges cleanly into `card.base_branch` without
/// conflicts. Returns `None` when the card has no dedicated branch (e.g. `use_worktree = false`),
/// when working directly on `base_branch`, when not inside a git worktree, or when
/// `git merge-tree` is unavailable.
pub fn check_merge_conflicts_step(card: &Card, workdir: &Path) -> Option<VerificationStepResult> {
    if !is_git_worktree(workdir) {
        return None;
    }

    let base_branch = {
        let b = card.base_branch.trim();
        if b.is_empty() { "main" } else { b }
    };

    let branch_name = card
        .branch_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    if branch_name == base_branch {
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
                "Merge conflict detected between '{branch_name}' and '{base_branch}':\n{file_list}\n\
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
    run_verification_with_options(card, workdir, cfg, &BTreeMap::new(), &[], false)
}

/// Execute the full automated verification gate with extra trusted repository environment
/// variables and protected-path enforcement options.
pub fn run_verification_with_options(
    card: &Card,
    workdir: &Path,
    cfg: &VerificationConfig,
    extra_env: &BTreeMap<String, String>,
    protected_paths: &[String],
    block_protected_paths: bool,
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
            protected_paths_touched: Vec::new(),
        };
    }

    let protected_paths_touched = detect_touched_protected_paths(card, workdir, protected_paths);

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
                protected_paths_touched,
            };
        }
    }

    if block_protected_paths && !protected_paths_touched.is_empty() {
        let list = protected_paths_touched
            .iter()
            .map(|p| format!("  - {p}"))
            .collect::<Vec<_>>()
            .join("\n");
        steps.push(VerificationStepResult {
            name: "protected-paths".to_string(),
            command: "protected-paths policy check".to_string(),
            passed: false,
            exit_code: Some(1),
            timed_out: false,
            duration_ms: 0,
            stdout: protected_paths_touched.join("\n"),
            stderr: format!(
                "Protected path(s) modified on this branch (blocked by base_branch {REPO_FACTORY_CONFIG_FILE} policy):\n{list}\nRevert changes to protected paths before re-submitting for review."
            ),
        });
        return VerificationReport {
            passed: false,
            workdir: workdir.to_string_lossy().to_string(),
            head_commit,
            checked_at,
            steps,
            protected_paths_touched,
        };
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
                protected_paths_touched,
            };
        }
    }

    for cmd in &cfg.commands {
        let trimmed = cmd.command.trim();
        if trimmed.is_empty() {
            continue;
        }
        let step = run_shell_verification_command(card, workdir, cmd, extra_env);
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
        protected_paths_touched,
    }
}

pub(crate) struct ShellCommandResult {
    pub passed: bool,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub duration_ms: u64,
    pub stdout: String,
    pub stderr: String,
}

/// Execute `sh -c <command>` in `workdir` with `extra_env`, standard `MID_*` environment
/// variables, a hard timeout, and bounded tail-preserved stdout/stderr capture.
pub(crate) fn run_shell_command_bounded(
    card: &Card,
    workdir: &Path,
    command: &str,
    timeout_secs: u64,
    extra_env: &BTreeMap<String, String>,
) -> ShellCommandResult {
    let started = Instant::now();
    let timeout = Duration::from_secs(timeout_secs.max(1));

    let mut proc_cmd = Command::new("sh");
    proc_cmd
        .arg("-c")
        .arg(command)
        .current_dir(workdir)
        .envs(extra_env)
        .env("MID_CARD_ID", &card.id)
        .env("MID_HOST_ID", &card.host_id)
        .env("MID_REPO_PATH", &card.repo_path)
        .env("MID_WORKDIR", workdir.to_string_lossy().as_ref())
        .env("MID_BASE_BRANCH", &card.base_branch)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    if let Some(branch) = card
        .branch_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        proc_cmd.env("MID_BRANCH", branch);
    }

    let mut child = match proc_cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return ShellCommandResult {
                passed: false,
                exit_code: None,
                timed_out: false,
                duration_ms: started.elapsed().as_millis() as u64,
                stdout: String::new(),
                stderr: format!("failed to spawn command: {e}"),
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
            "Command timed out after {}s and was terminated.",
            timeout_secs.max(1)
        ));
    }

    let exit_code = exit_status.and_then(|s| s.code());
    let passed = !timed_out && exit_status.is_some_and(|s| s.success());

    ShellCommandResult {
        passed,
        exit_code,
        timed_out,
        duration_ms: started.elapsed().as_millis() as u64,
        stdout: truncate_tail(&stdout_raw, MAX_VERIFY_OUTPUT_BYTES),
        stderr: truncate_tail(&stderr_raw, MAX_VERIFY_OUTPUT_BYTES),
    }
}

fn run_shell_verification_command(
    card: &Card,
    workdir: &Path,
    cmd: &VerificationCommand,
    extra_env: &BTreeMap<String, String>,
) -> VerificationStepResult {
    let name = if cmd.name.trim().is_empty() {
        derive_command_name(&cmd.command)
    } else {
        cmd.name.trim().to_string()
    };
    let res = run_shell_command_bounded(card, workdir, &cmd.command, cmd.timeout_secs, extra_env);
    VerificationStepResult {
        name,
        command: cmd.command.clone(),
        passed: res.passed,
        exit_code: res.exit_code,
        timed_out: res.timed_out,
        duration_ms: res.duration_ms,
        stdout: res.stdout,
        stderr: res.stderr,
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
