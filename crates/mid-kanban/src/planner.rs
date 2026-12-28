use crate::model::{Card, CardStatus};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

/// Board-level configuration for the Planner / Decomposer agent stage.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannerConfig {
    /// When `true`, newly created unplanned `TODO` cards (`planned_at == None`) wait for the
    /// planner agent to triage them (setting `depends_on`, `scope_hints`, `sort_order`, and
    /// optionally decomposing epics) before automatic worker dispatch claims them.
    #[serde(default)]
    pub auto_plan: bool,
    /// Optional harness override for the planner agent (`None` inherits board `default_harness`).
    #[serde(default)]
    pub harness: Option<String>,
    /// Optional custom repository/factory planning instructions appended to planner prompts.
    #[serde(default)]
    pub instructions: String,
}

/// Live & historical state of the board's planner/decomposer agent run, persisted in SQLite
/// `board_settings` so UI, CLI, and `watch` share one consistent view across restarts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannerRunState {
    #[serde(default)]
    pub active: bool,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub target_card_ids: Vec<String>,
    #[serde(default)]
    pub started_at: Option<i64>,
    #[serde(default)]
    pub last_completed_at: Option<i64>,
    #[serde(default)]
    pub last_summary: Option<String>,
    #[serde(default)]
    pub last_error: Option<String>,
}

/// A single scope overlap between a candidate `TODO` card and an active (`IN_PROGRESS` or
/// `IN_REVIEW`) card in the same repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeConflict {
    pub other_card_id: String,
    pub other_title: String,
    pub other_status: CardStatus,
    pub overlapping_scopes: Vec<(String, String)>,
}

/// Conflict-aware DAG scheduling readiness for a `TODO` card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ScheduleReadiness {
    /// Card is eligible to be claimed/dispatched immediately (subject to WIP & resource gates).
    /// When `stacked_base_branch` is `Some((dep_card_id, dep_branch_name))`, `branch_off_dep` is
    /// active and the card's worktree should branch off `dep_branch_name`.
    Ready {
        #[serde(default)]
        stacked_base_branch: Option<(String, String)>,
    },
    /// Parent epic / PRD card; must be decomposed into child cards rather than claimed directly.
    EpicNeedsDecomposition,
    /// Card requires human attention before re-claiming.
    NeedsHumanAttention,
    /// `auto_plan` is enabled and this card has not yet been triaged by the planner (`planned_at == None`).
    AwaitingPlan,
    /// Blocked on one or more unfinished upstream `depends_on` cards.
    WaitingOnDependencies { unfinished: Vec<String> },
    /// Deferred because one or more declared `scope_hints` overlap with an `IN_PROGRESS` or
    /// `IN_REVIEW` card in the same repository (strict until `DONE`).
    ScopeLocked { conflicts: Vec<ScopeConflict> },
}

impl ScheduleReadiness {
    pub fn is_ready(&self) -> bool {
        matches!(self, ScheduleReadiness::Ready { .. })
    }

    pub fn stacked_base_branch(&self) -> Option<(&str, &str)> {
        match self {
            ScheduleReadiness::Ready {
                stacked_base_branch: Some((dep_id, branch)),
            } => Some((dep_id.as_str(), branch.as_str())),
            _ => None,
        }
    }

    pub fn short_label(&self) -> &'static str {
        match self {
            ScheduleReadiness::Ready {
                stacked_base_branch: Some(_),
            } => "READY (STACKED)",
            ScheduleReadiness::Ready {
                stacked_base_branch: None,
            } => "READY",
            ScheduleReadiness::EpicNeedsDecomposition => "EPIC",
            ScheduleReadiness::NeedsHumanAttention => "NEEDS ATTENTION",
            ScheduleReadiness::AwaitingPlan => "AWAITING PLAN",
            ScheduleReadiness::WaitingOnDependencies { .. } => "WAIT DEPS",
            ScheduleReadiness::ScopeLocked { .. } => "SCOPE LOCKED",
        }
    }

    pub fn reason_summary(&self) -> String {
        match self {
            ScheduleReadiness::Ready {
                stacked_base_branch: Some((dep_id, branch)),
            } => format!("Ready (stacked on {dep_id} branch '{branch}')"),
            ScheduleReadiness::Ready {
                stacked_base_branch: None,
            } => "Ready for dispatch".to_string(),
            ScheduleReadiness::EpicNeedsDecomposition => {
                "Parent epic card; decompose into child cards rather than dispatching directly"
                    .to_string()
            }
            ScheduleReadiness::NeedsHumanAttention => {
                "Requires human attention before re-claiming".to_string()
            }
            ScheduleReadiness::AwaitingPlan => {
                "Waiting for planner triage (auto-plan enabled)".to_string()
            }
            ScheduleReadiness::WaitingOnDependencies { unfinished } => {
                format!("Waiting on unfinished dependencies: {}", unfinished.join(", "))
            }
            ScheduleReadiness::ScopeLocked { conflicts } => {
                let parts: Vec<String> = conflicts
                    .iter()
                    .map(|c| {
                        let pairs: Vec<String> = c
                            .overlapping_scopes
                            .iter()
                            .take(2)
                            .map(|(mine, theirs)| {
                                if mine == theirs {
                                    mine.clone()
                                } else {
                                    format!("{mine} ~ {theirs}")
                                }
                            })
                            .collect();
                        format!(
                            "{} [{}] ({})",
                            c.other_card_id,
                            c.other_status.as_str(),
                            pairs.join(", ")
                        )
                    })
                    .collect();
                format!("Scope locked by active card(s): {}", parts.join("; "))
            }
        }
    }
}

