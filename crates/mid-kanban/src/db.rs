use crate::config::FactoryConfig;
use crate::model::{
    ActorKind, Card, CardEvent, CardStatus, CardTelemetry, GuardrailOverrides, GuardrailPolicy,
    GuardrailTrip, KanbanError, KanbanSummary, NewCardRequest, PragmaStatus, ResourceProfile,
    ReviewStage, SweepOutcome, TelemetryState, UpdateCardRequest,
};
use crate::resources::{GateDecision, ResourceSnapshot, evaluate_resource_gate};
use crate::usage::UsageSnapshot;
use crate::verify::{VerificationCommand, VerificationConfig};
use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Mutex;
use uuid::Uuid;

pub fn now_epoch_secs() -> i64 {
    Utc::now().timestamp()
}

/// Per-host SQLite store for Kanban cards and append-only `card_events`.
pub struct KanbanStore {
    db_path: PathBuf,
    conn: Mutex<Connection>,
}

impl KanbanStore {
    /// Open (or create) the per-host SQLite database with WAL, busy_timeout=5000, foreign_keys=ON,
    /// and apply schema migrations idempotently.
    pub fn open(db_path: impl Into<PathBuf>) -> Result<Self, KanbanError> {
        let db_path = db_path.into();
        if let Some(parent) = db_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }

        let mut conn = Connection::open(&db_path)?;
        // Set busy_timeout FIRST so concurrent opens/migrations wait cleanly instead of failing.
        conn.execute_batch(
            "PRAGMA busy_timeout = 5000;
             PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;
             PRAGMA synchronous = NORMAL;",
        )?;

        run_migrations(&mut conn)?;

        Ok(Self {
            db_path,
            conn: Mutex::new(conn),
        })
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    /// Inspect live SQLite pragma values on this connection.
    pub fn pragmas(&self) -> Result<PragmaStatus, KanbanError> {
        let conn = self.lock_conn()?;
        let journal_mode: String = conn.query_row("PRAGMA journal_mode;", [], |r| r.get(0))?;
        let busy_timeout_ms: i64 = conn.query_row("PRAGMA busy_timeout;", [], |r| r.get(0))?;
        let foreign_keys: i64 = conn.query_row("PRAGMA foreign_keys;", [], |r| r.get(0))?;
        Ok(PragmaStatus {
            journal_mode,
            busy_timeout_ms,
            foreign_keys: foreign_keys != 0,
        })
    }

    pub fn create_card(
        &self,
        host_id: &str,
        req: NewCardRequest,
        default_harness: &str,
        actor: &ActorKind,
        now: i64,
    ) -> Result<Card, KanbanError> {
        let title = req.title.trim().to_string();
        if title.is_empty() {
            return Err(KanbanError::Validation("card title cannot be empty".into()));
        }
        let repo_path = req.repo_path.trim().to_string();
        if repo_path.is_empty() {
            return Err(KanbanError::Validation(
                "card repo_path cannot be empty".into(),
            ));
        }
        let base_branch = if req.base_branch.trim().is_empty() {
            "main".to_string()
        } else {
            req.base_branch.trim().to_string()
        };
        let harness = req
            .harness
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(default_harness)
            .to_string();
        let use_worktree = req.use_worktree.unwrap_or(true);
        let max_retries = req.max_retries.unwrap_or(2);
        let weight = req.resource_profile.weight.max(1);
        let est_ram_gb = sanitize_opt_nonneg(req.resource_profile.est_ram_gb, "est_ram_gb")?;
        let est_vram_gb = sanitize_opt_nonneg(req.resource_profile.est_vram_gb, "est_vram_gb")?;
        let max_runtime_secs = req.guardrails.max_runtime_secs.map(|v| v as i64);
        let max_idle_secs = req.guardrails.max_idle_secs.map(|v| v as i64);
        let max_tokens = req.guardrails.max_tokens.map(|v| v as i64);
        let max_cost_usd = sanitize_opt_nonneg(req.guardrails.max_cost_usd, "max_cost_usd")?;
        let verification_commands_json = serialize_opt_verify_cmds(req.verification_commands.as_deref())?;

        let card_id = generate_card_id();

        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let sort_order = next_sort_order_in_status(&tx, CardStatus::Todo)?;
        tx.execute(
            "INSERT INTO cards (
                id, host_id, title, spec, repo_path, base_branch, status, harness,
                use_worktree, worktree_path, branch_name, weight, est_ram_gb, est_vram_gb,
                herdr_session_id, harness_session_id, lease_owner, lease_expires_at,
                heartbeat_at, retry_count, max_retries, needs_human_attention,
                is_blocked, blocked_reason, blocked_kind, blocked_at,
                max_runtime_secs, max_idle_secs, max_tokens, max_cost_usd,
                sort_order,
                review_stage, reviewer_session_id, pre_review_rounds, pre_review_summary,
                pending_review_summary, pending_review_diff_ref, verification_commands_json,
                created_at, updated_at
            ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, 'TODO', ?7,
                ?8, NULL, NULL, ?9, ?10, ?11,
                NULL, NULL, NULL, NULL,
                NULL, 0, ?12, 0,
                0, NULL, NULL, NULL,
                ?13, ?14, ?15, ?16,
                ?17,
                'NONE', NULL, 0, NULL,
                NULL, NULL, ?18,
                ?19, ?19
            )",
            params![
                card_id,
                host_id,
                title,
                req.spec,
                repo_path,
                base_branch,
                harness,
                bool_to_int(use_worktree),
                weight as i64,
                est_ram_gb,
                est_vram_gb,
                max_retries as i64,
                max_runtime_secs,
                max_idle_secs,
                max_tokens,
                max_cost_usd,
                sort_order,
                verification_commands_json,
                now,
            ],
        )?;

        insert_event(
            &tx,
            &card_id,
            actor,
            "card_created",
            &json!({
                "title": title,
                "repo_path": repo_path,
                "base_branch": base_branch,
                "harness": harness,
                "use_worktree": use_worktree,
                "weight": weight,
                "est_ram_gb": est_ram_gb,
                "est_vram_gb": est_vram_gb,
                "max_retries": max_retries,
                "max_runtime_secs": req.guardrails.max_runtime_secs,
                "max_idle_secs": req.guardrails.max_idle_secs,
                "max_tokens": req.guardrails.max_tokens,
                "max_cost_usd": max_cost_usd,
            }),
            now,
        )?;

