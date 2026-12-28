use crate::config::FactoryConfig;
use crate::dispatcher::{
    AutoSessionLauncher, DirectProcessLauncher, FactoryDispatcher, SessionLauncher,
};
use crate::model::{
    ActorKind, CardStatus, GuardrailOverrides, NewCardRequest, ResourceProfile,
    format_guardrail_duration,
};
use crate::planner::{CardPlanPatch, PlanSpec, compute_epic_progress};
use crate::service::BoardService;
use crate::verify::VerificationCommand;
use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand};
use std::ffi::OsString;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;

/// Top-level CLI binary wrapper for `mid-factory`.
#[derive(Debug, Parser)]
#[command(
    name = "mid-factory",
    version = "1.0.0",
    about = "MidMngmnt Per-Host SQLite Kanban Software Factory CLI"
)]
pub struct MidFactoryCli {
    #[command(flatten)]
    pub args: FactoryArgs,
}

/// Reusable clap argument group so `mid-app` can wire `midmngmnt factory ...`.
#[derive(Debug, Args)]
pub struct FactoryArgs {
    /// Override persistent state directory (defaults to MID_FACTORY_STATE_DIR > state_dir > data_local_dir).
    #[arg(long, global = true)]
    pub state_dir: Option<PathBuf>,

    /// Override host ID used in `<state_dir>/kanban-<host_id>.db`.
    #[arg(long, global = true)]
    pub host_id: Option<String>,

    /// Override maximum concurrent IN_PROGRESS cards (default: 2).
    #[arg(long, global = true)]
    pub max_wip: Option<usize>,

    /// Force direct process launcher instead of auto-detecting `herdr-core`.
    #[arg(long, global = true)]
    pub direct: bool,

    #[command(subcommand)]
    pub command: FactoryCommand,
}

#[derive(Debug, Subcommand)]
pub enum FactoryCommand {
    /// Kanban board operations (create, delete, list, claim, heartbeat, ask-status, block, unblock, review, fail, approve, reject, dispatch, sweep, watch, status, events, cleanup-worktree).
    Board {
        #[command(subcommand)]
        command: BoardCommand,
    },
}

#[derive(Debug, Subcommand)]
pub enum BoardCommand {
    /// Create a new card in TODO.
    Create {
        #[arg(long)]
        title: String,
        #[arg(long, default_value = "")]
        spec: String,
        #[arg(long)]
        repo: PathBuf,
        #[arg(long, default_value = "main")]
        base_branch: String,
        #[arg(long)]
        harness: Option<String>,
        /// Run directly in repo_path instead of creating a git worktree.
        #[arg(long)]
        no_worktree: bool,
        #[arg(long, default_value_t = 1)]
        weight: u32,
        #[arg(long)]
        est_ram_gb: Option<f64>,
        #[arg(long)]
        est_vram_gb: Option<f64>,
        #[arg(long, default_value_t = 2)]
        max_retries: u32,
        /// Optional per-card active-runtime cap in seconds (`0` disables board default).
        #[arg(long)]
        max_runtime_secs: Option<u64>,
        /// Optional per-card continuous idle/blocked cap in seconds (`0` disables board default).
        #[arg(long)]
        max_idle_secs: Option<u64>,
        /// Optional per-card total token budget cap (`0` disables board default).
        #[arg(long)]
        max_tokens: Option<u64>,
        /// Optional per-card estimated USD cost cap (`0` disables board default).
        #[arg(long)]
        max_cost_usd: Option<f64>,
        /// Optional per-card verification command override (`name=cmd` or `cmd`; repeatable).
        #[arg(long = "verify-cmd")]
        verify_cmds: Vec<String>,
        /// Mark this card as a parent Epic / PRD (must be decomposed into child cards rather than claimed directly).
        #[arg(long)]
        epic: bool,
        /// Optional parent epic card ID.
        #[arg(long)]
        parent_epic: Option<String>,
        /// Upstream dependency card ID (`depends_on`; repeatable).
        #[arg(long = "depends-on")]
        depends_on: Vec<String>,
        /// File, directory, glob, or subsystem scope hint for conflict-aware scheduling (repeatable).
        #[arg(long = "scope")]
        scopes: Vec<String>,
        /// Allow branching off a single unfinished upstream dependency's branch (stacked branch mode).
        #[arg(long)]
        branch_off_dep: bool,
        /// Mark the card as already planned (`planned_at = now`).
        #[arg(long)]
        planned: bool,
        #[arg(long)]
        actor: Option<String>,
        #[arg(long)]
        json: bool,
    },

    /// List cards on this host's board.
    List {
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        json: bool,
    },

    /// Atomically claim a specific TODO card (or the next eligible TODO card) under WIP + resource gating.
    Claim {
        /// Optional explicit card ID; omits to claim the next eligible TODO card.
        card_id: Option<String>,
        #[arg(long)]
        owner: String,
        #[arg(long)]
        actor: Option<String>,
        #[arg(long)]
        json: bool,
    },

    /// Renew an active lease on an IN_PROGRESS card.
    Heartbeat {
        card_id: String,
        #[arg(long)]
        owner: String,
        #[arg(long)]
        json: bool,
    },

    /// Transition an IN_PROGRESS card to IN_REVIEW with summary and optional diff/PR pointer.
    Review {
        card_id: String,
        #[arg(long)]
        summary: String,
        #[arg(long)]
        diff_ref: Option<String>,
        #[arg(long)]
        actor: String,
        #[arg(long)]
        json: bool,
    },

    /// Record an execution failure on an IN_PROGRESS card (increments retries or flags human attention).
    Fail {
        card_id: String,
        #[arg(long)]
        reason: String,
        #[arg(long)]
        actor: String,
        #[arg(long)]
        json: bool,
    },

    /// Send a one-shot status check-in to a live IN_PROGRESS card's interactive session.
    AskStatus {
        card_id: String,
        #[arg(long)]
        actor: Option<String>,
        #[arg(long)]
        json: bool,
    },

    /// Mark an IN_PROGRESS card as blocked (e.g. waiting for user input or approval).
    Block {
        card_id: String,
        #[arg(long)]
        reason: String,
        #[arg(long)]
        kind: Option<String>,
        #[arg(long)]
        actor: Option<String>,
        #[arg(long)]
        json: bool,
    },

    /// Clear the blocked state on a card.
    Unblock {
        card_id: String,
        #[arg(long)]
        note: Option<String>,
        #[arg(long)]
        actor: Option<String>,
        #[arg(long)]
        json: bool,
    },

    /// Human-only approval gate: transition IN_REVIEW -> DONE (if merging hits git conflicts,
    /// automatically resumes the agent to merge base_branch, resolve conflicts, and auto-merge
    /// to DONE once verified).
    Approve {
        card_id: String,
        #[arg(long)]
        actor: Option<String>,
        #[arg(long)]
        note: Option<String>,
        #[arg(long)]
        json: bool,
    },

    /// Human-only 1-click conflict resolution: send an IN_REVIEW card back to its agent to merge
    /// base_branch, resolve conflicts, verify, and return to IN_REVIEW (without queuing auto-merge).
    ResolveConflicts {
        card_id: String,
        #[arg(long)]
        actor: Option<String>,
        #[arg(long, default_value = "factory-worker")]
        owner: String,
        #[arg(long)]
        json: bool,
    },

    /// Human-only cancellation of a queued auto-merge (card returns to IN_REVIEW once conflicts are resolved).
    CancelAutoMerge {
        card_id: String,
        #[arg(long)]
        actor: Option<String>,
        #[arg(long)]
        note: Option<String>,
        #[arg(long)]
        json: bool,
    },

    /// Human-only rejection gate: transition IN_REVIEW -> IN_PROGRESS with required review note.
    Reject {
        card_id: String,
        #[arg(long)]
        actor: Option<String>,
        #[arg(long)]
        note: String,
        /// Optional lease owner to assign (required if `--resume` is set).
        #[arg(long)]
        owner: Option<String>,
        /// Also attempt context-preserving resume (or history-seeded fallback dispatch).
        #[arg(long)]
        resume: bool,
        /// When `--resume` is set, wait and maintain heartbeats until the session finishes or transitions the card.
        #[arg(long)]
        wait: bool,
        #[arg(long)]
        json: bool,
    },