/// Schedule inspection row returned by `BoardService::schedule_overview` and CLI `board schedule`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduledCardEntry {
    pub card_id: String,
    pub title: String,
    pub sort_order: i64,
    pub is_epic: bool,
    pub parent_epic_id: Option<String>,
    pub depends_on: Vec<String>,
    pub scope_hints: Vec<String>,
    pub branch_off_dep: bool,
    pub planned_at: Option<i64>,
    pub readiness: ScheduleReadiness,
}

/// Progress rollup for a parent epic across all of its direct child cards.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EpicProgress {
    pub total: usize,
    pub todo: usize,
    pub in_progress: usize,
    pub in_review: usize,
    pub done: usize,
    pub blocked: usize,
}

impl EpicProgress {
    pub fn all_done(&self) -> bool {
        self.total > 0 && self.done == self.total
    }

    pub fn completion_ratio(&self) -> f32 {
        if self.total == 0 {
            0.0
        } else {
            self.done as f32 / self.total as f32
        }
    }
}

/// Structured JSON batch plan applied atomically by `mid-factory board apply-plan`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PlanSpec {
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub create_cards: Vec<PlanNewCard>,
    #[serde(default)]
    pub update_cards: Vec<PlanCardUpdate>,
    /// Ordered list of card IDs (or `temp_id`s from `create_cards`) defining priority order from
    /// top (`0`) of the `TODO` column. Any remaining `TODO` cards not listed keep their relative
    /// order below the listed ones.
    #[serde(default)]
    pub todo_order: Vec<String>,
}

/// Child/sub-task card definition inside a `PlanSpec`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PlanNewCard {
    /// Optional temporary identifier (e.g. `"sub-1"`) usable inside `depends_on`,
    /// `parent_epic_id`, and `todo_order` within the same `PlanSpec`.
    #[serde(default)]
    pub temp_id: Option<String>,
    pub title: String,
    #[serde(default)]
    pub spec: String,
    /// Optional repo path (inherits from `parent_epic_id` or fallback repo when omitted).
    #[serde(default)]
    pub repo_path: Option<String>,
    /// Optional base branch (inherits from `parent_epic_id` or `"main"` when omitted).
    #[serde(default)]
    pub base_branch: Option<String>,
    #[serde(default)]
    pub harness: Option<String>,
    #[serde(default)]
    pub use_worktree: Option<bool>,
    #[serde(default)]
    pub is_epic: bool,
    #[serde(default)]
    pub parent_epic_id: Option<String>,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub scope_hints: Vec<String>,
    #[serde(default)]
    pub branch_off_dep: bool,
    #[serde(default)]
    pub weight: Option<u32>,
    #[serde(default)]
    pub verify_commands: Vec<String>,
}

/// Planning metadata update for an existing card inside a `PlanSpec`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PlanCardUpdate {
    pub card_id: String,
    #[serde(default)]
    pub is_epic: Option<bool>,
    #[serde(default)]
    pub parent_epic_id: Option<String>,
    #[serde(default)]
    pub clear_parent_epic: bool,
    /// When `Some`, replaces the card's `depends_on` list completely.
    #[serde(default)]
    pub depends_on: Option<Vec<String>>,
    /// Additional dependencies appended to the card's `depends_on` list.
    #[serde(default)]
    pub add_depends_on: Vec<String>,
    /// When `Some`, replaces the card's `scope_hints` list completely.
    #[serde(default)]
    pub scope_hints: Option<Vec<String>>,
    #[serde(default)]
    pub branch_off_dep: Option<bool>,
    /// Optional clarifying notes appended to the card's spec.
    #[serde(default)]
    pub spec_append: Option<String>,
    /// Mark this card as planned (`planned_at = now`). Defaults to `true` when omitted in `apply-plan`.
    #[serde(default)]
    pub mark_planned: Option<bool>,
}

