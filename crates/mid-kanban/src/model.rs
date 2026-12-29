use crate::planner::{PlannerConfig, PlannerRunState};
use crate::resources::ResourceSnapshot;
use crate::verify::{VerificationCommand, VerificationConfig, VerificationReport};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;
use thiserror::Error;

/// Strict 4-column Kanban workflow state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CardStatus {
    Todo,
    InProgress,
    InReview,
    Done,
}

/// Default maximum automatic conflict-resolution bounce cycles before escalating to human attention.
pub const MAX_CONFLICT_RESOLUTION_ROUNDS: u32 = 3;

/// Optional automated pre-human review sub-stage for a card.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ReviewStage {
    #[default]
    None,
    /// Passed automated verification; waiting for the second-pass QA/breaker reviewer agent.
    PendingAutoReview,
    /// Second-pass QA/breaker reviewer agent is currently reviewing the card.
    AutoReviewing,
    /// Passed automated gates (and optional pre-human reviewer); ready for human decision.
    ReadyForHuman,
    /// Automated pre-human reviewer found issues and bounced work back (or escalated after max rounds).
    AutoRejected,
    /// Returned to the primary agent to merge `base_branch` and resolve git merge conflicts.
    ResolvingConflicts,
}

impl ReviewStage {
    pub const fn as_str(&self) -> &'static str {
        match self {
            ReviewStage::None => "NONE",
            ReviewStage::PendingAutoReview => "PENDING_AUTO_REVIEW",
            ReviewStage::AutoReviewing => "AUTO_REVIEWING",
            ReviewStage::ReadyForHuman => "READY_FOR_HUMAN",
            ReviewStage::AutoRejected => "AUTO_REJECTED",
            ReviewStage::ResolvingConflicts => "RESOLVING_CONFLICTS",
        }
    }

    pub const fn display_label(&self) -> &'static str {
        match self {
            ReviewStage::None => "NONE",
            ReviewStage::PendingAutoReview => "QA QUEUED",
            ReviewStage::AutoReviewing => "QA REVIEWING",
            ReviewStage::ReadyForHuman => "READY FOR HUMAN",
            ReviewStage::AutoRejected => "QA BOUNCED",
            ReviewStage::ResolvingConflicts => "RESOLVING CONFLICTS",
        }
    }

    pub const fn is_auto_review_active(&self) -> bool {
        matches!(
            self,
            ReviewStage::PendingAutoReview | ReviewStage::AutoReviewing
        )
    }
}

impl fmt::Display for ReviewStage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ReviewStage {
    type Err = KanbanError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_uppercase().as_str() {
            "" | "NONE" => Ok(ReviewStage::None),
            "PENDING_AUTO_REVIEW" | "PENDING-AUTO-REVIEW" => Ok(ReviewStage::PendingAutoReview),
            "AUTO_REVIEWING" | "AUTO-REVIEWING" => Ok(ReviewStage::AutoReviewing),
            "READY_FOR_HUMAN" | "READY-FOR-HUMAN" => Ok(ReviewStage::ReadyForHuman),
            "AUTO_REJECTED" | "AUTO-REJECTED" => Ok(ReviewStage::AutoRejected),
            "RESOLVING_CONFLICTS" | "RESOLVING-CONFLICTS" => Ok(ReviewStage::ResolvingConflicts),
            other => Err(KanbanError::Validation(format!(
                "Invalid review stage '{other}'"
            ))),
        }
    }
}

impl CardStatus {
    pub const ALL: [CardStatus; 4] = [
        CardStatus::Todo,
        CardStatus::InProgress,
        CardStatus::InReview,
        CardStatus::Done,
    ];