    /// Claim and dispatch a card through its configured harness + SessionLauncher.
    Dispatch {
        /// Optional explicit card ID; omits to dispatch the next eligible TODO card.
        card_id: Option<String>,
        #[arg(long, default_value = "factory-worker")]
        owner: String,
        /// Wait and maintain heartbeats until the launched process finishes or transitions the card.
        #[arg(long)]
        wait: bool,
        #[arg(long)]
        json: bool,
    },

    /// Reconcile active sessions (recovering live leases) and sweep remaining expired IN_PROGRESS leases.
    Sweep {
        #[arg(long)]
        json: bool,
    },

    /// Statelessly reconcile active IN_PROGRESS sessions (heartbeats, lease recovery, blocked sync, crash detection) and periodically sweep expired leases.
    Watch {
        /// Seconds between active-session reconciliation passes (default: 3).
        #[arg(long, default_value_t = 3)]
        interval_secs: u64,
        /// Seconds between full lease-sweep & DONE/visibility reconciliation passes (default: 10).
        #[arg(long, default_value_t = 10)]
        sweep_interval_secs: u64,
        /// Run a single reconciliation + sweep pass and exit.
        #[arg(long)]
        once: bool,
        #[arg(long)]
        json: bool,
    },

    /// Print board summary, resource telemetry, and card inventory.
    Status {
        #[arg(long)]
        json: bool,
    },

