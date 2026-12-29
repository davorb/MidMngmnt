use crate::config::FactoryConfig;
use crate::db::{KanbanStore, now_epoch_secs};
use crate::model::{
    ActorKind, BoardSnapshot, Card, CardEvent, CardStatus, GuardrailPolicy, GuardrailTrip,
    KanbanError, KanbanSummary, NewCardRequest, PragmaStatus, SweepOutcome, TelemetryState,
    UpdateCardRequest,
};
use crate::planner::{
    ApplyPlanOutcome, CardPlanPatch, PlanSpec, PlannerConfig, PlannerRunState, ScheduledCardEntry,
    compute_board_schedule,
};
use crate::resources::{ResourceProbe, ResourceSnapshot, SystemResourceProbe};
use crate::review::{ReviewPreview, collect_review_preview};
use crate::usage::UsageSnapshot;
use crate::verify::{
    TrustedRepoConfig, VerificationConfig, VerificationReport, check_clean_worktree_step,
    load_trusted_repo_config, resolve_repo_env, resolve_verification_config_for_repo,
    run_verification_with_options,
};
use crate::worktree::{MergeResult, WorktreeManager};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Summary of git worktree, branch, and per-card prompt/log artifacts cleaned up after deletion.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardArtifactCleanup {
    pub worktree_removed: bool,
    pub worktree_cleanup_error: Option<String>,
    pub branch_deleted: bool,
    pub branch_delete_error: Option<String>,
    pub removed_files: Vec<PathBuf>,
}

/// High-level typed Rust service for the host-local Kanban Software Factory.
pub struct BoardService {
    config: FactoryConfig,
    max_wip_override: Option<usize>,
    store: KanbanStore,
    probe: Arc<dyn ResourceProbe>,
}

impl BoardService {
    /// Open the per-host board using live OS resource telemetry (`SystemResourceProbe`).
    pub fn open(config: FactoryConfig) -> Result<Self, KanbanError> {
        Self::with_probe(config, Arc::new(SystemResourceProbe::new()))
    }

    /// Open the per-host board with a custom `ResourceProbe` (useful for tests or overrides).
    pub fn with_probe(
        config: FactoryConfig,
        probe: Arc<dyn ResourceProbe>,
    ) -> Result<Self, KanbanError> {
        let store = KanbanStore::open(config.db_path())?;
        Ok(Self {
            config,
            max_wip_override: None,
            store,
            probe,
        })
    }

    /// Apply an explicit per-invocation WIP limit override (e.g. from `--max-wip`) without
    /// modifying the persisted board setting or bypassing CPU/RAM/VRAM resource gates.
    pub fn with_max_wip_override(mut self, max_wip: usize) -> Result<Self, KanbanError> {
        if max_wip < 1 {
            return Err(KanbanError::Validation(
                "WIP limit must be at least 1".into(),
            ));
        }
        self.max_wip_override = Some(max_wip);
        Ok(self)
    }

    pub fn config(&self) -> &FactoryConfig {
        &self.config
    }

    pub fn db_path(&self) -> &Path {
        self.store.db_path()
    }

    pub fn store(&self) -> &KanbanStore {
        &self.store
    }

    pub fn probe(&self) -> &Arc<dyn ResourceProbe> {
        &self.probe
    }

    pub fn sample_resources(&self) -> ResourceSnapshot {
        self.probe.sample()
    }

    pub fn pragmas(&self) -> Result<PragmaStatus, KanbanError> {
        self.store.pragmas()
    }

    /// Capture a complete UI/CLI-ready snapshot of the board, events, and live host resources.
    pub fn snapshot(&self, recent_events_limit: usize) -> Result<BoardSnapshot, KanbanError> {
        let cards = self.store.list_cards(None)?;
        let recent_events = self.store.list_recent_events(recent_events_limit)?;
        let summary = self.store.summary()?;
        let resources = self.probe.sample();
        let auto_dispatch = self.store.get_auto_dispatch()?;
        let auto_approve = self.store.get_auto_approve()?;
        let max_wip = self.max_wip()?;
        let guardrails = self.guardrails()?;
        let verification = self.verification_config()?;
        let planner = self.planner_config()?;
        let planner_run = self.planner_run_state()?;
        let recent_repo_paths = self
            .store
            .get_recent_repo_paths(crate::db::MAX_RECENT_REPO_PATHS)?;
        Ok(BoardSnapshot {
            host_id: self.config.host_id.clone(),
            db_path: self.store.db_path().to_path_buf(),
            summary,
            cards,
            recent_events,
            resources,
            max_wip,
            max_cpu_pct: self.config.max_cpu_pct,
            min_free_ram_gb: self.config.min_free_ram_gb,
            min_free_vram_gb: self.config.min_free_vram_gb,
            auto_dispatch,
            auto_approve,
            guardrails,
            verification,
            planner,
            planner_run,
            recent_repo_paths,
        })
    }

    /// Return the effective board-level planner/decomposer configuration.
    pub fn planner_config(&self) -> Result<PlannerConfig, KanbanError> {
        Ok(self
            .store
            .get_planner_config()?
            .unwrap_or_else(|| self.config.planner.clone()))
    }

    /// Persist a new board-level planner/decomposer configuration.
    pub fn set_planner_config(&self, cfg: &PlannerConfig) -> Result<PlannerConfig, KanbanError> {
        self.store.set_planner_config(cfg, now_epoch_secs())
    }

    /// Convenience helper to toggle `auto_plan` on/off while preserving other planner settings.
    pub fn set_auto_plan(&self, enabled: bool) -> Result<PlannerConfig, KanbanError> {
        let mut cfg = self.planner_config()?;
        cfg.auto_plan = enabled;
        self.set_planner_config(&cfg)
    }

    /// Return the persisted live/historical planner run state.
    pub fn planner_run_state(&self) -> Result<PlannerRunState, KanbanError> {
        self.store.get_planner_run_state()
    }

    /// Persist an updated planner run state.
    pub fn set_planner_run_state(
        &self,
        state: &PlannerRunState,
    ) -> Result<PlannerRunState, KanbanError> {
        self.store.set_planner_run_state(state, now_epoch_secs())
    }

