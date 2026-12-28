use crate::model::{Card, CardEvent, KanbanError};
use crate::review::{ReviewPreview, format_review_summary_for_prompt};
use crate::verify::PreReviewConfig;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// How a harness receives its rendered prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum PromptDelivery {
    /// Pass `<flag> <prompt_file_path>` to the executable (e.g. `--prompt-file /path/to/prompt.md`).
    FlagFile { flag: String },
    /// Pass optional `<flag>` followed by the prompt text inline as an argv element
    /// (e.g. `agy --mode auto --dangerously-skip-permissions --settings '{"trustedWorkspaces":["/path"]}' -i "<prompt>"`).
    ArgInline { flag: Option<String> },
    /// Pipe the generated prompt file into the executable's stdin.
    StdinFile,
}

/// Declarative configuration for a pluggable coding-agent harness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessConfig {
    pub name: String,
    pub executable: String,
    #[serde(default)]
    pub args_template: Vec<String>,
    pub prompt_delivery: PromptDelivery,
    #[serde(default)]
    pub resume_flag: Option<String>,
    #[serde(default)]
    pub cooldown_secs: u64,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

/// Fully resolved OS command ready for a `SessionLauncher`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DispatchCommand {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: BTreeMap<String, String>,
    pub stdin_file: Option<PathBuf>,
}

/// Adapter converting a Kanban card + prompt into concrete start/resume CLI invocations.
pub trait HarnessAdapter: Send + Sync {
    fn name(&self) -> &str;
    fn config(&self) -> &HarnessConfig;

    fn build_start_command(
        &self,
        card: &Card,
        workdir: &Path,
        prompt_file: &Path,
        prompt_text: &str,
    ) -> Result<DispatchCommand, KanbanError>;

    fn build_resume_command(
        &self,
        card: &Card,
        workdir: &Path,
        harness_session_id: &str,
        prompt_file: &Path,
        prompt_text: &str,
    ) -> Result<Option<DispatchCommand>, KanbanError>;
}

/// Standard config-driven harness adapter supporting `agy`, `claude`, `codex`, `mock`, and custom presets.
#[derive(Debug, Clone)]
pub struct ConfigurableHarness {
    config: HarnessConfig,
}

impl ConfigurableHarness {
    pub fn new(config: HarnessConfig) -> Self {
        Self { config }
    }

    fn expand_args(
        &self,
        card: &Card,
        workdir: &Path,
        prompt_file: &Path,
        prompt_text: &str,
    ) -> Vec<String> {
        let workdir_s = workdir.to_string_lossy();
        let prompt_file_s = prompt_file.to_string_lossy();
        let branch = card
            .branch_name
            .as_deref()
            .unwrap_or(card.base_branch.as_str());
        let agy_trust_settings = self
            .config
            .args_template
            .iter()
            .any(|tok| tok.contains("{agy_trust_settings}"))
            .then(|| agy_trust_settings_json(workdir));

        self.config
            .args_template
            .iter()
            .map(|tok| {
                let mut expanded = tok.replace("{workdir}", &workdir_s);
                if let Some(ref settings) = agy_trust_settings {
                    expanded = expanded.replace("{agy_trust_settings}", settings);
                }
                expanded
                    .replace("{card_id}", &card.id)
                    .replace("{branch}", branch)
                    .replace("{prompt_file}", &prompt_file_s)
                    .replace("{prompt}", prompt_text)
            })
            .collect()
    }

    fn apply_prompt_delivery(
        &self,
        args: &mut Vec<String>,
        prompt_file: &Path,
        prompt_text: &str,
    ) -> Option<PathBuf> {
        match &self.config.prompt_delivery {
            PromptDelivery::FlagFile { flag } => {
                args.push(flag.clone());
                args.push(prompt_file.to_string_lossy().to_string());
                None
            }
            PromptDelivery::ArgInline { flag } => {
                if let Some(f) = flag {
                    args.push(f.clone());
                }
                args.push(prompt_text.to_string());
                None
            }
            PromptDelivery::StdinFile => Some(prompt_file.to_path_buf()),
        }
    }

    fn build_env(&self, card: &Card, prompt_file: &Path) -> BTreeMap<String, String> {
        let mut env = self.config.env.clone();
        env.insert("MID_CARD_ID".to_string(), card.id.clone());
        env.insert("MID_HOST_ID".to_string(), card.host_id.clone());
        env.insert("MID_HARNESS".to_string(), self.config.name.clone());
        env.insert("MID_REPO_PATH".to_string(), card.repo_path.clone());
        env.insert(
            "MID_PROMPT_FILE".to_string(),
            prompt_file.to_string_lossy().to_string(),
        );
        env
    }
}