        let card = get_card_in_tx(&tx, &card_id)?;
        tx.commit()?;
        Ok(card)
    }

    pub fn update_card(
        &self,
        card_id: &str,
        req: UpdateCardRequest,
        actor: &ActorKind,
        now: i64,
    ) -> Result<Card, KanbanError> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut card = get_card_in_tx(&tx, card_id)?;

        if let Some(title) = req.title {
            let trimmed = title.trim();
            if trimmed.is_empty() {
                return Err(KanbanError::Validation("card title cannot be empty".into()));
            }
            card.title = trimmed.to_string();
        }
        if let Some(spec) = req.spec {
            card.spec = spec;
        }
        if let Some(repo_path) = req.repo_path {
            let trimmed = repo_path.trim();
            if trimmed.is_empty() {
                return Err(KanbanError::Validation(
                    "card repo_path cannot be empty".into(),
                ));
            }
            card.repo_path = trimmed.to_string();
        }
        if let Some(base_branch) = req.base_branch {
            let trimmed = base_branch.trim();
            if !trimmed.is_empty() {
                card.base_branch = trimmed.to_string();
            }
        }
        if let Some(harness) = req.harness {
            let trimmed = harness.trim();
            if !trimmed.is_empty() {
                card.harness = trimmed.to_string();
            }
        }
        if let Some(use_worktree) = req.use_worktree {
            card.use_worktree = use_worktree;
        }
        if let Some(profile) = req.resource_profile {
            card.resource_profile = ResourceProfile {
                weight: profile.weight.max(1),
                est_ram_gb: sanitize_opt_nonneg(profile.est_ram_gb, "est_ram_gb")?,
                est_vram_gb: sanitize_opt_nonneg(profile.est_vram_gb, "est_vram_gb")?,
            };
        }
        if let Some(max_retries) = req.max_retries {
            card.max_retries = max_retries;
        }
        if let Some(guardrails) = req.guardrails {
            card.guardrails = GuardrailOverrides {
                max_runtime_secs: guardrails.max_runtime_secs,
                max_idle_secs: guardrails.max_idle_secs,
                max_tokens: guardrails.max_tokens,
                max_cost_usd: sanitize_opt_nonneg(guardrails.max_cost_usd, "max_cost_usd")?,
            };
        }
        if let Some(vcmds) = req.verification_commands {
            card.verification_commands = vcmds;
        }
        let verification_commands_json =
            serialize_opt_verify_cmds(card.verification_commands.as_deref())?;

        tx.execute(
            "UPDATE cards SET
                title = ?1, spec = ?2, repo_path = ?3, base_branch = ?4,
                harness = ?5, use_worktree = ?6, weight = ?7, est_ram_gb = ?8,
                est_vram_gb = ?9, max_retries = ?10,
                max_runtime_secs = ?11, max_idle_secs = ?12, max_tokens = ?13, max_cost_usd = ?14,
                verification_commands_json = ?15,
                updated_at = ?16
             WHERE id = ?17",
            params![
                card.title,
                card.spec,
                card.repo_path,
                card.base_branch,
                card.harness,
                bool_to_int(card.use_worktree),
                card.resource_profile.weight as i64,
                card.resource_profile.est_ram_gb,
                card.resource_profile.est_vram_gb,
                card.max_retries as i64,
                card.guardrails.max_runtime_secs.map(|v| v as i64),
                card.guardrails.max_idle_secs.map(|v| v as i64),
                card.guardrails.max_tokens.map(|v| v as i64),
                card.guardrails.max_cost_usd,
                verification_commands_json,
                now,
                card_id,
            ],
        )?;

        insert_event(
            &tx,
            card_id,
            actor,
            "card_updated",
            &json!({ "title": card.title, "harness": card.harness }),
            now,
        )?;

        let updated = get_card_in_tx(&tx, card_id)?;
        tx.commit()?;
        Ok(updated)
    }

    pub fn get_card(&self, card_id: &str) -> Result<Card, KanbanError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(&format!("{SELECT_CARD_COLS} FROM cards WHERE id = ?1"))?;
        stmt.query_row(params![card_id], row_to_card)
            .optional()?
            .ok_or_else(|| KanbanError::NotFound(card_id.to_string()))
    }

    pub fn list_cards(&self, status: Option<CardStatus>) -> Result<Vec<Card>, KanbanError> {
        let conn = self.lock_conn()?;
        if let Some(st) = status {
            let mut stmt = conn.prepare(&format!(
                "{SELECT_CARD_COLS} FROM cards WHERE status = ?1 ORDER BY sort_order ASC, created_at ASC, id ASC"
            ))?;
            let rows = stmt.query_map(params![st.as_str()], row_to_card)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        } else {
            let mut stmt = conn.prepare(&format!(
                "{SELECT_CARD_COLS} FROM cards ORDER BY sort_order ASC, created_at ASC, id ASC"
            ))?;
            let rows = stmt.query_map([], row_to_card)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        }
    }

    /// Reorder a card vertically within its current status column (`0` = top / highest priority).
    /// Densifies `sort_order` across all cards in that column and appends a `card_reordered` audit event
    /// when the card's position actually changes.
    pub fn reorder_card(
        &self,
        card_id: &str,
        target_index: usize,
        actor: &ActorKind,
        now: i64,
    ) -> Result<Card, KanbanError> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let card = get_card_in_tx(&tx, card_id)?;

        let mut ids: Vec<String> = {
            let mut stmt = tx.prepare(
                "SELECT id FROM cards
                 WHERE status = ?1
                 ORDER BY sort_order ASC, created_at ASC, id ASC",
            )?;
            let rows = stmt.query_map(params![card.status.as_str()], |r| r.get::<_, String>(0))?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            out
        };

        let Some(old_index) = ids.iter().position(|id| id == card_id) else {
            return Err(KanbanError::NotFound(card_id.to_string()));
        };
        let new_index = target_index.min(ids.len().saturating_sub(1));
        if old_index == new_index {
            return Ok(card);
        }

        let moved = ids.remove(old_index);
        ids.insert(new_index, moved);

        for (idx, id) in ids.iter().enumerate() {
            if id == card_id {
                tx.execute(
                    "UPDATE cards SET sort_order = ?1, updated_at = ?2 WHERE id = ?3",
                    params![idx as i64, now, id],
                )?;
            } else {
                tx.execute(
                    "UPDATE cards SET sort_order = ?1 WHERE id = ?2",
                    params![idx as i64, id],
                )?;
            }
        }

        insert_event(
            &tx,
            card_id,
            actor,
            "card_reordered",
            &json!({
                "status": card.status.as_str(),
                "from_index": old_index,
                "to_index": new_index,
            }),
            now,
        )?;

        let updated = get_card_in_tx(&tx, card_id)?;
        tx.commit()?;
        Ok(updated)
    }

    /// Permanently delete a card currently in `TODO` or `IN_PROGRESS` (and its cascaded
    /// `card_events`), then densify `sort_order` for the remaining cards in that column.
    /// Requires a human actor and refuses cards in `IN_REVIEW` or `DONE`.
    pub fn delete_card(&self, card_id: &str, actor: &ActorKind) -> Result<Card, KanbanError> {
        if !actor.is_human() {
            return Err(KanbanError::HumanApprovalRequired {
                actor: actor.as_db_string(),
                action: "delete card".to_string(),
            });
        }

        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let card = get_card_in_tx(&tx, card_id)?;

        if !matches!(card.status, CardStatus::Todo | CardStatus::InProgress) {
            return Err(KanbanError::Validation(format!(
                "only TODO or IN_PROGRESS cards can be deleted (card {} is {})",
                card.id, card.status
            )));
        }

        let deleted_status = card.status.as_str();
        tx.execute("DELETE FROM cards WHERE id = ?1", params![card_id])?;

        // Densify sort_order for remaining cards in the same column so priority ranks remain 0..N-1.
        let remaining_ids: Vec<String> = {
            let mut stmt = tx.prepare(
                "SELECT id FROM cards
                 WHERE status = ?1
                 ORDER BY sort_order ASC, created_at ASC, id ASC",
            )?;
            let rows = stmt.query_map(params![deleted_status], |r| r.get::<_, String>(0))?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            out
        };
        for (idx, id) in remaining_ids.iter().enumerate() {
            tx.execute(
                "UPDATE cards SET sort_order = ?1 WHERE id = ?2",
                params![idx as i64, id],
            )?;
        }

        tx.commit()?;
        Ok(card)
    }

    /// Chronological (oldest-first) append-only audit trail for a single card.
    pub fn list_card_events(&self, card_id: &str) -> Result<Vec<CardEvent>, KanbanError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT id, card_id, actor, event_type, payload_json, created_at
             FROM card_events
             WHERE card_id = ?1
             ORDER BY created_at ASC, id ASC",
        )?;
        let rows = stmt.query_map(params![card_id], row_to_event)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Most recent events across the board (newest-first, bounded by `limit`),
    /// excluding legacy `heartbeat` spam rows.
    pub fn list_recent_events(&self, limit: usize) -> Result<Vec<CardEvent>, KanbanError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT id, card_id, actor, event_type, payload_json, created_at
             FROM card_events
             WHERE event_type != 'heartbeat'
             ORDER BY id DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit.max(1) as i64], row_to_event)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Chronological (oldest-first) lifecycle events across all cards, excluding high-frequency
    /// `heartbeat` rows so executive analytics (cycle time, lead time, review wait, blocks,
    /// retries, merges) cover the entire board history efficiently.
    pub fn list_lifecycle_events(&self) -> Result<Vec<CardEvent>, KanbanError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT id, card_id, actor, event_type, payload_json, created_at
             FROM card_events
             WHERE event_type != 'heartbeat'
             ORDER BY created_at ASC, id ASC",
        )?;
        let rows = stmt.query_map([], row_to_event)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn append_event(
        &self,
        card_id: &str,
        actor: &ActorKind,
        event_type: &str,
        payload: &Value,
        now: i64,
    ) -> Result<CardEvent, KanbanError> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Ensure card exists so foreign key / NotFound error is clear.
        let _ = get_card_in_tx(&tx, card_id)?;
        let event = insert_event(&tx, card_id, actor, event_type, payload, now)?;
        tx.commit()?;
        Ok(event)
    }

    /// Atomically claim a specific `card_id` (or the next eligible `TODO` card when `None`)
    /// inside a `BEGIN IMMEDIATE` transaction, enforcing both `max_wip` and the hybrid resource gate.
    pub fn claim_card(
        &self,
        card_id: Option<&str>,
        owner: &str,
        actor: &ActorKind,
        snap: &ResourceSnapshot,
        cfg: &FactoryConfig,
        now: i64,
    ) -> Result<Card, KanbanError> {
        let owner = owner.trim();
        if owner.is_empty() {
            return Err(KanbanError::Validation(
                "lease owner cannot be empty".into(),
            ));
        }

        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let active_in_progress: usize = tx.query_row(
            "SELECT COUNT(*) FROM cards WHERE status = 'IN_PROGRESS'",
            [],
            |r| r.get::<_, i64>(0),
        )? as usize;

        if active_in_progress >= cfg.max_wip {
            return Err(KanbanError::WipLimitReached {
                active: active_in_progress,
                max_wip: cfg.max_wip,
            });
        }

        let chosen = if let Some(target_id) = card_id {
            let card = get_card_in_tx(&tx, target_id)?;
            if card.status != CardStatus::Todo {
                return Err(KanbanError::InvalidTransition {
                    card_id: card.id,
                    from: card.status,
                    to: CardStatus::InProgress,
                    reason: "only TODO cards can be claimed".into(),
                });
            }
            if card.needs_human_attention {
                return Err(KanbanError::InvalidTransition {
                    card_id: card.id,
                    from: card.status,
                    to: CardStatus::InProgress,
                    reason: "card requires human attention before re-claiming".into(),
                });
            }
            match evaluate_resource_gate(active_in_progress, &card.resource_profile, snap, cfg) {
                GateDecision::Allow => card,
                GateDecision::Deny(reason) => return Err(KanbanError::ResourceGateDenied(reason)),
            }
        } else {
            let candidates = {
                let mut stmt = tx.prepare(&format!(
                    "{SELECT_CARD_COLS} FROM cards
                     WHERE status = 'TODO' AND needs_human_attention = 0
                     ORDER BY sort_order ASC, created_at ASC, id ASC"
                ))?;
                let rows = stmt.query_map([], row_to_card)?;
                let mut vec = Vec::new();
                for r in rows {
                    vec.push(r?);
                }
                vec
            };

            if candidates.is_empty() {
                return Err(KanbanError::NothingToClaim);
            }

            let mut first_denial: Option<String> = None;
            let mut matched: Option<Card> = None;
            for cand in candidates {
                match evaluate_resource_gate(active_in_progress, &cand.resource_profile, snap, cfg)
                {
                    GateDecision::Allow => {
                        matched = Some(cand);
                        break;
                    }
                    GateDecision::Deny(reason) => {
                        if first_denial.is_none() {
                            first_denial = Some(reason);
                        }
                    }
                }
            }
            match matched {
                Some(c) => c,
                None => {
                    return Err(KanbanError::ResourceGateDenied(
                        first_denial.unwrap_or_else(|| "resource gate denied all TODO cards".into()),
                    ));
                }
            }
        };

        let lease_expires_at = now.saturating_add(cfg.lease_secs as i64);
        let next_order = next_sort_order_in_status(&tx, CardStatus::InProgress)?;
        tx.execute(
            "UPDATE cards SET
                status = 'IN_PROGRESS',
                lease_owner = ?1,
                lease_expires_at = ?2,
                heartbeat_at = ?3,
                is_blocked = 0,
                blocked_reason = NULL,
                blocked_kind = NULL,
                blocked_at = NULL,
                run_active_secs = 0,
                run_idle_secs = 0,
                telemetry_state = NULL,
                telemetry_updated_at = ?3,
                guardrail_kind = NULL,
                guardrail_reason = NULL,
                sort_order = ?4,
                review_stage = 'NONE',
                reviewer_session_id = NULL,
                pending_approval_actor = NULL,
                pending_approval_note = NULL,
                pending_approval_at = NULL,
                conflict_resolution_rounds = 0,
                updated_at = ?3
             WHERE id = ?5 AND status = 'TODO'",
            params![owner, lease_expires_at, now, next_order, chosen.id],
        )?;

        insert_event(
            &tx,
            &chosen.id,
            actor,
            "card_claimed",
            &json!({
                "owner": owner,
                "lease_expires_at": lease_expires_at,
                "cpu_pct": snap.cpu_pct,
                "free_ram_gb": snap.free_ram_gb,
                "free_vram_gb": snap.free_vram_gb,
            }),
            now,
        )?;

        let claimed = get_card_in_tx(&tx, &chosen.id)?;
        tx.commit()?;
        Ok(claimed)
    }

    /// Extend the active lease on an `IN_PROGRESS` card for `owner`.
    pub fn heartbeat(
        &self,
        card_id: &str,
        owner: &str,
        lease_secs: u64,
        now: i64,
    ) -> Result<Card, KanbanError> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let card = get_card_in_tx(&tx, card_id)?;

        if card.status != CardStatus::InProgress {
            return Err(KanbanError::InvalidTransition {
                card_id: card.id,
                from: card.status,
                to: CardStatus::InProgress,
                reason: "heartbeat only applies to IN_PROGRESS cards".into(),
            });
        }
        if card.lease_owner.as_deref() != Some(owner) {
            return Err(KanbanError::LeaseConflict {
                card_id: card.id,
                owner: owner.to_string(),
                expected: card.lease_owner,
            });
        }

        let lease_expires_at = now.saturating_add(lease_secs as i64);
        tx.execute(
            "UPDATE cards SET
                lease_expires_at = ?1,
                heartbeat_at = ?2,
                updated_at = ?2
             WHERE id = ?3",
            params![lease_expires_at, now, card_id],
        )?;

        let updated = get_card_in_tx(&tx, card_id)?;
        tx.commit()?;
        Ok(updated)
    }

    /// Persist prepared git worktree path and branch name on the card.
    pub fn set_worktree_info(
        &self,
        card_id: &str,
        worktree_path: &str,
        branch_name: &str,
        reused: bool,
        actor: &ActorKind,
        now: i64,
    ) -> Result<Card, KanbanError> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let _ = get_card_in_tx(&tx, card_id)?;
        tx.execute(
            "UPDATE cards SET worktree_path = ?1, branch_name = ?2, updated_at = ?3 WHERE id = ?4",
            params![worktree_path, branch_name, now, card_id],
        )?;
        insert_event(
            &tx,
            card_id,
            actor,
            "worktree_prepared",
            &json!({
                "worktree_path": worktree_path,
                "branch_name": branch_name,
                "reused": reused,
            }),
            now,
        )?;
        let updated = get_card_in_tx(&tx, card_id)?;
        tx.commit()?;
        Ok(updated)
    }

    pub fn clear_worktree_info(
        &self,
        card_id: &str,
        removed_path: &str,
        actor: &ActorKind,
        now: i64,
    ) -> Result<Card, KanbanError> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let _ = get_card_in_tx(&tx, card_id)?;
        tx.execute(
            "UPDATE cards SET worktree_path = NULL, updated_at = ?1 WHERE id = ?2",
            params![now, card_id],
        )?;
        insert_event(
            &tx,
            card_id,
            actor,
            "worktree_cleaned",
            &json!({ "worktree_path": removed_path }),
            now,
        )?;
        let updated = get_card_in_tx(&tx, card_id)?;
        tx.commit()?;
        Ok(updated)
    }

    /// Update console (`herdr_session_id`) and/or harness resume (`harness_session_id`) links.
    pub fn set_session_ids(
        &self,
        card_id: &str,
        herdr_session_id: Option<Option<String>>,
        harness_session_id: Option<Option<String>>,
        actor: &ActorKind,
        now: i64,
    ) -> Result<Card, KanbanError> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut card = get_card_in_tx(&tx, card_id)?;

        if let Some(h) = herdr_session_id {
            card.herdr_session_id = h;
        }
        if let Some(hs) = harness_session_id {
            card.harness_session_id = hs;
        }

        tx.execute(
            "UPDATE cards SET
                herdr_session_id = ?1,
                harness_session_id = ?2,
                updated_at = ?3
             WHERE id = ?4",
            params![card.herdr_session_id, card.harness_session_id, now, card_id],
        )?;

        insert_event(
            &tx,
            card_id,
            actor,
            "session_linked",
            &json!({
                "herdr_session_id": card.herdr_session_id,
                "harness_session_id": card.harness_session_id,
            }),
            now,
        )?;

        let updated = get_card_in_tx(&tx, card_id)?;
        tx.commit()?;
        Ok(updated)
    }

    /// Clear `herdr_session_id` after closing/reconciling a card's console session and
    /// record an append-only `session_closed` audit event.
    pub fn clear_herdr_session_id(
        &self,
        card_id: &str,
        closed_session_id: &str,
        reason: &str,
        actor: &ActorKind,
        now: i64,
    ) -> Result<Card, KanbanError> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let _ = get_card_in_tx(&tx, card_id)?;

        tx.execute(
            "UPDATE cards SET
                herdr_session_id = NULL,
                updated_at = ?1
             WHERE id = ?2",
            params![now, card_id],
        )?;

        insert_event(
            &tx,
            card_id,
            actor,
            "session_closed",
            &json!({
                "herdr_session_id": closed_session_id,
                "reason": reason,
            }),
            now,
        )?;

        let updated = get_card_in_tx(&tx, card_id)?;
        tx.commit()?;
        Ok(updated)
    }

    /// Transition `IN_PROGRESS -> IN_REVIEW` with summary and optional diff/PR pointer.
    pub fn submit_review(
        &self,
        card_id: &str,
        actor: &ActorKind,
        summary: &str,
        diff_ref: Option<&str>,
        now: i64,
    ) -> Result<Card, KanbanError> {
        let summary = summary.trim();
        if summary.is_empty() {
            return Err(KanbanError::Validation(
                "review summary cannot be empty".into(),
            ));
        }

        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let card = get_card_in_tx(&tx, card_id)?;

        if card.status != CardStatus::InProgress {
            return Err(KanbanError::InvalidTransition {
                card_id: card.id,
                from: card.status,
                to: CardStatus::InReview,
                reason: "only IN_PROGRESS cards can be submitted for review".into(),
            });
        }

        let (active_secs, idle_secs, blocked_secs, run_active_secs, run_idle_secs) =
            flush_telemetry_totals(&card.telemetry, now);
        let next_order = next_sort_order_in_status(&tx, CardStatus::InReview)?;
        tx.execute(
            "UPDATE cards SET
                status = 'IN_REVIEW',
                lease_owner = NULL,
                lease_expires_at = NULL,
                is_blocked = 0,
                blocked_reason = NULL,
                blocked_kind = NULL,
                blocked_at = NULL,
                active_secs = ?1,
                idle_secs = ?2,
                blocked_secs = ?3,
                run_active_secs = ?4,
                run_idle_secs = ?5,
                telemetry_state = NULL,
                telemetry_updated_at = NULL,
                sort_order = ?6,
                review_stage = 'READY_FOR_HUMAN',
                reviewer_session_id = NULL,
                pending_review_summary = ?7,
                pending_review_diff_ref = ?8,
                updated_at = ?9
             WHERE id = ?10",
            params![
                active_secs as i64,
                idle_secs as i64,
                blocked_secs as i64,
                run_active_secs as i64,
                run_idle_secs as i64,
                next_order,
                summary,
                diff_ref,
                now,
                card_id
            ],
        )?;

        insert_event(
            &tx,
            card_id,
            actor,
            "submitted_for_review",
            &json!({
                "summary": summary,
                "diff_ref": diff_ref,
            }),
            now,
        )?;

        let updated = get_card_in_tx(&tx, card_id)?;
        tx.commit()?;
        Ok(updated)
    }

    /// Queue an `IN_PROGRESS` card for the optional automated pre-human reviewer / QA / breaker stage
    /// after passing verification checks (card stays `IN_PROGRESS` until QA approves or escalates).
    pub fn queue_pre_review(
        &self,
        card_id: &str,
        actor: &ActorKind,
        summary: &str,
        diff_ref: Option<&str>,
        role: &str,
        now: i64,
    ) -> Result<Card, KanbanError> {
        let summary = summary.trim();
        if summary.is_empty() {
            return Err(KanbanError::Validation(
                "review summary cannot be empty".into(),
            ));
        }

        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let card = get_card_in_tx(&tx, card_id)?;

        if card.status != CardStatus::InProgress {
            return Err(KanbanError::InvalidTransition {
                card_id: card.id,
                from: card.status,
                to: CardStatus::InProgress,
                reason: "only IN_PROGRESS cards can enter pre-human automated review".into(),
            });
        }

        tx.execute(
            "UPDATE cards SET
                is_blocked = 0,
                blocked_reason = NULL,
                blocked_kind = NULL,
                blocked_at = NULL,
                review_stage = 'PENDING_AUTO_REVIEW',
                reviewer_session_id = NULL,
                pending_review_summary = ?1,
                pending_review_diff_ref = ?2,
                updated_at = ?3
             WHERE id = ?4",
            params![summary, diff_ref, now, card_id],
        )?;

        insert_event(
            &tx,
            card_id,
            actor,
            "pre_review_queued",
            &json!({
                "summary": summary,
                "diff_ref": diff_ref,
                "role": role,
                "round": card.pre_review_rounds + 1,
            }),
            now,
        )?;

        let updated = get_card_in_tx(&tx, card_id)?;
        tx.commit()?;
        Ok(updated)
    }

    /// Mark an automated pre-human reviewer session as active (`AUTO_REVIEWING`).
    /// Also supports manually triggering automated review on an `IN_REVIEW` card (returning it
    /// to `IN_PROGRESS` + `AUTO_REVIEWING` while preserving its pending summary and primary session).
    #[allow(clippy::too_many_arguments)]
    pub fn start_pre_review(
        &self,
        card_id: &str,
        reviewer_session_id: Option<&str>,
        role: &str,
        harness: &str,
        lease_owner: Option<&str>,
        lease_secs: u64,
        actor: &ActorKind,
        now: i64,
    ) -> Result<Card, KanbanError> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let card = get_card_in_tx(&tx, card_id)?;

        if !matches!(card.status, CardStatus::InProgress | CardStatus::InReview) {
            return Err(KanbanError::InvalidTransition {
                card_id: card.id,
                from: card.status,
                to: CardStatus::InProgress,
                reason: "only IN_PROGRESS or IN_REVIEW cards can start automated pre-review".into(),
            });
        }

        let effective_owner = card
            .lease_owner
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| lease_owner.filter(|s| !s.trim().is_empty()));
        let lease_expires_at = effective_owner.map(|_| now.saturating_add(lease_secs as i64));
        let heartbeat_at = effective_owner.map(|_| now);

        tx.execute(
            "UPDATE cards SET
                status = 'IN_PROGRESS',
                lease_owner = ?1,
                lease_expires_at = ?2,
                heartbeat_at = ?3,
                is_blocked = 0,
                blocked_reason = NULL,
                blocked_kind = NULL,
                blocked_at = NULL,
                review_stage = 'AUTO_REVIEWING',
                reviewer_session_id = ?4,
                updated_at = ?5
             WHERE id = ?6",
            params![
                effective_owner,
                lease_expires_at,
                heartbeat_at,
                reviewer_session_id,
                now,
                card_id
            ],
        )?;

        insert_event(
            &tx,
            card_id,
            actor,
            "pre_review_started",
            &json!({
                "role": role,
                "harness": harness,
                "reviewer_session_id": reviewer_session_id,
                "round": card.pre_review_rounds + 1,
            }),
            now,
        )?;

        let updated = get_card_in_tx(&tx, card_id)?;
        tx.commit()?;
        Ok(updated)
    }

    /// Record an automated pre-human reviewer PASS verdict and escalate the card to `IN_REVIEW`
    /// (`READY_FOR_HUMAN`) so a human reviewer can perform final approval.
    pub fn pass_pre_review(
        &self,
        card_id: &str,
        actor: &ActorKind,
        qa_summary: &str,
        now: i64,
    ) -> Result<Card, KanbanError> {
        let qa_summary = qa_summary.trim();
        if qa_summary.is_empty() {
            return Err(KanbanError::Validation(
                "pre-review verdict summary cannot be empty".into(),
            ));
        }

        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let card = get_card_in_tx(&tx, card_id)?;

        if card.status != CardStatus::InProgress
            || !card.review_stage.is_auto_review_active()
        {
            return Err(KanbanError::InvalidTransition {
                card_id: card.id,
                from: card.status,
                to: CardStatus::InReview,
                reason: "card is not currently awaiting automated pre-human review".into(),
            });
        }

        let primary_summary = card
            .pending_review_summary
            .clone()
            .unwrap_or_else(|| qa_summary.to_string());
        let diff_ref = card.pending_review_diff_ref.clone();

        let next_order = next_sort_order_in_status(&tx, CardStatus::InReview)?;
        tx.execute(
            "UPDATE cards SET
                status = 'IN_REVIEW',
                lease_owner = NULL,
                lease_expires_at = NULL,
                is_blocked = 0,
                blocked_reason = NULL,
                blocked_kind = NULL,
                blocked_at = NULL,
                needs_human_attention = 0,
                review_stage = 'READY_FOR_HUMAN',
                reviewer_session_id = NULL,
                pre_review_summary = ?1,
                sort_order = ?2,
                updated_at = ?3
             WHERE id = ?4",
            params![qa_summary, next_order, now, card_id],
        )?;

        insert_event(
            &tx,
            card_id,
            actor,
            "pre_review_passed",
            &json!({
                "summary": qa_summary,
                "round": card.pre_review_rounds + 1,
            }),
            now,
        )?;

        insert_event(
            &tx,
            card_id,
            actor,
            "submitted_for_review",
            &json!({
                "summary": primary_summary,
                "diff_ref": diff_ref,
                "pre_reviewed_by": actor.as_db_string(),
                "pre_review_summary": qa_summary,
            }),
            now,
        )?;

        let updated = get_card_in_tx(&tx, card_id)?;
        tx.commit()?;
        Ok(updated)
    }

    /// Record an automated pre-human reviewer REJECT verdict with actionable findings.
    /// Increments `pre_review_rounds`. If `pre_review_rounds >= max_rounds`, escalates to
    /// `IN_REVIEW` with `needs_human_attention = true` so a human breaks the deadlock;
    /// otherwise keeps the card `IN_PROGRESS` (`AUTO_REJECTED`) so findings bounce back to
    /// the primary agent.
    /// Returns `(updated_card, escalated_to_human)`.
    pub fn reject_pre_review(
        &self,
        card_id: &str,
        actor: &ActorKind,
        findings: &str,
        max_rounds: u32,
        now: i64,
    ) -> Result<(Card, bool), KanbanError> {
        let findings = findings.trim();
        if findings.is_empty() {
            return Err(KanbanError::Validation(
                "pre-review rejection findings cannot be empty".into(),
            ));
        }

        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let card = get_card_in_tx(&tx, card_id)?;

        if card.status != CardStatus::InProgress
            || !card.review_stage.is_auto_review_active()
        {
            return Err(KanbanError::InvalidTransition {
                card_id: card.id,
                from: card.status,
                to: CardStatus::InProgress,
                reason: "card is not currently awaiting automated pre-human review".into(),
            });
        }

        let new_rounds = card.pre_review_rounds.saturating_add(1);
        let max_r = max_rounds.max(1);
        let escalated = new_rounds >= max_r;

        if escalated {
            let next_order = next_sort_order_in_status(&tx, CardStatus::InReview)?;
            tx.execute(
                "UPDATE cards SET
                    status = 'IN_REVIEW',
                    lease_owner = NULL,
                    lease_expires_at = NULL,
                    is_blocked = 0,
                    blocked_reason = NULL,
                    blocked_kind = NULL,
                    blocked_at = NULL,
                    needs_human_attention = 1,
                    review_stage = 'AUTO_REJECTED',
                    reviewer_session_id = NULL,
                    pre_review_rounds = ?1,
                    pre_review_summary = ?2,
                    sort_order = ?3,
                    updated_at = ?4
                 WHERE id = ?5",
                params![new_rounds as i64, findings, next_order, now, card_id],
            )?;
        } else {
            tx.execute(
                "UPDATE cards SET
                    is_blocked = 0,
                    blocked_reason = NULL,
                    blocked_kind = NULL,
                    blocked_at = NULL,
                    review_stage = 'AUTO_REJECTED',
                    reviewer_session_id = NULL,
                    pre_review_rounds = ?1,
                    pre_review_summary = ?2,
                    updated_at = ?3
                 WHERE id = ?4",
                params![new_rounds as i64, findings, now, card_id],
            )?;
        }

        insert_event(
            &tx,
            card_id,
            actor,
            "pre_review_rejected",
            &json!({
                "findings": findings,
                "round": new_rounds,
                "max_rounds": max_r,
                "escalated_to_human": escalated,
            }),
            now,
        )?;

        if escalated {
            insert_event(
                &tx,
                card_id,
                &ActorKind::system("dispatcher"),
                "pre_review_escalated",
                &json!({
                    "reason": format!("automated pre-review rejected {new_rounds}/{max_r} round(s); escalated to human review"),
                    "findings": findings,
                }),
                now,
            )?;
        }

        let updated = get_card_in_tx(&tx, card_id)?;
        tx.commit()?;
        Ok((updated, escalated))
    }

    /// Escalate an active automated pre-review directly to `IN_REVIEW` (for example, when the
    /// automated reviewer process crashes without emitting a verdict or a human overrides it).
    pub fn escalate_pre_review_to_human(
        &self,
        card_id: &str,
        actor: &ActorKind,
        reason: &str,
        needs_attention: bool,
        now: i64,
    ) -> Result<Card, KanbanError> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let card = get_card_in_tx(&tx, card_id)?;

        if card.status != CardStatus::InProgress {
            return Err(KanbanError::InvalidTransition {
                card_id: card.id,
                from: card.status,
                to: CardStatus::InReview,
                reason: "only IN_PROGRESS cards can be escalated to IN_REVIEW".into(),
            });
        }

        let reason_trimmed = reason.trim();
        let effective_reason = if reason_trimmed.is_empty() {
            "Escalated directly to human review"
        } else {
            reason_trimmed
        };
        let stage_str = if needs_attention {
            "AUTO_REJECTED"
        } else {
            "READY_FOR_HUMAN"
        };

        let next_order = next_sort_order_in_status(&tx, CardStatus::InReview)?;
        tx.execute(
            "UPDATE cards SET
                status = 'IN_REVIEW',
                lease_owner = NULL,
                lease_expires_at = NULL,
                is_blocked = 0,
                blocked_reason = NULL,
                blocked_kind = NULL,
                blocked_at = NULL,
                needs_human_attention = ?1,
                review_stage = ?2,
                reviewer_session_id = NULL,
                pre_review_summary = ?3,
                sort_order = ?4,
                updated_at = ?5
             WHERE id = ?6",
            params![
                bool_to_int(needs_attention),
                stage_str,
                effective_reason,
                next_order,
                now,
                card_id
            ],
        )?;

        let event_type = if needs_attention {
            "pre_review_failed"
        } else {
            "pre_review_escalated"
        };
        insert_event(
            &tx,
            card_id,
            actor,
            event_type,
            &json!({
                "reason": effective_reason,
                "needs_human_attention": needs_attention,
            }),
            now,
        )?;

        let updated = get_card_in_tx(&tx, card_id)?;
        tx.commit()?;
        Ok(updated)
    }

    /// Record an execution failure on an `IN_PROGRESS` card, incrementing `retry_count`
    /// and requeuing to `TODO` (or flagging `needs_human_attention = true` once retries are exhausted).
    pub fn record_failure(
        &self,
        card_id: &str,
        actor: &ActorKind,
        reason: &str,
        now: i64,
    ) -> Result<Card, KanbanError> {
        let reason = reason.trim();
        let reason = if reason.is_empty() {
            "execution failed"
        } else {
            reason
        };

        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let card = get_card_in_tx(&tx, card_id)?;

        if card.status != CardStatus::InProgress {
            return Err(KanbanError::InvalidTransition {
                card_id: card.id,
                from: card.status,
                to: CardStatus::Todo,
                reason: "only IN_PROGRESS cards can record execution failures".into(),
            });
        }

        let new_retry_count = card.retry_count.saturating_add(1);
        let needs_attention = new_retry_count > card.max_retries;
        let (active_secs, idle_secs, blocked_secs, run_active_secs, run_idle_secs) =
            flush_telemetry_totals(&card.telemetry, now);
        let next_order = next_sort_order_in_status(&tx, CardStatus::Todo)?;

        tx.execute(
            "UPDATE cards SET
                status = 'TODO',
                lease_owner = NULL,
                lease_expires_at = NULL,
                retry_count = ?1,
                needs_human_attention = ?2,
                is_blocked = 0,
                blocked_reason = NULL,
                blocked_kind = NULL,
                blocked_at = NULL,
                active_secs = ?3,
                idle_secs = ?4,
                blocked_secs = ?5,
                run_active_secs = ?6,
                run_idle_secs = ?7,
                telemetry_state = NULL,
                telemetry_updated_at = NULL,
                sort_order = ?8,
                review_stage = 'NONE',
                reviewer_session_id = NULL,
                pending_approval_actor = NULL,
                pending_approval_note = NULL,
                pending_approval_at = NULL,
                updated_at = ?9
             WHERE id = ?10",
            params![
                new_retry_count as i64,
                bool_to_int(needs_attention),
                active_secs as i64,
                idle_secs as i64,
                blocked_secs as i64,
                run_active_secs as i64,
                run_idle_secs as i64,
                next_order,
                now,
                card_id
            ],
        )?;

        insert_event(
            &tx,
            card_id,
            actor,
            "execution_failed",
            &json!({
                "reason": reason,
                "retry_count": new_retry_count,
                "max_retries": card.max_retries,
                "needs_human_attention": needs_attention,
            }),
            now,
        )?;

        let updated = get_card_in_tx(&tx, card_id)?;
        tx.commit()?;
        Ok(updated)
    }

    /// Mark an `IN_PROGRESS` card as blocked (e.g., waiting for user input or permission).
    /// Idempotent when already blocked with the same reason and kind so periodic monitors do
    /// not spam `card_events`.
    pub fn set_blocked(
        &self,
        card_id: &str,
        actor: &ActorKind,
        reason: &str,
        kind: Option<&str>,
        now: i64,
    ) -> Result<Card, KanbanError> {
        let trimmed_reason = reason.trim();
        let effective_reason = if trimmed_reason.is_empty() {
            "Agent is blocked waiting for input"
        } else {
            trimmed_reason
        };
        let effective_kind = kind
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase());

        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let card = get_card_in_tx(&tx, card_id)?;

        if card.status != CardStatus::InProgress {
            return Err(KanbanError::InvalidTransition {
                card_id: card.id,
                from: card.status,
                to: CardStatus::InProgress,
                reason: "only IN_PROGRESS cards can be marked blocked".into(),
            });
        }

        if card.is_blocked
            && card.blocked_reason.as_deref() == Some(effective_reason)
            && card.blocked_kind == effective_kind
        {
            return Ok(card);
        }

        let blocked_at = card.blocked_at.unwrap_or(now);
        tx.execute(
            "UPDATE cards SET
                is_blocked = 1,
                blocked_reason = ?1,
                blocked_kind = ?2,
                blocked_at = ?3,
                updated_at = ?4
             WHERE id = ?5",
            params![effective_reason, effective_kind, blocked_at, now, card_id],
        )?;

        insert_event(
            &tx,
            card_id,
            actor,
            "card_blocked",
            &json!({
                "reason": effective_reason,
                "kind": effective_kind,
            }),
            now,
        )?;

        let updated = get_card_in_tx(&tx, card_id)?;
        tx.commit()?;
        Ok(updated)
    }

    /// Clear the blocked flag on a card. Idempotent when the card is not currently blocked.
    pub fn clear_blocked(
        &self,
        card_id: &str,
        actor: &ActorKind,
        note: Option<&str>,
        now: i64,
    ) -> Result<Card, KanbanError> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let card = get_card_in_tx(&tx, card_id)?;

        if !card.is_blocked {
            return Ok(card);
        }

        tx.execute(
            "UPDATE cards SET
                is_blocked = 0,
                blocked_reason = NULL,
                blocked_kind = NULL,
                blocked_at = NULL,
                updated_at = ?1
             WHERE id = ?2",
            params![now, card_id],
        )?;

        insert_event(
            &tx,
            card_id,
            actor,
            "card_unblocked",
            &json!({
                "previous_reason": card.blocked_reason,
                "previous_kind": card.blocked_kind,
                "note": note.map(str::trim).filter(|s| !s.is_empty()),
            }),
            now,
        )?;

        let updated = get_card_in_tx(&tx, card_id)?;
        tx.commit()?;
        Ok(updated)
    }

    /// **Mandatory human-only** transition `IN_REVIEW -> DONE`.
    /// Agents and system actors are strictly rejected in code.
    pub fn approve(
        &self,
        card_id: &str,
        actor: &ActorKind,
        note: Option<&str>,
        now: i64,
    ) -> Result<Card, KanbanError> {
        if !actor.is_human() {
            return Err(KanbanError::HumanApprovalRequired {
                actor: actor.as_db_string(),
                action: "approve (IN_REVIEW -> DONE)".to_string(),
            });
        }

        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let card = get_card_in_tx(&tx, card_id)?;

        if card.status != CardStatus::InReview {
            return Err(KanbanError::InvalidTransition {
                card_id: card.id,
                from: card.status,
                to: CardStatus::Done,
                reason: "only IN_REVIEW cards can be approved to DONE".into(),
            });
        }

        let next_order = next_sort_order_in_status(&tx, CardStatus::Done)?;
        tx.execute(
            "UPDATE cards SET
                status = 'DONE',
                lease_owner = NULL,
                lease_expires_at = NULL,
                needs_human_attention = 0,
                is_blocked = 0,
                blocked_reason = NULL,
                blocked_kind = NULL,
                blocked_at = NULL,
                sort_order = ?1,
                reviewer_session_id = NULL,
                pending_approval_actor = NULL,
                pending_approval_note = NULL,
                pending_approval_at = NULL,
                updated_at = ?2
             WHERE id = ?3",
            params![next_order, now, card_id],
        )?;

        insert_event(
            &tx,
            card_id,
            actor,
            "approved",
            &json!({ "note": note }),
            now,
        )?;

        let updated = get_card_in_tx(&tx, card_id)?;
        tx.commit()?;
        Ok(updated)
    }

    /// **Mandatory human-only** transition `IN_REVIEW -> IN_PROGRESS`, appending a required
    /// review note to `card_events` and optionally assigning a new lease owner.
    pub fn reject(
        &self,
        card_id: &str,
        actor: &ActorKind,
        review_note: &str,
        new_owner: Option<&str>,
        lease_secs: u64,
        now: i64,
    ) -> Result<Card, KanbanError> {
        if !actor.is_human() {
            return Err(KanbanError::HumanApprovalRequired {
                actor: actor.as_db_string(),
                action: "reject (IN_REVIEW -> IN_PROGRESS)".to_string(),
            });
        }

        let note = review_note.trim();
        if note.is_empty() {
            return Err(KanbanError::Validation(
                "review note is required when rejecting a card".into(),
            ));
        }

        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let card = get_card_in_tx(&tx, card_id)?;

        if card.status != CardStatus::InReview {
            return Err(KanbanError::InvalidTransition {
                card_id: card.id,
                from: card.status,
                to: CardStatus::InProgress,
                reason: "only IN_REVIEW cards can be rejected".into(),
            });
        }

        let owner_opt = new_owner.map(str::trim).filter(|s| !s.is_empty());
        let lease_expires_at = owner_opt.map(|_| now.saturating_add(lease_secs as i64));
        let heartbeat_at = owner_opt.map(|_| now);
        let next_order = next_sort_order_in_status(&tx, CardStatus::InProgress)?;

        tx.execute(
            "UPDATE cards SET
                status = 'IN_PROGRESS',
                needs_human_attention = 0,
                is_blocked = 0,
                blocked_reason = NULL,
                blocked_kind = NULL,
                blocked_at = NULL,
                review_stage = 'NONE',
                reviewer_session_id = NULL,
                pre_review_rounds = 0,
                pending_approval_actor = NULL,
                pending_approval_note = NULL,
                pending_approval_at = NULL,
                conflict_resolution_rounds = 0,
                lease_owner = ?1,
                lease_expires_at = ?2,
                heartbeat_at = ?3,
                run_active_secs = 0,
                run_idle_secs = 0,
                telemetry_state = NULL,
                telemetry_updated_at = ?5,
                guardrail_kind = NULL,
                guardrail_reason = NULL,
                sort_order = ?4,
                updated_at = ?5
             WHERE id = ?6",
            params![owner_opt, lease_expires_at, heartbeat_at, next_order, now, card_id],
        )?;

        insert_event(
            &tx,
            card_id,
            actor,
            "rejected",
            &json!({
                "note": note,
                "owner": owner_opt,
                "lease_expires_at": lease_expires_at,
            }),
            now,
        )?;

        let updated = get_card_in_tx(&tx, card_id)?;
        tx.commit()?;
        Ok(updated)
    }

    /// **Mandatory human-only** transition `IN_REVIEW -> IN_PROGRESS` to ask the card's agent
    /// to merge `base_branch` into the card's branch and resolve git merge conflicts.
    ///
    /// When `auto_merge` is `true` (triggered automatically by `approve` hitting a conflict),
    /// persists `pending_approval_actor`, `pending_approval_note`, and `pending_approval_at`
    /// so once the agent resolves conflicts and passes verification, the human approval
    /// completes the merge to `DONE` automatically.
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
        lease_secs: u64,
        now: i64,
    ) -> Result<Card, KanbanError> {
        if !actor.is_human() {
            return Err(KanbanError::HumanApprovalRequired {
                actor: actor.as_db_string(),
                action: "resolve_conflicts (IN_REVIEW -> IN_PROGRESS)".to_string(),
            });
        }

        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let card = get_card_in_tx(&tx, card_id)?;

        if card.status != CardStatus::InReview {
            return Err(KanbanError::InvalidTransition {
                card_id: card.id,
                from: card.status,
                to: CardStatus::InProgress,
                reason: "only IN_REVIEW cards can be sent to resolve merge conflicts".into(),
            });
        }

        let owner_opt = new_owner.map(str::trim).filter(|s| !s.is_empty());
        let lease_expires_at = owner_opt.map(|_| now.saturating_add(lease_secs as i64));
        let heartbeat_at = owner_opt.map(|_| now);
        let next_order = next_sort_order_in_status(&tx, CardStatus::InProgress)?;
        let new_round = card.conflict_resolution_rounds.saturating_add(1);

        let (pending_actor, pending_note, pending_at) = if auto_merge {
            (
                Some(actor.as_db_string()),
                approval_note
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                Some(now),
            )
        } else {
            (None, None, None)
        };

        tx.execute(
            "UPDATE cards SET
                status = 'IN_PROGRESS',
                needs_human_attention = 0,
                is_blocked = 0,
                blocked_reason = NULL,
                blocked_kind = NULL,
                blocked_at = NULL,
                review_stage = 'RESOLVING_CONFLICTS',
                reviewer_session_id = NULL,
                lease_owner = ?1,
                lease_expires_at = ?2,
                heartbeat_at = ?3,
                run_active_secs = 0,
                run_idle_secs = 0,
                telemetry_state = NULL,
                telemetry_updated_at = ?5,
                guardrail_kind = NULL,
                guardrail_reason = NULL,
                pending_approval_actor = ?6,
                pending_approval_note = ?7,
                pending_approval_at = ?8,
                conflict_resolution_rounds = ?9,
                sort_order = ?4,
                updated_at = ?5
             WHERE id = ?10",
            params![
                owner_opt,
                lease_expires_at,
                heartbeat_at,
                next_order,
                now,
                pending_actor,
                pending_note,
                pending_at,
                new_round as i64,
                card_id
            ],
        )?;

        insert_event(
            &tx,
            card_id,
            actor,
            "conflict_resolution_requested",
            &json!({
                "auto_merge": auto_merge,
                "approval_note": pending_note,
                "files": conflicting_files,
                "detail": conflict_detail,
                "round": new_round,
                "owner": owner_opt,
                "lease_expires_at": lease_expires_at,
            }),
            now,
        )?;

        let updated = get_card_in_tx(&tx, card_id)?;
        tx.commit()?;
        Ok(updated)
    }

    /// **Mandatory human-only** cancellation of a queued auto-merge (`pending_approval_*`).
    /// The card continues in its current status (e.g. `IN_PROGRESS` resolving conflicts) and will
    /// return to `IN_REVIEW` for human re-approval once submitted instead of auto-merging.
    pub fn cancel_pending_approval(
        &self,
        card_id: &str,
        actor: &ActorKind,
        note: Option<&str>,
        now: i64,
    ) -> Result<Card, KanbanError> {
        if !actor.is_human() {
            return Err(KanbanError::HumanApprovalRequired {
                actor: actor.as_db_string(),
                action: "cancel_pending_approval".to_string(),
            });
        }

        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let card = get_card_in_tx(&tx, card_id)?;
        if !card.has_pending_approval() {
            return Ok(card);
        }

        tx.execute(
            "UPDATE cards SET
                pending_approval_actor = NULL,
                pending_approval_note = NULL,
                pending_approval_at = NULL,
                updated_at = ?1
             WHERE id = ?2",
            params![now, card_id],
        )?;

        insert_event(
            &tx,
            card_id,
            actor,
            "pending_approval_cancelled",
            &json!({
                "previous_approval_actor": card.pending_approval_actor,
                "note": note.map(str::trim).filter(|s| !s.is_empty()),
            }),
            now,
        )?;

        let updated = get_card_in_tx(&tx, card_id)?;
        tx.commit()?;
        Ok(updated)
    }

    /// Clear `pending_approval_*` and flag `needs_human_attention = true` when automatic merge
    /// completion after conflict resolution cannot proceed (e.g. dirty main repo or conflict cap).
    pub fn clear_pending_approval_and_flag_attention(
        &self,
        card_id: &str,
        actor: &ActorKind,
        reason: &str,
        now: i64,
    ) -> Result<Card, KanbanError> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let card = get_card_in_tx(&tx, card_id)?;

        tx.execute(
            "UPDATE cards SET
                pending_approval_actor = NULL,
                pending_approval_note = NULL,
                pending_approval_at = NULL,
                needs_human_attention = 1,
                updated_at = ?1
             WHERE id = ?2",
            params![now, card_id],
        )?;

        insert_event(
            &tx,
            card_id,
            actor,
            "auto_merge_failed",
            &json!({
                "previous_approval_actor": card.pending_approval_actor,
                "reason": reason,
                "conflict_resolution_rounds": card.conflict_resolution_rounds,
            }),
            now,
        )?;

        let updated = get_card_in_tx(&tx, card_id)?;
        tx.commit()?;
        Ok(updated)
    }

    /// Clear `needs_human_attention`, reset `retry_count` to 0, clear stale lease, and return
    /// a non-`DONE` card to `TODO`. Requires a human actor.
    pub fn clear_attention_and_requeue(
        &self,
        card_id: &str,
        actor: &ActorKind,
        note: Option<&str>,
        now: i64,
    ) -> Result<Card, KanbanError> {
        if !actor.is_human() {
            return Err(KanbanError::HumanApprovalRequired {
                actor: actor.as_db_string(),
                action: "clear_attention_and_requeue".to_string(),
            });
        }

        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let card = get_card_in_tx(&tx, card_id)?;

        if card.status == CardStatus::Done {
            return Err(KanbanError::InvalidTransition {
                card_id: card.id,
                from: CardStatus::Done,
                to: CardStatus::Todo,
                reason: "DONE cards cannot be requeued".into(),
            });
        }

        let next_order = if card.status == CardStatus::Todo {
            card.sort_order
        } else {
            next_sort_order_in_status(&tx, CardStatus::Todo)?
        };
        tx.execute(
            "UPDATE cards SET
                status = 'TODO',
                needs_human_attention = 0,
                is_blocked = 0,
                blocked_reason = NULL,
                blocked_kind = NULL,
                blocked_at = NULL,
                review_stage = 'NONE',
                reviewer_session_id = NULL,
                pre_review_rounds = 0,
                pending_approval_actor = NULL,
                pending_approval_note = NULL,
                pending_approval_at = NULL,
                conflict_resolution_rounds = 0,
                retry_count = 0,
                lease_owner = NULL,
                lease_expires_at = NULL,
                run_active_secs = 0,
                run_idle_secs = 0,
                telemetry_state = NULL,
                telemetry_updated_at = NULL,
                guardrail_kind = NULL,
                guardrail_reason = NULL,
                sort_order = ?1,
                updated_at = ?2
             WHERE id = ?3",
            params![next_order, now, card_id],
        )?;

        insert_event(
            &tx,
            card_id,
            actor,
            "attention_cleared_requeued",
            &json!({ "note": note }),
            now,
        )?;

        let updated = get_card_in_tx(&tx, card_id)?;
        tx.commit()?;
        Ok(updated)
    }

    /// Sweep all `IN_PROGRESS` cards whose lease has expired (`lease_expires_at <= now`):
    /// increments `retry_count`, logs `lease_expired`, requeues to `TODO` when
    /// `retry_count <= max_retries`, otherwise sets `needs_human_attention = true` without looping.
    pub fn sweep_expired_leases(&self, now: i64) -> Result<Vec<SweepOutcome>, KanbanError> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let expired: Vec<Card> = {
            let mut stmt = tx.prepare(&format!(
                "{SELECT_CARD_COLS} FROM cards
                 WHERE status = 'IN_PROGRESS'
                   AND lease_expires_at IS NOT NULL
                   AND lease_expires_at <= ?1
                 ORDER BY lease_expires_at ASC, id ASC"
            ))?;
            let rows = stmt.query_map(params![now], row_to_card)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            out
        };

        let mut outcomes = Vec::with_capacity(expired.len());
        let sweeper = ActorKind::system("lease-sweeper");

        for card in expired {
            let new_retry_count = card.retry_count.saturating_add(1);
            let needs_attention = new_retry_count > card.max_retries;
            let action = if needs_attention {
                "needs_human_attention"
            } else {
                "requeued_todo"
            };

            let (active_secs, idle_secs, blocked_secs, run_active_secs, run_idle_secs) =
                flush_telemetry_totals(&card.telemetry, now);
            let next_order = next_sort_order_in_status(&tx, CardStatus::Todo)?;
            tx.execute(
                "UPDATE cards SET
                    status = 'TODO',
                    lease_owner = NULL,
                    lease_expires_at = NULL,
                    retry_count = ?1,
                    needs_human_attention = ?2,
                    is_blocked = 0,
                    blocked_reason = NULL,
                    blocked_kind = NULL,
                    blocked_at = NULL,
                    active_secs = ?3,
                    idle_secs = ?4,
                    blocked_secs = ?5,
                    run_active_secs = ?6,
                    run_idle_secs = ?7,
                    telemetry_state = NULL,
                    telemetry_updated_at = NULL,
                    review_stage = 'NONE',
                    reviewer_session_id = NULL,
                    pending_approval_actor = NULL,
                    pending_approval_note = NULL,
                    pending_approval_at = NULL,
                    sort_order = ?8,
                    updated_at = ?9
                 WHERE id = ?10",
                params![
                    new_retry_count as i64,
                    bool_to_int(needs_attention),
                    active_secs as i64,
                    idle_secs as i64,
                    blocked_secs as i64,
                    run_active_secs as i64,
                    run_idle_secs as i64,
                    next_order,
                    now,
                    card.id
                ],
            )?;

            insert_event(
                &tx,
                &card.id,
                &sweeper,
                "lease_expired",
                &json!({
                    "previous_owner": card.lease_owner,
                    "expired_at": card.lease_expires_at,
                    "retry_count": new_retry_count,
                    "max_retries": card.max_retries,
                    "needs_human_attention": needs_attention,
                    "action": action,
                }),
                now,
            )?;

            outcomes.push(SweepOutcome {
                card_id: card.id,
                previous_owner: card.lease_owner,
                previous_herdr_session_id: card.herdr_session_id,
                retry_count: new_retry_count,
                max_retries: card.max_retries,
                needs_human_attention: needs_attention,
            });
        }

        tx.commit()?;
        Ok(outcomes)
    }

    /// Compute aggregate column counts and active WIP weight.
    pub fn summary(&self) -> Result<KanbanSummary, KanbanError> {
        let cards = self.list_cards(None)?;
        let mut s = KanbanSummary {
            total: cards.len(),
            ..KanbanSummary::default()
        };
        for c in cards {
            match c.status {
                CardStatus::Todo => s.todo += 1,
                CardStatus::InProgress => {
                    s.in_progress += 1;
                    s.active_wip_weight = s.active_wip_weight.saturating_add(c.resource_profile.weight);
                }
                CardStatus::InReview => s.in_review += 1,
                CardStatus::Done => s.done += 1,
            }
            if c.is_blocked {
                s.blocked += 1;
            }
            if c.needs_human_attention {
                s.needs_attention += 1;
            }
        }
        Ok(s)
    }

    /// Read a persisted board-level setting by key.
    pub fn get_setting(&self, key: &str) -> Result<Option<String>, KanbanError> {
        let conn = self.lock_conn()?;
        let val = conn
            .query_row(
                "SELECT value FROM board_settings WHERE key = ?1",
                params![key],
                |r| r.get::<_, String>(0),
            )
            .optional()?;
        Ok(val)
    }

    /// Persist a board-level setting key/value pair.
    pub fn set_setting(&self, key: &str, value: &str, now: i64) -> Result<(), KanbanError> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO board_settings (key, value, updated_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET
                value = excluded.value,
                updated_at = excluded.updated_at",
            params![key, value, now],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Whether automatic dispatching of eligible TODO cards is enabled for this board (defaults to `false`).
    pub fn get_auto_dispatch(&self) -> Result<bool, KanbanError> {
        Ok(matches!(
            self.get_setting(SETTING_AUTO_DISPATCH)?
                .as_deref()
                .map(str::trim),
            Some("true" | "1" | "yes" | "on")
        ))
    }

    /// Persist whether automatic dispatching of eligible TODO cards is enabled for this board.
    pub fn set_auto_dispatch(&self, enabled: bool, now: i64) -> Result<bool, KanbanError> {
        self.set_setting(SETTING_AUTO_DISPATCH, if enabled { "true" } else { "false" }, now)?;
        Ok(enabled)
    }

    /// Read the persisted board-level WIP limit override, if configured (`>= 1`).
    /// Note: this only configures the user WIP ceiling and never bypasses CPU/RAM/VRAM resource gates.
    pub fn get_max_wip(&self) -> Result<Option<usize>, KanbanError> {
        Ok(self
            .get_setting(SETTING_MAX_WIP)?
            .as_deref()
            .map(str::trim)
            .and_then(|s| s.parse::<usize>().ok())
            .filter(|&v| v >= 1))
    }

    /// Accumulate elapsed active/idle/blocked duration on an `IN_PROGRESS` card atomically.
    /// Uses `telemetry_updated_at` inside a `BEGIN IMMEDIATE` transaction so concurrent monitors
    /// never double-count elapsed time, and persists state across restarts.
    pub fn tick_card_telemetry(
        &self,
        card_id: &str,
        observed: TelemetryState,
        now: i64,
    ) -> Result<Card, KanbanError> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let card = get_card_in_tx(&tx, card_id)?;

        if card.status != CardStatus::InProgress {
            return Ok(card);
        }

        let (active_secs, idle_secs, blocked_secs, run_active_secs, run_idle_secs) =
            advance_telemetry_totals(&card.telemetry, observed, now);

        tx.execute(
            "UPDATE cards SET
                active_secs = ?1,
                idle_secs = ?2,
                blocked_secs = ?3,
                run_active_secs = ?4,
                run_idle_secs = ?5,
                telemetry_state = ?6,
                telemetry_updated_at = ?7
             WHERE id = ?8",
            params![
                active_secs as i64,
                idle_secs as i64,
                blocked_secs as i64,
                run_active_secs as i64,
                run_idle_secs as i64,
                observed.as_str(),
                now,
                card_id
            ],
        )?;

        let updated = get_card_in_tx(&tx, card_id)?;
        tx.commit()?;
        Ok(updated)
    }

    /// Record optional incremental token and/or USD cost usage on a card (future-ready hook).
    pub fn record_usage(
        &self,
        card_id: &str,
        actor: &ActorKind,
        input_tokens_delta: Option<u64>,
        output_tokens_delta: Option<u64>,
        cost_usd_delta: Option<f64>,
        now: i64,
    ) -> Result<Card, KanbanError> {
        let cost_delta = sanitize_opt_nonneg(cost_usd_delta, "cost_usd")?;
        if input_tokens_delta.is_none()
            && output_tokens_delta.is_none()
            && cost_delta.is_none()
        {
            return Err(KanbanError::Validation(
                "at least one of input_tokens, output_tokens, or cost_usd must be provided".into(),
            ));
        }

        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let card = get_card_in_tx(&tx, card_id)?;

        let new_input = match (card.telemetry.input_tokens, input_tokens_delta) {
            (Some(cur), Some(d)) => Some(cur.saturating_add(d)),
            (None, Some(d)) => Some(d),
            (cur, None) => cur,
        };
        let new_output = match (card.telemetry.output_tokens, output_tokens_delta) {
            (Some(cur), Some(d)) => Some(cur.saturating_add(d)),
            (None, Some(d)) => Some(d),
            (cur, None) => cur,
        };
        let new_cost = match (card.telemetry.cost_usd, cost_delta) {
            (Some(cur), Some(d)) => Some(cur + d),
            (None, Some(d)) => Some(d),
            (cur, None) => cur,
        };

        tx.execute(
            "UPDATE cards SET
                input_tokens = ?1,
                output_tokens = ?2,
                cost_usd = ?3,
                updated_at = ?4
             WHERE id = ?5",
            params![
                new_input.map(|v| v as i64),
                new_output.map(|v| v as i64),
                new_cost,
                now,
                card_id
            ],
        )?;

        insert_event(
            &tx,
            card_id,
            actor,
            "usage_recorded",
            &json!({
                "input_tokens_delta": input_tokens_delta,
                "output_tokens_delta": output_tokens_delta,
                "cost_usd_delta": cost_delta,
                "input_tokens_total": new_input,
                "output_tokens_total": new_output,
                "cost_usd_total": new_cost,
            }),
            now,
        )?;

        let updated = get_card_in_tx(&tx, card_id)?;
        tx.commit()?;
        Ok(updated)
    }

    /// Idempotently synchronize cumulative token/cost telemetry observed from an external
    /// harness source (`agy` transcript, `claude` session JSONL, or `codex` rollout/output).
    ///
    /// Tracks per-`(card_id, source_key)` high-water marks in `card_usage_sources` so repeated
    /// reconciliation passes or process restarts never double-count usage, while multiple
    /// sessions/retries on the same card accumulate cleanly onto `cards.{input_tokens,output_tokens,cost_usd}`
    /// without clobbering manual `record_usage` adjustments.
    ///
    /// Returns `(card, changed)` where `changed` is `true` when new usage or a session link was persisted.
    pub fn sync_usage_source(
        &self,
        card_id: &str,
        snapshot: &UsageSnapshot,
        link_harness_session_id: bool,
        actor: &ActorKind,
        now: i64,
    ) -> Result<(Card, bool), KanbanError> {
        let source_key = snapshot.source_key.trim();
        if source_key.is_empty() {
            return Err(KanbanError::Validation(
                "usage source_key cannot be empty".into(),
            ));
        }
        let observed_cost = if snapshot.cost_usd.is_finite() && snapshot.cost_usd >= 0.0 {
            snapshot.cost_usd
        } else {
            0.0
        };
        if !snapshot.has_usage() && observed_cost <= 0.0 {
            let card = self.get_card(card_id)?;
            return Ok((card, false));
        }

        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let card = get_card_in_tx(&tx, card_id)?;

        let existing: Option<(i64, i64, i64, i64, f64)> = tx
            .query_row(
                "SELECT input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, cost_usd
                 FROM card_usage_sources
                 WHERE card_id = ?1 AND source_key = ?2",
                params![card_id, source_key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;

        let (prev_in, prev_out, prev_cr, prev_cw, prev_cost) = existing
            .map(|(i, o, cr, cw, c)| {
                (
                    i.max(0) as u64,
                    o.max(0) as u64,
                    cr.max(0) as u64,
                    cw.max(0) as u64,
                    if c.is_finite() && c >= 0.0 { c } else { 0.0 },
                )
            })
            .unwrap_or((0, 0, 0, 0, 0.0));

        let next_in = snapshot.input_tokens.max(prev_in);
        let next_out = snapshot.output_tokens.max(prev_out);
        let next_cr = snapshot.cache_read_tokens.max(prev_cr);
        let next_cw = snapshot.cache_write_tokens.max(prev_cw);
        let next_cost = observed_cost.max(prev_cost);

        let delta_in = next_in.saturating_sub(prev_in);
        let delta_out = next_out.saturating_sub(prev_out);
        let delta_cost = (next_cost - prev_cost).max(0.0);

        let newly_linked_session = if link_harness_session_id
            && card.harness_session_id.is_none()
            && let Some(hsid) = snapshot
                .harness_session_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            Some(hsid.to_string())
        } else {
            None
        };

        let is_new_source = existing.is_none();
        let usage_advanced = delta_in > 0 || delta_out > 0 || delta_cost > 1e-9;

        if !is_new_source && !usage_advanced && newly_linked_session.is_none() {
            return Ok((card, false));
        }

        tx.execute(
            "INSERT INTO card_usage_sources (
                card_id, source_key, harness, model,
                input_tokens, output_tokens, cache_read_tokens, cache_write_tokens,
                cost_usd, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(card_id, source_key) DO UPDATE SET
                harness = excluded.harness,
                model = COALESCE(excluded.model, card_usage_sources.model),
                input_tokens = excluded.input_tokens,
                output_tokens = excluded.output_tokens,
                cache_read_tokens = excluded.cache_read_tokens,
                cache_write_tokens = excluded.cache_write_tokens,
                cost_usd = excluded.cost_usd,
                updated_at = excluded.updated_at",
            params![
                card_id,
                source_key,
                snapshot.harness,
                snapshot.model,
                next_in as i64,
                next_out as i64,
                next_cr as i64,
                next_cw as i64,
                next_cost,
                now,
            ],
        )?;

        let new_input = if usage_advanced || card.telemetry.input_tokens.is_some() || next_in > 0 {
            Some(card.telemetry.input_tokens.unwrap_or(0).saturating_add(delta_in))
        } else {
            card.telemetry.input_tokens
        };
        let new_output =
            if usage_advanced || card.telemetry.output_tokens.is_some() || next_out > 0 {
                Some(card.telemetry.output_tokens.unwrap_or(0).saturating_add(delta_out))
            } else {
                card.telemetry.output_tokens
            };
        let new_cost = if delta_cost > 0.0 || (is_new_source && next_cost > 0.0) {
            Some(card.telemetry.cost_usd.unwrap_or(0.0) + delta_cost)
        } else {
            card.telemetry.cost_usd
        };
        let eff_hsid = newly_linked_session
            .as_deref()
            .or(card.harness_session_id.as_deref());

        tx.execute(
            "UPDATE cards SET
                input_tokens = ?1,
                output_tokens = ?2,
                cost_usd = ?3,
                harness_session_id = ?4,
                updated_at = ?5
             WHERE id = ?6",
            params![
                new_input.map(|v| v as i64),
                new_output.map(|v| v as i64),
                new_cost,
                eff_hsid,
                now,
                card_id,
            ],
        )?;

        if is_new_source {
            insert_event(
                &tx,
                card_id,
                actor,
                "usage_source_linked",
                &json!({
                    "source_key": source_key,
                    "harness": snapshot.harness,
                    "model": snapshot.model,
                    "harness_session_id": newly_linked_session,
                    "input_tokens": next_in,
                    "output_tokens": next_out,
                    "cache_read_tokens": next_cr,
                    "cache_write_tokens": next_cw,
                    "cost_usd": next_cost,
                }),
                now,
            )?;
        }

        let updated = get_card_in_tx(&tx, card_id)?;
        tx.commit()?;
        Ok((updated, true))
    }

    /// Trip a hard guardrail on an `IN_PROGRESS` card: pauses it back to `TODO` with
    /// `needs_human_attention = true`, **without incrementing `retry_count`** (zero auto-retry),
    /// clears the lease, records the guardrail kind/reason, and appends a typed `guardrail_tripped`
    /// audit event.
    pub fn trip_guardrail(
        &self,
        card_id: &str,
        actor: &ActorKind,
        trip: &GuardrailTrip,
        now: i64,
    ) -> Result<Card, KanbanError> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let card = get_card_in_tx(&tx, card_id)?;

        if card.status != CardStatus::InProgress {
            return Err(KanbanError::InvalidTransition {
                card_id: card.id,
                from: card.status,
                to: CardStatus::Todo,
                reason: "only IN_PROGRESS cards can trip guardrails".into(),
            });
        }

        let next_order = next_sort_order_in_status(&tx, CardStatus::Todo)?;
        tx.execute(
            "UPDATE cards SET
                status = 'TODO',
                lease_owner = NULL,
                lease_expires_at = NULL,
                needs_human_attention = 1,
                is_blocked = 0,
                blocked_reason = NULL,
                blocked_kind = NULL,
                blocked_at = NULL,
                telemetry_state = NULL,
                telemetry_updated_at = NULL,
                guardrail_kind = ?1,
                guardrail_reason = ?2,
                sort_order = ?3,
                review_stage = 'NONE',
                reviewer_session_id = NULL,
                pending_approval_actor = NULL,
                pending_approval_note = NULL,
                pending_approval_at = NULL,
                updated_at = ?4
             WHERE id = ?5",
            params![trip.kind.as_str(), trip.reason, next_order, now, card_id],
        )?;

        insert_event(
            &tx,
            card_id,
            actor,
            "guardrail_tripped",
            &json!({
                "guardrail": trip.kind.as_str(),
                "limit": trip.limit,
                "observed": trip.observed,
                "reason": trip.reason,
                "active_secs": card.telemetry.active_secs,
                "idle_secs": card.telemetry.idle_secs,
                "blocked_secs": card.telemetry.blocked_secs,
                "run_active_secs": card.telemetry.run_active_secs,
                "run_idle_secs": card.telemetry.run_idle_secs,
                "input_tokens": card.telemetry.input_tokens,
                "output_tokens": card.telemetry.output_tokens,
                "cost_usd": card.telemetry.cost_usd,
                "needs_human_attention": true,
                "auto_retry": false,
            }),
            now,
        )?;

        let updated = get_card_in_tx(&tx, card_id)?;
        tx.commit()?;
        Ok(updated)
    }

    /// Read the board-wide guardrail policy, overlaying persisted `board_settings` on `defaults`.
    pub fn get_guardrails(&self, defaults: &GuardrailPolicy) -> Result<GuardrailPolicy, KanbanError> {
        let max_runtime_secs = match self.get_setting(SETTING_MAX_RUNTIME_SECS)? {
            Some(raw) => parse_opt_u64_setting(&raw),
            None => defaults.max_runtime_secs.filter(|&v| v > 0),
        };
        let max_idle_secs = match self.get_setting(SETTING_MAX_IDLE_SECS)? {
            Some(raw) => parse_opt_u64_setting(&raw),
            None => defaults.max_idle_secs.filter(|&v| v > 0),
        };
        let max_tokens = match self.get_setting(SETTING_MAX_TOKENS)? {
            Some(raw) => parse_opt_u64_setting(&raw),
            None => defaults.max_tokens.filter(|&v| v > 0),
        };
        let max_cost_usd = match self.get_setting(SETTING_MAX_COST_USD)? {
            Some(raw) => parse_opt_f64_setting(&raw),
            None => defaults.max_cost_usd.filter(|v| v.is_finite() && *v > 0.0),
        };
        Ok(GuardrailPolicy {
            max_runtime_secs,
            max_idle_secs,
            max_tokens,
            max_cost_usd,
        })
    }

    /// Persist the board-wide guardrail policy to `board_settings`.
    pub fn set_guardrails(
        &self,
        policy: &GuardrailPolicy,
        now: i64,
    ) -> Result<GuardrailPolicy, KanbanError> {
        let normalized = GuardrailPolicy {
            max_runtime_secs: policy.max_runtime_secs.filter(|&v| v > 0),
            max_idle_secs: policy.max_idle_secs.filter(|&v| v > 0),
            max_tokens: policy.max_tokens.filter(|&v| v > 0),
            max_cost_usd: sanitize_opt_nonneg(policy.max_cost_usd, "max_cost_usd")?
                .filter(|&v| v > 0.0),
        };
        self.set_setting(
            SETTING_MAX_RUNTIME_SECS,
            &format_opt_u64_setting(normalized.max_runtime_secs),
            now,
        )?;
        self.set_setting(
            SETTING_MAX_IDLE_SECS,
            &format_opt_u64_setting(normalized.max_idle_secs),
            now,
        )?;
        self.set_setting(
            SETTING_MAX_TOKENS,
            &format_opt_u64_setting(normalized.max_tokens),
            now,
        )?;
        self.set_setting(
            SETTING_MAX_COST_USD,
            &format_opt_f64_setting(normalized.max_cost_usd),
            now,
        )?;
        Ok(normalized)
    }

    /// Persist the board-level WIP limit (`>= 1`).
    /// Note: this only configures the user WIP ceiling and never bypasses CPU/RAM/VRAM resource gates.
    pub fn set_max_wip(&self, max_wip: usize, now: i64) -> Result<usize, KanbanError> {
        if max_wip < 1 {
            return Err(KanbanError::Validation(
                "WIP limit must be at least 1".into(),
            ));
        }
        self.set_setting(SETTING_MAX_WIP, &max_wip.to_string(), now)?;
        Ok(max_wip)
    }

    /// Read the persisted board-level verification & pre-review gate configuration, if set.
    pub fn get_verification_config(&self) -> Result<Option<VerificationConfig>, KanbanError> {
        let Some(raw) = self.get_setting(SETTING_VERIFICATION_CONFIG)? else {
            return Ok(None);
        };
        let cfg = serde_json::from_str::<VerificationConfig>(&raw).map_err(|e| {
            KanbanError::Other(format!("corrupt verification_config setting in SQLite: {e}"))
        })?;
        Ok(Some(cfg))
    }

    /// Persist the board-level verification & pre-review gate configuration.
    pub fn set_verification_config(
        &self,
        cfg: &VerificationConfig,
        now: i64,
    ) -> Result<VerificationConfig, KanbanError> {
        let mut normalized = cfg.clone();
        normalized.pre_review.max_rounds = normalized.pre_review.max_rounds.max(1);
        if normalized.pre_review.role.trim().is_empty() {
            normalized.pre_review.role = crate::verify::DEFAULT_PRE_REVIEW_ROLE.to_string();
        }
        for c in &mut normalized.commands {
            c.timeout_secs = c.timeout_secs.max(1);
        }
        let encoded = serde_json::to_string(&normalized)
            .map_err(|e| KanbanError::Other(format!("failed serializing verification config: {e}")))?;
        self.set_setting(SETTING_VERIFICATION_CONFIG, &encoded, now)?;
        Ok(normalized)
    }

    fn lock_conn(&self) -> Result<std::sync::MutexGuard<'_, Connection>, KanbanError> {
        self.conn
            .lock()
            .map_err(|_| KanbanError::Other("kanban store mutex poisoned".into()))
    }
}