/// Result returned after atomically applying a `PlanSpec`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyPlanOutcome {
    pub summary: String,
    pub created_card_ids: Vec<String>,
    pub temp_id_map: BTreeMap<String, String>,
    pub updated_card_ids: Vec<String>,
    pub reordered_todo: bool,
}

/// Direct single-card DAG/epic/scope update request (`board plan-card` / UI Inspector).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardPlanPatch {
    pub is_epic: Option<bool>,
    pub parent_epic_id: Option<Option<String>>,
    pub depends_on: Option<Vec<String>>,
    pub scope_hints: Option<Vec<String>>,
    pub branch_off_dep: Option<bool>,
    pub mark_planned: bool,
    pub clear_planned: bool,
}

/// Normalize a single scope hint string for reliable comparison.
pub fn normalize_scope(raw: &str) -> String {
    let mut s = raw.trim().replace('\\', "/");
    while let Some(stripped) = s.strip_prefix("./") {
        s = stripped.to_string();
    }
    while s.contains("//") {
        s = s.replace("//", "/");
    }
    while s.len() > 1 && s.ends_with('/') {
        s.pop();
    }
    s
}

/// Trim, normalize, drop empties, and deduplicate a list of scope hints preserving order.
pub fn sanitize_scopes(raw: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for item in raw {
        let norm = normalize_scope(&item);
        if norm.is_empty() {
            continue;
        }
        if seen.insert(norm.clone()) {
            out.push(norm);
        }
    }
    out
}

/// Deduplicate card IDs preserving order and dropping blanks.
pub fn sanitize_id_list(raw: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for item in raw {
        let trimmed = item.trim().to_string();
        if trimmed.is_empty() {
            continue;
        }
        if seen.insert(trimmed.clone()) {
            out.push(trimmed);
        }
    }
    out
}

/// Return `true` if two file/directory/glob/subsystem scope hints overlap.
pub fn single_scope_overlaps(a_raw: &str, b_raw: &str) -> bool {
    let a = normalize_scope(a_raw);
    let b = normalize_scope(b_raw);
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a == b {
        return true;
    }
    if is_repo_wide_scope(&a) || is_repo_wide_scope(&b) {
        return true;
    }

    let a_has_glob = a.contains('*') || a.contains('?');
    let b_has_glob = b.contains('*') || b.contains('?');

    match (a_has_glob, b_has_glob) {
        (false, false) => path_contains(&a, &b) || path_contains(&b, &a),
        (true, false) => glob_overlaps_concrete(&a, &b),
        (false, true) => glob_overlaps_concrete(&b, &a),
        (true, true) => {
            let a_prefix = glob_static_dir_prefix(&a);
            let b_prefix = glob_static_dir_prefix(&b);
            if a_prefix.is_empty() || b_prefix.is_empty() {
                return true;
            }
            a_prefix == b_prefix
                || path_contains(&a_prefix, &b_prefix)
                || path_contains(&b_prefix, &a_prefix)
        }
    }
}

fn is_repo_wide_scope(s: &str) -> bool {
    matches!(s, "*" | "**" | "." | "**/*")
}

fn path_contains(dir: &str, target: &str) -> bool {
    target.len() > dir.len()
        && target.starts_with(dir)
        && target.as_bytes()[dir.len()] == b'/'
}

fn glob_static_dir_prefix(pattern: &str) -> String {
    let mut segs = Vec::new();
    for seg in pattern.split('/') {
        if seg.contains('*') || seg.contains('?') {
            break;
        }
        segs.push(seg);
    }
    segs.join("/")
}

fn glob_overlaps_concrete(pattern: &str, concrete: &str) -> bool {
    if glob_matches(pattern, concrete) {
        return true;
    }
    // Also check if `concrete` is an ancestor directory of the glob's static prefix
    // (e.g. concrete="crates/mid-kanban" and pattern="crates/mid-kanban/src/*.rs"),
    // or if pattern is a recursive dir glob ("crates/mid-kanban/**") covering concrete or vice-versa.
    let prefix = glob_static_dir_prefix(pattern);
    if !prefix.is_empty() && (prefix == concrete || path_contains(concrete, &prefix)) {
        return true;
    }
    if let Some(dir_base) = pattern.strip_suffix("/**").or_else(|| pattern.strip_suffix("/*")) {
        let base = normalize_scope(dir_base);
        if !base.is_empty()
            && (base == concrete || path_contains(&base, concrete) || path_contains(concrete, &base))
        {
            return true;
        }
    }
    false
}