    pub const fn as_str(&self) -> &'static str {
        match self {
            CardStatus::Todo => "TODO",
            CardStatus::InProgress => "IN_PROGRESS",
            CardStatus::InReview => "IN_REVIEW",
            CardStatus::Done => "DONE",
        }
    }

    pub const fn display_label(&self) -> &'static str {
        match self {
            CardStatus::Todo => "TODO",
            CardStatus::InProgress => "IN PROGRESS",
            CardStatus::InReview => "IN REVIEW",
            CardStatus::Done => "DONE",
        }
    }
}

impl fmt::Display for CardStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for CardStatus {
    type Err = KanbanError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_uppercase().as_str() {
            "TODO" => Ok(CardStatus::Todo),
            "IN_PROGRESS" | "IN-PROGRESS" | "INPROGRESS" => Ok(CardStatus::InProgress),
            "IN_REVIEW" | "IN-REVIEW" | "INREVIEW" => Ok(CardStatus::InReview),
            "DONE" => Ok(CardStatus::Done),
            other => Err(KanbanError::Validation(format!(
                "Invalid card status '{other}'; expected TODO, IN_PROGRESS, IN_REVIEW, or DONE"
            ))),
        }
    }
}

/// Default active-running wall-clock cap per attempt (60 minutes).
/// Applies ONLY while the session is actively `Running`; `Idle`/`Blocked` time does not count
/// against this cap so waiting agents are never prematurely stopped.
pub const DEFAULT_MAX_RUNTIME_SECS: u64 = 3600;

/// Typed guardrail category recorded when a wall-clock or budget limit trips.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuardrailKind {
    MaxRuntime,
    MaxIdle,
    MaxTokens,
    MaxCost,
}

impl GuardrailKind {
    pub const fn as_str(&self) -> &'static str {
        match self {
            GuardrailKind::MaxRuntime => "max_runtime",
            GuardrailKind::MaxIdle => "max_idle",
            GuardrailKind::MaxTokens => "max_tokens",
            GuardrailKind::MaxCost => "max_cost",
        }
    }

    pub const fn display_label(&self) -> &'static str {
        match self {
            GuardrailKind::MaxRuntime => "MAX RUNTIME",
            GuardrailKind::MaxIdle => "MAX IDLE",
            GuardrailKind::MaxTokens => "MAX TOKENS",
            GuardrailKind::MaxCost => "MAX COST",
        }
    }
}

impl fmt::Display for GuardrailKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for GuardrailKind {
    type Err = KanbanError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "max_runtime" | "runtime" => Ok(GuardrailKind::MaxRuntime),
            "max_idle" | "idle" => Ok(GuardrailKind::MaxIdle),
            "max_tokens" | "tokens" => Ok(GuardrailKind::MaxTokens),
            "max_cost" | "cost" => Ok(GuardrailKind::MaxCost),
            other => Err(KanbanError::Validation(format!(
                "Invalid guardrail kind '{other}'; expected max_runtime, max_idle, max_tokens, or max_cost"
            ))),
        }
    }
}

/// Live execution state bucket used to accumulate per-card duration telemetry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TelemetryState {
    Running,
    Idle,
    Blocked,
}

impl TelemetryState {
    pub const fn as_str(&self) -> &'static str {
        match self {
            TelemetryState::Running => "running",
            TelemetryState::Idle => "idle",
            TelemetryState::Blocked => "blocked",
        }
    }

    pub fn from_db_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "running" => Some(TelemetryState::Running),
            "idle" => Some(TelemetryState::Idle),
            "blocked" => Some(TelemetryState::Blocked),
            _ => None,
        }
    }
}

/// Board-wide default guardrail limits.
///
/// `max_runtime_secs` caps active `Running` time per attempt (default: 60 minutes).
/// `max_idle_secs` caps continuous `Idle`/`Blocked` wait time (default: `None` = unlimited so
/// intentionally idle agents are never interrupted or auto-retried).
/// `max_tokens` and `max_cost_usd` are optional future-ready budget caps (default: `None`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GuardrailPolicy {
    #[serde(default = "default_max_runtime_secs")]
    pub max_runtime_secs: Option<u64>,
    #[serde(default)]
    pub max_idle_secs: Option<u64>,
    #[serde(default)]
    pub max_tokens: Option<u64>,
    #[serde(default)]
    pub max_cost_usd: Option<f64>,
}