impl HarnessAdapter for ConfigurableHarness {
    fn name(&self) -> &str {
        &self.config.name
    }

    fn config(&self) -> &HarnessConfig {
        &self.config
    }

    fn build_start_command(
        &self,
        card: &Card,
        workdir: &Path,
        prompt_file: &Path,
        prompt_text: &str,
    ) -> Result<DispatchCommand, KanbanError> {
        if self.config.executable.trim().is_empty() {
            return Err(KanbanError::Harness(format!(
                "harness '{}' has empty executable",
                self.config.name
            )));
        }
        let mut args = self.expand_args(card, workdir, prompt_file, prompt_text);
        let stdin_file = self.apply_prompt_delivery(&mut args, prompt_file, prompt_text);
        Ok(DispatchCommand {
            program: self.config.executable.clone(),
            args,
            cwd: workdir.to_path_buf(),
            env: self.build_env(card, prompt_file),
            stdin_file,
        })
    }

    fn build_resume_command(
        &self,
        card: &Card,
        workdir: &Path,
        harness_session_id: &str,
        prompt_file: &Path,
        prompt_text: &str,
    ) -> Result<Option<DispatchCommand>, KanbanError> {
        let Some(resume_flag) = self
            .config
            .resume_flag
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Ok(None);
        };
        let session_id = harness_session_id.trim();
        if session_id.is_empty() {
            return Ok(None);
        }

        let mut args = self.expand_args(card, workdir, prompt_file, prompt_text);
        args.push(resume_flag.to_string());
        args.push(session_id.to_string());
        let stdin_file = self.apply_prompt_delivery(&mut args, prompt_file, prompt_text);

        Ok(Some(DispatchCommand {
            program: self.config.executable.clone(),
            args,
            cwd: workdir.to_path_buf(),
            env: self.build_env(card, prompt_file),
            stdin_file,
        }))
    }
}

/// Build an inline `agy --settings` JSON payload that trusts `workdir` (including its
/// canonicalized path when it differs, such as through symlinks) for the session only,
/// without modifying `~/.gemini/antigravity-cli/settings.json`.
pub fn agy_trust_settings_json(workdir: &Path) -> String {
    let mut workspaces = Vec::new();
    if let Ok(canonical) = std::fs::canonicalize(workdir) {
        workspaces.push(canonical.to_string_lossy().into_owned());
    }
    let raw = workdir.to_string_lossy().into_owned();
    if !workspaces.iter().any(|p| p == &raw) {
        workspaces.push(raw);
    }
    serde_json::json!({ "trustedWorkspaces": workspaces }).to_string()
}

/// Built-in harness presets (running in auto mode by default): `agy` (default, verified against
/// `agy --help`), `claude`, `codex`, and `mock`.
pub fn default_harnesses() -> BTreeMap<String, HarnessConfig> {
    let mut map = BTreeMap::new();

    map.insert(
        "agy".to_string(),
        HarnessConfig {
            name: "agy".to_string(),
            executable: "agy".to_string(),
            args_template: vec![
                "--mode".into(),
                "auto".into(),
                "--dangerously-skip-permissions".into(),
                "--settings".into(),
                "{agy_trust_settings}".into(),
            ],
            prompt_delivery: PromptDelivery::ArgInline {
                flag: Some("-i".into()),
            },
            resume_flag: Some("--resume".into()),
            cooldown_secs: 5,
            env: BTreeMap::new(),
        },
    );

    map.insert(
        "claude".to_string(),
        HarnessConfig {
            name: "claude".to_string(),
            executable: "claude".to_string(),
            args_template: vec!["--permission-mode".into(), "auto".into()],
            prompt_delivery: PromptDelivery::ArgInline { flag: None },
            resume_flag: Some("--resume".into()),
            cooldown_secs: 5,
            env: BTreeMap::new(),
        },
    );

    map.insert(
        "codex".to_string(),
        HarnessConfig {
            name: "codex".to_string(),
            executable: "codex".to_string(),
            args_template: vec!["exec".into(), "--approve-for-me".into()],
            prompt_delivery: PromptDelivery::StdinFile,
            resume_flag: None,
            cooldown_secs: 5,
            env: BTreeMap::new(),
        },
    );

    map.insert(
        "mock".to_string(),
        HarnessConfig {
            name: "mock".to_string(),
            executable: "sh".to_string(),
            args_template: vec!["-c".into(), "cat >/dev/null".into()],
            prompt_delivery: PromptDelivery::StdinFile,
            resume_flag: None,
            cooldown_secs: 0,
            env: BTreeMap::new(),
        },
    );

    map
}