    /// Print append-only card_events audit trail.
    Events {
        /// Optional card ID; omits to show recent events across the board.
        card_id: Option<String>,
        #[arg(long, default_value_t = 50)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },

    /// Explicitly remove the git worktree attached to a card.
    CleanupWorktree {
        card_id: String,
        #[arg(long)]
        actor: Option<String>,
        #[arg(long)]
        json: bool,
    },

    /// Inspect or toggle automatic dispatching of eligible TODO cards (`on` | `off`).
    AutoDispatch {
        /// Optional target state (`on`/`true` or `off`/`false`); omit to display current setting.
        state: Option<String>,
        #[arg(long)]
        json: bool,
    },

    /// Human-only: inspect or toggle automatic approval and merging of verified IN_REVIEW cards (`on` | `off`).
    AutoApprove {
        /// Optional target state (`on`/`true` or `off`/`false`); omit to display current setting.
        state: Option<String>,
        #[arg(long)]
        actor: Option<String>,
        #[arg(long)]
        json: bool,
    },

    /// Inspect or update the persisted WIP limit (does not override host CPU/RAM/VRAM resource gates).
    Wip {
        /// Optional new maximum concurrent IN_PROGRESS cards (>= 1); omit to display current setting.
        limit: Option<usize>,
        #[arg(long)]
        json: bool,
    },

    /// Inspect or update board-wide wall-clock & budget guardrails (pass `0` to disable a cap).
    Guardrails {
        /// Max active-running seconds per attempt (`0` = unlimited).
        #[arg(long)]
        max_runtime_secs: Option<u64>,
        /// Max continuous idle/blocked seconds (`0` = unlimited; default is off to protect idle agents).
        #[arg(long)]
        max_idle_secs: Option<u64>,
        /// Optional total token budget cap (`0` = unlimited).
        #[arg(long)]
        max_tokens: Option<u64>,
        /// Optional estimated USD cost budget cap (`0` = unlimited).
        #[arg(long)]
        max_cost_usd: Option<f64>,
        #[arg(long)]
        json: bool,
    },

    /// Record optional incremental token and/or USD cost usage telemetry on a card.
    Usage {
        card_id: String,
        #[arg(long)]
        input_tokens: Option<u64>,
        #[arg(long)]
        output_tokens: Option<u64>,
        #[arg(long)]
        cost_usd: Option<f64>,
        #[arg(long)]
        actor: Option<String>,
        #[arg(long)]
        json: bool,
    },

    /// Reorder a card vertically within its current column (0 = top / highest priority).
    Reorder {
        card_id: String,
        /// 0-based target position within the card's status column (0 = top / highest priority).
        #[arg(long)]
        index: usize,
        #[arg(long)]
        actor: Option<String>,
        #[arg(long)]
        json: bool,
    },

    /// Permanently delete a card from TODO or IN_PROGRESS (human-only; stops active agent sessions and cleans up worktree, branch, and logs).
    Delete {
        card_id: String,
        #[arg(long)]
        actor: Option<String>,
        #[arg(long)]
        json: bool,
    },

    /// Run the configured verification gate (clean-worktree + repo checks) on demand for a card.
    Verify {
        card_id: String,
        #[arg(long)]
        actor: Option<String>,
        #[arg(long)]
        json: bool,
    },

    /// Inspect or update board-level verification commands and optional pre-human reviewer settings.
    VerifyConfig {
        /// Require clean git working tree before review (`on` | `off`).
        #[arg(long)]
        clean_worktree: Option<String>,
        /// Add a verification command (`name=cmd` or `cmd`; repeatable).
        #[arg(long = "add-cmd")]
        add_cmds: Vec<String>,
        /// Clear all configured verification commands before applying `--add-cmd`.
        #[arg(long)]
        clear_cmds: bool,
        /// Enable or disable the optional automated pre-human reviewer stage (`on` | `off`).
        #[arg(long)]
        pre_review: Option<String>,
        /// Harness for the automated pre-human reviewer (`inherit` clears override).
        #[arg(long)]
        reviewer_harness: Option<String>,
        /// Role/persona for the automated pre-human reviewer (e.g. `qa-breaker`).
        #[arg(long)]
        reviewer_role: Option<String>,
        /// Custom instructions appended to the automated pre-human reviewer prompt.
        #[arg(long)]
        reviewer_instructions: Option<String>,
        /// Max QA bounce rounds before escalating to human review.
        #[arg(long)]
        max_rounds: Option<u32>,
        #[arg(long)]
        json: bool,
    },

    /// Preview commits, file stats, merge readiness, verification results, and unified diff for a card.
    Preview {
        card_id: String,
        /// Optional commit SHA to inspect a single commit instead of the full branch diff.
        #[arg(long)]
        commit: Option<String>,
        #[arg(long)]
        json: bool,
    },

    /// Manually dispatch the automated pre-human reviewer / QA / breaker agent for a card.
    DispatchPreReview {
        card_id: String,
        #[arg(long)]
        json: bool,
    },

    /// Automated pre-human reviewer PASS verdict: escalate card to human review (`IN_REVIEW`).
    PreReviewPass {
        card_id: String,
        #[arg(long)]
        summary: String,
        #[arg(long)]
        actor: String,
        #[arg(long)]
        json: bool,
    },

    /// Automated pre-human reviewer REJECT verdict: bounce findings back to primary agent (or escalate after max rounds).
    PreReviewReject {
        card_id: String,
        #[arg(long)]
        findings: String,
        #[arg(long)]
        actor: String,
        #[arg(long, default_value = "factory-worker")]
        owner: String,
        #[arg(long)]
        json: bool,
    },

    /// Dispatch the board Planner / Triage agent to inspect TODO/IN_PROGRESS/IN_REVIEW cards,
    /// assign dependencies & scope hints, prioritize TODO, and decompose epics.
    Plan {
        /// Optional focus card IDs (repeatable); omits to plan the full backlog.
        #[arg(long = "card")]
        cards: Vec<String>,
        /// Optional harness override for this planner run.
        #[arg(long)]
        harness: Option<String>,
        #[arg(long)]
        json: bool,
    },

    /// Promote a card to a parent Epic / PRD and dispatch the Decomposer agent to turn it into a
    /// DAG of small, verifiable child cards with explicit scope hints.
    Decompose {
        card_id: String,
        /// Optional harness override for this decomposition run.
        #[arg(long)]
        harness: Option<String>,
        #[arg(long)]
        json: bool,
    },

    /// Directly update DAG dependencies, scope hints, epic linkage, or stacked-branch mode on a card.
    PlanCard {
        card_id: String,
        /// Replace `depends_on` with these card IDs (repeatable).
        #[arg(long = "depends-on")]
        depends_on: Vec<String>,
        /// Clear all `depends_on` edges on this card.
        #[arg(long)]
        clear_deps: bool,
        /// Replace `scope_hints` with these paths/patterns (repeatable).
        #[arg(long = "scope")]
        scopes: Vec<String>,
        /// Clear all `scope_hints` on this card.
        #[arg(long)]
        clear_scopes: bool,
        /// Set parent epic card ID.
        #[arg(long)]
        parent_epic: Option<String>,
        /// Clear `parent_epic_id`.
        #[arg(long)]
        clear_parent_epic: bool,
        /// Toggle whether this card is a parent epic (`on` | `off`).
        #[arg(long)]
        epic: Option<String>,
        /// Toggle optional stacked-branch mode (`on` | `off`).
        #[arg(long)]
        branch_off_dep: Option<String>,
        /// Mark this card as planned (`planned_at = now`).
        #[arg(long)]
        mark_planned: bool,
        /// Clear `planned_at` so auto-plan will re-triage this card.
        #[arg(long)]
        clear_planned: bool,
        #[arg(long)]
        actor: Option<String>,
        #[arg(long)]
        json: bool,
    },

    /// Atomically apply a structured JSON plan file (creating child cards with temp_id links,
    /// updating DAG dependencies/scopes/planned timestamps, reordering TODO, and completing the planner run).
    ApplyPlan {
        /// Path to the JSON `PlanSpec` file.
        #[arg(long)]
        file: PathBuf,
        /// Optional fallback repo path for newly created cards without a parent epic or repo_path.
        #[arg(long)]
        repo: Option<PathBuf>,
        #[arg(long)]
        actor: Option<String>,
        #[arg(long)]
        json: bool,
    },

    /// Mark an active planner agent run completed without further board mutations.
    PlannerComplete {
        #[arg(long, default_value = "")]
        summary: String,
        #[arg(long)]
        actor: Option<String>,
        #[arg(long)]
        json: bool,
    },

    /// Cancel an active planner agent run and terminate its session if live.
    PlannerCancel {
        #[arg(long, default_value = "Cancelled by operator")]
        reason: String,
        #[arg(long)]
        actor: Option<String>,
        #[arg(long)]
        json: bool,
    },

    /// Inspect or update board-level planner/decomposer settings (`auto_plan`, harness, instructions).
    PlannerConfig {
        /// Toggle automatic planner triage of unplanned TODO cards before auto-dispatch (`on` | `off`).
        #[arg(long)]
        auto_plan: Option<String>,
        /// Optional harness override for planner/decomposer runs (`inherit` clears override).
        #[arg(long)]
        harness: Option<String>,
        /// Custom repository planning instructions appended to planner prompts.
        #[arg(long)]
        instructions: Option<String>,
        #[arg(long)]
        json: bool,
    },

    /// Show conflict-aware DAG scheduling readiness for every TODO card (ready, waiting on deps,
    /// scope-locked, awaiting plan, or epic).
    Schedule {
        #[arg(long)]
        json: bool,
    },

    /// Human-only completion of an Epic card once all child cards are DONE.
    CompleteEpic {
        card_id: String,
        #[arg(long)]
        actor: Option<String>,
        #[arg(long)]
        note: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

/// Parse an iterator of CLI args (like `["mid-factory", "board", "status", "--json"]`) and execute.
pub fn run_from_args<I, T>(args: I) -> Result<String>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let parsed = MidFactoryCli::try_parse_from(args)?;
    execute(parsed.args)
}

/// Execute parsed `FactoryArgs` and return the formatted stdout payload.
pub fn execute(args: FactoryArgs) -> Result<String> {
    let mut cfg = FactoryConfig::default();
    if let Some(dir) = args.state_dir {
        cfg.state_dir = dir;
    }
    if let Some(host) = args.host_id {
        cfg.host_id = crate::config::sanitize_host_id(&host);
    }
    let max_wip_override = args.max_wip;
    if let Some(wip) = max_wip_override {
        cfg.max_wip = wip;
    }

    let mut service = BoardService::open(cfg)?;
    if let Some(wip) = max_wip_override {
        service = service.with_max_wip_override(wip)?;
    }
    let service = Arc::new(service);
    let launcher: Arc<dyn SessionLauncher> = if args.direct {
        Arc::new(DirectProcessLauncher::new())
    } else {
        Arc::new(AutoSessionLauncher::default())
    };
    let dispatcher = FactoryDispatcher::new(Arc::clone(&service), launcher);

    let FactoryCommand::Board { command } = args.command;
    match command {
        BoardCommand::Create {
            title,
            spec,
            repo,
            base_branch,
            harness,
            no_worktree,
            weight,
            est_ram_gb,
            est_vram_gb,
            max_retries,
            max_runtime_secs,
            max_idle_secs,
            max_tokens,
            max_cost_usd,
            verify_cmds,
            epic,
            parent_epic,
            depends_on,
            scopes,
            branch_off_dep,
            planned,
            actor,
            json,
        } => {
            let actor = parse_or_default_human(actor.as_deref())?;
            let parsed_verify_cmds: Vec<VerificationCommand> = verify_cmds
                .iter()
                .filter_map(|raw| VerificationCommand::parse_spec(raw))
                .collect();
            let req = NewCardRequest {
                title,
                spec,
                repo_path: repo.to_string_lossy().to_string(),
                base_branch,
                harness,
                use_worktree: Some(!no_worktree),
                resource_profile: ResourceProfile {
                    weight,
                    est_ram_gb,
                    est_vram_gb,
                },
                max_retries: Some(max_retries),
                guardrails: GuardrailOverrides {
                    max_runtime_secs,
                    max_idle_secs,
                    max_tokens,
                    max_cost_usd,
                },
                verification_commands: (!parsed_verify_cmds.is_empty())
                    .then_some(parsed_verify_cmds),
                is_epic: epic,
                parent_epic_id: parent_epic,
                depends_on,
                scope_hints: scopes,
                branch_off_dep,
                mark_planned: planned,
            };
            let card = service.create_card(req, &actor)?;
            if json {
                Ok(serde_json::to_string_pretty(&card)?)
            } else {
                let kind_tag = if card.is_epic { " [EPIC]" } else { "" };
                Ok(format!(
                    "Created {} [{}]{kind_tag} \"{}\" (harness={}, worktree={}, deps={}, scopes={})",
                    card.id,
                    card.status,
                    card.title,
                    card.harness,
                    card.use_worktree,
                    card.depends_on.len(),
                    card.scope_hints.len()
                ))
            }
        }

        BoardCommand::List { status, json } => {
            let filter = match status {
                Some(s) => Some(CardStatus::from_str(&s)?),
                None => None,
            };
            let cards = service.list_cards(filter)?;
            let all_cards = if filter.is_some() {
                service.list_cards(None)?
            } else {
                cards.clone()
            };
            if json {
                Ok(serde_json::to_string_pretty(&cards)?)
            } else if cards.is_empty() {
                Ok("No cards on board.".to_string())
            } else {
                let mut lines = Vec::with_capacity(cards.len());
                for c in cards {
                    let epic_tag = if c.is_epic {
                        let prog = compute_epic_progress(&c.id, &all_cards);
                        format!(" [EPIC {}/{}]", prog.done, prog.total)
                    } else if let Some(ref pid) = c.parent_epic_id {
                        format!(" [epic={pid}]")
                    } else {
                        String::new()
                    };
                    let deps_tag = if !c.depends_on.is_empty() {
                        format!(" [deps:{}]", c.depends_on.join(","))
                    } else {
                        String::new()
                    };
                    let scopes_tag = if !c.scope_hints.is_empty() {
                        format!(" [scopes:{}]", c.scope_hints.join(","))
                    } else {
                        String::new()
                    };
                    let blocked = if c.is_blocked {
                        match c.blocked_reason.as_deref() {
                            Some(r) if !r.trim().is_empty() => format!(" [BLOCKED: {r}]"),
                            _ => " [BLOCKED]".to_string(),
                        }
                    } else {
                        String::new()
                    };
                    let guardrail = match c.guardrail_kind.as_deref() {
                        Some(k) if !k.trim().is_empty() => {
                            format!(" [GUARDRAIL:{}]", k.to_ascii_uppercase())
                        }
                        _ => String::new(),
                    };
                    let attn = if c.needs_human_attention {
                        " [NEEDS_ATTENTION]"
                    } else {
                        ""
                    };
                    let owner = c
                        .lease_owner
                        .as_deref()
                        .map(|o| format!(" owner={o}"))
                        .unwrap_or_default();
                    let dur = if c.telemetry.total_tracked_secs() > 0 {
                        format!(
                            " run={} idle={} blk={}",
                            format_guardrail_duration(c.telemetry.active_secs),
                            format_guardrail_duration(c.telemetry.idle_secs),
                            format_guardrail_duration(c.telemetry.blocked_secs),
                        )
                    } else {
                        String::new()
                    };
                    let usage_str = match (c.telemetry.total_tokens(), c.telemetry.cost_usd) {
                        (Some(t), Some(cost)) => format!(" tok={t} ${cost:.4}"),
                        (Some(t), None) => format!(" tok={t}"),
                        (None, Some(cost)) => format!(" ${cost:.4}"),
                        (None, None) => String::new(),
                    };
                    lines.push(format!(
                        "{}  {:11}  {}  (harness={}, retries={}/{}){}{}{}{}{}{}{}{}{}",
                        c.id,
                        c.status.as_str(),
                        c.title,
                        c.harness,
                        c.retry_count,
                        c.max_retries,
                        owner,
                        dur,
                        usage_str,
                        epic_tag,
                        deps_tag,
                        scopes_tag,
                        blocked,
                        guardrail,
                        attn
                    ));
                }
                Ok(lines.join("\n"))
            }
        }

        BoardCommand::Claim {
            card_id,
            owner,
            actor,
            json,
        } => {
            let actor = match actor.as_deref() {
                Some(a) => ActorKind::parse_actor(a)?,
                None => ActorKind::agent(&owner),
            };
            let card = match card_id.as_deref() {
                Some(id) => service.claim_card(id, &owner, &actor)?,
                None => service.claim_next(&owner, &actor)?,
            };
            if json {
                Ok(serde_json::to_string_pretty(&card)?)
            } else {
                Ok(format!(
                    "Claimed {} [{}] owner={} lease_expires_at={:?}",
                    card.id, card.status, owner, card.lease_expires_at
                ))
            }
        }

        BoardCommand::Heartbeat {
            card_id,
            owner,
            json,
        } => {
            let card = service.heartbeat(&card_id, &owner)?;
            if json {
                Ok(serde_json::to_string_pretty(&card)?)
            } else {
                Ok(format!(
                    "Heartbeat renewed for {} owner={} lease_expires_at={:?}",
                    card.id, owner, card.lease_expires_at
                ))
            }
        }

        BoardCommand::Review {
            card_id,
            summary,
            diff_ref,
            actor,
            json,
        } => {
            let actor = ActorKind::parse_actor(&actor)?;
            let outcome =
                dispatcher.submit_review(&card_id, &actor, &summary, diff_ref.as_deref())?;
            if json {
                Ok(serde_json::to_string_pretty(&outcome.card)?)
            } else if let Some(m) = &outcome.auto_merged {
                let sha = &m.target_commit[..m.target_commit.len().min(7)];
                Ok(format!(
                    "Verification passed & auto-merged {} -> [{}] (merged {} -> {} @ {sha})",
                    outcome.card.id, outcome.card.status, m.branch_name, m.base_branch
                ))
            } else if outcome.auto_approved {
                Ok(format!(
                    "Verification passed & auto-approved {} -> [{}]",
                    outcome.card.id, outcome.card.status
                ))
            } else if let Some(reason) = &outcome.auto_merge_deferred_reason {
                Ok(format!(
                    "Submitted {} for human review [{}] (auto-merge paused: {reason})",
                    outcome.card.id, outcome.card.status
                ))
            } else if outcome.pre_review_dispatched {
                Ok(format!(
                    "Verification passed for {}; dispatched automated pre-human reviewer [stage={}] (session={:?})",
                    outcome.card.id,
                    outcome.card.review_stage.display_label(),
                    outcome.reviewer_session.and_then(|s| s.herdr_session_id)
                ))
            } else {
                Ok(format!(
                    "Submitted {} for human review [{}]",
                    outcome.card.id, outcome.card.status
                ))
            }
        }

        BoardCommand::Fail {
            card_id,
            reason,
            actor,
            json,
        } => {
            let actor = ActorKind::parse_actor(&actor)?;
            let card = service.record_failure(&card_id, &actor, &reason)?;
            if json {
                Ok(serde_json::to_string_pretty(&card)?)
            } else {
                Ok(format!(
                    "Recorded failure for {} -> [{}] retries={}/{} attention={}",
                    card.id,
                    card.status,
                    card.retry_count,
                    card.max_retries,
                    card.needs_human_attention
                ))
            }
        }

        BoardCommand::AskStatus {
            card_id,
            actor,
            json,
        } => {
            let actor = parse_or_default_human(actor.as_deref())?;
            let sent = dispatcher.ask_status(&card_id, &actor)?;
            if json {
                Ok(serde_json::to_string_pretty(&serde_json::json!({
                    "card_id": card_id,
                    "sent": sent,
                }))?)
            } else if sent {
                Ok(format!("Sent status check-in to live session for {card_id}"))
            } else {
                Ok(format!(
                    "No live interactive session available to ask status for {card_id}"
                ))
            }
        }

        BoardCommand::Block {
            card_id,
            reason,
            kind,
            actor,
            json,
        } => {
            let actor = parse_or_default_human(actor.as_deref())?;
            let effective_kind = kind.as_deref().or(Some("manual"));
            let card = service.block_card(&card_id, &actor, &reason, effective_kind)?;
            if json {
                Ok(serde_json::to_string_pretty(&card)?)
            } else {
                Ok(format!(
                    "Marked {} [BLOCKED] ({}): {}",
                    card.id,
                    card.blocked_kind.as_deref().unwrap_or("blocked"),
                    card.blocked_reason.as_deref().unwrap_or("")
                ))
            }
        }

        BoardCommand::Unblock {
            card_id,
            note,
            actor,
            json,
        } => {
            let actor = parse_or_default_human(actor.as_deref())?;
            let card = service.unblock_card(&card_id, &actor, note.as_deref())?;
            if json {
                Ok(serde_json::to_string_pretty(&card)?)
            } else {
                Ok(format!("Unblocked {} [{}]", card.id, card.status))
            }
        }

        BoardCommand::Approve {
            card_id,
            actor,
            note,
            json,
        } => {
            let actor = parse_or_default_human(actor.as_deref())?;
            let outcome = dispatcher.approve(&card_id, &actor, note.as_deref())?;
            if json {
                Ok(serde_json::to_string_pretty(&outcome.card)?)
            } else if let Some(disp) = &outcome.conflict_resolution {
                let strat = disp
                    .resume_strategy
                    .as_deref()
                    .unwrap_or(if disp.resumed { "resumed" } else { "fresh_with_history" });
                let files_note = if outcome.conflict_files.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", outcome.conflict_files.join(", "))
                };
                Ok(format!(
                    "Merge conflict on {}{files_note}; dispatched agent to merge '{}' & resolve conflicts [{}] (strategy={strat}, auto-merge queued -> DONE once verified)",
                    outcome.card.id, outcome.card.base_branch, outcome.card.status
                ))
            } else {
                let mut details = Vec::new();
                if let Some(m) = &outcome.merge
                    && !m.already_merged
                {
                    let sha = &m.target_commit[..m.target_commit.len().min(7)];
                    details.push(format!("merged {} -> {} @ {sha}", m.branch_name, m.base_branch));
                }
                if let Some(err) = &outcome.session_close_error {
                    details.push(format!("warning: failed closing session: {err}"));
                } else if let Some(sid) = &outcome.closed_session_id {
                    details.push(format!("closed session {sid}"));
                }
                if details.is_empty() {
                    Ok(format!(
                        "Approved {} -> [{}] by {}",
                        outcome.card.id, outcome.card.status, actor
                    ))
                } else {
                    Ok(format!(
                        "Approved {} -> [{}] by {} ({})",
                        outcome.card.id,
                        outcome.card.status,
                        actor,
                        details.join(", ")
                    ))
                }
            }
        }

        BoardCommand::ResolveConflicts {
            card_id,
            actor,
            owner,
            json,
        } => {
            let actor = parse_or_default_human(actor.as_deref())?;
            let outcome = dispatcher.resolve_conflicts(&card_id, &actor, &owner)?;
            if json {
                Ok(serde_json::to_string_pretty(&outcome)?)
            } else {
                let strat = outcome
                    .resume_strategy
                    .as_deref()
                    .unwrap_or(if outcome.resumed { "resumed" } else { "fresh_with_history" });
                Ok(format!(
                    "Sent {} to agent to merge '{}' & resolve conflicts -> [{}] (strategy={strat})",
                    outcome.card.id, outcome.card.base_branch, outcome.card.status
                ))
            }
        }

        BoardCommand::CancelAutoMerge {
            card_id,
            actor,
            note,
            json,
        } => {
            let actor = parse_or_default_human(actor.as_deref())?;
            let card = service.cancel_pending_approval(&card_id, &actor, note.as_deref())?;
            if json {
                Ok(serde_json::to_string_pretty(&card)?)
            } else {
                Ok(format!(
                    "Cancelled pending auto-merge on {} [{}]",
                    card.id, card.status
                ))
            }
        }

        BoardCommand::Reject {
            card_id,
            actor,
            note,
            owner,
            resume,
            wait,
            json,
        } => {
            let actor = parse_or_default_human(actor.as_deref())?;
            if resume {
                let owner_name = owner.unwrap_or_else(|| "factory-worker".to_string());
                let outcome = dispatcher.reject_and_resume(&card_id, &actor, &note, &owner_name)?;
                if wait
                    && let Some(sid) = outcome.session.herdr_session_id.clone()
                {
                    let handle = dispatcher.spawn_monitor(
                        outcome.card.id.clone(),
                        owner_name.clone(),
                        sid,
                        None,
                    );
                    handle.wait()?;
                }
                if json {
                    Ok(serde_json::to_string_pretty(&outcome)?)
                } else {
                    Ok(format!(
                        "Rejected {} -> [{}] resumed={} strategy={:?}",
                        outcome.card.id,
                        outcome.card.status,
                        outcome.resumed,
                        outcome.resume_strategy
                    ))
                }
            } else {
                let card = service.reject(&card_id, &actor, &note, owner.as_deref())?;
                if json {
                    Ok(serde_json::to_string_pretty(&card)?)
                } else {
                    Ok(format!(
                        "Rejected {} -> [{}] by {}",
                        card.id, card.status, actor
                    ))
                }
            }
        }

        BoardCommand::Dispatch {
            card_id,
            owner,
            wait,
            json,
        } => {
            let outcome = match card_id.as_deref() {
                Some(id) => dispatcher.dispatch_card(id, &owner)?,
                None => dispatcher.dispatch_next(&owner)?,
            };
            if wait
                && let Some(sid) = outcome.session.herdr_session_id.clone()
            {
                let handle = dispatcher.spawn_monitor(
                    outcome.card.id.clone(),
                    owner.clone(),
                    sid,
                    None,
                );
                handle.wait()?;
            }
            if json {
                Ok(serde_json::to_string_pretty(&outcome)?)
            } else {
                Ok(format!(
                    "Dispatched {} [{}] harness={} workdir={} session={:?}",
                    outcome.card.id,
                    outcome.card.status,
                    outcome.card.harness,
                    outcome.workdir.display(),
                    outcome.session.herdr_session_id
                ))
            }
        }

        BoardCommand::Sweep { json } => {
            let outcomes = dispatcher.sweep_and_reconcile()?;
            if json {
                Ok(serde_json::to_string_pretty(&outcomes)?)
            } else if outcomes.is_empty() {
                Ok("No expired leases found.".to_string())
            } else {
                let lines: Vec<String> = outcomes
                    .iter()
                    .map(|o| {
                        format!(
                            "Swept {} retries={}/{} needs_human_attention={}",
                            o.card_id, o.retry_count, o.max_retries, o.needs_human_attention
                        )
                    })
                    .collect();
                Ok(lines.join("\n"))
            }
        }

        BoardCommand::Watch {
            interval_secs,
            sweep_interval_secs,
            once,
            json,
        } => {
            let interval = std::time::Duration::from_secs(interval_secs.max(1));
            let sweep_interval = std::time::Duration::from_secs(sweep_interval_secs.max(1));
            if once {
                let (reconciled, swept) = dispatcher.sweep_and_reconcile_detailed()?;
                if json {
                    Ok(serde_json::to_string_pretty(&serde_json::json!({
                        "reconciled": reconciled,
                        "swept": swept,
                    }))?)
                } else {
                    Ok(format_watch_summary(&reconciled, &swept))
                }
            } else {
                let mut last_sweep = std::time::Instant::now()
                    .checked_sub(sweep_interval)
                    .unwrap_or_else(std::time::Instant::now);
                loop {
                    let due_sweep = last_sweep.elapsed() >= sweep_interval;
                    let (reconciled, swept) = if due_sweep {
                        last_sweep = std::time::Instant::now();
                        dispatcher.sweep_and_reconcile_detailed()?
                    } else {
                        (dispatcher.reconcile_active_sessions()?, Vec::new())
                    };
                    if !reconciled.is_empty() || !swept.is_empty() {
                        if json {
                            println!(
                                "{}",
                                serde_json::to_string(&serde_json::json!({
                                    "reconciled": reconciled,
                                    "swept": swept,
                                }))?
                            );
                        } else {
                            println!("{}", format_watch_summary(&reconciled, &swept));
                        }
                    }
                    std::thread::sleep(interval);
                }
            }
        }

        BoardCommand::Status { json } => {
            let snap = service.snapshot(20)?;
            if json {
                Ok(serde_json::to_string_pretty(&snap)?)
            } else {
                let vram = match (snap.resources.free_vram_gb, snap.resources.total_vram_gb) {
                    (Some(f), Some(t)) => format!("{f:.1}/{t:.1} GB"),
                    _ => "n/a".to_string(),
                };
                let planner_line = if snap.planner_run.active {
                    format!(
                        "ACTIVE ({}, session={})",
                        snap.planner_run.mode,
                        snap.planner_run.session_id.as_deref().unwrap_or("?")
                    )
                } else if let Some(ref s) = snap.planner_run.last_summary {
                    format!("IDLE (last: {s})")
                } else {
                    "IDLE".to_string()
                };
                Ok(format!(
                    "Host: {} | DB: {}\nWIP: {}/{} | AUTO-DISPATCH={} | AUTO-APPROVE={} | AUTO-PLAN={} | PLANNER={}\nTODO={} IN_PROGRESS={} IN_REVIEW={} DONE={} BLOCKED={} ATTENTION={}\nGuardrails: {}\nResources: CPU={:.1}% (max {:.0}%) | RAM={:.1}/{:.1} GB (floor {:.1} GB) | VRAM={}",
                    snap.host_id,
                    snap.db_path.display(),
                    snap.summary.in_progress,
                    snap.max_wip,
                    if snap.auto_dispatch { "ON" } else { "OFF" },
                    if snap.auto_approve { "ON" } else { "OFF" },
                    if snap.planner.auto_plan { "ON" } else { "OFF" },
                    planner_line,
                    snap.summary.todo,
                    snap.summary.in_progress,
                    snap.summary.in_review,
                    snap.summary.done,
                    snap.summary.blocked,
                    snap.summary.needs_attention,
                    format_guardrails_line(&snap.guardrails),
                    snap.resources.cpu_pct,
                    snap.max_cpu_pct,
                    snap.resources.free_ram_gb,
                    snap.resources.total_ram_gb,
                    snap.min_free_ram_gb,
                    vram
                ))
            }
        }

        BoardCommand::Events {
            card_id,
            limit,
            json,
        } => {
            let events = match card_id.as_deref() {
                Some(id) => service.list_card_events(id)?,
                None => service.list_recent_events(limit)?,
            };
            if json {
                Ok(serde_json::to_string_pretty(&events)?)
            } else if events.is_empty() {
                Ok("No events recorded.".to_string())
            } else {
                let lines: Vec<String> = events
                    .iter()
                    .map(|e| {
                        format!(
                            "#{} [{}] {} {} by {} :: {}",
                            e.id, e.created_at, e.card_id, e.event_type, e.actor, e.payload_json
                        )
                    })
                    .collect();
                Ok(lines.join("\n"))
            }
        }

        BoardCommand::CleanupWorktree {
            card_id,
            actor,
            json,
        } => {
            let actor = parse_or_default_human(actor.as_deref())?;
            let removed = service.cleanup_worktree(&card_id, &actor)?;
            if json {
                Ok(serde_json::to_string_pretty(&serde_json::json!({
                    "card_id": card_id,
                    "removed": removed,
                }))?)
            } else if removed {
                Ok(format!("Removed worktree for {card_id}."))
            } else {
                Ok(format!("No active worktree to remove for {card_id}."))
            }
        }

        BoardCommand::AutoDispatch { state, json } => {
            let enabled = match state.as_deref() {
                Some(raw) => {
                    let parsed = parse_bool_toggle(raw, "auto-dispatch")?;
                    service.set_auto_dispatch(parsed)?
                }
                None => service.auto_dispatch()?,
            };
            if json {
                Ok(serde_json::to_string_pretty(&serde_json::json!({
                    "auto_dispatch": enabled,
                }))?)
            } else {
                Ok(format!(
                    "Auto-dispatch: {}",
                    if enabled { "ON" } else { "OFF" }
                ))
            }
        }

        BoardCommand::AutoApprove { state, actor, json } => {
            let enabled = match state.as_deref() {
                Some(raw) => {
                    let parsed = parse_bool_toggle(raw, "auto-approve")?;
                    let actor = parse_or_default_human(actor.as_deref())?;
                    service.set_auto_approve(parsed, &actor)?
                }
                None => service.auto_approve()?,
            };
            let authorized_by = service
                .auto_approve_actor()?
                .map(|a| a.as_db_string());
            if json {
                Ok(serde_json::to_string_pretty(&serde_json::json!({
                    "auto_approve": enabled,
                    "actor": authorized_by,
                }))?)
            } else if enabled {
                match authorized_by {
                    Some(by) => Ok(format!("Auto-approve: ON (authorized by {by})")),
                    None => Ok("Auto-approve: ON".to_string()),
                }
            } else {
                Ok("Auto-approve: OFF".to_string())
            }
        }

        BoardCommand::Wip { limit, json } => {
            let max_wip = match limit {
                Some(n) => service.set_max_wip(n)?,
                None => service.max_wip()?,
            };
            if json {
                Ok(serde_json::to_string_pretty(&serde_json::json!({
                    "max_wip": max_wip,
                }))?)
            } else {
                Ok(format!(
                    "WIP limit: {max_wip} (host CPU/RAM/VRAM resource gates still apply)"
                ))
            }
        }

        BoardCommand::Guardrails {
            max_runtime_secs,
            max_idle_secs,
            max_tokens,
            max_cost_usd,
            json,
        } => {
            let mut policy = service.guardrails()?;
            let changed = max_runtime_secs.is_some()
                || max_idle_secs.is_some()
                || max_tokens.is_some()
                || max_cost_usd.is_some();
            if let Some(v) = max_runtime_secs {
                policy.max_runtime_secs = (v > 0).then_some(v);
            }
            if let Some(v) = max_idle_secs {
                policy.max_idle_secs = (v > 0).then_some(v);
            }
            if let Some(v) = max_tokens {
                policy.max_tokens = (v > 0).then_some(v);
            }
            if let Some(v) = max_cost_usd {
                policy.max_cost_usd = (v.is_finite() && v > 0.0).then_some(v);
            }
            let effective = if changed {
                service.set_guardrails(&policy)?
            } else {
                policy
            };
            if json {
                Ok(serde_json::to_string_pretty(&effective)?)
            } else {
                Ok(format!("Guardrails: {}", format_guardrails_line(&effective)))
            }
        }

        BoardCommand::Usage {
            card_id,
            input_tokens,
            output_tokens,
            cost_usd,
            actor,
            json,
        } => {
            let actor = match actor.as_deref() {
                Some(a) => ActorKind::parse_actor(a)?,
                None => ActorKind::agent("telemetry"),
            };
            let card =
                service.record_usage(&card_id, &actor, input_tokens, output_tokens, cost_usd)?;
            if json {
                Ok(serde_json::to_string_pretty(&card)?)
            } else {
                let tok = card
                    .telemetry
                    .total_tokens()
                    .map(|t| format!("{t} tokens"))
                    .unwrap_or_else(|| "n/a".to_string());
                let cost = card
                    .telemetry
                    .cost_usd
                    .map(|c| format!("${c:.4}"))
                    .unwrap_or_else(|| "n/a".to_string());
                Ok(format!(
                    "Recorded usage for {} (total: {tok}, cost: {cost})",
                    card.id
                ))
            }
        }

        BoardCommand::Reorder {
            card_id,
            index,
            actor,
            json,
        } => {
            let actor = parse_or_default_human(actor.as_deref())?;
            let card = service.reorder_card(&card_id, index, &actor)?;
            if json {
                Ok(serde_json::to_string_pretty(&card)?)
            } else {
                Ok(format!(
                    "Reordered {} [{}] -> #{}",
                    card.id,
                    card.status,
                    card.sort_order + 1
                ))
            }
        }

        BoardCommand::Delete {
            card_id,
            actor,
            json,
        } => {
            let actor = parse_or_default_human(actor.as_deref())?;
            let outcome = dispatcher.delete_card(&card_id, &actor)?;
            if json {
                Ok(serde_json::to_string_pretty(&outcome.card)?)
            } else {
                let mut details = Vec::new();
                if !outcome.closed_session_ids.is_empty() {
                    details.push(format!(
                        "stopped session {}",
                        outcome.closed_session_ids.join(", ")
                    ));
                }
                if outcome.worktree_removed {
                    details.push("removed worktree".to_string());
                }
                if outcome.branch_deleted
                    && let Some(branch) = outcome.card.branch_name.as_deref()
                {
                    details.push(format!("deleted branch {branch}"));
                } else if outcome.branch_deleted {
                    details.push("deleted branch".to_string());
                }
                if !outcome.session_close_errors.is_empty() {
                    details.push(format!(
                        "warning: failed stopping session: {}",
                        outcome.session_close_errors.join("; ")
                    ));
                }
                if let Some(err) = &outcome.worktree_cleanup_error {
                    details.push(format!("warning: worktree cleanup failed: {err}"));
                }
                if let Some(err) = &outcome.branch_delete_error {
                    details.push(format!("warning: branch delete failed: {err}"));
                }
                if details.is_empty() {
                    Ok(format!(
                        "Deleted {} [{}] \"{}\" by {}",
                        outcome.card.id, outcome.card.status, outcome.card.title, actor
                    ))
                } else {
                    Ok(format!(
                        "Deleted {} [{}] \"{}\" by {} ({})",
                        outcome.card.id,
                        outcome.card.status,
                        outcome.card.title,
                        actor,
                        details.join(", ")
                    ))
                }
            }
        }

        BoardCommand::Verify {
            card_id,
            actor,
            json,
        } => {
            let actor = parse_or_default_human(actor.as_deref())?;
            let report = service.verify_card(&card_id, &actor)?;
            if json {
                Ok(serde_json::to_string_pretty(&report)?)
            } else if report.passed {
                let steps: Vec<String> = report
                    .steps
                    .iter()
                    .map(|s| format!("  [PASS] {} (`{}`) — {} ms", s.name, s.command, s.duration_ms))
                    .collect();
                if steps.is_empty() {
                    Ok(format!(
                        "Verification PASSED for {card_id} (0 configured commands)"
                    ))
                } else {
                    Ok(format!(
                        "Verification PASSED for {card_id} ({}/{} steps):\n{}",
                        report.passed_count(),
                        report.steps.len(),
                        steps.join("\n")
                    ))
                }
            } else {
                anyhow::bail!("{}", report.format_bounce_message());
            }
        }

        BoardCommand::VerifyConfig {
            clean_worktree,
            add_cmds,
            clear_cmds,
            pre_review,
            reviewer_harness,
            reviewer_role,
            reviewer_instructions,
            max_rounds,
            json,
        } => {
            let mut cfg = service.verification_config()?;
            let mut changed = false;

            if let Some(raw) = clean_worktree {
                cfg.require_clean_worktree = parse_bool_toggle(&raw, "clean-worktree")?;
                changed = true;
            }
            if clear_cmds {
                cfg.commands.clear();
                changed = true;
            }
            for raw in add_cmds {
                if let Some(cmd) = VerificationCommand::parse_spec(&raw) {
                    cfg.commands.push(cmd);
                    changed = true;
                }
            }
            if let Some(raw) = pre_review {
                cfg.pre_review.enabled = parse_bool_toggle(&raw, "pre-review")?;
                changed = true;
            }
            if let Some(h) = reviewer_harness {
                let trimmed = h.trim();
                cfg.pre_review.harness = if trimmed.is_empty()
                    || trimmed.eq_ignore_ascii_case("inherit")
                    || trimmed.eq_ignore_ascii_case("none")
                {
                    None
                } else {
                    Some(trimmed.to_string())
                };
                changed = true;
            }
            if let Some(role) = reviewer_role {
                cfg.pre_review.role = role.trim().to_string();
                changed = true;
            }
            if let Some(instr) = reviewer_instructions {
                cfg.pre_review.instructions = instr;
                changed = true;
            }
            if let Some(mr) = max_rounds {
                cfg.pre_review.max_rounds = mr.max(1);
                changed = true;
            }

            let effective = if changed {
                service.set_verification_config(&cfg)?
            } else {
                cfg
            };

            if json {
                Ok(serde_json::to_string_pretty(&effective)?)
            } else {
                let cmds_txt = if effective.commands.is_empty() {
                    "  (none configured)".to_string()
                } else {
                    effective
                        .commands
                        .iter()
                        .map(|c| format!("  - {} => `{}` (timeout={}s)", c.name, c.command, c.timeout_secs))
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                Ok(format!(
                    "Verification Gate Config:\n  clean_worktree: {}\n  commands:\n{}\nPre-Human Reviewer Stage:\n  enabled: {} | role: {} | harness: {} | max_rounds: {}",
                    if effective.require_clean_worktree { "ON" } else { "OFF" },
                    cmds_txt,
                    if effective.pre_review.enabled { "ON" } else { "OFF" },
                    effective.pre_review.role,
                    effective.pre_review.harness.as_deref().unwrap_or("(inherit)"),
                    effective.pre_review.max_rounds
                ))
            }
        }

        BoardCommand::Preview {
            card_id,
            commit,
            json,
        } => {
            let preview = service.review_preview(&card_id, commit.as_deref())?;
            if json {
                Ok(serde_json::to_string_pretty(&preview)?)
            } else {
                let mut out = crate::review::format_review_summary_for_prompt(&preview);
                if let Some(err) = &preview.error {
                    out.push_str(&format!("\nNote: {err}\n"));
                }
                if let Some(summary) = &preview.latest_submission_summary {
                    out.push_str(&format!("\nSubmission Summary:\n{summary}\n"));
                }
                if let Some(qa) = &preview.latest_pre_review_summary {
                    out.push_str(&format!("\nPre-Review QA Summary:\n{qa}\n"));
                }
                Ok(out)
            }
        }

        BoardCommand::DispatchPreReview { card_id, json } => {
            let outcome = dispatcher.dispatch_pre_review(&card_id)?;
            if json {
                Ok(serde_json::to_string_pretty(&outcome)?)
            } else {
                Ok(format!(
                    "Dispatched automated pre-human reviewer ({}) for {} using harness={} session={:?}",
                    outcome.role,
                    outcome.card.id,
                    outcome.harness,
                    outcome.session.herdr_session_id
                ))
            }
        }

        BoardCommand::PreReviewPass {
            card_id,
            summary,
            actor,
            json,
        } => {
            let actor = ActorKind::parse_actor(&actor)?;
            let card = dispatcher.pre_review_pass(&card_id, &actor, &summary)?;
            if json {
                Ok(serde_json::to_string_pretty(&card)?)
            } else if card.status == CardStatus::Done {
                Ok(format!(
                    "Pre-human QA PASSED & auto-approved {} -> [{}]",
                    card.id, card.status
                ))
            } else if card.review_stage == crate::model::ReviewStage::ResolvingConflicts {
                Ok(format!(
                    "Pre-human QA PASSED for {}; merge conflict encountered — dispatched agent to resolve conflicts (auto-merge queued) [{}]",
                    card.id, card.status
                ))
            } else {
                Ok(format!(
                    "Pre-human QA PASSED for {}; escalated to human review [{}]",
                    card.id, card.status
                ))
            }
        }

        BoardCommand::PreReviewReject {
            card_id,
            findings,
            actor,
            owner,
            json,
        } => {
            let actor = ActorKind::parse_actor(&actor)?;
            let outcome =
                dispatcher.pre_review_reject_and_bounce(&card_id, &actor, &findings, &owner)?;
            if json {
                Ok(serde_json::to_string_pretty(&outcome)?)
            } else if outcome.escalated_to_human {
                Ok(format!(
                    "Pre-human QA rejected {} (max rounds reached); escalated to human review [{}] with attention flag",
                    outcome.card.id, outcome.card.status
                ))
            } else {
                let strat = outcome
                    .bounced_dispatch
                    .as_ref()
                    .and_then(|d| d.resume_strategy.as_deref())
                    .unwrap_or("bounced");
                Ok(format!(
                    "Pre-human QA rejected {}; bounced findings back to primary agent ({strat})",
                    outcome.card.id
                ))
            }
        }

        BoardCommand::Plan {
            cards,
            harness,
            json,
        } => {
            let outcome = dispatcher.dispatch_planner(&cards, harness.as_deref())?;
            if json {
                Ok(serde_json::to_string_pretty(&outcome)?)
            } else {
                Ok(format!(
                    "Dispatched board planner [mode={}] harness={} workdir={} session={:?} plan_file={}",
                    outcome.mode,
                    outcome.harness,
                    outcome.workdir.display(),
                    outcome.session.herdr_session_id,
                    outcome.plan_file.display()
                ))
            }
        }

        BoardCommand::Decompose {
            card_id,
            harness,
            json,
        } => {
            let outcome = dispatcher.dispatch_decompose_epic(&card_id, harness.as_deref())?;
            if json {
                Ok(serde_json::to_string_pretty(&outcome)?)
            } else {
                Ok(format!(
                    "Dispatched epic decomposer for {} harness={} workdir={} session={:?} plan_file={}",
                    card_id,
                    outcome.harness,
                    outcome.workdir.display(),
                    outcome.session.herdr_session_id,
                    outcome.plan_file.display()
                ))
            }
        }

        BoardCommand::PlanCard {
            card_id,
            depends_on,
            clear_deps,
            scopes,
            clear_scopes,
            parent_epic,
            clear_parent_epic,
            epic,
            branch_off_dep,
            mark_planned,
            clear_planned,
            actor,
            json,
        } => {
            let actor = parse_or_default_human(actor.as_deref())?;
            let patch = CardPlanPatch {
                is_epic: match epic {
                    Some(raw) => Some(parse_bool_toggle(&raw, "epic")?),
                    None => None,
                },
                parent_epic_id: if clear_parent_epic {
                    Some(None)
                } else {
                    parent_epic.map(Some)
                },
                depends_on: if clear_deps {
                    Some(Vec::new())
                } else if !depends_on.is_empty() {
                    Some(depends_on)
                } else {
                    None
                },
                scope_hints: if clear_scopes {
                    Some(Vec::new())
                } else if !scopes.is_empty() {
                    Some(scopes)
                } else {
                    None
                },
                branch_off_dep: match branch_off_dep {
                    Some(raw) => Some(parse_bool_toggle(&raw, "branch-off-dep")?),
                    None => None,
                },
                mark_planned,
                clear_planned,
            };
            let card = service.patch_card_plan(&card_id, patch, &actor)?;
            if json {
                Ok(serde_json::to_string_pretty(&card)?)
            } else {
                Ok(format!(
                    "Updated plan for {} (epic={}, parent={:?}, deps={:?}, scopes={:?}, stacked={}, planned={})",
                    card.id,
                    card.is_epic,
                    card.parent_epic_id,
                    card.depends_on,
                    card.scope_hints,
                    card.branch_off_dep,
                    card.planned_at.is_some()
                ))
            }
        }

        BoardCommand::ApplyPlan {
            file,
            repo,
            actor,
            json,
        } => {
            let actor = match actor.as_deref() {
                Some(a) => ActorKind::parse_actor(a)?,
                None => ActorKind::agent("planner"),
            };
            let raw = std::fs::read_to_string(&file)
                .with_context(|| format!("failed reading plan file {}", file.display()))?;
            let spec: PlanSpec = serde_json::from_str(&raw)
                .with_context(|| format!("invalid PlanSpec JSON in {}", file.display()))?;
            let fallback_repo = repo.map(|p| p.to_string_lossy().to_string());
            let outcome =
                dispatcher.apply_plan(&spec, fallback_repo.as_deref(), &actor)?;
            if json {
                Ok(serde_json::to_string_pretty(&outcome)?)
            } else {
                Ok(format!(
                    "Applied plan: created {} card(s), updated {} card(s), reordered_todo={} — {}",
                    outcome.created_card_ids.len(),
                    outcome.updated_card_ids.len(),
                    outcome.reordered_todo,
                    outcome.summary
                ))
            }
        }

        BoardCommand::PlannerComplete {
            summary,
            actor,
            json,
        } => {
            let actor = match actor.as_deref() {
                Some(a) => ActorKind::parse_actor(a)?,
                None => ActorKind::agent("planner"),
            };
            let state = dispatcher.complete_planner_run(&actor, &summary)?;
            if json {
                Ok(serde_json::to_string_pretty(&state)?)
            } else {
                Ok(format!(
                    "Planner run completed: {}",
                    state.last_summary.as_deref().unwrap_or("")
                ))
            }
        }

        BoardCommand::PlannerCancel {
            reason,
            actor,
            json,
        } => {
            let actor = parse_or_default_human(actor.as_deref())?;
            let state = dispatcher.cancel_planner_run(&actor, &reason)?;
            if json {
                Ok(serde_json::to_string_pretty(&state)?)
            } else {
                Ok(format!(
                    "Cancelled planner run: {}",
                    state.last_error.as_deref().unwrap_or("")
                ))
            }
        }

        BoardCommand::PlannerConfig {
            auto_plan,
            harness,
            instructions,
            json,
        } => {
            let mut cfg = service.planner_config()?;
            let mut changed = false;
            if let Some(raw) = auto_plan {
                cfg.auto_plan = parse_bool_toggle(&raw, "auto-plan")?;
                changed = true;
            }
            if let Some(h) = harness {
                let trimmed = h.trim();
                cfg.harness = if trimmed.is_empty()
                    || trimmed.eq_ignore_ascii_case("inherit")
                    || trimmed.eq_ignore_ascii_case("none")
                {
                    None
                } else {
                    Some(trimmed.to_string())
                };
                changed = true;
            }
            if let Some(instr) = instructions {
                cfg.instructions = instr;
                changed = true;
            }
            let effective = if changed {
                service.set_planner_config(&cfg)?
            } else {
                cfg
            };
            if json {
                Ok(serde_json::to_string_pretty(&effective)?)
            } else {
                Ok(format!(
                    "Planner Config:\n  auto_plan: {} | harness: {}\n  instructions: {}",
                    if effective.auto_plan { "ON" } else { "OFF" },
                    effective.harness.as_deref().unwrap_or("(inherit)"),
                    if effective.instructions.is_empty() {
                        "(none)"
                    } else {
                        effective.instructions.as_str()
                    }
                ))
            }
        }

        BoardCommand::Schedule { json } => {
            let entries = service.schedule_overview()?;
            if json {
                Ok(serde_json::to_string_pretty(&entries)?)
            } else if entries.is_empty() {
                Ok("No TODO cards in schedule.".to_string())
            } else {
                let lines: Vec<String> = entries
                    .iter()
                    .map(|e| {
                        format!(
                            "#{}  {}  [{:15}]  {}  — {}",
                            e.sort_order + 1,
                            e.card_id,
                            e.readiness.short_label(),
                            e.title,
                            e.readiness.reason_summary()
                        )
                    })
                    .collect();
                Ok(lines.join("\n"))
            }
        }

        BoardCommand::CompleteEpic {
            card_id,
            actor,
            note,
            json,
        } => {
            let actor = parse_or_default_human(actor.as_deref())?;
            let card = service.complete_epic(&card_id, &actor, note.as_deref())?;
            if json {
                Ok(serde_json::to_string_pretty(&card)?)
            } else {
                Ok(format!(
                    "Completed epic {} -> [{}] by {}",
                    card.id, card.status, actor
                ))
            }
        }
    }
}

fn parse_bool_toggle(raw: &str, flag: &str) -> Result<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "on" | "true" | "1" | "yes" | "enable" | "enabled" => Ok(true),
        "off" | "false" | "0" | "no" | "disable" | "disabled" => Ok(false),
        other => anyhow::bail!("invalid --{flag} value '{other}'; expected 'on' or 'off'"),
    }
}