const fn default_max_runtime_secs() -> Option<u64> {
    Some(DEFAULT_MAX_RUNTIME_SECS)
}

impl Default for GuardrailPolicy {
    fn default() -> Self {
        Self {
            max_runtime_secs: Some(DEFAULT_MAX_RUNTIME_SECS),
            max_idle_secs: None,
            max_tokens: None,
            max_cost_usd: None,
        }
    }
}

impl GuardrailPolicy {
    /// Resolve effective guardrail limits for a card by overlaying per-card overrides on top of
    /// board defaults. A per-card value of `None` inherits the board default; `Some(0)` (or
    /// `Some(v <= 0.0)` for cost) explicitly disables that cap on the card.
    pub fn resolve_for_overrides(&self, overrides: &GuardrailOverrides) -> GuardrailPolicy {
        GuardrailPolicy {
            max_runtime_secs: resolve_u64_override(
                self.max_runtime_secs,
                overrides.max_runtime_secs,
            ),
            max_idle_secs: resolve_u64_override(self.max_idle_secs, overrides.max_idle_secs),
            max_tokens: resolve_u64_override(self.max_tokens, overrides.max_tokens),
            max_cost_usd: resolve_f64_override(self.max_cost_usd, overrides.max_cost_usd),
        }
    }
}

fn resolve_u64_override(board: Option<u64>, card: Option<u64>) -> Option<u64> {
    match card {
        None => board.filter(|&v| v > 0),
        Some(0) => None,
        Some(v) => Some(v),
    }
}

fn resolve_f64_override(board: Option<f64>, card: Option<f64>) -> Option<f64> {
    match card {
        None => board.filter(|v| v.is_finite() && *v > 0.0),
        Some(v) if !v.is_finite() || v <= 0.0 => None,
        Some(v) => Some(v),
    }
}

/// Optional per-card guardrail overrides.
/// `None` inherits the board-wide default; `Some(0)` / `Some(0.0)` disables that cap for this card.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GuardrailOverrides {
    #[serde(default)]
    pub max_runtime_secs: Option<u64>,
    #[serde(default)]
    pub max_idle_secs: Option<u64>,
    #[serde(default)]
    pub max_tokens: Option<u64>,
    #[serde(default)]
    pub max_cost_usd: Option<f64>,
}

impl GuardrailOverrides {
    pub fn is_empty(&self) -> bool {
        self.max_runtime_secs.is_none()
            && self.max_idle_secs.is_none()
            && self.max_tokens.is_none()
            && self.max_cost_usd.is_none()
    }
}

/// Per-card duration and optional future-ready token/cost telemetry persisted in SQLite.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CardTelemetry {
    /// Cumulative seconds the card spent actively `Running` across all attempts.
    #[serde(default)]
    pub active_secs: u64,
    /// Cumulative seconds the card spent `Idle` (post-turn waiting for user) across all attempts.
    #[serde(default)]
    pub idle_secs: u64,
    /// Cumulative seconds the card spent `Blocked` across all attempts.
    #[serde(default)]
    pub blocked_secs: u64,
    /// Active `Running` seconds elapsed in the current execution attempt (reset on claim/reject/requeue).
    #[serde(default)]
    pub run_active_secs: u64,
    /// Continuous `Idle`/`Blocked` streak seconds in the current non-running wait (reset on `Running`).
    #[serde(default)]
    pub run_idle_secs: u64,
    /// Most recently observed telemetry state while `IN_PROGRESS` (`"running"`, `"idle"`, `"blocked"`).
    #[serde(default)]
    pub last_state: Option<String>,
    /// Epoch seconds of the most recent telemetry accumulation tick.
    #[serde(default)]
    pub last_state_at: Option<i64>,
    /// Cumulative input tokens ingested for this card (from harness transcripts/output or manual usage).
    #[serde(default)]
    pub input_tokens: Option<u64>,
    /// Cumulative output tokens ingested for this card (from harness transcripts/output or manual usage).
    #[serde(default)]
    pub output_tokens: Option<u64>,
    /// Cumulative estimated USD cost ingested for this card (from harness transcripts/output or manual usage).
    #[serde(default)]
    pub cost_usd: Option<f64>,
}