const SELECT_CARD_COLS: &str = "SELECT
    id, host_id, title, spec, repo_path, base_branch, status, harness,
    use_worktree, worktree_path, branch_name, weight, est_ram_gb, est_vram_gb,
    herdr_session_id, harness_session_id, lease_owner, lease_expires_at,
    heartbeat_at, retry_count, max_retries, needs_human_attention,
    is_blocked, blocked_reason, blocked_kind, blocked_at,
    sort_order,
    review_stage, reviewer_session_id, pre_review_rounds, pre_review_summary,
    pending_review_summary, pending_review_diff_ref, verification_commands_json,
    created_at, updated_at,
    max_runtime_secs, max_idle_secs, max_tokens, max_cost_usd,
    active_secs, idle_secs, blocked_secs, run_active_secs, run_idle_secs,
    telemetry_state, telemetry_updated_at, input_tokens, output_tokens, cost_usd,
    guardrail_kind, guardrail_reason,
    pending_approval_actor, pending_approval_note, pending_approval_at, conflict_resolution_rounds";

fn next_sort_order_in_status(
    tx: &rusqlite::Transaction<'_>,
    status: CardStatus,
) -> Result<i64, KanbanError> {
    let max_order: Option<i64> = tx.query_row(
        "SELECT MAX(sort_order) FROM cards WHERE status = ?1",
        params![status.as_str()],
        |r| r.get(0),
    )?;
    Ok(max_order.map_or(0, |v| v.saturating_add(1)))
}

