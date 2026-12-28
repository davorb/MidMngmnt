use crate::config::FactoryConfig;
use crate::db::{KanbanStore, now_epoch_secs};
use crate::model::{
    ActorKind, BoardSnapshot, Card, CardEvent, CardStatus, GuardrailPolicy, GuardrailTrip,
    KanbanError, KanbanSummary, NewCardRequest, PragmaStatus, SweepOutcome, TelemetryState,
    UpdateCardRequest,
};
use crate::resources::{ResourceProbe, ResourceSnapshot, SystemResourceProbe};
use crate::worktree::{MergeResult, WorktreeManager};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;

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
        let max_wip = self.max_wip()?;
        let guardrails = self.guardrails()?;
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
            guardrails,
        })
    }

    /// Return the effective board-wide guardrail policy (persisted `board_settings` over `FactoryConfig` defaults).
    pub fn guardrails(&self) -> Result<GuardrailPolicy, KanbanError> {
        self.store.get_guardrails(&self.config.default_guardrails())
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

    pub fn submit_review(
        &self,
        card_id: &str,
        actor: &ActorKind,
        summary: &str,
        diff_ref: Option<&str>,
    ) -> Result<Card, KanbanError> {
        self.store
            .submit_review(card_id, actor, summary, diff_ref, now_epoch_secs())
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

        let info = WorktreeManager::prepare_worktree(
            Path::new(&card.repo_path),
            &card.base_branch,
            &card.id,
            &self.config.worktrees_dir(),
        )?;
        self.store.set_worktree_info(
            &card.id,
            &info.worktree_path.to_string_lossy(),
            &info.branch_name,
            info.reused,
            actor,
            now_epoch_secs(),
        )?;
        Ok(info.worktree_path)
    }

    /// Explicitly remove the git worktree attached to `card_id`, if any.
    pub fn cleanup_worktree(
        &self,
        card_id: &str,
        actor: &ActorKind,
    ) -> Result<bool, KanbanError> {
        let card = self.store.get_card(card_id)?;
        let Some(wt_path) = card.worktree_path.clone() else {
            return Ok(false);
        };
        let removed = WorktreeManager::remove_worktree(
            Path::new(&card.repo_path),
            Path::new(&wt_path),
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