impl CardTelemetry {
    /// Total tracked wall-clock seconds across active, idle, and blocked states.
    pub fn total_tracked_secs(&self) -> u64 {
        self.active_secs
            .saturating_add(self.idle_secs)
            .saturating_add(self.blocked_secs)
    }

    /// Total reported tokens (`input_tokens + output_tokens`), or `None` if neither has been reported.
    pub fn total_tokens(&self) -> Option<u64> {
        match (self.input_tokens, self.output_tokens) {
            (None, None) => None,
            (i, o) => Some(i.unwrap_or(0).saturating_add(o.unwrap_or(0))),
        }
    }
}

/// Structured result produced when a guardrail limit is breached.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuardrailTrip {
    pub kind: GuardrailKind,
    pub limit: String,
    pub observed: String,
    pub reason: String,
}

/// Format a duration in seconds into a compact human-readable string (e.g. `45s`, `12m`, `1h 5m`).
pub fn format_guardrail_duration(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        let mins = secs / 60;
        let rem = secs % 60;
        if rem == 0 {
            format!("{mins}m")
        } else {
            format!("{mins}m {rem}s")
        }
    } else {
        let hours = secs / 3600;
        let mins = (secs % 3600) / 60;
        if mins == 0 {
            format!("{hours}h")
        } else {
            format!("{hours}h {mins}m")
        }
    }
}

/// Optional per-card resource hints used together with host safety floors and `max_wip`.
///
/// When `est_ram_gb` or `est_vram_gb` is `None`, the resource gate relies on host safety
/// floors (`max_cpu_pct`, `min_free_ram_gb`) and hard `max_wip`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResourceProfile {
    #[serde(default = "default_weight")]
    pub weight: u32,
    #[serde(default)]
    pub est_ram_gb: Option<f64>,
    #[serde(default)]
    pub est_vram_gb: Option<f64>,
}

const fn default_weight() -> u32 {
    1
}

impl Default for ResourceProfile {
    fn default() -> Self {
        Self {
            weight: 1,
            est_ram_gb: None,
            est_vram_gb: None,
        }
    }
}

/// Typed actor identity for auditability and mandatory human-only review gates.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum ActorKind {
    Human(String),
    Agent(String),
    System(String),
}

impl ActorKind {
    pub fn human(name: impl Into<String>) -> Self {
        let name = name.into();
        let trimmed = name.trim();
        Self::Human(if trimmed.is_empty() {
            "operator".to_string()
        } else {
            trimmed.to_string()
        })
    }

    pub fn agent(name: impl Into<String>) -> Self {
        let name = name.into();
        let trimmed = name.trim();
        Self::Agent(if trimmed.is_empty() {
            "worker".to_string()
        } else {
            trimmed.to_string()
        })
    }

    pub fn system(name: impl Into<String>) -> Self {
        let name = name.into();
        let trimmed = name.trim();
        Self::System(if trimmed.is_empty() {
            "factory".to_string()
        } else {
            trimmed.to_string()
        })
    }

    pub fn is_human(&self) -> bool {
        matches!(self, ActorKind::Human(_))
    }

    pub fn name(&self) -> &str {
        match self {
            ActorKind::Human(s) | ActorKind::Agent(s) | ActorKind::System(s) => s.as_str(),
        }
    }