fn get_card_in_tx(tx: &rusqlite::Transaction<'_>, card_id: &str) -> Result<Card, KanbanError> {
    let mut stmt = tx.prepare(&format!("{SELECT_CARD_COLS} FROM cards WHERE id = ?1"))?;
    stmt.query_row(params![card_id], row_to_card)
        .optional()?
        .ok_or_else(|| KanbanError::NotFound(card_id.to_string()))
}

fn insert_event(
    tx: &rusqlite::Transaction<'_>,
    card_id: &str,
    actor: &ActorKind,
    event_type: &str,
    payload: &Value,
    created_at: i64,
) -> Result<CardEvent, KanbanError> {
    let actor_str = actor.as_db_string();
    let payload_json = serde_json::to_string(payload)
        .map_err(|e| KanbanError::Other(format!("failed to serialize event payload: {e}")))?;
    tx.execute(
        "INSERT INTO card_events (card_id, actor, event_type, payload_json, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![card_id, actor_str, event_type, payload_json, created_at],
    )?;
    let id = tx.last_insert_rowid();
    Ok(CardEvent {
        id,
        card_id: card_id.to_string(),
        actor: actor_str,
        event_type: event_type.to_string(),
        payload_json,
        created_at,
    })
}

fn row_to_card(row: &Row<'_>) -> rusqlite::Result<Card> {
    let status_str: String = row.get(6)?;
    let status = CardStatus::from_str(&status_str).unwrap_or(CardStatus::Todo);
    Ok(Card {
        id: row.get(0)?,
        host_id: row.get(1)?,
        title: row.get(2)?,
        spec: row.get(3)?,
        repo_path: row.get(4)?,
        base_branch: row.get(5)?,
        status,
        harness: row.get(7)?,
        use_worktree: row.get::<_, i64>(8)? != 0,
        worktree_path: row.get(9)?,
        branch_name: row.get(10)?,
        resource_profile: ResourceProfile {
            weight: row.get::<_, i64>(11)?.max(1) as u32,
            est_ram_gb: row.get(12)?,
            est_vram_gb: row.get(13)?,
        },
        herdr_session_id: row.get(14)?,
        harness_session_id: row.get(15)?,
        lease_owner: row.get(16)?,
        lease_expires_at: row.get(17)?,
        heartbeat_at: row.get(18)?,
        retry_count: row.get::<_, i64>(19)?.max(0) as u32,
        max_retries: row.get::<_, i64>(20)?.max(0) as u32,
        needs_human_attention: row.get::<_, i64>(21)? != 0,
        is_blocked: row.get::<_, i64>(22)? != 0,
        blocked_reason: row.get(23)?,
        blocked_kind: row.get(24)?,
        blocked_at: row.get(25)?,
        sort_order: row.get(26)?,
        review_stage: {
            let s: String = row.get(27)?;
            ReviewStage::from_str(&s).unwrap_or(ReviewStage::None)
        },
        reviewer_session_id: row.get(28)?,
        pre_review_rounds: row.get::<_, i64>(29)?.max(0) as u32,
        pre_review_summary: row.get(30)?,
        pending_review_summary: row.get(31)?,
        pending_review_diff_ref: row.get(32)?,
        verification_commands: {
            let raw: Option<String> = row.get(33)?;
            raw.and_then(|s| serde_json::from_str::<Vec<VerificationCommand>>(&s).ok())
        },
        created_at: row.get(34)?,
        updated_at: row.get(35)?,
        guardrails: GuardrailOverrides {
            max_runtime_secs: row.get::<_, Option<i64>>(36)?.map(|v| v.max(0) as u64),
            max_idle_secs: row.get::<_, Option<i64>>(37)?.map(|v| v.max(0) as u64),
            max_tokens: row.get::<_, Option<i64>>(38)?.map(|v| v.max(0) as u64),
            max_cost_usd: row.get(39)?,
        },
        telemetry: CardTelemetry {
            active_secs: row.get::<_, i64>(40)?.max(0) as u64,
            idle_secs: row.get::<_, i64>(41)?.max(0) as u64,
            blocked_secs: row.get::<_, i64>(42)?.max(0) as u64,
            run_active_secs: row.get::<_, i64>(43)?.max(0) as u64,
            run_idle_secs: row.get::<_, i64>(44)?.max(0) as u64,
            last_state: row.get(45)?,
            last_state_at: row.get(46)?,
            input_tokens: row.get::<_, Option<i64>>(47)?.map(|v| v.max(0) as u64),
            output_tokens: row.get::<_, Option<i64>>(48)?.map(|v| v.max(0) as u64),
            cost_usd: row.get(49)?,
        },
        guardrail_kind: row.get(50)?,
        guardrail_reason: row.get(51)?,
        pending_approval_actor: row.get(52)?,
        pending_approval_note: row.get(53)?,
        pending_approval_at: row.get(54)?,
        conflict_resolution_rounds: row.get::<_, i64>(55)?.max(0) as u32,
    })
}