/// Glob matcher supporting `*` (single path segment), `**` (any depth), and `?` (single char).
fn glob_matches(pattern: &str, text: &str) -> bool {
    let p_segs: Vec<&str> = pattern.split('/').collect();
    let t_segs: Vec<&str> = text.split('/').collect();
    glob_match_segments(&p_segs, &t_segs)
}

fn glob_match_segments(p: &[&str], t: &[&str]) -> bool {
    match (p.first(), t.first()) {
        (None, None) => true,
        (Some(&"**"), _) => {
            // `**` matches 0 segments or consumes 1 segment and stays on `**`.
            glob_match_segments(&p[1..], t)
                || (!t.is_empty() && glob_match_segments(p, &t[1..]))
        }
        (None, Some(_)) | (Some(_), None) => false,
        (Some(p_head), Some(t_head)) => {
            segment_wildcard_match(p_head, t_head) && glob_match_segments(&p[1..], &t[1..])
        }
    }
}

fn segment_wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti: usize = 0;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }

    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Return all overlapping `(scope_a, scope_b)` pairs between two scope lists.
pub fn find_overlapping_scopes(a: &[String], b: &[String]) -> Vec<(String, String)> {
    let mut overlaps = Vec::new();
    for sa in a {
        for sb in b {
            if single_scope_overlaps(sa, sb) {
                overlaps.push((sa.clone(), sb.clone()));
            }
        }
    }
    overlaps
}

/// Compare two repository paths after trimming trailing slashes (so `/a/b` and `/a/b/` match).
pub fn same_repo_path(a: &str, b: &str) -> bool {
    let na = normalize_scope(a);
    let nb = normalize_scope(b);
    !na.is_empty() && na == nb
}

/// Evaluate DAG, epic, auto-plan, stacked-branch, and strict-until-DONE scope-lock readiness for
/// a single `TODO` card against the complete board snapshot `all_cards`.
pub fn evaluate_card_schedule(
    card: &Card,
    all_cards: &[Card],
    auto_plan_enabled: bool,
    respect_auto_plan: bool,
) -> ScheduleReadiness {
    if card.is_epic {
        return ScheduleReadiness::EpicNeedsDecomposition;
    }
    if card.needs_human_attention {
        return ScheduleReadiness::NeedsHumanAttention;
    }
    if respect_auto_plan && auto_plan_enabled && card.planned_at.is_none() {
        return ScheduleReadiness::AwaitingPlan;
    }

    let by_id: HashMap<&str, &Card> = all_cards.iter().map(|c| (c.id.as_str(), c)).collect();

    // 1. Check upstream `depends_on` edges.
    let mut unfinished_ids: Vec<String> = Vec::new();
    let mut unfinished_cards: Vec<&Card> = Vec::new();
    for dep_id in &card.depends_on {
        match by_id.get(dep_id.as_str()) {
            Some(dep) if dep.status == CardStatus::Done => {}
            Some(dep) => {
                unfinished_ids.push(dep_id.clone());
                unfinished_cards.push(dep);
            }
            None => {
                unfinished_ids.push(dep_id.clone());
            }
        }
    }

    let mut stacked_base_branch: Option<(String, String)> = None;
    if !unfinished_ids.is_empty() {
        // Optional per-card stacked-branch mode: if `branch_off_dep` is true AND there is
        // exactly one unfinished upstream dependency AND that dependency already has a prepared
        // git branch (`branch_name`), allow dispatching stacked off that branch.
        if card.branch_off_dep
            && unfinished_ids.len() == 1
            && unfinished_cards.len() == 1
            && let Some(dep_branch) = unfinished_cards[0]
                .branch_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            stacked_base_branch = Some((unfinished_cards[0].id.clone(), dep_branch.to_string()));
        } else {
            return ScheduleReadiness::WaitingOnDependencies {
                unfinished: unfinished_ids,
            };
        }
    }

    // 2. Strict-until-DONE scope-lock check against all `IN_PROGRESS` and `IN_REVIEW` cards in
    //    the same repository (excluding the single stacked upstream dependency if `branch_off_dep`
    //    is intentionally branching off it).
    if !card.scope_hints.is_empty() {
        let stacked_dep_id = stacked_base_branch.as_ref().map(|(id, _)| id.as_str());
        let mut conflicts = Vec::new();
        for other in all_cards {
            if other.id == card.id {
                continue;
            }
            if !matches!(other.status, CardStatus::InProgress | CardStatus::InReview) {
                continue;
            }
            if stacked_dep_id == Some(other.id.as_str()) {
                continue;
            }
            if other.scope_hints.is_empty() || !same_repo_path(&card.repo_path, &other.repo_path) {
                continue;
            }
            let overlapping = find_overlapping_scopes(&card.scope_hints, &other.scope_hints);
            if !overlapping.is_empty() {
                conflicts.push(ScopeConflict {
                    other_card_id: other.id.clone(),
                    other_title: other.title.clone(),
                    other_status: other.status,
                    overlapping_scopes: overlapping,
                });
            }
        }
        if !conflicts.is_empty() {
            return ScheduleReadiness::ScopeLocked { conflicts };
        }
    }

    ScheduleReadiness::Ready {
        stacked_base_branch,
    }
}