    pub fn as_db_string(&self) -> String {
        match self {
            ActorKind::Human(s) => format!("human:{s}"),
            ActorKind::Agent(s) => format!("agent:{s}"),
            ActorKind::System(s) => format!("system:{s}"),
        }
    }

    pub fn parse_actor(raw: &str) -> Result<Self, KanbanError> {
        let trimmed = raw.trim();
        if let Some(rest) = trimmed.strip_prefix("human:") {
            let id = rest.trim();
            if id.is_empty() {
                return Err(KanbanError::Validation(
                    "human actor id cannot be empty".into(),
                ));
            }
            return Ok(ActorKind::Human(id.to_string()));
        }
        if let Some(rest) = trimmed.strip_prefix("agent:") {
            let id = rest.trim();
            if id.is_empty() {
                return Err(KanbanError::Validation(
                    "agent actor id cannot be empty".into(),
                ));
            }
            return Ok(ActorKind::Agent(id.to_string()));
        }
        if let Some(rest) = trimmed.strip_prefix("system:") {
            let id = rest.trim();
            if id.is_empty() {
                return Err(KanbanError::Validation(
                    "system actor id cannot be empty".into(),
                ));
            }
            return Ok(ActorKind::System(id.to_string()));
        }
        Err(KanbanError::Validation(format!(
            "Invalid actor '{raw}'; expected prefix 'human:', 'agent:', or 'system:'"
        )))
    }
}

impl fmt::Display for ActorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.as_db_string())
    }
}

impl FromStr for ActorKind {
    type Err = KanbanError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse_actor(s)
    }
}