    /// Compute the conflict-aware DAG scheduling overview for every `TODO` card on the board.
    pub fn schedule_overview(&self) -> Result<Vec<ScheduledCardEntry>, KanbanError> {
        let cards = self.store.list_cards(None)?;
        let planner = self.planner_config()?;
        Ok(compute_board_schedule(&cards, planner.auto_plan))
    }

    /// Patch DAG/epic/scope/planning metadata on a single card.
    pub fn patch_card_plan(
        &self,
        card_id: &str,
        patch: CardPlanPatch,
        actor: &ActorKind,
    ) -> Result<Card, KanbanError> {
        self.store
            .patch_card_plan(card_id, patch, actor, now_epoch_secs())
    }

    /// Atomically apply a structured JSON `PlanSpec` (creating child cards, setting DAG edges &
    /// scopes, reordering `TODO`, and completing the active planner run).
    pub fn apply_plan(
        &self,
        plan: &PlanSpec,
        fallback_repo: Option<&str>,
        actor: &ActorKind,
    ) -> Result<ApplyPlanOutcome, KanbanError> {
        self.store.apply_plan(
            &self.config.host_id,
            plan,
            &self.config.default_harness,
            fallback_repo,
            actor,
            now_epoch_secs(),
        )
    }

    /// **Mandatory human-only** completion of an epic card once all child cards are `DONE`.
    pub fn complete_epic(
        &self,
        card_id: &str,
        actor: &ActorKind,
        note: Option<&str>,
    ) -> Result<Card, KanbanError> {
        self.store
            .complete_epic(card_id, actor, note, now_epoch_secs())
    }

    /// Return the effective board-wide guardrail policy (persisted `board_settings` over `FactoryConfig` defaults).
    pub fn guardrails(&self) -> Result<GuardrailPolicy, KanbanError> {
        self.store.get_guardrails(&self.config.default_guardrails())
    }

    /// Return up to 5 most recent distinct repository folders for this board (newest first).
    pub fn recent_repo_paths(&self) -> Result<Vec<String>, KanbanError> {
        self.store
            .get_recent_repo_paths(crate::db::MAX_RECENT_REPO_PATHS)
    }

    /// Persist a repository folder as the most recent entry for this board.
    pub fn record_recent_repo_path(&self, repo_path: &str) -> Result<Vec<String>, KanbanError> {
        self.store
            .record_recent_repo_path(repo_path, now_epoch_secs())
    }

    /// Persist updated board-wide guardrail defaults.
    pub fn set_guardrails(&self, policy: &GuardrailPolicy) -> Result<GuardrailPolicy, KanbanError> {
        self.store.set_guardrails(policy, now_epoch_secs())
    }

    /// Resolve effective guardrail limits for a specific card (card overrides over board defaults).
    pub fn effective_guardrails_for_card(&self, card: &Card) -> Result<GuardrailPolicy, KanbanError> {
        Ok(self.guardrails()?.resolve_for_overrides(&card.guardrails))
    }

    /// Accumulate active/idle/blocked duration telemetry for an `IN_PROGRESS` card.
    pub fn tick_card_telemetry(
        &self,
        card_id: &str,
        observed: TelemetryState,
    ) -> Result<Card, KanbanError> {
        self.store
            .tick_card_telemetry(card_id, observed, now_epoch_secs())
    }

    /// Deterministic-timestamp variant of `tick_card_telemetry` (for tests and stateless passes).
    pub fn tick_card_telemetry_at(
        &self,
        card_id: &str,
        observed: TelemetryState,
        now: i64,
    ) -> Result<Card, KanbanError> {
        self.store.tick_card_telemetry(card_id, observed, now)
    }

    /// Record optional incremental token and/or USD cost usage on a card (future-ready hook).
    pub fn record_usage(
        &self,
        card_id: &str,
        actor: &ActorKind,
        input_tokens_delta: Option<u64>,
        output_tokens_delta: Option<u64>,
        cost_usd_delta: Option<f64>,
    ) -> Result<Card, KanbanError> {
        self.store.record_usage(
            card_id,
            actor,
            input_tokens_delta,
            output_tokens_delta,
            cost_usd_delta,
            now_epoch_secs(),
        )
    }

    /// Deterministic-timestamp variant of `record_usage`.
    pub fn record_usage_at(
        &self,
        card_id: &str,
        actor: &ActorKind,
        input_tokens_delta: Option<u64>,
        output_tokens_delta: Option<u64>,
        cost_usd_delta: Option<f64>,
        now: i64,
    ) -> Result<Card, KanbanError> {
        self.store.record_usage(
            card_id,
            actor,
            input_tokens_delta,
            output_tokens_delta,
            cost_usd_delta,
            now,
        )
    }

    /// Idempotently sync cumulative token & USD cost telemetry parsed from an external harness
    /// transcript/session source (`agy`, `claude`, or `codex`).
    pub fn sync_usage_source(
        &self,
        card_id: &str,
        snapshot: &UsageSnapshot,
        link_harness_session_id: bool,
        actor: &ActorKind,
    ) -> Result<(Card, bool), KanbanError> {
        self.store.sync_usage_source(
            card_id,
            snapshot,
            link_harness_session_id,
            actor,
            now_epoch_secs(),
        )
    }

    /// Deterministic-timestamp variant of `sync_usage_source`.
    pub fn sync_usage_source_at(
        &self,
        card_id: &str,
        snapshot: &UsageSnapshot,
        link_harness_session_id: bool,
        actor: &ActorKind,
        now: i64,
    ) -> Result<(Card, bool), KanbanError> {
        self.store
            .sync_usage_source(card_id, snapshot, link_harness_session_id, actor, now)
    }

    /// Trip a hard guardrail on an `IN_PROGRESS` card (pauses with `needs_human_attention = true`, zero auto-retry).
    pub fn trip_guardrail(
        &self,
        card_id: &str,
        actor: &ActorKind,
        trip: &GuardrailTrip,
    ) -> Result<Card, KanbanError> {
        self.store
            .trip_guardrail(card_id, actor, trip, now_epoch_secs())
    }

