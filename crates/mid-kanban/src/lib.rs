pub mod cli;
pub mod config;
pub mod db;
pub mod dispatcher;
pub mod harness;
pub mod model;
pub mod planner;
pub mod resources;
pub mod review;
pub mod service;
pub mod verify;
pub mod worktree;

pub use config::{FactoryConfig, sanitize_host_id};
pub use db::{KanbanStore, now_epoch_secs};
pub use dispatcher::{
    ApproveOutcome, AutoSessionLauncher, DEFAULT_HERDR_SPACE_ID, DEFAULT_IDLE_BLOCK_GRACE,
    DEFAULT_STATUS_CHECK_COOLDOWN, DeleteOutcome, DirectProcessLauncher, DispatchOutcome,
    FactoryDispatcher, HERDR_SPACE_LABEL, HerdrLauncherConfig, HerdrSessionLauncher,
    LaunchedSession, MID_HERDR_ENROLLED_LABEL, MonitorHandle, PlannerDispatchOutcome,
    PreReviewBounceOutcome, PreReviewDispatchOutcome, ReconcileOutcome, SessionLauncher,
    SessionState, SubmitReviewOutcome,
    classify_herdr_terminal_get, classify_herdr_terminal_get_for_card, evaluate_guardrails,
    format_blocked_reason, resolve_herdr_space_id_from_snapshot,
};
pub use harness::{
    ConfigurableHarness, DispatchCommand, HarnessAdapter, HarnessConfig, PromptDelivery,
    agy_trust_settings_json, default_harnesses, render_card_prompt, render_pre_review_prompt,
    render_status_check_prompt,
};
pub use model::{
    ActorKind, BoardSnapshot, Card, CardEvent, CardStatus, CardTelemetry, DEFAULT_MAX_RUNTIME_SECS,
    GuardrailKind, GuardrailOverrides, GuardrailPolicy, GuardrailTrip, KanbanError, KanbanSummary,
    MAX_CONFLICT_RESOLUTION_ROUNDS, NewCardRequest, PragmaStatus, ResourceProfile, ReviewStage,
    SweepOutcome, TelemetryState, UpdateCardRequest, format_guardrail_duration,
};
pub use planner::{
    ApplyPlanOutcome, CardPlanPatch, EpicProgress, PlanCardUpdate, PlanNewCard, PlanSpec,
    PlannerConfig, PlannerRunState, ScheduleReadiness, ScheduledCardEntry, ScopeConflict,
    compute_board_schedule, compute_epic_progress, detect_dependency_cycle, evaluate_card_schedule,
    find_dependents, find_overlapping_scopes, has_unplanned_todo_cards, normalize_scope,
    render_decompose_epic_prompt, render_planner_prompt, same_repo_path, sanitize_id_list,
    sanitize_scopes, single_scope_overlaps,
};
pub use resources::{
    GateDecision, ResourceProbe, ResourceSnapshot, StaticResourceProbe, SystemResourceProbe,
    evaluate_resource_gate,
};
pub use review::{
    MergeReadiness, ReviewCommit, ReviewFileDiff, ReviewFileStat, ReviewPreview,
    collect_review_preview, format_review_summary_for_prompt,
};
pub use service::{BoardService, CardArtifactCleanup};
pub use verify::{
    DEFAULT_MAX_PRE_REVIEW_ROUNDS, DEFAULT_PRE_REVIEW_ROLE, DEFAULT_VERIFY_TIMEOUT_SECS,
    MAX_VERIFY_OUTPUT_BYTES, PreReviewConfig, REPO_FACTORY_CONFIG_FILE, RepoVerificationOverride,
    VerificationCommand, VerificationConfig, VerificationReport, VerificationStepResult,
    check_clean_worktree_step, check_merge_conflicts_step, resolve_verification_config,
    run_verification,
};
pub use worktree::{MergeResult, WorktreeInfo, WorktreeManager};