/// Render a structured task prompt file containing spec, workspace context, exact
/// `mid-factory` CLI commands, and (when present) review feedback + full audit history.
pub fn render_card_prompt(
    card: &Card,
    workdir: &Path,
    owner: &str,
    state_dir: &Path,
    events: &[CardEvent],
    review_note: Option<&str>,
) -> String {
    let state_arg = state_dir.to_string_lossy();
    let branch_line = card
        .branch_name
        .as_deref()
        .unwrap_or(card.base_branch.as_str());

    let mut out = String::new();
    out.push_str("# MidMngmnt Kanban Software Factory Assignment\n\n");
    out.push_str(&format!("- **Card ID:** `{}`\n", card.id));
    out.push_str(&format!("- **Host:** `{}`\n", card.host_id));
    out.push_str(&format!("- **Title:** {}\n", card.title));
    out.push_str(&format!("- **Harness:** `{}`\n", card.harness));
    out.push_str(&format!("- **Working Directory:** `{}`\n", workdir.display()));
    out.push_str(&format!("- **Repository:** `{}`\n", card.repo_path));
    out.push_str(&format!("- **Branch:** `{branch_line}` (base `{}`)\n", card.base_branch));
    out.push_str(&format!("- **Lease Owner:** `{owner}`\n"));
    out.push_str(&format!(
        "- **Retry:** `{}/{}`\n\n",
        card.retry_count, card.max_retries
    ));

    let stacked_from: Option<(String, String)> = events.iter().rev().find_map(|ev| {
        if ev.event_type != "worktree_stacked" {
            return None;
        }
        let val = serde_json::from_str::<serde_json::Value>(&ev.payload_json).ok()?;
        let dep_id = val.get("stacked_from_card_id")?.as_str()?.to_string();
        let dep_branch = val.get("stacked_from_branch")?.as_str()?.to_string();
        Some((dep_id, dep_branch))
    });

    if card.parent_epic_id.is_some()
        || !card.depends_on.is_empty()
        || !card.scope_hints.is_empty()
        || stacked_from.is_some()
    {
        out.push_str("## Task DAG, Epic & Scope Hints\n\n");
        if let Some(ref epic_id) = card.parent_epic_id {
            out.push_str(&format!("- **Parent Epic:** `{epic_id}`\n"));
        }
        if !card.depends_on.is_empty() {
            out.push_str(&format!(
                "- **Depends On:** {}\n",
                card.depends_on
                    .iter()
                    .map(|d| format!("`{d}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if let Some((ref dep_id, ref dep_branch)) = stacked_from {
            out.push_str(&format!(
                "- **Stacked Branch:** This worktree was branched off upstream dependency `{dep_id}` (`{dep_branch}`). Keep changes focused on this card's delta.\n"
            ));
        }
        if !card.scope_hints.is_empty() {
            out.push_str(&format!(
                "- **Declared Scope Hints:** {}\n",
                card.scope_hints
                    .iter()
                    .map(|s| format!("`{s}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
            out.push_str(
                "  Stay within these files/modules where possible so parallel cards on other subsystems merge cleanly without conflicts.\n",
            );
        }
        out.push('\n');
    }

    out.push_str("## Specification & Acceptance Criteria\n\n");
    if card.spec.trim().is_empty() {
        out.push_str("(No additional specification provided.)\n\n");
    } else {
        out.push_str(card.spec.trim());
        out.push_str("\n\n");
    }

    if let Some(note) = review_note.map(str::trim).filter(|s| !s.is_empty()) {
        out.push_str("## Review Feedback (Action Required)\n\n");
        out.push_str("Your previous submission was returned for revisions with the following feedback:\n\n");
        out.push_str(&format!("> {note}\n\n"));
        out.push_str("Address every point in the feedback, re-verify tests, commit your changes, and re-submit for review.\n\n");
    }

    if !events.is_empty() {
        out.push_str("## Card Event History\n\n");
        for ev in events {
            out.push_str(&format!(
                "- [#{} @ {}] `{}` by `{}`: `{}`\n",
                ev.id, ev.created_at, ev.event_type, ev.actor, ev.payload_json
            ));
        }
        out.push('\n');
    }

    out.push_str("## Factory Lifecycle Commands\n\n");
    out.push_str(
        "Use these exact commands to report state transitions back to the Kanban board. **Do NOT run periodic heartbeats or polling timers** — the host monitors your session process automatically without using tokens.\n\n",
    );
    out.push_str("```bash\n");
    out.push_str(&format!(
        "# Mark card blocked if waiting on user input/approval (and clear once unblocked):\nmid-factory --state-dir \"{state_arg}\" --host-id \"{}\" board block {} --actor \"agent:{}\" --reason \"<why blocked>\"\nmid-factory --state-dir \"{state_arg}\" --host-id \"{}\" board unblock {} --actor \"agent:{}\"\n\n",
        card.host_id, card.id, owner, card.host_id, card.id, owner
    ));
    out.push_str(&format!(
        "# Submit completed work for mandatory human review (IN_PROGRESS -> IN_REVIEW):\nmid-factory --state-dir \"{state_arg}\" --host-id \"{}\" board review {} --actor \"agent:{}\" --summary \"<concise summary of changes and verification>\"\n\n",
        card.host_id, card.id, owner
    ));
    out.push_str(&format!(
        "# Report an unrecoverable error or blocker:\nmid-factory --state-dir \"{state_arg}\" --host-id \"{}\" board fail {} --actor \"agent:{}\" --reason \"<reason>\"\n",
        card.host_id, card.id, owner
    ));
    out.push_str("```\n\n");
    out.push_str(&format!(
        "**IMPORTANT:** Commit all changes on `{branch_line}` before submitting for review — `board review` runs the automated verification gate (clean worktree + merge-conflict check against `{}` + configured build/test/lint checks) and optional automated pre-human QA review before escalating to a human, and approving `IN_REVIEW -> DONE` automatically merges `{branch_line}` into `{}`. If `{}` has advanced and causes merge conflicts, run `git merge {}` inside this worktree, resolve conflicts carefully, re-run verification checks, commit, and re-submit. Only a human operator may approve `IN_REVIEW -> DONE`; do not attempt to approve your own card.\n",
        card.base_branch, card.base_branch, card.base_branch, card.base_branch
    ));

    out
}

/// Render a concise one-shot status check-in sent only when an `IN_PROGRESS` agent stops working
/// without transitioning the card (or when explicitly triggered by an operator via `ask-status`).
pub fn render_status_check_prompt(card: &Card, state_dir: &Path, owner: &str) -> String {
    let state_arg = state_dir.to_string_lossy();
    format!(
        "Status check for card {} (\"{}\"): you appear to have stopped working while this card is still IN_PROGRESS.\n\
         - If your work is complete, commit all changes and run:\n  \
           mid-factory --state-dir \"{state_arg}\" --host-id \"{}\" board review {} --actor \"agent:{}\" --summary \"<concise summary>\"\n\
         - If you are waiting on human input or a decision, run:\n  \
           mid-factory --state-dir \"{state_arg}\" --host-id \"{}\" board block {} --actor \"agent:{}\" --reason \"<why blocked>\"\n\
         - If you hit an unrecoverable blocker, run:\n  \
           mid-factory --state-dir \"{state_arg}\" --host-id \"{}\" board fail {} --actor \"agent:{}\" --reason \"<reason>\"\n\
         (No periodic heartbeats are needed — only report state transitions.)",
        card.id,
        card.title,
        card.host_id,
        card.id,
        owner,
        card.host_id,
        card.id,
        owner,
        card.host_id,
        card.id,
        owner,
    )
}

/// Render a structured second-pass prompt for the optional automated pre-human reviewer /
/// QA / breaker agent stage.
pub fn render_pre_review_prompt(
    card: &Card,
    workdir: &Path,
    state_dir: &Path,
    pre_cfg: &PreReviewConfig,
    preview: &ReviewPreview,
    events: &[CardEvent],
) -> String {
    let state_arg = state_dir.to_string_lossy();
    let role = if pre_cfg.role.trim().is_empty() {
        "qa-breaker"
    } else {
        pre_cfg.role.trim()
    };
    let round = card.pre_review_rounds + 1;
    let max_rounds = pre_cfg.max_rounds.max(1);

    let mut out = String::new();
    out.push_str(&format!(
        "# MidMngmnt Automated Pre-Human Review ({role} — Round {round}/{max_rounds})\n\n"
    ));
    out.push_str("You are an independent second-pass **reviewer / QA / breaker agent**.\n");
    out.push_str("Your job is to rigorously inspect the primary agent's diff, check acceptance criteria, ");
    out.push_str("probe edge cases, and try to break the implementation **before** a human reviewer sees it.\n\n");

    out.push_str(&format!("- **Card ID:** `{}`\n", card.id));
    out.push_str(&format!("- **Host:** `{}`\n", card.host_id));
    out.push_str(&format!("- **Title:** {}\n", card.title));
    out.push_str(&format!("- **Working Directory:** `{}`\n", workdir.display()));
    out.push_str(&format!(
        "- **Branch:** `{}` (base `{}`)\n",
        card.branch_name.as_deref().unwrap_or("HEAD"),
        card.base_branch
    ));
    out.push_str(&format!("- **Reviewer Role:** `{role}`\n"));
    out.push_str(&format!("- **Review Round:** `{round}/{max_rounds}`\n\n"));

    out.push_str("## Original Specification & Acceptance Criteria\n\n");
    if card.spec.trim().is_empty() {
        out.push_str("(No additional specification provided.)\n\n");
    } else {
        out.push_str(card.spec.trim());
        out.push_str("\n\n");
    }

    if let Some(summary) = preview
        .latest_submission_summary
        .as_deref()
        .or(card.pending_review_summary.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        out.push_str("## Primary Agent Submission Summary\n\n");
        out.push_str(summary);
        out.push_str("\n\n");
    }

    if let Some(ref report) = preview.latest_verification {
        out.push_str("## Automated Verification Gate Results\n\n");
        out.push_str(&format!(
            "- **Status:** `{}` ({}/{} passed)\n",
            if report.passed { "PASSED" } else { "FAILED" },
            report.passed_count(),
            report.steps.len()
        ));
        for step in &report.steps {
            out.push_str(&format!(
                "- `{}` (`{}`): {} ({} ms)\n",
                step.name,
                step.command,
                if step.passed { "PASS" } else { "FAIL" },
                step.duration_ms
            ));
        }
        out.push('\n');
    }

    out.push_str("## Git Diff & Commit Overview\n\n");
    out.push_str(&format_review_summary_for_prompt(preview));
    out.push('\n');

    if !pre_cfg.instructions.trim().is_empty() {
        out.push_str("## Reviewer Checklist & Custom Instructions\n\n");
        out.push_str(pre_cfg.instructions.trim());
        out.push_str("\n\n");
    }

    if !events.is_empty() {
        let tail_start = events.len().saturating_sub(12);
        out.push_str("## Recent Card Audit Events\n\n");
        for ev in &events[tail_start..] {
            out.push_str(&format!(
                "- [#{} @ {}] `{}` by `{}`\n",
                ev.id, ev.created_at, ev.event_type, ev.actor
            ));
        }
        out.push('\n');
    }

    out.push_str("## Verdict Commands (Choose Exactly One)\n\n");
    out.push_str("Inspect the diff (`git diff ");
    out.push_str(&card.base_branch);
    out.push_str("...HEAD`), review every modified file, and run any targeted edge-case checks.\n");
    out.push_str("**Do NOT modify tracked files or leave untracked files behind.**\n\n");
    out.push_str("```bash\n");
    out.push_str(&format!(
        "# If everything meets the spec and passes scrutiny, escalate to human review:\nmid-factory --state-dir \"{state_arg}\" --host-id \"{}\" board pre-review-pass {} --actor \"agent:{role}\" --summary \"<concise QA sign-off and checks verified>\"\n\n",
        card.host_id, card.id
    ));
    out.push_str(&format!(
        "# If you find bugs, regressions, missing tests, or unmet criteria, bounce back to the primary agent:\nmid-factory --state-dir \"{state_arg}\" --host-id \"{}\" board pre-review-reject {} --actor \"agent:{role}\" --findings \"<specific, actionable defects with file/line references>\"\n",
        card.host_id, card.id
    ));
    out.push_str("```\n\n");
    out.push_str("Only a human operator may approve `IN_REVIEW -> DONE`; never call `board approve`.\n");

    out
}