/// Core Kanban Software Factory work item stored in per-host SQLite.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Card {
    pub id: String,
    pub host_id: String,
    pub title: String,
    pub spec: String,
    pub repo_path: String,
    pub base_branch: String,
    pub status: CardStatus,
    pub harness: String,
    pub use_worktree: bool,
    pub worktree_path: Option<String>,
    pub branch_name: Option<String>,
    pub resource_profile: ResourceProfile,
    /// Interactive console session ID (e.g. `herdr-core` address like `t12` or `direct:<pid>`).
    pub herdr_session_id: Option<String>,
    /// Underlying agent harness resume ID (e.g. `agy --resume <id>`).
    pub harness_session_id: Option<String>,
    pub lease_owner: Option<String>,
    pub lease_expires_at: Option<i64>,
    pub heartbeat_at: Option<i64>,
    pub retry_count: u32,
    pub max_retries: u32,
    pub needs_human_attention: bool,
    /// True when the active agent on this card is blocked (e.g. waiting for user input/permission).
    #[serde(default)]
    pub is_blocked: bool,
    /// Human-readable reason describing why the card is currently blocked.
    #[serde(default)]
    pub blocked_reason: Option<String>,
    /// Machine-readable blocked category (e.g. `permission`, `question`, `waiting_input`, `auth`, `manual`).
    #[serde(default)]
    pub blocked_kind: Option<String>,
    /// Epoch seconds when the card entered the blocked state.
    #[serde(default)]
    pub blocked_at: Option<i64>,
    /// Optional per-card guardrail overrides (`None` = inherit board default, `Some(0)` = unlimited).
    #[serde(default)]
    pub guardrails: GuardrailOverrides,
    /// Per-card accumulated duration & optional token/cost telemetry.
    #[serde(default)]
    pub telemetry: CardTelemetry,
    /// Guardrail category that paused this card (`max_runtime`, `max_idle`, `max_tokens`, `max_cost`), if any.
    #[serde(default)]
    pub guardrail_kind: Option<String>,
    /// Human-readable reason recorded when a guardrail tripped on this card.
    #[serde(default)]
    pub guardrail_reason: Option<String>,
    /// Explicit vertical display & priority order within the card's status column (smaller = higher priority / top).
    #[serde(default)]
    pub sort_order: i64,
    /// Automated pre-human review stage (for optional QA / breaker second-pass review).
    #[serde(default)]
    pub review_stage: ReviewStage,
    /// Console session ID of the active second-pass automated reviewer agent (kept separate
    /// from `herdr_session_id` so the primary agent can still be resumed on QA rejection).
    #[serde(default)]
    pub reviewer_session_id: Option<String>,
    /// Number of automated pre-human QA rejection rounds completed on this card.
    #[serde(default)]
    pub pre_review_rounds: u32,
    /// Latest verdict summary or findings emitted by the automated pre-human reviewer.
    #[serde(default)]
    pub pre_review_summary: Option<String>,
    /// Primary agent's submission summary stored while awaiting automated pre-human review.
    #[serde(default)]
    pub pending_review_summary: Option<String>,
    /// Optional diff/PR reference stored while awaiting automated pre-human review.
    #[serde(default)]
    pub pending_review_diff_ref: Option<String>,
    /// Optional per-card verification command overrides (layered over board/repo config).
    #[serde(default)]
    pub verification_commands: Option<Vec<VerificationCommand>>,
    /// Human actor (`human:<name>`) who approved this card while it had merge conflicts,
    /// queuing automatic merge completion to `DONE` once conflicts are resolved and verified.
    #[serde(default)]
    pub pending_approval_actor: Option<String>,
    /// Optional approval note persisted alongside `pending_approval_actor`.
    #[serde(default)]
    pub pending_approval_note: Option<String>,
    /// Epoch seconds when the deferred human approval was recorded.
    #[serde(default)]
    pub pending_approval_at: Option<i64>,
    /// Number of conflict-resolution bounce cycles executed on this card.
    #[serde(default)]
    pub conflict_resolution_rounds: u32,
    /// True when this card represents a parent Epic / PRD that should be decomposed into child
    /// cards rather than claimed directly by a worker agent.
    #[serde(default)]
    pub is_epic: bool,
    /// Optional parent epic card ID when this card was decomposed from an epic / PRD.
    #[serde(default)]
    pub parent_epic_id: Option<String>,
    /// Upstream card IDs that must finish (or provide a branch when `branch_off_dep` is true)
    /// before this card can be dispatched.
    #[serde(default)]
    pub depends_on: Vec<String>,
    /// Explicit file, directory, glob, or subsystem scope hints used by the conflict-aware
    /// scheduler to avoid dispatching overlapping cards concurrently (strict until `DONE`).
    #[serde(default)]
    pub scope_hints: Vec<String>,
    /// Optional stacked-branch override: when `true` and exactly one unfinished upstream
    /// dependency already has a git `branch_name`, allows branching off that dependency's branch.
    #[serde(default)]
    pub branch_off_dep: bool,
    /// Epoch seconds when this card was triaged/planned by a planner agent or human (`None` = unplanned).
    #[serde(default)]
    pub planned_at: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
}

impl Card {
    /// Effective working directory for execution (worktree if prepared, otherwise `repo_path`).
    pub fn effective_workdir(&self) -> &str {
        self.worktree_path
            .as_deref()
            .filter(|p| !p.trim().is_empty())
            .unwrap_or(self.repo_path.as_str())
    }

    /// Seconds remaining on the current lease relative to `now_epoch`, if any.
    pub fn lease_remaining_secs(&self, now_epoch: i64) -> Option<i64> {
        self.lease_expires_at.map(|exp| exp - now_epoch)
    }

    /// Returns `true` when a human operator has already approved this card and queued
    /// automatic merge completion once merge conflicts are resolved and verified.
    pub fn has_pending_approval(&self) -> bool {
        self.pending_approval_actor
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
    }
}

/// Append-only audit event recorded for every card transition, heartbeat, failure, or review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardEvent {
    pub id: i64,
    pub card_id: String,
    pub actor: String,
    pub event_type: String,
    pub payload_json: String,
    pub created_at: i64,
}