    /// Deterministic-timestamp variant of `trip_guardrail`.
    pub fn trip_guardrail_at(
        &self,
        card_id: &str,
        actor: &ActorKind,
        trip: &GuardrailTrip,
        now: i64,
    ) -> Result<Card, KanbanError> {
        self.store.trip_guardrail(card_id, actor, trip, now)
    }

    /// Return the effective board-level verification & pre-review gate configuration.
    /// Resolution order: persisted SQLite `board_settings` > `config.verification`.
    pub fn verification_config(&self) -> Result<VerificationConfig, KanbanError> {
        Ok(self
            .store
            .get_verification_config()?
            .unwrap_or_else(|| self.config.verification.clone()))
    }

    /// Persist a new board-level verification & pre-review gate configuration.
    pub fn set_verification_config(
        &self,
        cfg: &VerificationConfig,
    ) -> Result<VerificationConfig, KanbanError> {
        self.store.set_verification_config(cfg, now_epoch_secs())
    }

    /// Securely load trusted `.mid-factory.json` for `card` from `card.repo_path` at
    /// `card.base_branch` (never trusting the agent-writable worktree).
    pub fn resolve_repo_factory_config(&self, card: &Card) -> TrustedRepoConfig {
        let repo_path = Path::new(&card.repo_path);
        let workdir = Path::new(card.effective_workdir());
        load_trusted_repo_config(repo_path, &card.base_branch, Some(workdir))
    }

    /// Resolve extra shared cache & repo environment variables from trusted `.mid-factory.json`
    /// for `card` running in `workdir`.
    pub fn resolve_card_env(&self, card: &Card, workdir: &Path) -> BTreeMap<String, String> {
        let trusted = self.resolve_repo_factory_config(card);
        let Some(repo_cfg) = trusted.config else {
            return BTreeMap::new();
        };
        let wt_cfg = repo_cfg.effective_worktree_config();
        resolve_repo_env(card, workdir, &self.config.state_dir, &wt_cfg)
    }

    /// Resolve the effective verification & pre-review configuration for a specific card,
    /// layering board defaults, trusted `.mid-factory.json` loaded from `card.base_branch`,
    /// and optional per-card overrides.
    pub fn resolve_verification_config(&self, card: &Card) -> Result<VerificationConfig, KanbanError> {
        let board_cfg = self.verification_config()?;
        let repo_path = Path::new(&card.repo_path);
        let workdir = Path::new(card.effective_workdir());
        Ok(resolve_verification_config_for_repo(
            &board_cfg,
            repo_path,
            &card.base_branch,
            Some(workdir),
            card.verification_commands.as_deref(),
        ))
    }

    /// Run the automated verification gate on demand for `card_id` without transitioning its status.
    /// Records a `verification_passed` or `verification_failed` event in the card's audit trail.
    pub fn verify_card(
        &self,
        card_id: &str,
        actor: &ActorKind,
    ) -> Result<VerificationReport, KanbanError> {
        let card = self.store.get_card(card_id)?;
        let vcfg = self.resolve_verification_config(&card)?;
        let trusted = self.resolve_repo_factory_config(&card);
        let workdir = Path::new(card.effective_workdir());
        let (extra_env, protected_paths, block_protected_paths) =
            if let Some(ref repo_cfg) = trusted.config {
                let wt_cfg = repo_cfg.effective_worktree_config();
                (
                    resolve_repo_env(&card, workdir, &self.config.state_dir, &wt_cfg),
                    repo_cfg.protected_paths.clone(),
                    repo_cfg.block_protected_paths,
                )
            } else {
                (BTreeMap::new(), Vec::new(), false)
            };
        let report = run_verification_with_options(
            &card,
            workdir,
            &vcfg,
            &extra_env,
            &protected_paths,
            block_protected_paths,
        );
        let now = now_epoch_secs();
        if !report.protected_paths_touched.is_empty() {
            let _ = self.store.append_event(
                &card.id,
                &ActorKind::system("verifier"),
                "protected_paths_modified",
                &json!({
                    "paths": &report.protected_paths_touched,
                    "blocked": block_protected_paths,
                    "on_demand": true,
                }),
                now,
            );
        }
        let event_type = if report.passed {
            "verification_passed"
        } else {
            "verification_failed"
        };
        let _ = self.store.append_event(
            &card.id,
            actor,
            event_type,
            &json!({
                "on_demand": true,
                "report": &report,
            }),
            now,
        );
        Ok(report)
    }

    /// Collect a read-only git diff, commit list, dry-run merge readiness, and review context
    /// preview for `card_id` (suitable for the Kanban Review Surface UI and CLI `board preview`).
    pub fn review_preview(
        &self,
        card_id: &str,
        selected_commit: Option<&str>,
    ) -> Result<ReviewPreview, KanbanError> {
        let card = self.store.get_card(card_id)?;
        let events = self.store.list_card_events(card_id)?;
        Ok(collect_review_preview(&card, &events, selected_commit))
    }

    /// Return the effective user-configured WIP limit for this board.
    /// Resolution order: explicit per-invocation override > persisted DB setting > `config.max_wip`.
    /// Note: live host CPU/RAM/VRAM safety gates are always evaluated separately and never overridden.
    pub fn max_wip(&self) -> Result<usize, KanbanError> {
        if let Some(wip) = self.max_wip_override {
            return Ok(wip);
        }
        Ok(self.store.get_max_wip()?.unwrap_or(self.config.max_wip))
    }

    /// Persist a new user-configured WIP limit (`>= 1`) for this board.
    /// Note: live host CPU/RAM/VRAM safety gates remain fully enforced and are never overridden.
    pub fn set_max_wip(&self, max_wip: usize) -> Result<usize, KanbanError> {
        self.store.set_max_wip(max_wip, now_epoch_secs())
    }

    /// Return a `FactoryConfig` reflecting the board's effective `max_wip` while preserving all
    /// host CPU/RAM/VRAM safety limits untouched.
    pub fn effective_config(&self) -> Result<FactoryConfig, KanbanError> {
        let mut cfg = self.config.clone();
        cfg.max_wip = self.max_wip()?;
        Ok(cfg)
    }

    /// Return whether automatic dispatching of eligible TODO cards is enabled on this board.
    pub fn auto_dispatch(&self) -> Result<bool, KanbanError> {
        self.store.get_auto_dispatch()
    }

