use crate::config::FactoryConfig;
use crate::dispatcher::{
    AutoSessionLauncher, DirectProcessLauncher, FactoryDispatcher, SessionLauncher,
};
use crate::model::{
    ActorKind, CardStatus, GuardrailOverrides, NewCardRequest, ResourceProfile,
    format_guardrail_duration,
};
use crate::service::BoardService;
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
    /// Kanban board operations (create, list, claim, heartbeat, block, unblock, review, fail, approve, reject, dispatch, sweep, watch, status, events, cleanup-worktree).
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

    /// Human-only approval gate: transition IN_REVIEW -> DONE.
    Approve {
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
            actor,
            json,
        } => {
            let actor = parse_or_default_human(actor.as_deref())?;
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
            };
            let card = service.create_card(req, &actor)?;
            if json {
                Ok(serde_json::to_string_pretty(&card)?)
            } else {
                Ok(format!(
                    "Created {} [{}] \"{}\" (harness={}, worktree={})",
                    card.id, card.status, card.title, card.harness, card.use_worktree
                ))
            }
        }

        BoardCommand::List { status, json } => {
            let filter = match status {
                Some(s) => Some(CardStatus::from_str(&s)?),
                None => None,
            };
            let cards = service.list_cards(filter)?;
            if json {
                Ok(serde_json::to_string_pretty(&cards)?)
            } else if cards.is_empty() {
                Ok("No cards on board.".to_string())
            } else {
                let mut lines = Vec::with_capacity(cards.len());
                for c in cards {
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
                    lines.push(format!(
                        "{}  {:11}  {}  (harness={}, retries={}/{}){}{}{}{}{}",
                        c.id,
                        c.status.as_str(),
                        c.title,
                        c.harness,
                        c.retry_count,
                        c.max_retries,
                        owner,
                        dur,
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
            let card = service.submit_review(&card_id, &actor, &summary, diff_ref.as_deref())?;
            if json {
                Ok(serde_json::to_string_pretty(&card)?)
            } else {
                Ok(format!(
                    "Submitted {} for human review [{}]",
                    card.id, card.status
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
                Ok(format!(
                    "Host: {} | DB: {}\nWIP: {}/{} | AUTO-DISPATCH={} | TODO={} IN_PROGRESS={} IN_REVIEW={} DONE={} BLOCKED={} ATTENTION={}\nGuardrails: {}\nResources: CPU={:.1}% (max {:.0}%) | RAM={:.1}/{:.1} GB (floor {:.1} GB) | VRAM={}",
                    snap.host_id,
                    snap.db_path.display(),
                    snap.summary.in_progress,
                    snap.max_wip,
                    if snap.auto_dispatch { "ON" } else { "OFF" },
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
                    let parsed = match raw.trim().to_ascii_lowercase().as_str() {
                        "on" | "true" | "1" | "yes" | "enable" | "enabled" => true,
                        "off" | "false" | "0" | "no" | "disable" | "disabled" => false,
                        other => {
                            anyhow::bail!(
                                "invalid auto-dispatch state '{other}'; expected 'on' or 'off'"
                            );
                        }
                    };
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