fn format_guardrails_line(policy: &crate::model::GuardrailPolicy) -> String {
    let runtime = policy
        .max_runtime_secs
        .map(format_guardrail_duration)
        .unwrap_or_else(|| "off".to_string());
    let idle = policy
        .max_idle_secs
        .map(format_guardrail_duration)
        .unwrap_or_else(|| "off".to_string());
    let tokens = policy
        .max_tokens
        .map(|t| t.to_string())
        .unwrap_or_else(|| "off".to_string());
    let cost = policy
        .max_cost_usd
        .map(|c| format!("${c:.2}"))
        .unwrap_or_else(|| "off".to_string());
    format!("runtime={runtime} | idle={idle} | tokens={tokens} | cost={cost}")
}

fn format_watch_summary(
    reconciled: &crate::dispatcher::ReconcileOutcome,
    swept: &[crate::model::SweepOutcome],
) -> String {
    if reconciled.is_empty() && swept.is_empty() {
        return "Reconcile pass: no active changes.".to_string();
    }
    let mut parts = Vec::new();
    if !reconciled.heartbeated.is_empty() {
        parts.push(format!("heartbeated={}", reconciled.heartbeated.len()));
    }
    if !reconciled.leases_recovered.is_empty() {
        parts.push(format!(
            "leases_recovered={}",
            reconciled.leases_recovered.len()
        ));
    }
    if !reconciled.blocked.is_empty() {
        parts.push(format!("blocked={}", reconciled.blocked.len()));
    }
    if !reconciled.unblocked.is_empty() {
        parts.push(format!("unblocked={}", reconciled.unblocked.len()));
    }
    if !reconciled.failed.is_empty() {
        parts.push(format!("failed={}", reconciled.failed.len()));
    }
    if !reconciled.guardrail_tripped.is_empty() {
        parts.push(format!(
            "guardrail_tripped={}",
            reconciled.guardrail_tripped.len()
        ));
    }
    if !reconciled.usage_synced.is_empty() {
        parts.push(format!("usage_synced={}", reconciled.usage_synced.len()));
    }
    if !reconciled.auto_approved.is_empty() {
        parts.push(format!("auto_approved={}", reconciled.auto_approved.len()));
    }
    if !reconciled.auto_approve_conflicts.is_empty() {
        parts.push(format!(
            "auto_approve_conflicts={}",
            reconciled.auto_approve_conflicts.len()
        ));
    }
    if !reconciled.auto_approve_failed.is_empty() {
        parts.push(format!(
            "auto_approve_failed={}",
            reconciled.auto_approve_failed.len()
        ));
    }
    if !swept.is_empty() {
        parts.push(format!("swept={}", swept.len()));
    }
    format!("Reconcile pass: {}", parts.join(" "))
}

fn parse_or_default_human(raw: Option<&str>) -> Result<ActorKind> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => ActorKind::parse_actor(s).with_context(|| format!("invalid actor '{s}'")),
        None => {
            let user = std::env::var("USER")
                .or_else(|_| std::env::var("USERNAME"))
                .unwrap_or_else(|_| "operator".to_string());
            Ok(ActorKind::human(user))
        }
    }
}