    /// Enable or disable automatic dispatching of eligible TODO cards on this board.
    pub fn set_auto_dispatch(&self, enabled: bool) -> Result<bool, KanbanError> {
        self.store.set_auto_dispatch(enabled, now_epoch_secs())
    }

    /// Return whether automatic approval & merging of verified `IN_REVIEW` cards is enabled on this board.
    pub fn auto_approve(&self) -> Result<bool, KanbanError> {
        self.store.get_auto_approve()
    }

    /// Return the human operator who authorized `auto_approve` on this board, if any.
    pub fn auto_approve_actor(&self) -> Result<Option<ActorKind>, KanbanError> {
        self.store.get_auto_approve_actor()
    }

    /// **Mandatory human-only** toggle for automatic approval & merging of verified `IN_REVIEW` cards.
    pub fn set_auto_approve(
        &self,
        enabled: bool,
        actor: &ActorKind,
    ) -> Result<bool, KanbanError> {
        self.store
            .set_auto_approve(enabled, actor, now_epoch_secs())
    }

    pub fn summary(&self) -> Result<KanbanSummary, KanbanError> {
        self.store.summary()
    }

    pub fn list_cards(&self, status: Option<CardStatus>) -> Result<Vec<Card>, KanbanError> {
        self.store.list_cards(status)
    }

    pub fn get_card(&self, card_id: &str) -> Result<Card, KanbanError> {
        self.store.get_card(card_id)
    }

    pub fn list_card_events(&self, card_id: &str) -> Result<Vec<CardEvent>, KanbanError> {
        self.store.list_card_events(card_id)
    }

    pub fn list_recent_events(&self, limit: usize) -> Result<Vec<CardEvent>, KanbanError> {
        self.store.list_recent_events(limit)
    }

    pub fn list_lifecycle_events(&self) -> Result<Vec<CardEvent>, KanbanError> {
        self.store.list_lifecycle_events()
    }

    pub fn create_card(
        &self,
        req: NewCardRequest,
        actor: &ActorKind,
    ) -> Result<Card, KanbanError> {
        self.store.create_card(
            &self.config.host_id,
            req,
            &self.config.default_harness,
            actor,
            now_epoch_secs(),
        )
    }

    pub fn update_card(
        &self,
        card_id: &str,
        req: UpdateCardRequest,
        actor: &ActorKind,
    ) -> Result<Card, KanbanError> {
        self.store
            .update_card(card_id, req, actor, now_epoch_secs())
    }

    /// Reorder a card vertically within its current status column (`0` = top / highest priority).
    pub fn reorder_card(
        &self,
        card_id: &str,
        target_index: usize,
        actor: &ActorKind,
    ) -> Result<Card, KanbanError> {
        self.store
            .reorder_card(card_id, target_index, actor, now_epoch_secs())
    }

    /// Permanently delete a card currently in `TODO` or `IN_PROGRESS` (human-only).
    /// Also cleans up any attached git worktree, factory-owned branch, prompt files, and log files
    /// once the database row has been atomically removed.
    ///
    /// Note: callers that also manage live agent sessions (CLI, UI, factory runtime) should call
    /// `FactoryDispatcher::delete_card` so running agent sessions are terminated *before*
    /// cleaning up the worktree.
    pub fn delete_card(&self, card_id: &str, actor: &ActorKind) -> Result<Card, KanbanError> {
        let deleted = self.store.delete_card(card_id, actor)?;
        let _ = self.cleanup_deleted_card_artifacts(&deleted);
        Ok(deleted)
    }