/// Compute the conflict-aware scheduling status for every `TODO` card on the board (in priority order).
pub fn compute_board_schedule(cards: &[Card], auto_plan_enabled: bool) -> Vec<ScheduledCardEntry> {
    let mut todos: Vec<&Card> = cards
        .iter()
        .filter(|c| c.status == CardStatus::Todo)
        .collect();
    todos.sort_by(|a, b| {
        a.sort_order
            .cmp(&b.sort_order)
            .then_with(|| a.created_at.cmp(&b.created_at))
            .then_with(|| a.id.cmp(&b.id))
    });
    todos
        .into_iter()
        .map(|c| ScheduledCardEntry {
            card_id: c.id.clone(),
            title: c.title.clone(),
            sort_order: c.sort_order,
            is_epic: c.is_epic,
            parent_epic_id: c.parent_epic_id.clone(),
            depends_on: c.depends_on.clone(),
            scope_hints: c.scope_hints.clone(),
            branch_off_dep: c.branch_off_dep,
            planned_at: c.planned_at,
            readiness: evaluate_card_schedule(c, cards, auto_plan_enabled, true),
        })
        .collect()
}

/// Compute child-card progress rollup for an epic card.
pub fn compute_epic_progress(epic_id: &str, cards: &[Card]) -> EpicProgress {
    let mut prog = EpicProgress::default();
    for c in cards {
        if c.parent_epic_id.as_deref() == Some(epic_id) {
            prog.total += 1;
            match c.status {
                CardStatus::Todo => prog.todo += 1,
                CardStatus::InProgress => prog.in_progress += 1,
                CardStatus::InReview => prog.in_review += 1,
                CardStatus::Done => prog.done += 1,
            }
            if c.is_blocked {
                prog.blocked += 1;
            }
        }
    }
    prog
}

/// Return all cards that directly list `card_id` in their `depends_on` edges.
pub fn find_dependents<'a>(card_id: &str, cards: &'a [Card]) -> Vec<&'a Card> {
    cards
        .iter()
        .filter(|c| c.depends_on.iter().any(|d| d == card_id))
        .collect()
}

/// Check if setting `card_id`'s dependencies to `proposed_deps` introduces a cycle in the
/// directed graph `u -> v` ("`u` depends on `v`"). Returns `Some(cycle_path)` if cyclic.
pub fn detect_dependency_cycle(
    existing_edges: &HashMap<String, Vec<String>>,
    card_id: &str,
    proposed_deps: &[String],
) -> Option<Vec<String>> {
    for dep in proposed_deps {
        if dep == card_id {
            return Some(vec![card_id.to_string(), dep.clone()]);
        }
        // DFS from `dep` following `existing_edges` to see if `card_id` is reachable.
        let mut stack: Vec<(String, Vec<String>)> = vec![(
            dep.clone(),
            vec![card_id.to_string(), dep.clone()],
        )];
        let mut visited: HashSet<String> = HashSet::new();
        while let Some((curr, path)) = stack.pop() {
            if !visited.insert(curr.clone()) {
                continue;
            }
            if let Some(neighbors) = existing_edges.get(&curr) {
                for next in neighbors {
                    if next == card_id {
                        let mut cyc = path.clone();
                        cyc.push(card_id.to_string());
                        return Some(cyc);
                    }
                    if !visited.contains(next) {
                        let mut next_path = path.clone();
                        next_path.push(next.clone());
                        stack.push((next.clone(), next_path));
                    }
                }
            }
        }
    }
    None
}

