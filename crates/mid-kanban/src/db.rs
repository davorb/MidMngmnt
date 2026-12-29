use crate::config::FactoryConfig;
use crate::model::{
    ActorKind, Card, CardEvent, CardStatus, CardTelemetry, GuardrailOverrides, GuardrailPolicy,
    GuardrailTrip, KanbanError, KanbanSummary, NewCardRequest, PragmaStatus, ResourceProfile,
    ReviewStage, SweepOutcome, TelemetryState, UpdateCardRequest,
};
use crate::planner::{
    ApplyPlanOutcome, CardPlanPatch, PlanSpec, PlannerConfig, PlannerRunState, ScheduleReadiness,
    detect_dependency_cycle, evaluate_card_schedule, sanitize_id_list, sanitize_scopes,
};
use crate::resources::{GateDecision, ResourceSnapshot, evaluate_resource_gate};
use crate::usage::UsageSnapshot;
use crate::verify::{VerificationCommand, VerificationConfig};
use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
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
        let is_epic = req.is_epic;
        let parent_epic_id = req
            .parent_epic_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let depends_on = sanitize_id_list(req.depends_on);
        let scope_hints = sanitize_scopes(req.scope_hints);
        let scope_hints_json = serialize_opt_scopes(&scope_hints)?;
        let branch_off_dep = req.branch_off_dep;
        let planned_at = req.mark_planned.then_some(now);

        let card_id = generate_card_id();

        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(ref epic_id) = parent_epic_id {
            validate_parent_epic_in_tx(&tx, &card_id, epic_id)?;
        }
        for dep_id in &depends_on {
            if dep_id == &card_id {
                return Err(KanbanError::Validation(format!(
                    "card {card_id} cannot depend on itself"
                )));
            }
            let _ = get_card_in_tx(&tx, dep_id)?;
        }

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
                is_epic, parent_epic_id, scope_hints_json, branch_off_dep, planned_at,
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
                ?19, ?20, ?21, ?22, ?23,
                ?24, ?24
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
                bool_to_int(is_epic),
                parent_epic_id,
                scope_hints_json,
                bool_to_int(branch_off_dep),
                planned_at,
                now,
            ],
        )?;

        if !depends_on.is_empty() {
            replace_card_dependencies_in_tx(&tx, &card_id, &depends_on)?;
        }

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
                "is_epic": is_epic,
                "parent_epic_id": parent_epic_id,
                "depends_on": depends_on,
                "scope_hints": scope_hints,
                "branch_off_dep": branch_off_dep,
                "planned_at": planned_at,
            }),
            now,
        )?;

        record_recent_repo_path_in_tx(&tx, &repo_path, MAX_RECENT_REPO_PATHS, now)?;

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
        if let Some(is_epic) = req.is_epic {
            card.is_epic = is_epic;
        }
        if let Some(parent_opt) = req.parent_epic_id {
            let normalized = parent_opt
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            if let Some(ref epic_id) = normalized {
                validate_parent_epic_in_tx(&tx, card_id, epic_id)?;
            }
            card.parent_epic_id = normalized;
        }
        if let Some(scopes) = req.scope_hints {
            card.scope_hints = sanitize_scopes(scopes);
        }
        if let Some(branch_off_dep) = req.branch_off_dep {
            card.branch_off_dep = branch_off_dep;
        }
        if let Some(planned_at) = req.planned_at {
            card.planned_at = planned_at;
        }
        let updated_deps = if let Some(deps) = req.depends_on {
            let clean = sanitize_id_list(deps);
            validate_dependencies_in_tx(&tx, card_id, &clean)?;
            Some(clean)
        } else {
            None
        };

        let verification_commands_json =
            serialize_opt_verify_cmds(card.verification_commands.as_deref())?;
        let scope_hints_json = serialize_opt_scopes(&card.scope_hints)?;

        tx.execute(
            "UPDATE cards SET
                title = ?1, spec = ?2, repo_path = ?3, base_branch = ?4,
                harness = ?5, use_worktree = ?6, weight = ?7, est_ram_gb = ?8,
                est_vram_gb = ?9, max_retries = ?10,
                max_runtime_secs = ?11, max_idle_secs = ?12, max_tokens = ?13, max_cost_usd = ?14,
                verification_commands_json = ?15,
                is_epic = ?16, parent_epic_id = ?17, scope_hints_json = ?18,
                branch_off_dep = ?19, planned_at = ?20,
                updated_at = ?21
             WHERE id = ?22",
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
                bool_to_int(card.is_epic),
                card.parent_epic_id,
                scope_hints_json,
                bool_to_int(card.branch_off_dep),
                card.planned_at,
                now,
                card_id,
            ],
        )?;

        if let Some(deps) = updated_deps {
            replace_card_dependencies_in_tx(&tx, card_id, &deps)?;
        }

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

    /// Update DAG, epic, scope, and planning metadata for a single card and record `card_planned`.
    pub fn patch_card_plan(
        &self,
        card_id: &str,
        patch: CardPlanPatch,
        actor: &ActorKind,
        now: i64,
    ) -> Result<Card, KanbanError> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut card = get_card_in_tx(&tx, card_id)?;

        if let Some(is_epic) = patch.is_epic {
            card.is_epic = is_epic;
        }
        if let Some(parent_opt) = patch.parent_epic_id {
            let normalized = parent_opt
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            if let Some(ref epic_id) = normalized {
                validate_parent_epic_in_tx(&tx, card_id, epic_id)?;
            }
            card.parent_epic_id = normalized;
        }
        if let Some(scopes) = patch.scope_hints {
            card.scope_hints = sanitize_scopes(scopes);
        }
        if let Some(branch_off_dep) = patch.branch_off_dep {
            card.branch_off_dep = branch_off_dep;
        }
        if patch.clear_planned {
            card.planned_at = None;
        } else if patch.mark_planned {
            card.planned_at = Some(now);
        }

        let updated_deps = if let Some(deps) = patch.depends_on {
            let clean = sanitize_id_list(deps);
            validate_dependencies_in_tx(&tx, card_id, &clean)?;
            Some(clean)
        } else {
            None
        };

        let scope_hints_json = serialize_opt_scopes(&card.scope_hints)?;
        tx.execute(
            "UPDATE cards SET
                is_epic = ?1,
                parent_epic_id = ?2,
                scope_hints_json = ?3,
                branch_off_dep = ?4,
                planned_at = ?5,
                updated_at = ?6
             WHERE id = ?7",
            params![
                bool_to_int(card.is_epic),
                card.parent_epic_id,
                scope_hints_json,
                bool_to_int(card.branch_off_dep),
                card.planned_at,
                now,
                card_id,
            ],
        )?;

        if let Some(deps) = updated_deps {
            replace_card_dependencies_in_tx(&tx, card_id, &deps)?;
            card.depends_on = deps;
        }

        insert_event(
            &tx,
            card_id,
            actor,
            "card_planned",
            &json!({
                "is_epic": card.is_epic,
                "parent_epic_id": card.parent_epic_id,
                "depends_on": card.depends_on,
                "scope_hints": card.scope_hints,
                "branch_off_dep": card.branch_off_dep,
                "planned_at": card.planned_at,
            }),
            now,
        )?;

        let updated = get_card_in_tx(&tx, card_id)?;
        tx.commit()?;
        Ok(updated)
    }

    /// Atomically apply a structured `PlanSpec` (creating child cards with `temp_id` resolution,
    /// updating DAG dependencies/scopes/epic links/planned timestamps, reordering `TODO`, and
    /// closing out the active `PlannerRunState`) in a single `BEGIN IMMEDIATE` transaction.
    pub fn apply_plan(
        &self,
        host_id: &str,
        plan: &PlanSpec,
        default_harness: &str,
        fallback_repo: Option<&str>,
        actor: &ActorKind,
        now: i64,
    ) -> Result<ApplyPlanOutcome, KanbanError> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let mut temp_id_map: BTreeMap<String, String> = BTreeMap::new();
        let mut new_card_ids: Vec<String> = Vec::with_capacity(plan.create_cards.len());
        for (idx, item) in plan.create_cards.iter().enumerate() {
            let title = item.title.trim();
            if title.is_empty() {
                return Err(KanbanError::Validation(format!(
                    "create_cards[{idx}] title cannot be empty"
                )));
            }
            let cid = generate_card_id();
            if let Some(tid) = item
                .temp_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if temp_id_map.contains_key(tid) {
                    return Err(KanbanError::Validation(format!(
                        "duplicate temp_id '{tid}' in plan"
                    )));
                }
                temp_id_map.insert(tid.to_string(), cid.clone());
            }
            new_card_ids.push(cid);
        }

        let resolve_id = |raw: &str, map: &BTreeMap<String, String>| -> String {
            let trimmed = raw.trim();
            map.get(trimmed)
                .cloned()
                .unwrap_or_else(|| trimmed.to_string())
        };

        // 1. Insert all newly created cards (without parent_epic_id/depends_on yet so forward refs work).
        let mut pending_parent_links: Vec<(String, String)> = Vec::new();
        let mut pending_deps: Vec<(String, Vec<String>)> = Vec::new();
        let mut next_todo_order = next_sort_order_in_status(&tx, CardStatus::Todo)?;

        for (item, card_id) in plan.create_cards.iter().zip(new_card_ids.iter()) {
            let resolved_parent = item
                .parent_epic_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|raw| resolve_id(raw, &temp_id_map));

            let inherited_parent = resolved_parent
                .as_deref()
                .and_then(|pid| get_card_in_tx(&tx, pid).ok());

            let repo_path = item
                .repo_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| inherited_parent.as_ref().map(|p| p.repo_path.clone()))
                .or_else(|| {
                    fallback_repo
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                })
                .ok_or_else(|| {
                    KanbanError::Validation(format!(
                        "create_cards '{}' requires repo_path or a valid parent_epic_id",
                        item.title
                    ))
                })?;

            let base_branch = item
                .base_branch
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| inherited_parent.as_ref().map(|p| p.base_branch.clone()))
                .unwrap_or_else(|| "main".to_string());

            let harness = item
                .harness
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(default_harness)
                .to_string();
            let use_worktree = item.use_worktree.unwrap_or(true);
            let weight = item.weight.unwrap_or(1).max(1);
            let scope_hints = sanitize_scopes(item.scope_hints.clone());
            let scope_hints_json = serialize_opt_scopes(&scope_hints)?;
            let parsed_verify: Vec<VerificationCommand> = item
                .verify_commands
                .iter()
                .filter_map(|raw| VerificationCommand::parse_spec(raw))
                .collect();
            let verify_json = serialize_opt_verify_cmds(
                (!parsed_verify.is_empty()).then_some(parsed_verify.as_slice()),
            )?;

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
                    is_epic, parent_epic_id, scope_hints_json, branch_off_dep, planned_at,
                    created_at, updated_at
                ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6, 'TODO', ?7,
                    ?8, NULL, NULL, ?9, NULL, NULL,
                    NULL, NULL, NULL, NULL,
                    NULL, 0, 2, 0,
                    0, NULL, NULL, NULL,
                    NULL, NULL, NULL, NULL,
                    ?10,
                    'NONE', NULL, 0, NULL,
                    NULL, NULL, ?11,
                    ?12, NULL, ?13, ?14, ?15,
                    ?15, ?15
                )",
                params![
                    card_id,
                    host_id,
                    item.title.trim(),
                    item.spec.trim(),
                    repo_path,
                    base_branch,
                    harness,
                    bool_to_int(use_worktree),
                    weight as i64,
                    next_todo_order,
                    verify_json,
                    bool_to_int(item.is_epic),
                    scope_hints_json,
                    bool_to_int(item.branch_off_dep),
                    now,
                ],
            )?;
            next_todo_order = next_todo_order.saturating_add(1);

            if let Some(pid) = resolved_parent {
                pending_parent_links.push((card_id.clone(), pid));
            }
            if !item.depends_on.is_empty() {
                let resolved_deps = sanitize_id_list(
                    item.depends_on
                        .iter()
                        .map(|d| resolve_id(d, &temp_id_map)),
                );
                pending_deps.push((card_id.clone(), resolved_deps));
            }
        }

        // Link parent_epic_id for newly created cards now that all cards exist.
        for (card_id, epic_id) in &pending_parent_links {
            validate_parent_epic_in_tx(&tx, card_id, epic_id)?;
            tx.execute(
                "UPDATE cards SET parent_epic_id = ?1, is_epic = is_epic, updated_at = ?2 WHERE id = ?3",
                params![epic_id, now, card_id],
            )?;
            // Auto-ensure referenced parent is marked as an epic.
            tx.execute(
                "UPDATE cards SET is_epic = 1, updated_at = ?1 WHERE id = ?2",
                params![now, epic_id],
            )?;
        }

        // 2. Apply updates to existing (or newly created) cards.
        let mut updated_card_ids: Vec<String> = Vec::new();
        for upd in &plan.update_cards {
            let cid = resolve_id(&upd.card_id, &temp_id_map);
            let mut card = get_card_in_tx(&tx, &cid)?;

            if let Some(is_epic) = upd.is_epic {
                card.is_epic = is_epic;
            }
            if upd.clear_parent_epic {
                card.parent_epic_id = None;
            } else if let Some(ref raw_pid) = upd.parent_epic_id {
                let pid = resolve_id(raw_pid, &temp_id_map);
                if !pid.is_empty() {
                    validate_parent_epic_in_tx(&tx, &cid, &pid)?;
                    card.parent_epic_id = Some(pid.clone());
                    tx.execute(
                        "UPDATE cards SET is_epic = 1, updated_at = ?1 WHERE id = ?2",
                        params![now, pid],
                    )?;
                }
            }
            if let Some(ref scopes) = upd.scope_hints {
                card.scope_hints = sanitize_scopes(scopes.clone());
            }
            if let Some(branch_off) = upd.branch_off_dep {
                card.branch_off_dep = branch_off;
            }
            if let Some(extra) = upd
                .spec_append
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if card.spec.trim().is_empty() {
                    card.spec = extra.to_string();
                } else {
                    card.spec = format!("{}\n\n{extra}", card.spec.trim_end());
                }
            }
            if upd.mark_planned.unwrap_or(true) {
                card.planned_at = Some(now);
            }

            let scope_hints_json = serialize_opt_scopes(&card.scope_hints)?;
            tx.execute(
                "UPDATE cards SET
                    spec = ?1,
                    is_epic = ?2,
                    parent_epic_id = ?3,
                    scope_hints_json = ?4,
                    branch_off_dep = ?5,
                    planned_at = ?6,
                    updated_at = ?7
                 WHERE id = ?8",
                params![
                    card.spec,
                    bool_to_int(card.is_epic),
                    card.parent_epic_id,
                    scope_hints_json,
                    bool_to_int(card.branch_off_dep),
                    card.planned_at,
                    now,
                    cid,
                ],
            )?;

            if let Some(ref replace_deps) = upd.depends_on {
                let mut resolved = sanitize_id_list(
                    replace_deps.iter().map(|d| resolve_id(d, &temp_id_map)),
                );
                if !upd.add_depends_on.is_empty() {
                    resolved.extend(
                        upd.add_depends_on
                            .iter()
                            .map(|d| resolve_id(d, &temp_id_map)),
                    );
                    resolved = sanitize_id_list(resolved);
                }
                pending_deps.push((cid.clone(), resolved));
            } else if !upd.add_depends_on.is_empty() {
                let mut merged = card.depends_on.clone();
                merged.extend(
                    upd.add_depends_on
                        .iter()
                        .map(|d| resolve_id(d, &temp_id_map)),
                );
                let resolved = sanitize_id_list(merged);
                pending_deps.push((cid.clone(), resolved));
            }

            if !updated_card_ids.contains(&cid) {
                updated_card_ids.push(cid);
            }
        }

        // 3. Apply and cycle-validate all pending dependency lists atomically.
        for (cid, deps) in &pending_deps {
            validate_dependencies_in_tx(&tx, cid, deps)?;
            replace_card_dependencies_in_tx(&tx, cid, deps)?;
        }

        // 4. Reorder TODO column if `todo_order` was provided.
        let mut reordered_todo = false;
        if !plan.todo_order.is_empty() {
            let existing_todo: Vec<String> = {
                let mut stmt = tx.prepare(
                    "SELECT id FROM cards
                     WHERE status = 'TODO'
                     ORDER BY sort_order ASC, created_at ASC, id ASC",
                )?;
                let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
                let mut out = Vec::new();
                for r in rows {
                    out.push(r?);
                }
                out
            };
            let todo_set: HashSet<&str> = existing_todo.iter().map(String::as_str).collect();
            let mut ordered: Vec<String> = Vec::with_capacity(existing_todo.len());
            let mut placed: HashSet<String> = HashSet::new();
            for raw in &plan.todo_order {
                let resolved = resolve_id(raw, &temp_id_map);
                if todo_set.contains(resolved.as_str()) && placed.insert(resolved.clone()) {
                    ordered.push(resolved);
                }
            }
            for id in existing_todo {
                if placed.insert(id.clone()) {
                    ordered.push(id);
                }
            }
            for (idx, id) in ordered.iter().enumerate() {
                tx.execute(
                    "UPDATE cards SET sort_order = ?1 WHERE id = ?2",
                    params![idx as i64, id],
                )?;
            }
            reordered_todo = true;
        }

        // 5. Record audit events on created & updated cards.
        let summary_clean = if plan.summary.trim().is_empty() {
            format!(
                "Applied plan: created {} card(s), updated {} card(s)",
                new_card_ids.len(),
                updated_card_ids.len()
            )
        } else {
            plan.summary.trim().to_string()
        };

        for cid in &new_card_ids {
            let c = get_card_in_tx(&tx, cid)?;
            insert_event(
                &tx,
                cid,
                actor,
                "card_created",
                &json!({
                    "title": c.title,
                    "repo_path": c.repo_path,
                    "base_branch": c.base_branch,
                    "harness": c.harness,
                    "is_epic": c.is_epic,
                    "parent_epic_id": c.parent_epic_id,
                    "depends_on": c.depends_on,
                    "scope_hints": c.scope_hints,
                    "branch_off_dep": c.branch_off_dep,
                    "created_by_planner": true,
                    "plan_summary": summary_clean,
                }),
                now,
            )?;
        }

        for cid in &updated_card_ids {
            let c = get_card_in_tx(&tx, cid)?;
            insert_event(
                &tx,
                cid,
                actor,
                "card_planned",
                &json!({
                    "is_epic": c.is_epic,
                    "parent_epic_id": c.parent_epic_id,
                    "depends_on": c.depends_on,
                    "scope_hints": c.scope_hints,
                    "branch_off_dep": c.branch_off_dep,
                    "planned_at": c.planned_at,
                    "plan_summary": summary_clean,
                }),
                now,
            )?;
        }

        // 6. Close out active planner run state in `board_settings`.
        let mut run_state = get_planner_run_state_in_tx(&tx)?;
        run_state.active = false;
        run_state.session_id = None;
        run_state.last_completed_at = Some(now);
        run_state.last_summary = Some(summary_clean.clone());
        run_state.last_error = None;
        set_planner_run_state_in_tx(&tx, &run_state, now)?;

        tx.commit()?;
        Ok(ApplyPlanOutcome {
            summary: summary_clean,
            created_card_ids: new_card_ids,
            temp_id_map,
            updated_card_ids,
            reordered_todo,
        })
    }

    /// **Mandatory human-only** epic completion (`is_epic = true` -> `DONE`) once all child cards
    /// (if any) are `DONE`. Never merges git branches (epics are parent containers).
    pub fn complete_epic(
        &self,
        card_id: &str,
        actor: &ActorKind,
        note: Option<&str>,
        now: i64,
    ) -> Result<Card, KanbanError> {
        if !actor.is_human() {
            return Err(KanbanError::HumanApprovalRequired {
                actor: actor.as_db_string(),
                action: "complete_epic (EPIC -> DONE)".to_string(),
            });
        }

        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let card = get_card_in_tx(&tx, card_id)?;
        if !card.is_epic {
            return Err(KanbanError::Validation(format!(
                "card {} is not an epic (use approve for normal cards)",
                card.id
            )));
        }
        if card.status == CardStatus::Done {
            return Err(KanbanError::InvalidTransition {
                card_id: card.id,
                from: card.status,
                to: CardStatus::Done,
                reason: "epic is already DONE".into(),
            });
        }

        let unfinished_children: i64 = tx.query_row(
            "SELECT COUNT(*) FROM cards WHERE parent_epic_id = ?1 AND status != 'DONE'",
            params![card_id],
            |r| r.get(0),
        )?;
        if unfinished_children > 0 {
            return Err(KanbanError::InvalidTransition {
                card_id: card.id,
                from: card.status,
                to: CardStatus::Done,
                reason: format!(
                    "epic still has {unfinished_children} child card(s) not yet DONE"
                ),
            });
        }

        let next_order = next_sort_order_in_status(&tx, CardStatus::Done)?;
        tx.execute(
            "UPDATE cards SET
                status = 'DONE',
                needs_human_attention = 0,
                is_blocked = 0,
                blocked_reason = NULL,
                blocked_kind = NULL,
                blocked_at = NULL,
                sort_order = ?1,
                updated_at = ?2
             WHERE id = ?3",
            params![next_order, now, card_id],
        )?;

        insert_event(
            &tx,
            card_id,
            actor,
            "epic_completed",
            &json!({
                "note": note.map(str::trim).filter(|s| !s.is_empty()),
            }),
            now,
        )?;

        let done = get_card_in_tx(&tx, card_id)?;
        tx.commit()?;
        Ok(done)
    }

    pub fn get_card(&self, card_id: &str) -> Result<Card, KanbanError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(&format!("{SELECT_CARD_COLS} FROM cards WHERE id = ?1"))?;
        let mut card = stmt
            .query_row(params![card_id], row_to_card)
            .optional()?
            .ok_or_else(|| KanbanError::NotFound(card_id.to_string()))?;
        card.depends_on = load_card_dependencies_conn(&conn, &card.id)?;
        Ok(card)
    }

    pub fn list_cards(&self, status: Option<CardStatus>) -> Result<Vec<Card>, KanbanError> {
        let conn = self.lock_conn()?;
        let deps_map = load_all_dependencies_conn(&conn)?;
        let mut out = if let Some(st) = status {
            let mut stmt = conn.prepare(&format!(
                "{SELECT_CARD_COLS} FROM cards WHERE status = ?1 ORDER BY sort_order ASC, created_at ASC, id ASC"
            ))?;
            let rows = stmt.query_map(params![st.as_str()], row_to_card)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            out
        } else {
            let mut stmt = conn.prepare(&format!(
                "{SELECT_CARD_COLS} FROM cards ORDER BY sort_order ASC, created_at ASC, id ASC"
            ))?;
            let rows = stmt.query_map([], row_to_card)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            out
        };
        for c in &mut out {
            if let Some(deps) = deps_map.get(&c.id) {
                c.depends_on = deps.clone();
            }
        }
        Ok(out)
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

        let all_cards = list_all_cards_in_tx(&tx)?;
        let planner_cfg = get_planner_config_in_tx(&tx)?.unwrap_or_else(|| cfg.planner.clone());
        let planner_run = get_planner_run_state_in_tx(&tx)?;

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
            if card.is_epic {
                return Err(KanbanError::InvalidTransition {
                    card_id: card.id,
                    from: card.status,
                    to: CardStatus::InProgress,
                    reason: "epic cards must be decomposed into child cards rather than claimed directly".into(),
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
            match evaluate_card_schedule(&card, &all_cards, planner_cfg.auto_plan, false) {
                ScheduleReadiness::Ready { .. } => {}
                other => {
                    return Err(KanbanError::SchedulingBlocked {
                        card_id: Some(card.id),
                        reason: other.reason_summary(),
                    });
                }
            }
            match evaluate_resource_gate(active_in_progress, &card.resource_profile, snap, cfg) {
                GateDecision::Allow => card,
                GateDecision::Deny(reason) => return Err(KanbanError::ResourceGateDenied(reason)),
            }
        } else {
            if planner_cfg.auto_plan && planner_run.active {
                return Err(KanbanError::SchedulingBlocked {
                    card_id: None,
                    reason: "Planner agent is currently triaging the backlog".into(),
                });
            }

            let candidates: Vec<Card> = all_cards
                .iter()
                .filter(|c| {
                    c.status == CardStatus::Todo && !c.needs_human_attention && !c.is_epic
                })
                .cloned()
                .collect();

            if candidates.is_empty() {
                return Err(KanbanError::NothingToClaim);
            }

            let mut first_resource_denial: Option<String> = None;
            let mut first_sched_block: Option<(String, String)> = None;
            let mut matched: Option<Card> = None;
            for cand in candidates {
                match evaluate_card_schedule(&cand, &all_cards, planner_cfg.auto_plan, true) {
                    ScheduleReadiness::Ready { .. } => {
                        match evaluate_resource_gate(
                            active_in_progress,
                            &cand.resource_profile,
                            snap,
                            cfg,
                        ) {
                            GateDecision::Allow => {
                                matched = Some(cand);
                                break;
                            }
                            GateDecision::Deny(reason) => {
                                if first_resource_denial.is_none() {
                                    first_resource_denial = Some(reason);
                                }
                            }
                        }
                    }
                    other => {
                        if first_sched_block.is_none() {
                            first_sched_block = Some((cand.id.clone(), other.reason_summary()));
                        }
                    }
                }
            }
            match matched {
                Some(c) => c,
                None => {
                    if let Some(reason) = first_resource_denial {
                        return Err(KanbanError::ResourceGateDenied(reason));
                    }
                    if let Some((cid, reason)) = first_sched_block {
                        return Err(KanbanError::SchedulingBlocked {
                            card_id: Some(cid),
                            reason,
                        });
                    }
                    return Err(KanbanError::NothingToClaim);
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
        if card.status == CardStatus::Done {
            tx.commit()?;
            return Ok(card);
        }

        tx.execute(
            "UPDATE cards SET
                pending_approval_actor = NULL,
                pending_approval_note = NULL,
                pending_approval_at = NULL,
                needs_human_attention = 1,
                updated_at = ?1
             WHERE id = ?2 AND status != 'DONE'",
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

    /// Whether automatic approval & merging of verified `IN_REVIEW` cards is enabled for this board (defaults to `false`).
    pub fn get_auto_approve(&self) -> Result<bool, KanbanError> {
        Ok(matches!(
            self.get_setting(SETTING_AUTO_APPROVE)?
                .as_deref()
                .map(str::trim),
            Some("true" | "1" | "yes" | "on")
        ))
    }

    /// Return the human operator who authorized `auto_approve` on this board, if any.
    pub fn get_auto_approve_actor(&self) -> Result<Option<ActorKind>, KanbanError> {
        let Some(raw) = self.get_setting(SETTING_AUTO_APPROVE_ACTOR)? else {
            return Ok(None);
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        match ActorKind::parse_actor(trimmed) {
            Ok(actor) if actor.is_human() => Ok(Some(actor)),
            _ => Ok(None),
        }
    }

    /// **Mandatory human-only** toggle for board-level automatic approval & merging of verified `IN_REVIEW` cards.
    /// Persists both `auto_approve` and the authorizing human actor atomically in `board_settings`.
    pub fn set_auto_approve(
        &self,
        enabled: bool,
        actor: &ActorKind,
        now: i64,
    ) -> Result<bool, KanbanError> {
        if !actor.is_human() {
            return Err(KanbanError::HumanApprovalRequired {
                actor: actor.as_db_string(),
                action: "set_auto_approve".to_string(),
            });
        }
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO board_settings (key, value, updated_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET
                value = excluded.value,
                updated_at = excluded.updated_at",
            params![
                SETTING_AUTO_APPROVE,
                if enabled { "true" } else { "false" },
                now
            ],
        )?;
        let actor_val = if enabled { actor.as_db_string() } else { String::new() };
        tx.execute(
            "INSERT INTO board_settings (key, value, updated_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET
                value = excluded.value,
                updated_at = excluded.updated_at",
            params![SETTING_AUTO_APPROVE_ACTOR, actor_val, now],
        )?;
        tx.commit()?;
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

    /// Return up to `limit` most recent distinct repository folders for this board (newest first),
    /// combining explicitly persisted recent paths with historical cards as fallback.
    pub fn get_recent_repo_paths(&self, limit: usize) -> Result<Vec<String>, KanbanError> {
        let conn = self.lock_conn()?;
        get_recent_repo_paths_in_tx(&conn, limit)
    }

    /// Record a repository folder as the most recent entry in `board_settings`, deduplicating
    /// and capping the persisted list at `MAX_RECENT_REPO_PATHS`.
    pub fn record_recent_repo_path(
        &self,
        repo_path: &str,
        now: i64,
    ) -> Result<Vec<String>, KanbanError> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let updated = record_recent_repo_path_in_tx(&tx, repo_path, MAX_RECENT_REPO_PATHS, now)?;
        tx.commit()?;
        Ok(updated)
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

    /// Read the persisted board-level planner/decomposer configuration, if set.
    pub fn get_planner_config(&self) -> Result<Option<PlannerConfig>, KanbanError> {
        let Some(raw) = self.get_setting(SETTING_PLANNER_CONFIG)? else {
            return Ok(None);
        };
        let cfg = serde_json::from_str::<PlannerConfig>(&raw).map_err(|e| {
            KanbanError::Other(format!("corrupt planner_config setting in SQLite: {e}"))
        })?;
        Ok(Some(cfg))
    }

    /// Persist the board-level planner/decomposer configuration.
    pub fn set_planner_config(
        &self,
        cfg: &PlannerConfig,
        now: i64,
    ) -> Result<PlannerConfig, KanbanError> {
        let normalized = PlannerConfig {
            auto_plan: cfg.auto_plan,
            harness: cfg
                .harness
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("inherit"))
                .map(str::to_string),
            instructions: cfg.instructions.trim().to_string(),
        };
        let encoded = serde_json::to_string(&normalized)
            .map_err(|e| KanbanError::Other(format!("failed serializing planner config: {e}")))?;
        self.set_setting(SETTING_PLANNER_CONFIG, &encoded, now)?;
        Ok(normalized)
    }

    /// Read the persisted live/historical planner run state.
    pub fn get_planner_run_state(&self) -> Result<PlannerRunState, KanbanError> {
        let Some(raw) = self.get_setting(SETTING_PLANNER_RUN_STATE)? else {
            return Ok(PlannerRunState::default());
        };
        serde_json::from_str::<PlannerRunState>(&raw).map_err(|e| {
            KanbanError::Other(format!("corrupt planner_run_state setting in SQLite: {e}"))
        })
    }

    /// Persist the live/historical planner run state.
    pub fn set_planner_run_state(
        &self,
        state: &PlannerRunState,
        now: i64,
    ) -> Result<PlannerRunState, KanbanError> {
        let encoded = serde_json::to_string(state)
            .map_err(|e| KanbanError::Other(format!("failed serializing planner run state: {e}")))?;
        self.set_setting(SETTING_PLANNER_RUN_STATE, &encoded, now)?;
        Ok(state.clone())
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
    pending_approval_actor, pending_approval_note, pending_approval_at, conflict_resolution_rounds,
    is_epic, parent_epic_id, scope_hints_json, branch_off_dep, planned_at";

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
    let mut card = stmt
        .query_row(params![card_id], row_to_card)
        .optional()?
        .ok_or_else(|| KanbanError::NotFound(card_id.to_string()))?;
    card.depends_on = load_card_dependencies_conn(tx, &card.id)?;
    Ok(card)
}

fn list_all_cards_in_tx(tx: &rusqlite::Transaction<'_>) -> Result<Vec<Card>, KanbanError> {
    let deps_map = load_all_dependencies_conn(tx)?;
    let mut stmt = tx.prepare(&format!(
        "{SELECT_CARD_COLS} FROM cards ORDER BY sort_order ASC, created_at ASC, id ASC"
    ))?;
    let rows = stmt.query_map([], row_to_card)?;
    let mut out = Vec::new();
    for r in rows {
        let mut c = r?;
        if let Some(deps) = deps_map.get(&c.id) {
            c.depends_on = deps.clone();
        }
        out.push(c);
    }
    Ok(out)
}

fn load_card_dependencies_conn(conn: &Connection, card_id: &str) -> Result<Vec<String>, KanbanError> {
    let mut stmt = conn.prepare(
        "SELECT depends_on_id FROM card_dependencies
         WHERE card_id = ?1
         ORDER BY position ASC, depends_on_id ASC",
    )?;
    let rows = stmt.query_map(params![card_id], |r| r.get::<_, String>(0))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

fn load_all_dependencies_conn(
    conn: &Connection,
) -> Result<HashMap<String, Vec<String>>, KanbanError> {
    let mut stmt = conn.prepare(
        "SELECT card_id, depends_on_id FROM card_dependencies
         ORDER BY position ASC, depends_on_id ASC",
    )?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    for r in rows {
        let (cid, dep) = r?;
        map.entry(cid).or_default().push(dep);
    }
    Ok(map)
}

fn replace_card_dependencies_in_tx(
    tx: &rusqlite::Transaction<'_>,
    card_id: &str,
    depends_on: &[String],
) -> Result<(), KanbanError> {
    tx.execute(
        "DELETE FROM card_dependencies WHERE card_id = ?1",
        params![card_id],
    )?;
    for (pos, dep_id) in depends_on.iter().enumerate() {
        tx.execute(
            "INSERT INTO card_dependencies (card_id, depends_on_id, position)
             VALUES (?1, ?2, ?3)",
            params![card_id, dep_id, pos as i64],
        )?;
    }
    Ok(())
}

fn validate_parent_epic_in_tx(
    tx: &rusqlite::Transaction<'_>,
    card_id: &str,
    epic_id: &str,
) -> Result<(), KanbanError> {
    if card_id == epic_id {
        return Err(KanbanError::Validation(format!(
            "card {card_id} cannot be its own parent epic"
        )));
    }
    let _ = get_card_in_tx(tx, epic_id)?;
    // Walk up parent_epic_id chain to ensure no parent cycle.
    let mut curr = Some(epic_id.to_string());
    let mut seen = HashSet::new();
    while let Some(pid) = curr {
        if pid == card_id {
            return Err(KanbanError::Validation(format!(
                "circular parent epic relationship involving {card_id} and {epic_id}"
            )));
        }
        if !seen.insert(pid.clone()) {
            break;
        }
        curr = tx
            .query_row(
                "SELECT parent_epic_id FROM cards WHERE id = ?1",
                params![pid],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten();
    }
    Ok(())
}

fn validate_dependencies_in_tx(
    tx: &rusqlite::Transaction<'_>,
    card_id: &str,
    proposed_deps: &[String],
) -> Result<(), KanbanError> {
    for dep_id in proposed_deps {
        if dep_id == card_id {
            return Err(KanbanError::Validation(format!(
                "card {card_id} cannot depend on itself"
            )));
        }
        let exists: Option<String> = tx
            .query_row(
                "SELECT id FROM cards WHERE id = ?1",
                params![dep_id],
                |r| r.get(0),
            )
            .optional()?;
        if exists.is_none() {
            return Err(KanbanError::NotFound(dep_id.clone()));
        }
    }
    let mut edges = load_all_dependencies_conn(tx)?;
    edges.remove(card_id);
    if let Some(cycle) = detect_dependency_cycle(&edges, card_id, proposed_deps) {
        return Err(KanbanError::Validation(format!(
            "dependency cycle detected: {}",
            cycle.join(" -> ")
        )));
    }
    Ok(())
}

fn get_planner_config_in_tx(
    tx: &rusqlite::Transaction<'_>,
) -> Result<Option<PlannerConfig>, KanbanError> {
    let raw: Option<String> = tx
        .query_row(
            "SELECT value FROM board_settings WHERE key = ?1",
            params![SETTING_PLANNER_CONFIG],
            |r| r.get(0),
        )
        .optional()?;
    match raw {
        None => Ok(None),
        Some(s) => serde_json::from_str::<PlannerConfig>(&s)
            .map(Some)
            .map_err(|e| {
                KanbanError::Other(format!("corrupt planner_config setting in SQLite: {e}"))
            }),
    }
}

fn get_planner_run_state_in_tx(
    tx: &rusqlite::Transaction<'_>,
) -> Result<PlannerRunState, KanbanError> {
    let raw: Option<String> = tx
        .query_row(
            "SELECT value FROM board_settings WHERE key = ?1",
            params![SETTING_PLANNER_RUN_STATE],
            |r| r.get(0),
        )
        .optional()?;
    match raw {
        None => Ok(PlannerRunState::default()),
        Some(s) => serde_json::from_str::<PlannerRunState>(&s).map_err(|e| {
            KanbanError::Other(format!("corrupt planner_run_state setting in SQLite: {e}"))
        }),
    }
}

fn set_planner_run_state_in_tx(
    tx: &rusqlite::Transaction<'_>,
    state: &PlannerRunState,
    now: i64,
) -> Result<(), KanbanError> {
    let encoded = serde_json::to_string(state)
        .map_err(|e| KanbanError::Other(format!("failed serializing planner run state: {e}")))?;
    tx.execute(
        "INSERT INTO board_settings (key, value, updated_at)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
        params![SETTING_PLANNER_RUN_STATE, encoded, now],
    )?;
    Ok(())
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
        is_epic: row.get::<_, i64>(56)? != 0,
        parent_epic_id: row.get(57)?,
        depends_on: Vec::new(),
        scope_hints: {
            let raw: Option<String> = row.get(58)?;
            raw.and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok())
                .unwrap_or_default()
        },
        branch_off_dep: row.get::<_, i64>(59)? != 0,
        planned_at: row.get(60)?,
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
            "ALTER TABLE cards ADD COLUMN is_epic INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE cards ADD COLUMN parent_epic_id TEXT REFERENCES cards(id) ON DELETE SET NULL;
             ALTER TABLE cards ADD COLUMN scope_hints_json TEXT;
             ALTER TABLE cards ADD COLUMN branch_off_dep INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE cards ADD COLUMN planned_at INTEGER;

             CREATE TABLE IF NOT EXISTS card_dependencies (
                 card_id TEXT NOT NULL REFERENCES cards(id) ON DELETE CASCADE,
                 depends_on_id TEXT NOT NULL REFERENCES cards(id) ON DELETE CASCADE,
                 position INTEGER NOT NULL DEFAULT 0,
                 PRIMARY KEY (card_id, depends_on_id),
                 CHECK (card_id != depends_on_id)
             );

             CREATE INDEX IF NOT EXISTS idx_card_dependencies_depends_on
                 ON card_dependencies(depends_on_id);
             CREATE INDEX IF NOT EXISTS idx_cards_parent_epic
                 ON cards(parent_epic_id);",
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (8, ?1)",
            params![now_epoch_secs()],
        )?;
    }

    if current < 9 {
        // Ensure v8 epic/DAG columns & table exist even if a pre-merge dev binary stamped version 8
        // with `card_usage_sources` before `main` claimed version 8.
        let has_is_epic: bool = {
            let mut stmt = tx.prepare("PRAGMA table_info(cards)")?;
            let names: Vec<String> = stmt
                .query_map([], |r| r.get::<_, String>(1))?
                .filter_map(Result::ok)
                .collect();
            names.iter().any(|n| n == "is_epic")
        };
        if !has_is_epic {
            tx.execute_batch(
                "ALTER TABLE cards ADD COLUMN is_epic INTEGER NOT NULL DEFAULT 0;
                 ALTER TABLE cards ADD COLUMN parent_epic_id TEXT REFERENCES cards(id) ON DELETE SET NULL;
                 ALTER TABLE cards ADD COLUMN scope_hints_json TEXT;
                 ALTER TABLE cards ADD COLUMN branch_off_dep INTEGER NOT NULL DEFAULT 0;
                 ALTER TABLE cards ADD COLUMN planned_at INTEGER;

                 CREATE TABLE IF NOT EXISTS card_dependencies (
                     card_id TEXT NOT NULL REFERENCES cards(id) ON DELETE CASCADE,
                     depends_on_id TEXT NOT NULL REFERENCES cards(id) ON DELETE CASCADE,
                     position INTEGER NOT NULL DEFAULT 0,
                     PRIMARY KEY (card_id, depends_on_id),
                     CHECK (card_id != depends_on_id)
                 );

                 CREATE INDEX IF NOT EXISTS idx_card_dependencies_depends_on
                     ON card_dependencies(depends_on_id);
                 CREATE INDEX IF NOT EXISTS idx_cards_parent_epic
                     ON cards(parent_epic_id);",
            )?;
        }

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
            "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (9, ?1)",
            params![now_epoch_secs()],
        )?;
    }

    tx.commit()?;
    Ok(())
}

pub const MAX_RECENT_REPO_PATHS: usize = 5;

const SETTING_AUTO_DISPATCH: &str = "auto_dispatch";
const SETTING_AUTO_APPROVE: &str = "auto_approve";
const SETTING_AUTO_APPROVE_ACTOR: &str = "auto_approve_actor";
const SETTING_MAX_WIP: &str = "max_wip";
const SETTING_RECENT_REPO_PATHS: &str = "recent_repo_paths";
const SETTING_VERIFICATION_CONFIG: &str = "verification_config";
const SETTING_PLANNER_CONFIG: &str = "planner_config";
const SETTING_PLANNER_RUN_STATE: &str = "planner_run_state";
const SETTING_MAX_RUNTIME_SECS: &str = "max_runtime_secs";
const SETTING_MAX_IDLE_SECS: &str = "max_idle_secs";
const SETTING_MAX_TOKENS: &str = "max_tokens";
const SETTING_MAX_COST_USD: &str = "max_cost_usd";

/// Normalize a repository folder path for recent-folder display and deduplication:
/// trims whitespace and strips redundant trailing path separators while preserving roots.
pub fn normalize_recent_repo_path(raw: &str) -> Option<String> {
    let mut s = raw.trim();
    if s.is_empty() {
        return None;
    }
    while s.len() > 1 && (s.ends_with('/') || s.ends_with('\\')) {
        let bytes = s.as_bytes();
        if bytes.len() == 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            break;
        }
        s = &s[..s.len() - 1];
    }
    Some(s.to_string())
}

fn push_unique_repo_path(
    out: &mut Vec<String>,
    seen: &mut HashSet<String>,
    raw: &str,
    limit: usize,
) {
    if out.len() >= limit {
        return;
    }
    if let Some(norm) = normalize_recent_repo_path(raw)
        && seen.insert(norm.clone())
    {
        out.push(norm);
    }
}

fn get_recent_repo_paths_in_tx(
    conn: &Connection,
    limit: usize,
) -> Result<Vec<String>, KanbanError> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let mut out: Vec<String> = Vec::with_capacity(limit);
    let mut seen: HashSet<String> = HashSet::with_capacity(limit);

    if let Some(raw_json) = conn
        .query_row(
            "SELECT value FROM board_settings WHERE key = ?1",
            params![SETTING_RECENT_REPO_PATHS],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        && let Ok(stored) = serde_json::from_str::<Vec<String>>(&raw_json)
    {
        for p in stored {
            push_unique_repo_path(&mut out, &mut seen, &p, limit);
        }
    }

    if out.len() < limit {
        let mut stmt = conn.prepare(
            "SELECT repo_path FROM cards
             ORDER BY MAX(created_at, updated_at) DESC, created_at DESC, rowid DESC",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        for row in rows {
            if out.len() >= limit {
                break;
            }
            push_unique_repo_path(&mut out, &mut seen, &row?, limit);
        }
    }

    Ok(out)
}

fn record_recent_repo_path_in_tx(
    tx: &Connection,
    repo_path: &str,
    limit: usize,
    now: i64,
) -> Result<Vec<String>, KanbanError> {
    let Some(norm) = normalize_recent_repo_path(repo_path) else {
        return get_recent_repo_paths_in_tx(tx, limit);
    };
    let existing = get_recent_repo_paths_in_tx(tx, limit)?;
    let mut updated = Vec::with_capacity(limit);
    updated.push(norm.clone());
    for entry in existing {
        if updated.len() >= limit {
            break;
        }
        if entry != norm {
            updated.push(entry);
        }
    }
    let json = serde_json::to_string(&updated)
        .map_err(|e| KanbanError::Other(format!("failed serializing recent_repo_paths: {e}")))?;
    tx.execute(
        "INSERT INTO board_settings (key, value, updated_at)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(key) DO UPDATE SET
            value = excluded.value,
            updated_at = excluded.updated_at",
        params![SETTING_RECENT_REPO_PATHS, json, now],
    )?;
    Ok(updated)
}

fn serialize_opt_scopes(scopes: &[String]) -> Result<Option<String>, KanbanError> {
    if scopes.is_empty() {
        return Ok(None);
    }
    serde_json::to_string(scopes)
        .map(Some)
        .map_err(|e| KanbanError::Other(format!("failed serializing scope_hints: {e}")))
}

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