fn row_to_event(row: &Row<'_>) -> rusqlite::Result<CardEvent> {
    Ok(CardEvent {
        id: row.get(0)?,
        card_id: row.get(1)?,
        actor: row.get(2)?,
        event_type: row.get(3)?,
        payload_json: row.get(4)?,
        created_at: row.get(5)?,
    })
}

fn run_migrations(conn: &mut Connection) -> Result<(), KanbanError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
            version INTEGER PRIMARY KEY,
            applied_at INTEGER NOT NULL
        );",
    )?;

    let current: i64 = tx
        .query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);

    if current < 1 {
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS cards (
                id TEXT PRIMARY KEY,
                host_id TEXT NOT NULL,
                title TEXT NOT NULL,
                spec TEXT NOT NULL,
                repo_path TEXT NOT NULL,
                base_branch TEXT NOT NULL,
                status TEXT NOT NULL CHECK (status IN ('TODO', 'IN_PROGRESS', 'IN_REVIEW', 'DONE')),
                harness TEXT NOT NULL DEFAULT 'agy',
                use_worktree INTEGER NOT NULL DEFAULT 1,
                worktree_path TEXT,
                branch_name TEXT,
                weight INTEGER NOT NULL DEFAULT 1,
                est_ram_gb REAL,
                est_vram_gb REAL,
                herdr_session_id TEXT,
                harness_session_id TEXT,
                lease_owner TEXT,
                lease_expires_at INTEGER,
                heartbeat_at INTEGER,
                retry_count INTEGER NOT NULL DEFAULT 0,
                max_retries INTEGER NOT NULL DEFAULT 2,
                needs_human_attention INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_cards_status_created
                ON cards(status, created_at, id);
            CREATE INDEX IF NOT EXISTS idx_cards_lease
                ON cards(status, lease_expires_at);

            CREATE TABLE IF NOT EXISTS card_events (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                card_id TEXT NOT NULL REFERENCES cards(id) ON DELETE CASCADE,
                actor TEXT NOT NULL,
                event_type TEXT NOT NULL,
                payload_json TEXT NOT NULL,
                created_at INTEGER NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_card_events_card_created
                ON card_events(card_id, created_at, id);",
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (1, ?1)",
            params![now_epoch_secs()],
        )?;
    }

    if current < 2 {
        tx.execute_batch(
            "ALTER TABLE cards ADD COLUMN is_blocked INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE cards ADD COLUMN blocked_reason TEXT;
             ALTER TABLE cards ADD COLUMN blocked_kind TEXT;
             ALTER TABLE cards ADD COLUMN blocked_at INTEGER;",
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (2, ?1)",
            params![now_epoch_secs()],
        )?;
    }

    if current < 3 {
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS board_settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL,
                updated_at INTEGER NOT NULL
            );",
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (3, ?1)",
            params![now_epoch_secs()],
        )?;
    }

    if current < 4 {
        tx.execute_batch(
            "ALTER TABLE cards ADD COLUMN review_stage TEXT NOT NULL DEFAULT 'NONE';
             ALTER TABLE cards ADD COLUMN reviewer_session_id TEXT;
             ALTER TABLE cards ADD COLUMN pre_review_rounds INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE cards ADD COLUMN pre_review_summary TEXT;
             ALTER TABLE cards ADD COLUMN pending_review_summary TEXT;
             ALTER TABLE cards ADD COLUMN pending_review_diff_ref TEXT;
             ALTER TABLE cards ADD COLUMN verification_commands_json TEXT;",
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (4, ?1)",
            params![now_epoch_secs()],
        )?;
    }

    if current < 5 {
        tx.execute_batch(
            "ALTER TABLE cards ADD COLUMN sort_order INTEGER NOT NULL DEFAULT 0;
             CREATE INDEX IF NOT EXISTS idx_cards_status_sort
                ON cards(status, sort_order, created_at, id);",
        )?;
        for status in CardStatus::ALL {
            let ids: Vec<String> = {
                let mut stmt = tx.prepare(
                    "SELECT id FROM cards
                     WHERE status = ?1
                     ORDER BY created_at ASC, id ASC",
                )?;
                let rows = stmt.query_map(params![status.as_str()], |r| r.get::<_, String>(0))?;
                let mut out = Vec::new();
                for r in rows {
                    out.push(r?);
                }
                out
            };
            for (idx, id) in ids.iter().enumerate() {
                tx.execute(
                    "UPDATE cards SET sort_order = ?1 WHERE id = ?2",
                    params![idx as i64, id],
                )?;
            }
        }
        tx.execute(
            "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (5, ?1)",
            params![now_epoch_secs()],
        )?;
    }

    if current < 6 {
        tx.execute_batch(
            "ALTER TABLE cards ADD COLUMN max_runtime_secs INTEGER;
             ALTER TABLE cards ADD COLUMN max_idle_secs INTEGER;
             ALTER TABLE cards ADD COLUMN max_tokens INTEGER;
             ALTER TABLE cards ADD COLUMN max_cost_usd REAL;
             ALTER TABLE cards ADD COLUMN active_secs INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE cards ADD COLUMN idle_secs INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE cards ADD COLUMN blocked_secs INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE cards ADD COLUMN run_active_secs INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE cards ADD COLUMN run_idle_secs INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE cards ADD COLUMN telemetry_state TEXT;
             ALTER TABLE cards ADD COLUMN telemetry_updated_at INTEGER;
             ALTER TABLE cards ADD COLUMN input_tokens INTEGER;
             ALTER TABLE cards ADD COLUMN output_tokens INTEGER;
             ALTER TABLE cards ADD COLUMN cost_usd REAL;
             ALTER TABLE cards ADD COLUMN guardrail_kind TEXT;
             ALTER TABLE cards ADD COLUMN guardrail_reason TEXT;",
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (6, ?1)",
            params![now_epoch_secs()],
        )?;
    }

    if current < 7 {
        tx.execute_batch(
            "ALTER TABLE cards ADD COLUMN pending_approval_actor TEXT;
             ALTER TABLE cards ADD COLUMN pending_approval_note TEXT;
             ALTER TABLE cards ADD COLUMN pending_approval_at INTEGER;
             ALTER TABLE cards ADD COLUMN conflict_resolution_rounds INTEGER NOT NULL DEFAULT 0;",
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (7, ?1)",
            params![now_epoch_secs()],
        )?;
    }

    if current < 8 {
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS card_usage_sources (
                card_id            TEXT NOT NULL REFERENCES cards(id) ON DELETE CASCADE,
                source_key         TEXT NOT NULL,
                harness            TEXT NOT NULL,
                model              TEXT,
                input_tokens       INTEGER NOT NULL DEFAULT 0,
                output_tokens      INTEGER NOT NULL DEFAULT 0,
                cache_read_tokens  INTEGER NOT NULL DEFAULT 0,
                cache_write_tokens INTEGER NOT NULL DEFAULT 0,
                cost_usd           REAL NOT NULL DEFAULT 0.0,
                updated_at         INTEGER NOT NULL,
                PRIMARY KEY (card_id, source_key)
            );
            CREATE INDEX IF NOT EXISTS idx_card_usage_sources_card
                ON card_usage_sources(card_id);",
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (8, ?1)",
            params![now_epoch_secs()],
        )?;
    }

    tx.commit()?;
    Ok(())
}