/// Request payload for creating a new card in `TODO`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewCardRequest {
    pub title: String,
    pub spec: String,
    pub repo_path: String,
    pub base_branch: String,
    pub harness: Option<String>,
    pub use_worktree: Option<bool>,
    #[serde(default)]
    pub resource_profile: ResourceProfile,
    pub max_retries: Option<u32>,
    #[serde(default)]
    pub guardrails: GuardrailOverrides,
    /// Optional per-card verification command overrides (e.g. `cargo test`).
    #[serde(default)]
    pub verification_commands: Option<Vec<VerificationCommand>>,
    /// Mark this card as a parent Epic / PRD rather than a directly dispatchable worker card.
    #[serde(default)]
    pub is_epic: bool,
    /// Optional parent epic card ID.
    #[serde(default)]
    pub parent_epic_id: Option<String>,
    /// Optional upstream dependency card IDs (`depends_on`).
    #[serde(default)]
    pub depends_on: Vec<String>,
    /// Explicit file/directory/module scope hints for conflict-aware scheduling.
    #[serde(default)]
    pub scope_hints: Vec<String>,
    /// Optional stacked-branch override (branch off upstream dependency branch when available).
    #[serde(default)]
    pub branch_off_dep: bool,
    /// If `true`, marks `planned_at = Some(now)` immediately on creation.
    #[serde(default)]
    pub mark_planned: bool,
}

impl NewCardRequest {
    pub fn new(
        title: impl Into<String>,
        spec: impl Into<String>,
        repo_path: impl Into<String>,
    ) -> Self {
        Self {
            title: title.into(),
            spec: spec.into(),
            repo_path: repo_path.into(),
            base_branch: "main".to_string(),
            harness: None,
            use_worktree: Some(true),
            resource_profile: ResourceProfile::default(),
            max_retries: Some(2),
            guardrails: GuardrailOverrides::default(),
            verification_commands: None,
            is_epic: false,
            parent_epic_id: None,
            depends_on: Vec::new(),
            scope_hints: Vec::new(),
            branch_off_dep: false,
            mark_planned: false,
        }
    }
}

/// Partial update payload for mutable card metadata.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UpdateCardRequest {
    pub title: Option<String>,
    pub spec: Option<String>,
    pub repo_path: Option<String>,
    pub base_branch: Option<String>,
    pub harness: Option<String>,
    pub use_worktree: Option<bool>,
    pub resource_profile: Option<ResourceProfile>,
    pub max_retries: Option<u32>,
    #[serde(default)]
    pub guardrails: Option<GuardrailOverrides>,
    #[serde(default)]
    pub verification_commands: Option<Option<Vec<VerificationCommand>>>,
    #[serde(default)]
    pub is_epic: Option<bool>,
    #[serde(default)]
    pub parent_epic_id: Option<Option<String>>,
    #[serde(default)]
    pub depends_on: Option<Vec<String>>,
    #[serde(default)]
    pub scope_hints: Option<Vec<String>>,
    #[serde(default)]
    pub branch_off_dep: Option<bool>,
    #[serde(default)]
    pub planned_at: Option<Option<i64>>,
}

/// Aggregate column & health counters for quick HUD / 3D board rendering.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KanbanSummary {
    pub todo: usize,
    pub in_progress: usize,
    pub in_review: usize,
    pub done: usize,
    #[serde(default)]
    pub blocked: usize,
    pub needs_attention: usize,
    pub active_wip_weight: u32,
    pub total: usize,
}

/// Complete board snapshot returned to UI and CLI `status --json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BoardSnapshot {
    pub host_id: String,
    pub db_path: PathBuf,
    pub summary: KanbanSummary,
    pub cards: Vec<Card>,
    pub recent_events: Vec<CardEvent>,
    pub resources: ResourceSnapshot,
    pub max_wip: usize,
    pub max_cpu_pct: f64,
    pub min_free_ram_gb: f64,
    pub min_free_vram_gb: f64,
    #[serde(default)]
    pub auto_dispatch: bool,
    #[serde(default)]
    pub auto_approve: bool,
    #[serde(default)]
    pub guardrails: GuardrailPolicy,
    #[serde(default)]
    pub verification: VerificationConfig,
    #[serde(default)]
    pub planner: PlannerConfig,
    #[serde(default)]
    pub planner_run: PlannerRunState,
    #[serde(default)]
    pub recent_repo_paths: Vec<String>,
}

