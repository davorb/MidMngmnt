pub mod cli;
pub mod config;
pub mod db;
pub mod dispatcher;
pub mod harness;
pub mod model;
pub mod resources;
pub mod service;
pub mod worktree;

pub use config::{FactoryConfig, sanitize_host_id};
pub use db::{KanbanStore, now_epoch_secs};
pub use dispatcher::{
    ApproveOutcome, AutoSessionLauncher, DEFAULT_HERDR_SPACE_ID, DEFAULT_IDLE_BLOCK_GRACE,
    DirectProcessLauncher, DispatchOutcome, FactoryDispatcher, HERDR_SPACE_LABEL,
    HerdrLauncherConfig, HerdrSessionLauncher, LaunchedSession, MID_HERDR_ENROLLED_LABEL,
    MonitorHandle, ReconcileOutcome, SessionLauncher, SessionState, classify_herdr_terminal_get,
    classify_herdr_terminal_get_for_card, format_blocked_reason,
    resolve_herdr_space_id_from_snapshot,
};
pub use harness::{
    ConfigurableHarness, DispatchCommand, HarnessAdapter, HarnessConfig, PromptDelivery,
    agy_trust_settings_json, default_harnesses, render_card_prompt,
};
pub use model::{
    ActorKind, BoardSnapshot, Card, CardEvent, CardStatus, KanbanError, KanbanSummary,
    NewCardRequest, PragmaStatus, ResourceProfile, SweepOutcome, UpdateCardRequest,
};
pub use resources::{
    GateDecision, ResourceProbe, ResourceSnapshot, StaticResourceProbe, SystemResourceProbe,
    evaluate_resource_gate,
};
pub use service::BoardService;
pub use worktree::{MergeResult, WorktreeInfo, WorktreeManager};