    /// Best-effort cleanup of local git worktree, factory-owned `factory/<card_id>` branch,
    /// prompt files, and log files belonging to an already-deleted card.
    pub fn cleanup_deleted_card_artifacts(&self, card: &Card) -> CardArtifactCleanup {
        let mut out = CardArtifactCleanup::default();
        let repo_path = Path::new(&card.repo_path);
        let worktrees_dir = self.config.worktrees_dir();

        // 1. Remove card worktree directory (never touching `repo_path` itself).
        let candidate_wt: Option<PathBuf> = card
            .worktree_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                if card.use_worktree {
                    let expected = WorktreeManager::worktree_path_for(&worktrees_dir, &card.id);
                    expected.exists().then_some(expected)
                } else {
                    None
                }
            });

        if let Some(wt) = candidate_wt
            && !paths_refer_to_same_dir(&wt, repo_path)
        {
            let wt_existed = wt.exists();
            if wt_existed {
                let trusted = load_trusted_repo_config(repo_path, &card.base_branch, Some(&wt));
                if let Some(ref repo_cfg) = trusted.config {
                    let wt_cfg = repo_cfg.effective_worktree_config();
                    let _ = WorktreeManager::run_teardown_hook(
                        card,
                        &wt,
                        &self.config.state_dir,
                        &wt_cfg,
                    );
                }
            }
            match WorktreeManager::remove_worktree(repo_path, &wt) {
                Ok(removed) => {
                    out.worktree_removed = removed;
                }
                Err(e) => {
                    // Fallback: if the directory lives inside our managed `worktrees_dir`
                    // (e.g. an orphaned/corrupted worktree git refuses to unregister), remove it
                    // directly and prune git worktree metadata.
                    if wt.exists() && is_strictly_inside_dir(&wt, &worktrees_dir) {
                        match std::fs::remove_dir_all(&wt) {
                            Ok(()) => {
                                let _ = WorktreeManager::remove_worktree(repo_path, &wt);
                                out.worktree_removed = true;
                            }
                            Err(fs_err) => {
                                out.worktree_cleanup_error =
                                    Some(format!("{e}; fallback remove_dir_all failed: {fs_err}"));
                            }
                        }
                    } else if wt_existed {
                        out.worktree_cleanup_error = Some(e.to_string());
                    }
                }
            }
        }

        // 2. Delete the factory-owned branch (`factory/<card_id>`) if present and distinct from `base_branch`.
        let expected_branch = WorktreeManager::branch_name_for(&card.id);
        let candidate_branch: Option<&str> = card
            .branch_name
            .as_deref()
            .map(str::trim)
            .filter(|b| !b.is_empty() && *b == expected_branch && *b != card.base_branch.trim())
            .or_else(|| {
                (card.use_worktree && expected_branch != card.base_branch.trim())
                    .then_some(expected_branch.as_str())
            });

        if let Some(branch) = candidate_branch {
            match WorktreeManager::delete_branch(repo_path, branch) {
                Ok(deleted) => {
                    out.branch_deleted = deleted;
                }
                Err(e) => {
                    out.branch_delete_error = Some(e.to_string());
                }
            }
        }

        // 3. Remove per-card prompt and log files (primary and QA pre-review rounds).
        remove_card_files(
            &self.config.prompts_dir(),
            &card.id,
            ".md",
            &mut out.removed_files,
        );
        remove_card_files(
            &self.config.logs_dir(),
            &card.id,
            ".log",
            &mut out.removed_files,
        );

        out
    }

    /// Atomically claim the next eligible `TODO` card under WIP and live resource gating.
    pub fn claim_next(&self, owner: &str, actor: &ActorKind) -> Result<Card, KanbanError> {
        let snap = self.probe.sample();
        let cfg = self.effective_config()?;
        self.store
            .claim_card(None, owner, actor, &snap, &cfg, now_epoch_secs())
    }

    /// Atomically claim a specific `TODO` card under WIP and live resource gating.
    pub fn claim_card(
        &self,
        card_id: &str,
        owner: &str,
        actor: &ActorKind,
    ) -> Result<Card, KanbanError> {
        let snap = self.probe.sample();
        let cfg = self.effective_config()?;
        self.store
            .claim_card(Some(card_id), owner, actor, &snap, &cfg, now_epoch_secs())
    }

    /// Atomically claim with an explicit timestamp (primarily for deterministic testing).
    pub fn claim_card_at(
        &self,
        card_id: Option<&str>,
        owner: &str,
        actor: &ActorKind,
        now: i64,
    ) -> Result<Card, KanbanError> {
        let snap = self.probe.sample();
        let cfg = self.effective_config()?;
        self.store
            .claim_card(card_id, owner, actor, &snap, &cfg, now)
    }

    pub fn heartbeat(&self, card_id: &str, owner: &str) -> Result<Card, KanbanError> {
        self.store
            .heartbeat(card_id, owner, self.config.lease_secs, now_epoch_secs())
    }

    pub fn heartbeat_at(&self, card_id: &str, owner: &str, now: i64) -> Result<Card, KanbanError> {
        self.store
            .heartbeat(card_id, owner, self.config.lease_secs, now)
    }

    /// Submit an `IN_PROGRESS` card for review after passing the automated verification gate
    /// (clean-worktree check + configured build/test/lint commands).
    ///
    /// - If verification fails, logs `verification_failed` (with stderr/stdout) and returns
    ///   `KanbanError::VerificationFailed`, leaving the card `IN_PROGRESS` before any human sees it.
    /// - If verification passes and the automated pre-human reviewer stage is enabled, queues
    ///   the card into `ReviewStage::PendingAutoReview` (still `IN_PROGRESS`).
    /// - Otherwise transitions directly to `IN_REVIEW` (`ReviewStage::ReadyForHuman`).
    pub fn submit_review(
        &self,
        card_id: &str,
        actor: &ActorKind,
        summary: &str,
        diff_ref: Option<&str>,
    ) -> Result<Card, KanbanError> {
        let trimmed_summary = summary.trim();
        if trimmed_summary.is_empty() {
            return Err(KanbanError::Validation(
                "review summary cannot be empty".into(),
            ));
        }

        let card = self.store.get_card(card_id)?;
        if card.status != CardStatus::InProgress {
            return Err(KanbanError::InvalidTransition {
                card_id: card.id,
                from: card.status,
                to: CardStatus::InReview,
                reason: "only IN_PROGRESS cards can be submitted for review".into(),
            });
        }

        // Renew active lease before running potentially long verification commands (e.g. cargo test).
        if let Some(owner) = card.lease_owner.as_deref() {
            let _ = self.heartbeat(&card.id, owner);
        }

        let vcfg = self.resolve_verification_config(&card)?;
        let trusted = self.resolve_repo_factory_config(&card);
        let workdir = Path::new(card.effective_workdir());
        let (extra_env, protected_paths, block_protected_paths) =
            if let Some(ref repo_cfg) = trusted.config {
                let wt_cfg = repo_cfg.effective_worktree_config();
                (
                    resolve_repo_env(&card, workdir, &self.config.state_dir, &wt_cfg),
                    repo_cfg.protected_paths.clone(),
                    repo_cfg.block_protected_paths,
                )
            } else {
                (BTreeMap::new(), Vec::new(), false)
            };
        let report = run_verification_with_options(
            &card,
            workdir,
            &vcfg,
            &extra_env,
            &protected_paths,
            block_protected_paths,
        );

        // Renew lease again after verification completes.
        if let Some(owner) = card.lease_owner.as_deref() {
            let _ = self.heartbeat(&card.id, owner);
        }

        let now = now_epoch_secs();
        if !report.protected_paths_touched.is_empty() {
            let _ = self.store.append_event(
                &card.id,
                &ActorKind::system("verifier"),
                "protected_paths_modified",
                &json!({
                    "attempted_by": actor.as_db_string(),
                    "paths": &report.protected_paths_touched,
                    "blocked": block_protected_paths,
                }),
                now,
            );
        }
        if !report.passed {
            let _ = self.store.append_event(
                &card.id,
                &ActorKind::system("verifier"),
                "verification_failed",
                &json!({
                    "attempted_by": actor.as_db_string(),
                    "summary": trimmed_summary,
                    "report": &report,
                }),
                now,
            );
            return Err(KanbanError::VerificationFailed {
                card_id: card.id,
                summary: trimmed_summary.to_string(),
                report: Box::new(report),
            });
        }

        if !report.steps.is_empty() {
            let _ = self.store.append_event(
                &card.id,
                &ActorKind::system("verifier"),
                "verification_passed",
                &json!({
                    "submitted_by": actor.as_db_string(),
                    "report": &report,
                }),
                now,
            );
        }

        if vcfg.pre_review.enabled && !card.has_pending_approval() {
            self.store.queue_pre_review(
                card_id,
                actor,
                trimmed_summary,
                diff_ref,
                &vcfg.pre_review.role,
                now,
            )
        } else {
            self.store
                .submit_review(card_id, actor, trimmed_summary, diff_ref, now)
        }
    }

    /// Record an automated pre-human reviewer PASS verdict and escalate the card to `IN_REVIEW`
    /// (`READY_FOR_HUMAN`). Re-verifies clean worktree when configured so the QA pass did not
    /// leave dirty artifacts behind.
    pub fn pre_review_pass(
        &self,
        card_id: &str,
        actor: &ActorKind,
        qa_summary: &str,
    ) -> Result<Card, KanbanError> {
        let card = self.store.get_card(card_id)?;
        let vcfg = self.resolve_verification_config(&card)?;
        if vcfg.require_clean_worktree {
            let workdir = Path::new(card.effective_workdir());
            if let Some(clean_step) = check_clean_worktree_step(workdir)
                && !clean_step.passed
            {
                let report = VerificationReport {
                    passed: false,
                    workdir: workdir.to_string_lossy().to_string(),
                    head_commit: None,
                    checked_at: now_epoch_secs(),
                    steps: vec![clean_step],
                    protected_paths_touched: Vec::new(),
                };
                return Err(KanbanError::VerificationFailed {
                    card_id: card.id,
                    summary: qa_summary.trim().to_string(),
                    report: Box::new(report),
                });
            }
        }
        self.store
            .pass_pre_review(card_id, actor, qa_summary, now_epoch_secs())
    }

    /// Record an automated pre-human reviewer REJECT verdict with findings.
    /// Returns `(updated_card, escalated_to_human)`.
    pub fn pre_review_reject(
        &self,
        card_id: &str,
        actor: &ActorKind,
        findings: &str,
    ) -> Result<(Card, bool), KanbanError> {
        let card = self.store.get_card(card_id)?;
        let vcfg = self.resolve_verification_config(&card)?;
        self.store.reject_pre_review(
            card_id,
            actor,
            findings,
            vcfg.pre_review.max_rounds,
            now_epoch_secs(),
        )
    }

    /// Escalate a card directly from automated pre-human review into `IN_REVIEW`.
    pub fn escalate_pre_review(
        &self,
        card_id: &str,
        actor: &ActorKind,
        reason: &str,
        needs_attention: bool,
    ) -> Result<Card, KanbanError> {
        self.store.escalate_pre_review_to_human(
            card_id,
            actor,
            reason,
            needs_attention,
            now_epoch_secs(),
        )
    }

    pub fn record_failure(
        &self,
        card_id: &str,
        actor: &ActorKind,
        reason: &str,
    ) -> Result<Card, KanbanError> {
        self.store
            .record_failure(card_id, actor, reason, now_epoch_secs())
    }

    /// Mark an `IN_PROGRESS` card as blocked (e.g., waiting for user input or permission).
    pub fn block_card(
        &self,
        card_id: &str,
        actor: &ActorKind,
        reason: &str,
        kind: Option<&str>,
    ) -> Result<Card, KanbanError> {
        self.store
            .set_blocked(card_id, actor, reason, kind, now_epoch_secs())
    }

    /// Deterministic-timestamp variant of `block_card` (primarily for tests).
    pub fn block_card_at(
        &self,
        card_id: &str,
        actor: &ActorKind,
        reason: &str,
        kind: Option<&str>,
        now: i64,
    ) -> Result<Card, KanbanError> {
        self.store
            .set_blocked(card_id, actor, reason, kind, now)
    }

    /// Clear the blocked state on a card (idempotent).
    pub fn unblock_card(
        &self,
        card_id: &str,
        actor: &ActorKind,
        note: Option<&str>,
    ) -> Result<Card, KanbanError> {
        self.store
            .clear_blocked(card_id, actor, note, now_epoch_secs())
    }

    /// Deterministic-timestamp variant of `unblock_card` (primarily for tests).
    pub fn unblock_card_at(
        &self,
        card_id: &str,
        actor: &ActorKind,
        note: Option<&str>,
        now: i64,
    ) -> Result<Card, KanbanError> {
        self.store
            .clear_blocked(card_id, actor, note, now)
    }

    /// **Mandatory human-only** approval (`IN_REVIEW -> DONE`).
    /// When the card ran on a dedicated branch (`branch_name`), merges that branch into
    /// `card.base_branch` before marking the card `DONE`. Fails without transitioning if the
    /// worktree has uncommitted changes or the merge into `base_branch` fails.
    /// Leaves git worktree intact unless `config.auto_cleanup_worktree_on_done` is `true`.
    pub fn approve(
        &self,
        card_id: &str,
        actor: &ActorKind,
        note: Option<&str>,
    ) -> Result<Card, KanbanError> {
        self.approve_with_merge_outcome(card_id, actor, note)
            .map(|(card, _)| card)
    }

    /// **Mandatory human-only** approval (`IN_REVIEW -> DONE`) returning both the updated card
    /// and any git merge result performed before closing.
    pub fn approve_with_merge_outcome(
        &self,
        card_id: &str,
        actor: &ActorKind,
        note: Option<&str>,
    ) -> Result<(Card, Option<MergeResult>), KanbanError> {
        if !actor.is_human() {
            return Err(KanbanError::HumanApprovalRequired {
                actor: actor.as_db_string(),
                action: "approve (IN_REVIEW -> DONE)".to_string(),
            });
        }

        let current = self.store.get_card(card_id)?;
        if current.status != CardStatus::InReview {
            return Err(KanbanError::InvalidTransition {
                card_id: current.id,
                from: current.status,
                to: CardStatus::Done,
                reason: "only IN_REVIEW cards can be approved to DONE".into(),
            });
        }

        let merge_result = if let Some(branch) = current
            .branch_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            match WorktreeManager::merge_into_base(
                Path::new(&current.repo_path),
                current.worktree_path.as_deref().map(Path::new),
                branch,
                &current.base_branch,
            ) {
                Ok(mr) => Some(mr),
                Err(e) => {
                    let _ = self.store.append_event(
                        card_id,
                        &ActorKind::system("dispatcher"),
                        "merge_failed",
                        &json!({
                            "branch_name": branch,
                            "base_branch": current.base_branch,
                            "error": e.to_string(),
                        }),
                        now_epoch_secs(),
                    );
                    return Err(e);
                }
            }
        } else {
            None
        };

        let mut card = self.store.approve(card_id, actor, note, now_epoch_secs())?;
        if let Some(ref mr) = merge_result {
            let _ = self.store.append_event(
                card_id,
                actor,
                "branch_merged",
                &json!({
                    "branch_name": mr.branch_name,
                    "base_branch": mr.base_branch,
                    "target_commit": mr.target_commit,
                    "already_merged": mr.already_merged,
                    "fast_forward": mr.fast_forward,
                }),
                now_epoch_secs(),
            );
        }
        if self.config.auto_cleanup_worktree_on_done && card.worktree_path.is_some() {
            let _ = self.cleanup_worktree(card_id, actor)?;
            card = self.store.get_card(card_id)?;
        }
        Ok((card, merge_result))
    }

    /// **Mandatory human-only** rejection (`IN_REVIEW -> IN_PROGRESS`), appending the review note.
    pub fn reject(
        &self,
        card_id: &str,
        actor: &ActorKind,
        review_note: &str,
        new_owner: Option<&str>,
    ) -> Result<Card, KanbanError> {
        self.store.reject(
            card_id,
            actor,
            review_note,
            new_owner,
            self.config.lease_secs,
            now_epoch_secs(),
        )
    }

    /// **Mandatory human-only** transition `IN_REVIEW -> IN_PROGRESS` to send a card back to its
    /// agent to merge `base_branch` and resolve git merge conflicts (optionally queuing automatic
    /// merge completion to `DONE` when triggered by human approval).
    #[allow(clippy::too_many_arguments)]
    pub fn start_conflict_resolution(
        &self,
        card_id: &str,
        actor: &ActorKind,
        auto_merge: bool,
        approval_note: Option<&str>,
        conflicting_files: &[String],
        conflict_detail: &str,
        new_owner: Option<&str>,
    ) -> Result<Card, KanbanError> {
        self.store.start_conflict_resolution(
            card_id,
            actor,
            auto_merge,
            approval_note,
            conflicting_files,
            conflict_detail,
            new_owner,
            self.config.lease_secs,
            now_epoch_secs(),
        )
    }

    /// **Mandatory human-only** cancellation of a queued auto-merge (`pending_approval_*`).
    pub fn cancel_pending_approval(
        &self,
        card_id: &str,
        actor: &ActorKind,
        note: Option<&str>,
    ) -> Result<Card, KanbanError> {
        self.store
            .cancel_pending_approval(card_id, actor, note, now_epoch_secs())
    }

    /// Clear pending auto-merge and flag human attention when automatic merge completion fails.
    pub fn clear_pending_approval_and_flag_attention(
        &self,
        card_id: &str,
        actor: &ActorKind,
        reason: &str,
    ) -> Result<Card, KanbanError> {
        self.store
            .clear_pending_approval_and_flag_attention(card_id, actor, reason, now_epoch_secs())
    }

    pub fn clear_attention_and_requeue(
        &self,
        card_id: &str,
        actor: &ActorKind,
        note: Option<&str>,
    ) -> Result<Card, KanbanError> {
        self.store
            .clear_attention_and_requeue(card_id, actor, note, now_epoch_secs())
    }

    pub fn sweep_expired_leases(&self) -> Result<Vec<SweepOutcome>, KanbanError> {
        self.store.sweep_expired_leases(now_epoch_secs())
    }

    pub fn sweep_expired_leases_at(&self, now: i64) -> Result<Vec<SweepOutcome>, KanbanError> {
        self.store.sweep_expired_leases(now)
    }

    /// Prepare (or idempotently reuse) the execution working directory for a card.
    /// Creates `factory/<card_id>` git worktree when `use_worktree = true`; otherwise returns `repo_path`.
    /// When `card.branch_off_dep` is `true` and the card has a single unfinished upstream
    /// dependency with an existing git branch, branches the new worktree off that upstream branch.
    pub fn prepare_workdir(&self, card_id: &str, actor: &ActorKind) -> Result<PathBuf, KanbanError> {
        let card = self.store.get_card(card_id)?;
        if !card.use_worktree {
            let path = PathBuf::from(&card.repo_path);
            if !path.exists() {
                return Err(KanbanError::Worktree(format!(
                    "repo_path does not exist: {}",
                    path.display()
                )));
            }
            return Ok(path);
        }

        let mut start_point = card.base_branch.clone();
        let mut stacked_from: Option<(String, String)> = None;
        if card.branch_off_dep && card.worktree_path.is_none() && !card.depends_on.is_empty() {
            let all_cards = self.store.list_cards(None)?;
            let unfinished: Vec<&Card> = card
                .depends_on
                .iter()
                .filter_map(|dep_id| all_cards.iter().find(|c| &c.id == dep_id))
                .filter(|c| c.status != CardStatus::Done)
                .collect();
            if unfinished.len() == 1
                && let Some(dep_branch) = unfinished[0]
                    .branch_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                && WorktreeManager::resolve_base_ref(Path::new(&card.repo_path), dep_branch)
                    .is_some()
            {
                start_point = dep_branch.to_string();
                stacked_from = Some((unfinished[0].id.clone(), dep_branch.to_string()));
            }
        }

        let info = WorktreeManager::prepare_worktree(
            Path::new(&card.repo_path),
            &start_point,
            &card.id,
            &self.config.worktrees_dir(),
        )?;

        let mut card_for_bootstrap = card.clone();
        card_for_bootstrap.worktree_path = Some(info.worktree_path.to_string_lossy().into_owned());
        card_for_bootstrap.branch_name = Some(info.branch_name.clone());

        let trusted = load_trusted_repo_config(
            Path::new(&card.repo_path),
            &card.base_branch,
            Some(&info.worktree_path),
        );
        if let Some(ref parse_err) = trusted.parse_error {
            let _ = self.store.append_event(
                &card.id,
                &ActorKind::system("factory"),
                "repo_config_parse_error",
                &json!({
                    "error": parse_err,
                    "source": &trusted.source,
                }),
                now_epoch_secs(),
            );
        }
        if let Some(ref repo_cfg) = trusted.config {
            let wt_cfg = repo_cfg.effective_worktree_config();
            if !wt_cfg.is_empty() {
                match WorktreeManager::bootstrap_worktree(
                    &card_for_bootstrap,
                    Path::new(&card.repo_path),
                    &info.worktree_path,
                    &self.config.state_dir,
                    &wt_cfg,
                    !info.reused,
                ) {
                    Ok(report) => {
                        if report.did_work() {
                            let _ = self.store.append_event(
                                &card.id,
                                actor,
                                "worktree_bootstrapped",
                                &json!({
                                    "worktree_path": info.worktree_path.to_string_lossy(),
                                    "created_symlinks": report.created_symlinks,
                                    "skipped_symlinks": report.skipped_symlinks,
                                    "setup_ran": report.setup_ran,
                                    "setup_duration_ms": report.setup_duration_ms,
                                    "env_keys": report.env_keys,
                                    "config_source": &trusted.source,
                                }),
                                now_epoch_secs(),
                            );
                        }
                    }
                    Err(err) => {
                        let _ = self.store.append_event(
                            &card.id,
                            &ActorKind::system("factory"),
                            "worktree_bootstrap_failed",
                            &json!({
                                "worktree_path": info.worktree_path.to_string_lossy(),
                                "error": err.to_string(),
                            }),
                            now_epoch_secs(),
                        );
                        // Roll back freshly created worktree so the next retry runs setup_cmd again.
                        if !info.reused {
                            let _ = WorktreeManager::remove_worktree(
                                Path::new(&card.repo_path),
                                &info.worktree_path,
                            );
                        }
                        return Err(err);
                    }
                }
            }
        }

        self.store.set_worktree_info(
            &card.id,
            &info.worktree_path.to_string_lossy(),
            &info.branch_name,
            info.reused,
            actor,
            now_epoch_secs(),
        )?;
        if let Some((dep_id, dep_branch)) = stacked_from
            && !info.reused
        {
            let _ = self.store.append_event(
                &card.id,
                actor,
                "worktree_stacked",
                &json!({
                    "stacked_from_card_id": dep_id,
                    "stacked_from_branch": dep_branch,
                    "branch_name": info.branch_name,
                }),
                now_epoch_secs(),
            );
        }
        Ok(info.worktree_path)
    }

    /// Explicitly remove the git worktree attached to `card_id`, if any (running optional
    /// best-effort `teardown_cmd` from trusted `base_branch` `.mid-factory.json` first).
    pub fn cleanup_worktree(
        &self,
        card_id: &str,
        actor: &ActorKind,
    ) -> Result<bool, KanbanError> {
        let card = self.store.get_card(card_id)?;
        let Some(wt_path) = card.worktree_path.clone() else {
            return Ok(false);
        };
        let wt = Path::new(&wt_path);
        if wt.exists() {
            let trusted =
                load_trusted_repo_config(Path::new(&card.repo_path), &card.base_branch, Some(wt));
            if let Some(ref repo_cfg) = trusted.config {
                let wt_cfg = repo_cfg.effective_worktree_config();
                match WorktreeManager::run_teardown_hook(
                    &card,
                    wt,
                    &self.config.state_dir,
                    &wt_cfg,
                ) {
                    Ok(Some(duration_ms)) => {
                        let _ = self.store.append_event(
                            card_id,
                            actor,
                            "worktree_teardown",
                            &json!({
                                "worktree_path": &wt_path,
                                "duration_ms": duration_ms,
                            }),
                            now_epoch_secs(),
                        );
                    }
                    Ok(None) => {}
                    Err(err) => {
                        let _ = self.store.append_event(
                            card_id,
                            &ActorKind::system("factory"),
                            "worktree_teardown_failed",
                            &json!({
                                "worktree_path": &wt_path,
                                "error": err,
                            }),
                            now_epoch_secs(),
                        );
                    }
                }
            }
        }
        let removed = WorktreeManager::remove_worktree(
            Path::new(&card.repo_path),
            wt,
        )?;
        self.store
            .clear_worktree_info(card_id, &wt_path, actor, now_epoch_secs())?;
        Ok(removed)
    }

    pub fn set_session_ids(
        &self,
        card_id: &str,
        herdr_session_id: Option<Option<String>>,
        harness_session_id: Option<Option<String>>,
        actor: &ActorKind,
    ) -> Result<Card, KanbanError> {
        self.store.set_session_ids(
            card_id,
            herdr_session_id,
            harness_session_id,
            actor,
            now_epoch_secs(),
        )
    }

    /// Clear `herdr_session_id` after closing a card's console session and record `session_closed`.
    pub fn clear_herdr_session_id(
        &self,
        card_id: &str,
        closed_session_id: &str,
        reason: &str,
        actor: &ActorKind,
    ) -> Result<Card, KanbanError> {
        self.store.clear_herdr_session_id(
            card_id,
            closed_session_id,
            reason,
            actor,
            now_epoch_secs(),
        )
    }

    pub fn append_event(
        &self,
        card_id: &str,
        actor: &ActorKind,
        event_type: &str,
        payload: &Value,
    ) -> Result<CardEvent, KanbanError> {
        self.store
            .append_event(card_id, actor, event_type, payload, now_epoch_secs())
    }
}

fn paths_refer_to_same_dir(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

fn is_strictly_inside_dir(path: &Path, base: &Path) -> bool {
    let Ok(c_base) = std::fs::canonicalize(base) else {
        return false;
    };
    let Ok(c_path) = std::fs::canonicalize(path) else {
        return false;
    };
    c_path != c_base && c_path.starts_with(&c_base)
}

fn remove_card_files(dir: &Path, card_id: &str, ext: &str, removed: &mut Vec<PathBuf>) {
    if !dir.exists() {
        return;
    }
    let primary = dir.join(format!("{card_id}{ext}"));
    if primary.is_file() && std::fs::remove_file(&primary).is_ok() {
        removed.push(primary);
    }
    let qa_prefix = format!("{card_id}-qa-r");
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            if name_str.starts_with(&qa_prefix) && name_str.ends_with(ext) {
                let path = entry.path();
                if path.is_file() && std::fs::remove_file(&path).is_ok() {
                    removed.push(path);
                }
            }
        }
    }
}