const SETTING_AUTO_DISPATCH: &str = "auto_dispatch";
const SETTING_MAX_WIP: &str = "max_wip";
const SETTING_VERIFICATION_CONFIG: &str = "verification_config";
const SETTING_MAX_RUNTIME_SECS: &str = "max_runtime_secs";
const SETTING_MAX_IDLE_SECS: &str = "max_idle_secs";
const SETTING_MAX_TOKENS: &str = "max_tokens";
const SETTING_MAX_COST_USD: &str = "max_cost_usd";

fn serialize_opt_verify_cmds(
    cmds: Option<&[VerificationCommand]>,
) -> Result<Option<String>, KanbanError> {
    let Some(list) = cmds else {
        return Ok(None);
    };
    if list.is_empty() {
        return Ok(None);
    }
    serde_json::to_string(list)
        .map(Some)
        .map_err(|e| KanbanError::Other(format!("failed serializing verification_commands: {e}")))
}

fn parse_opt_u64_setting(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("none")
        || trimmed.eq_ignore_ascii_case("off")
    {
        return None;
    }
    trimmed.parse::<u64>().ok().filter(|&v| v > 0)
}

fn parse_opt_f64_setting(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("none")
        || trimmed.eq_ignore_ascii_case("off")
    {
        return None;
    }
    trimmed
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v > 0.0)
}