/// Return `true` if there is at least one unplanned `TODO` card eligible for auto-planning.
pub fn has_unplanned_todo_cards(cards: &[Card]) -> bool {
    cards
        .iter()
        .any(|c| c.status == CardStatus::Todo && !c.needs_human_attention && c.planned_at.is_none())
}

/// Render the structured prompt for the Board Backlog Planner / Triage agent.
#[allow(clippy::too_many_arguments)]
pub fn render_planner_prompt(
    host_id: &str,
    state_dir: &Path,
    primary_repo: &Path,
    cards: &[Card],
    planner_cfg: &PlannerConfig,
    target_card_ids: &[String],
    plan_file_hint: &Path,
) -> String {
    let state_arg = state_dir.to_string_lossy();
    let plan_file_arg = plan_file_hint.to_string_lossy();

    let mut out = String::new();
    out.push_str("# MidMngmnt Kanban Software Factory — Backlog Planner & Decomposer Agent\n\n");
    out.push_str("You are the **Factory Planner / Technical Architect** for this Kanban board.\n");
    out.push_str("Your job is to read the backlog (`TODO` tickets, epics/PRDs, and active `IN_PROGRESS`/`IN_REVIEW` tickets), inspect the repository structure, and organize the board into a **conflict-aware Task DAG** so worker agents execute work in the safest, fastest, highest-parallelism order with minimal git merge conflicts.\n\n");

    out.push_str(&format!("- **Host:** `{host_id}`\n"));
    out.push_str(&format!("- **Primary Repository:** `{}`\n", primary_repo.display()));
    out.push_str(&format!("- **State Directory:** `{state_arg}`\n"));
    if !target_card_ids.is_empty() {
        out.push_str(&format!(
            "- **Priority Focus Cards:** {}\n",
            target_card_ids
                .iter()
                .map(|id| format!("`{id}`"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    out.push('\n');

    append_board_context(&mut out, cards);

    out.push_str("## Your Planning Objectives\n\n");
    out.push_str("1. **Inspect the repository** (read-only) to identify which exact files, directories, or crates each `TODO` ticket will touch.\n");
    out.push_str("2. **Assign explicit `scope_hints`** to every `TODO` card (e.g. `[\"crates/mid-kanban/src/db.rs\", \"crates/mid-kanban/src/model.rs\"]` or `[\"crates/mid-app/src/kanban_view.rs\"]`). The factory scheduler uses **strict-until-DONE scope locking**: two cards with overlapping scopes in the same repo will NOT run concurrently while one is `IN_PROGRESS` or `IN_REVIEW`, and independent cards will be dispatched in parallel instead.\n");
    out.push_str("3. **Add `depends_on` edges** whenever Card B logically builds on Card A's schema, API, or changes (including depending on an `IN_PROGRESS` or `IN_REVIEW` card if needed). Never create dependency cycles.\n");
    out.push_str("   - By default (`branch_off_dep: false`), dependent cards wait until upstream dependencies are `DONE` (merged cleanly to `main`).\n");
    out.push_str("   - Only set `branch_off_dep: true` when a card has a single upstream dependency that is already `IN_REVIEW` / branched and stacking directly on top of it is genuinely beneficial.\n");
    out.push_str("4. **Decompose Epics / Oversized PRDs**: Any card marked `[EPIC]` without child cards (or any huge multi-subsystem PRD ticket that clearly spans multiple independent deliverables) should be promoted to `is_epic: true` and decomposed into small, independently verifiable child cards with `parent_epic_id`, `depends_on`, `scope_hints`, and targeted `verify_commands`.\n");
    out.push_str("5. **Prioritize `todo_order`**: Order `TODO` cards so unblocked foundation tasks and non-overlapping parallelizable tasks sit at the top of the queue.\n");
    out.push_str("6. **Mark triaged cards planned** (`mark_planned: true`) so `auto_plan` knows they are ready for scheduling.\n\n");

    if !planner_cfg.instructions.trim().is_empty() {
        out.push_str("## Custom Repository Planning Instructions\n\n");
        out.push_str(planner_cfg.instructions.trim());
        out.push_str("\n\n");
    }

    append_planner_apply_instructions(&mut out, host_id, &state_arg, &plan_file_arg);
    out
}

/// Render the structured prompt for decomposing a specific Epic / PRD card into a DAG of child cards.
pub fn render_decompose_epic_prompt(
    host_id: &str,
    state_dir: &Path,
    epic: &Card,
    cards: &[Card],
    planner_cfg: &PlannerConfig,
    plan_file_hint: &Path,
) -> String {
    let state_arg = state_dir.to_string_lossy();
    let plan_file_arg = plan_file_hint.to_string_lossy();

    let mut out = String::new();
    out.push_str("# MidMngmnt Kanban Software Factory — Epic / PRD Decomposer Agent\n\n");
    out.push_str("You are the **Factory Epic Decomposer**.\n");
    out.push_str("Your job is to turn the parent Epic / PRD below into a clean, verifiable **Task DAG** of small child cards with explicit `scope_hints`, `depends_on` edges, and verification commands.\n\n");

    out.push_str(&format!("- **Host:** `{host_id}`\n"));
    out.push_str(&format!("- **Epic Card ID:** `{}`\n", epic.id));
    out.push_str(&format!("- **Epic Title:** {}\n", epic.title));
    out.push_str(&format!("- **Repository:** `{}`\n", epic.repo_path));
    out.push_str(&format!("- **Base Branch:** `{}`\n\n", epic.base_branch));

    out.push_str("## Epic Specification / PRD\n\n");
    if epic.spec.trim().is_empty() {
        out.push_str("(No detailed specification provided; inspect the repository and decompose based on the title and codebase conventions.)\n\n");
    } else {
        out.push_str(epic.spec.trim());
        out.push_str("\n\n");
    }

    let existing_children: Vec<&Card> = cards
        .iter()
        .filter(|c| c.parent_epic_id.as_deref() == Some(epic.id.as_str()))
        .collect();
    if !existing_children.is_empty() {
        out.push_str("## Existing Child Cards of This Epic\n\n");
        for child in existing_children {
            out.push_str(&format!(
                "- `{}` [{}] \"{}\" | deps={:?} | scopes={:?}\n",
                child.id,
                child.status.as_str(),
                child.title,
                child.depends_on,
                child.scope_hints
            ));
        }
        out.push_str("\nDo NOT duplicate work already covered by existing child cards.\n\n");
    }

    append_board_context(&mut out, cards);

    out.push_str("## Decomposition Guidelines\n\n");
    out.push_str(&format!(
        "1. Keep `{}` marked `is_epic: true` and `mark_planned: true`.\n",
        epic.id
    ));
    out.push_str(&format!(
        "2. Create 2 to 8 focused, independently testable child cards with `parent_epic_id: \"{}\"` and clear acceptance criteria in `spec`.\n",
        epic.id
    ));
    out.push_str("3. Give EVERY child card explicit, accurate `scope_hints` (file or directory paths discovered by inspecting the codebase) so independent sub-tasks run in parallel while overlapping sub-tasks serialize safely.\n");
    out.push_str("4. Express ordering constraints via `depends_on` (you may use `temp_id` values like `\"step-1\"`, `\"step-2\"` inside `create_cards`, and reference existing active/pending card IDs on the board if a child depends on them).\n");
    out.push_str("5. Include targeted `verify_commands` (e.g. `[\"cargo test -p my-crate\"]`) on each child card where helpful.\n\n");

    if !planner_cfg.instructions.trim().is_empty() {
        out.push_str("## Custom Repository Planning Instructions\n\n");
        out.push_str(planner_cfg.instructions.trim());
        out.push_str("\n\n");
    }

    append_planner_apply_instructions(&mut out, host_id, &state_arg, &plan_file_arg);
    out
}

fn append_board_context(out: &mut String, cards: &[Card]) {
    let in_progress: Vec<&Card> = cards
        .iter()
        .filter(|c| c.status == CardStatus::InProgress)
        .collect();
    let in_review: Vec<&Card> = cards
        .iter()
        .filter(|c| c.status == CardStatus::InReview)
        .collect();
    let todos: Vec<&Card> = cards
        .iter()
        .filter(|c| c.status == CardStatus::Todo)
        .collect();
    let mut done: Vec<&Card> = cards
        .iter()
        .filter(|c| c.status == CardStatus::Done)
        .collect();
    done.sort_by_key(|a| std::cmp::Reverse(a.updated_at));
    done.truncate(10);

    out.push_str("## Current Board State\n\n");

    out.push_str(&format!("### Active IN_PROGRESS ({})\n", in_progress.len()));
    if in_progress.is_empty() {
        out.push_str("- (none)\n");
    } else {
        for c in in_progress {
            format_card_context_line(out, c, cards, true);
        }
    }
    out.push('\n');

    out.push_str(&format!("### Pending Review IN_REVIEW ({})\n", in_review.len()));
    if in_review.is_empty() {
        out.push_str("- (none)\n");
    } else {
        for c in in_review {
            format_card_context_line(out, c, cards, true);
        }
    }
    out.push('\n');

    out.push_str(&format!("### Backlog TODO ({})\n", todos.len()));
    if todos.is_empty() {
        out.push_str("- (none)\n");
    } else {
        for c in todos {
            format_card_context_line(out, c, cards, true);
        }
    }
    out.push('\n');

    if !done.is_empty() {
        out.push_str(&format!("### Recent DONE (last {})\n", done.len()));
        for c in done {
            out.push_str(&format!("- `{}` \"{}\" (scopes={:?})\n", c.id, c.title, c.scope_hints));
        }
        out.push('\n');
    }
}

fn format_card_context_line(out: &mut String, c: &Card, all_cards: &[Card], include_spec: bool) {
    let mut tags = Vec::new();
    if c.is_epic {
        let prog = compute_epic_progress(&c.id, all_cards);
        tags.push(format!("EPIC {}/{}", prog.done, prog.total));
    }
    if let Some(ref epic_id) = c.parent_epic_id {
        tags.push(format!("parent={epic_id}"));
    }
    if c.status == CardStatus::Todo && c.planned_at.is_none() {
        tags.push("UNPLANNED".to_string());
    }
    if c.branch_off_dep {
        tags.push("STACKED".to_string());
    }
    if c.is_blocked {
        tags.push("BLOCKED".to_string());
    }
    if c.needs_human_attention {
        tags.push("ATTENTION".to_string());
    }
    let tag_str = if tags.is_empty() {
        String::new()
    } else {
        format!(" [{}]", tags.join(" | "))
    };
    let branch_str = c
        .branch_name
        .as_deref()
        .map(|b| format!(" | branch=`{b}`"))
        .unwrap_or_default();

    out.push_str(&format!(
        "- `{}` (#{}) **{}**{} | repo=`{}`{} | deps={:?} | scopes={:?}\n",
        c.id,
        c.sort_order + 1,
        c.title,
        tag_str,
        c.repo_path,
        branch_str,
        c.depends_on,
        c.scope_hints
    ));
    if include_spec && !c.spec.trim().is_empty() {
        let snippet: String = c.spec.trim().chars().take(600).collect();
        let ellipsis = if c.spec.trim().chars().count() > 600 {
            "..."
        } else {
            ""
        };
        for line in snippet.lines() {
            out.push_str(&format!("  > {line}\n"));
        }
        if !ellipsis.is_empty() {
            out.push_str("  > ...\n");
        }
    }
}

fn append_planner_apply_instructions(
    out: &mut String,
    host_id: &str,
    state_arg: &str,
    plan_file_arg: &str,
) {
    out.push_str("## How to Apply Your Plan (Required)\n\n");
    out.push_str("**IMPORTANT:** Do **NOT** modify repository source files or make git commits. You are planning the Kanban board only.\n\n");
    out.push_str(&format!(
        "Write a JSON plan file to `{plan_file_arg}` with the following schema:\n\n"
    ));
    out.push_str("```json\n");
    out.push_str(r#"{
  "summary": "Concise summary of dependencies, scopes, ordering, and any decomposed cards.",
  "create_cards": [
    {
      "temp_id": "sub-1",
      "title": "Short imperative card title",
      "spec": "Clear specification and verifiable acceptance criteria.",
      "parent_epic_id": "card-epic-id",
      "depends_on": [],
      "scope_hints": ["crates/example/src/file.rs"],
      "branch_off_dep": false,
      "verify_commands": ["cargo test -p example"]
    }
  ],
  "update_cards": [
    {
      "card_id": "card-existing-id",
      "is_epic": false,
      "depends_on": ["sub-1"],
      "scope_hints": ["crates/example/src/other.rs"],
      "branch_off_dep": false,
      "mark_planned": true
    }
  ],
  "todo_order": ["sub-1", "card-existing-id"]
}"#);
    out.push_str("\n```\n\n");
    out.push_str("Then apply the plan atomically with:\n\n");
    out.push_str("```bash\n");
    out.push_str(&format!(
        "mid-factory --state-dir \"{state_arg}\" --host-id \"{host_id}\" board apply-plan --file \"{plan_file_arg}\" --actor \"agent:planner\"\n"
    ));
    out.push_str("```\n\n");
    out.push_str("If no card updates or creations are needed, finalize the planner run cleanly with:\n\n");
    out.push_str("```bash\n");
    out.push_str(&format!(
        "mid-factory --state-dir \"{state_arg}\" --host-id \"{host_id}\" board planner-complete --actor \"agent:planner\" --summary \"<concise explanation>\"\n"
    ));
    out.push_str("```\n");
}