impl BoardSnapshot {
    /// Returns a human-readable reason if live host CPU/RAM safety floors currently block
    /// admitting any new card, regardless of how high `max_wip` is configured.
    pub fn resource_gate_denial(&self) -> Option<String> {
        if self.resources.cpu_pct > self.max_cpu_pct {
            return Some(format!(
                "CPU load {:.1}% exceeds cap {:.1}%",
                self.resources.cpu_pct, self.max_cpu_pct
            ));
        }
        if self.resources.free_ram_gb < self.min_free_ram_gb {
            return Some(format!(
                "Free RAM {:.2} GB below floor {:.2} GB",
                self.resources.free_ram_gb, self.min_free_ram_gb
            ));
        }
        None
    }
}

/// Result for each card processed by `sweep_expired_leases`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SweepOutcome {
    pub card_id: String,
    pub previous_owner: Option<String>,
    pub previous_herdr_session_id: Option<String>,
    pub retry_count: u32,
    pub max_retries: u32,
    pub needs_human_attention: bool,
}

/// SQLite connection pragma diagnostics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PragmaStatus {
    pub journal_mode: String,
    pub busy_timeout_ms: i64,
    pub foreign_keys: bool,
}

/// Unified typed error for all Kanban Software Factory operations.
#[derive(Debug, Error)]
pub enum KanbanError {
    #[error("card not found: {0}")]
    NotFound(String),

    #[error("human approval required for '{action}'; rejected non-human actor '{actor}'")]
    HumanApprovalRequired { actor: String, action: String },

    #[error("invalid transition for card {card_id} ({from} -> {to}): {reason}")]
    InvalidTransition {
        card_id: String,
        from: CardStatus,
        to: CardStatus,
        reason: String,
    },

    #[error("lease conflict for card {card_id}: caller '{owner}' does not hold lease (holder: {expected:?})")]
    LeaseConflict {
        card_id: String,
        owner: String,
        expected: Option<String>,
    },

    #[error("WIP limit reached ({active}/{max_wip} cards in progress)")]
    WipLimitReached { active: usize, max_wip: usize },

    #[error("resource gate denied claim: {0}")]
    ResourceGateDenied(String),

    #[error("scheduling deferred{}: {reason}", card_id.as_deref().map(|id| format!(" for {id}")).unwrap_or_default())]
    SchedulingBlocked {
        card_id: Option<String>,
        reason: String,
    },

    #[error("no eligible TODO cards available to claim")]
    NothingToClaim,

    #[error("validation error: {0}")]
    Validation(String),

    #[error("verification gate failed for card {card_id}:\n{}", report.format_bounce_message())]
    VerificationFailed {
        card_id: String,
        summary: String,
        report: Box<VerificationReport>,
    },

    #[error("git worktree error: {0}")]
    Worktree(String),

    #[error("merge conflict merging '{branch_name}' into '{base_branch}'{}: {detail}", format_conflict_files_suffix(files))]
    MergeConflict {
        branch_name: String,
        base_branch: String,
        files: Vec<String>,
        detail: String,
    },

    #[error("harness/session error: {0}")]
    Harness(String),

    #[error("sqlite error: {0}")]
    Database(#[from] rusqlite::Error),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("{0}")]
    Other(String),
}

fn format_conflict_files_suffix(files: &[String]) -> String {
    if files.is_empty() {
        String::new()
    } else {
        format!(" (files: {})", files.join(", "))
    }
}