fn format_opt_u64_setting(val: Option<u64>) -> String {
    match val.filter(|&v| v > 0) {
        Some(v) => v.to_string(),
        None => "none".to_string(),
    }
}

fn format_opt_f64_setting(val: Option<f64>) -> String {
    match val.filter(|v| v.is_finite() && *v > 0.0) {
        Some(v) => format!("{v:.6}"),
        None => "none".to_string(),
    }
}

fn advance_telemetry_totals(
    telemetry: &CardTelemetry,
    observed: TelemetryState,
    now: i64,
) -> (u64, u64, u64, u64, u64) {
    let delta = match telemetry.last_state_at {
        Some(prev) if now > prev => (now - prev) as u64,
        _ => 0,
    };
    let prev_state = telemetry
        .last_state
        .as_deref()
        .and_then(TelemetryState::from_db_str);
    let bucket = prev_state.unwrap_or(observed);

    let mut active_secs = telemetry.active_secs;
    let mut idle_secs = telemetry.idle_secs;
    let mut blocked_secs = telemetry.blocked_secs;
    let mut run_active_secs = telemetry.run_active_secs;
    let mut run_idle_secs = telemetry.run_idle_secs;

    match bucket {
        TelemetryState::Running => {
            active_secs = active_secs.saturating_add(delta);
            run_active_secs = run_active_secs.saturating_add(delta);
        }
        TelemetryState::Idle => {
            idle_secs = idle_secs.saturating_add(delta);
            run_idle_secs = run_idle_secs.saturating_add(delta);
        }
        TelemetryState::Blocked => {
            blocked_secs = blocked_secs.saturating_add(delta);
            run_idle_secs = run_idle_secs.saturating_add(delta);
        }
    }

    if observed == TelemetryState::Running || prev_state == Some(TelemetryState::Running) {
        run_idle_secs = 0;
    }

    (active_secs, idle_secs, blocked_secs, run_active_secs, run_idle_secs)
}

fn flush_telemetry_totals(telemetry: &CardTelemetry, now: i64) -> (u64, u64, u64, u64, u64) {
    let Some(prev) = telemetry.last_state_at else {
        return (
            telemetry.active_secs,
            telemetry.idle_secs,
            telemetry.blocked_secs,
            telemetry.run_active_secs,
            telemetry.run_idle_secs,
        );
    };
    let delta = if now > prev { (now - prev) as u64 } else { 0 };
    let bucket = telemetry
        .last_state
        .as_deref()
        .and_then(TelemetryState::from_db_str)
        .unwrap_or(TelemetryState::Running);
    let mut active_secs = telemetry.active_secs;
    let mut idle_secs = telemetry.idle_secs;
    let mut blocked_secs = telemetry.blocked_secs;
    let mut run_active_secs = telemetry.run_active_secs;
    let mut run_idle_secs = telemetry.run_idle_secs;
    match bucket {
        TelemetryState::Running => {
            active_secs = active_secs.saturating_add(delta);
            run_active_secs = run_active_secs.saturating_add(delta);
        }
        TelemetryState::Idle => {
            idle_secs = idle_secs.saturating_add(delta);
            run_idle_secs = run_idle_secs.saturating_add(delta);
        }
        TelemetryState::Blocked => {
            blocked_secs = blocked_secs.saturating_add(delta);
            run_idle_secs = run_idle_secs.saturating_add(delta);
        }
    }
    (active_secs, idle_secs, blocked_secs, run_active_secs, run_idle_secs)
}

fn generate_card_id() -> String {
    let raw = Uuid::new_v4().simple().to_string();
    format!("card-{}", &raw[..12])
}

const fn bool_to_int(v: bool) -> i64 {
    if v { 1 } else { 0 }
}

fn sanitize_opt_nonneg(val: Option<f64>, field: &str) -> Result<Option<f64>, KanbanError> {
    match val {
        None => Ok(None),
        Some(v) if !v.is_finite() || v < 0.0 => Err(KanbanError::Validation(format!(
            "{field} must be a non-negative finite number"
        ))),
        Some(v) => Ok(Some(v)),
    }
}
