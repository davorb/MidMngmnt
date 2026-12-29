use crate::hud::HudAction;
use egui::{
    Align2, Color32, Context, CornerRadius, FontId, Frame, Margin, Pos2, Rect, RichText,
    ScrollArea, Stroke, TextEdit, Vec2,
};
use mid_core::AgentSession;
use mid_kanban::{
    BoardSnapshot, Card, CardEvent, CardPlanPatch, CardStatus, GuardrailOverrides, GuardrailPolicy,
    MAX_RECENT_REPO_PATHS, MergeReadiness, NewCardRequest, PlannerConfig, PreReviewConfig,
    ResourceProfile, ReviewFileDiff, ReviewPreview, ReviewStage, ScheduleReadiness,
    VerificationCommand, VerificationConfig, VerificationReport, compute_epic_progress,
    evaluate_card_schedule, find_dependents, format_guardrail_duration, normalize_recent_repo_path,
    now_epoch_secs,
};

// Retro corporate-slate palette matching `terminal_view.rs` & `hud.rs`.
const CHROME_BG: Color32 = Color32::from_rgb(9, 12, 16);
const HEADER_BG: Color32 = Color32::from_rgb(13, 18, 24);
const COLUMN_BG: Color32 = Color32::from_rgb(14, 19, 25);
const CARD_BG: Color32 = Color32::from_rgb(20, 27, 35);
const CARD_BG_SELECTED: Color32 = Color32::from_rgb(26, 40, 56);
const CARD_BG_BLOCKED: Color32 = Color32::from_rgb(66, 20, 22);
const CARD_BG_BLOCKED_SELECTED: Color32 = Color32::from_rgb(92, 26, 30);
const INSPECTOR_BG: Color32 = Color32::from_rgb(13, 18, 24);
const MODAL_BG: Color32 = Color32::from_rgb(12, 18, 24);
const BORDER_SUBTLE: Color32 = Color32::from_rgb(38, 50, 62);
const BORDER_SLATE: Color32 = Color32::from_rgb(76, 98, 112);
const TEXT_BRIGHT: Color32 = Color32::from_rgb(234, 241, 240);
const TEXT_SECONDARY: Color32 = Color32::from_rgb(174, 190, 196);
const TEXT_MUTED: Color32 = Color32::from_rgb(120, 138, 148);
const COL_TODO: Color32 = Color32::from_rgb(96, 165, 250);
const COL_PROG: Color32 = Color32::from_rgb(242, 194, 78);
const COL_REV: Color32 = Color32::from_rgb(176, 132, 248);
const COL_DONE: Color32 = Color32::from_rgb(82, 224, 134);
const COL_RED: Color32 = Color32::from_rgb(244, 96, 86);
const COL_RED_SOFT: Color32 = Color32::from_rgb(252, 178, 172);
const COL_PHOSPHOR: Color32 = Color32::from_rgb(126, 246, 168);
const COL_EPIC: Color32 = Color32::from_rgb(56, 212, 232);
const COL_LOCKED: Color32 = Color32::from_rgb(245, 146, 62);
const DIFF_ADD_BG: Color32 = Color32::from_rgb(14, 38, 24);
const DIFF_ADD_FG: Color32 = Color32::from_rgb(138, 244, 168);
const DIFF_DEL_BG: Color32 = Color32::from_rgb(46, 17, 20);
const DIFF_DEL_FG: Color32 = Color32::from_rgb(252, 152, 146);
const DIFF_HUNK_BG: Color32 = Color32::from_rgb(22, 26, 44);
const DIFF_HUNK_FG: Color32 = Color32::from_rgb(168, 186, 252);
const DIFF_META_FG: Color32 = Color32::from_rgb(120, 172, 214);

const HARNESS_PRESETS: [&str; 4] = ["agy", "claude", "codex", "mock"];
pub const MAX_UI_WIP_LIMIT: usize = 99;
const DRAG_START_THRESHOLD: f32 = 5.0;
const CARD_GAP: f32 = 6.0;

/// Parse and validate a user-entered WIP limit string (`1..=MAX_UI_WIP_LIMIT`).
pub fn parse_wip_limit_input(raw: &str) -> Result<usize, String> {
    let trimmed = raw.trim();
    match trimmed.parse::<usize>() {
        Ok(v) if (1..=MAX_UI_WIP_LIMIT).contains(&v) => Ok(v),
        Ok(0) => Err("WIP limit must be at least 1.".to_string()),
        Ok(_) => Err(format!("WIP limit must be at most {MAX_UI_WIP_LIMIT}.")),
        Err(_) => Err("WIP limit must be a positive integer.".to_string()),
    }
}

/// Form state for the Create-Card modal inside the full-screen Kanban workspace.
#[derive(Debug, Clone)]
pub struct CreateCardForm {
    pub title: String,
    pub spec: String,
    pub repo_path: String,
    pub base_branch: String,
    pub harness: String,
    pub use_worktree: bool,
    pub weight_str: String,
    pub est_ram_gb_str: String,
    pub est_vram_gb_str: String,
    pub max_runtime_mins_str: String,
    pub max_idle_mins_str: String,
    pub max_tokens_str: String,
    pub max_cost_usd_str: String,
    pub verify_commands_text: String,
    pub is_epic: bool,
    pub parent_epic_id: String,
    pub depends_on_text: String,
    pub scope_hints_text: String,
    pub branch_off_dep: bool,
    pub validation_error: Option<String>,
}

impl Default for CreateCardForm {
    fn default() -> Self {
        let default_repo = std::env::current_dir()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|_| ".".to_string());
        Self {
            title: String::new(),
            spec: String::new(),
            repo_path: default_repo,
            base_branch: "main".to_string(),
            harness: "agy".to_string(),
            use_worktree: true,
            weight_str: "1".to_string(),
            est_ram_gb_str: String::new(),
            est_vram_gb_str: String::new(),
            max_runtime_mins_str: String::new(),
            max_idle_mins_str: String::new(),
            max_tokens_str: String::new(),
            max_cost_usd_str: String::new(),
            verify_commands_text: String::new(),
            is_epic: false,
            parent_epic_id: String::new(),
            depends_on_text: String::new(),
            scope_hints_text: String::new(),
            branch_off_dep: false,
            validation_error: None,
        }
    }
}

impl CreateCardForm {
    pub fn reset_keeping_repo(&mut self) {
        let repo = if self.repo_path.trim().is_empty() {
            Self::default().repo_path
        } else {
            self.repo_path.clone()
        };
        *self = Self::default();
        self.repo_path = repo;
    }

    pub fn try_build_request(&mut self) -> Option<NewCardRequest> {
        let title = self.title.trim();
        if title.is_empty() {
            self.validation_error = Some("Card title is required.".to_string());
            return None;
        }
        let repo = self.repo_path.trim();
        if repo.is_empty() {
            self.validation_error = Some("Repository path is required.".to_string());
            return None;
        }
        let weight = match self.weight_str.trim().parse::<u32>() {
            Ok(w) if w >= 1 => w,
            _ => {
                self.validation_error = Some("Weight must be a positive integer (>= 1).".to_string());
                return None;
            }
        };
        let est_ram_gb = if self.est_ram_gb_str.trim().is_empty() {
            None
        } else {
            match self.est_ram_gb_str.trim().parse::<f64>() {
                Ok(v) if v >= 0.0 => Some(v),
                _ => {
                    self.validation_error =
                        Some("Estimated RAM GB must be a valid non-negative number.".to_string());
                    return None;
                }
            }
        };
        let est_vram_gb = if self.est_vram_gb_str.trim().is_empty() {
            None
        } else {
            match self.est_vram_gb_str.trim().parse::<f64>() {
                Ok(v) if v >= 0.0 => Some(v),
                _ => {
                    self.validation_error =
                        Some("Estimated VRAM GB must be a valid non-negative number.".to_string());
                    return None;
                }
            }
        };
        let max_runtime_secs = match parse_optional_minutes_override(&self.max_runtime_mins_str) {
            Ok(v) => v,
            Err(err) => {
                self.validation_error = Some(format!("Max runtime (min): {err}"));
                return None;
            }
        };
        let max_idle_secs = match parse_optional_minutes_override(&self.max_idle_mins_str) {
            Ok(v) => v,
            Err(err) => {
                self.validation_error = Some(format!("Max idle (min): {err}"));
                return None;
            }
        };
        let max_tokens = match parse_optional_u64_override(&self.max_tokens_str) {
            Ok(v) => v,
            Err(err) => {
                self.validation_error = Some(format!("Max tokens: {err}"));
                return None;
            }
        };
        let max_cost_usd = match parse_optional_cost_override(&self.max_cost_usd_str) {
            Ok(v) => v,
            Err(err) => {
                self.validation_error = Some(format!("Max cost USD: {err}"));
                return None;
            }
        };
        let base_branch = if self.base_branch.trim().is_empty() {
            "main".to_string()
        } else {
            self.base_branch.trim().to_string()
        };
        let harness = if self.harness.trim().is_empty() {
            None
        } else {
            Some(self.harness.trim().to_string())
        };

        let parsed_verify_cmds: Vec<VerificationCommand> = self
            .verify_commands_text
            .lines()
            .filter_map(VerificationCommand::parse_spec)
            .collect();
        let parent_epic_id = {
            let trimmed = self.parent_epic_id.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        };
        let depends_on = parse_list_field(&self.depends_on_text);
        let scope_hints = parse_list_field(&self.scope_hints_text);

        self.validation_error = None;
        Some(NewCardRequest {
            title: title.to_string(),
            spec: self.spec.trim().to_string(),
            repo_path: repo.to_string(),
            base_branch,
            harness,
            use_worktree: Some(self.use_worktree),
            resource_profile: ResourceProfile {
                weight,
                est_ram_gb,
                est_vram_gb,
            },
            max_retries: Some(2),
            guardrails: GuardrailOverrides {
                max_runtime_secs,
                max_idle_secs,
                max_tokens,
                max_cost_usd,
            },
            verification_commands: (!parsed_verify_cmds.is_empty()).then_some(parsed_verify_cmds),
            is_epic: self.is_epic,
            parent_epic_id,
            depends_on,
            scope_hints,
            branch_off_dep: self.branch_off_dep,
            mark_planned: false,
        })
    }
}

fn parse_list_field(raw: &str) -> Vec<String> {
    raw.split([',', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Form state for the Planner / Decomposer configuration modal.
#[derive(Debug, Clone, Default)]
pub struct PlannerConfigForm {
    pub auto_plan: bool,
    pub harness: String,
    pub instructions: String,
}

impl PlannerConfigForm {
    pub fn from_config(cfg: &PlannerConfig) -> Self {
        Self {
            auto_plan: cfg.auto_plan,
            harness: cfg
                .harness
                .clone()
                .unwrap_or_else(|| "inherit".to_string()),
            instructions: cfg.instructions.clone(),
        }
    }

    pub fn build_config(&self) -> PlannerConfig {
        let harness = {
            let h = self.harness.trim();
            if h.is_empty() || h.eq_ignore_ascii_case("inherit") {
                None
            } else {
                Some(h.to_string())
            }
        };
        PlannerConfig {
            auto_plan: self.auto_plan,
            harness,
            instructions: self.instructions.trim().to_string(),
        }
    }
}

/// Parse an optional minutes input (`""` => inherit `None`, `"0"` => explicit unlimited `Some(0)`,
/// positive integer `N` => `Some(N * 60)`).
pub fn parse_optional_minutes_override(raw: &str) -> Result<Option<u64>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    match trimmed.parse::<u64>() {
        Ok(0) => Ok(Some(0)),
        Ok(mins) => Ok(Some(mins.saturating_mul(60))),
        Err(_) => Err("enter blank (board default), 0 (unlimited), or minutes".to_string()),
    }
}

/// Parse an optional integer token cap (`""` => inherit `None`, `"0"` => explicit unlimited `Some(0)`,
/// positive integer `N` => `Some(N)`).
pub fn parse_optional_u64_override(raw: &str) -> Result<Option<u64>, String> {
    let trimmed = raw.trim().replace([',', '_'], "");
    if trimmed.is_empty() {
        return Ok(None);
    }
    match trimmed.parse::<u64>() {
        Ok(v) => Ok(Some(v)),
        Err(_) => Err("enter blank (board default), 0 (unlimited), or token count".to_string()),
    }
}

/// Parse an optional USD cost cap (`""` => inherit `None`, `"0"` => explicit unlimited `Some(0.0)`,
/// positive float `N` => `Some(N)`). Accepts an optional leading `$`.
pub fn parse_optional_cost_override(raw: &str) -> Result<Option<f64>, String> {
    let trimmed = raw.trim().trim_start_matches('$').trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    match trimmed.parse::<f64>() {
        Ok(v) if v.is_finite() && v >= 0.0 => Ok(Some(v)),
        _ => Err("enter blank (board default), 0 (unlimited), or USD amount (e.g. 2.50)".to_string()),
    }
}

/// Editable row for a single verification command in the Gate Config modal.
#[derive(Debug, Clone)]
pub struct GateCommandDraft {
    pub name: String,
    pub command: String,
    pub timeout_secs_str: String,
}

/// Form state for the board-level Verification Gate & Pre-Human Reviewer settings modal.
#[derive(Debug, Clone)]
pub struct GateConfigForm {
    pub require_clean_worktree: bool,
    pub commands: Vec<GateCommandDraft>,
    pub pre_review_enabled: bool,
    pub pre_review_harness: String,
    pub pre_review_role: String,
    pub pre_review_instructions: String,
    pub pre_review_max_rounds_str: String,
    pub validation_error: Option<String>,
}

impl Default for GateConfigForm {
    fn default() -> Self {
        Self::from_config(&VerificationConfig::default())
    }
}

impl GateConfigForm {
    pub fn from_config(cfg: &VerificationConfig) -> Self {
        Self {
            require_clean_worktree: cfg.require_clean_worktree,
            commands: cfg
                .commands
                .iter()
                .map(|c| GateCommandDraft {
                    name: c.name.clone(),
                    command: c.command.clone(),
                    timeout_secs_str: c.timeout_secs.to_string(),
                })
                .collect(),
            pre_review_enabled: cfg.pre_review.enabled,
            pre_review_harness: cfg
                .pre_review
                .harness
                .clone()
                .unwrap_or_else(|| "inherit".to_string()),
            pre_review_role: cfg.pre_review.role.clone(),
            pre_review_instructions: cfg.pre_review.instructions.clone(),
            pre_review_max_rounds_str: cfg.pre_review.max_rounds.to_string(),
            validation_error: None,
        }
    }

    pub fn try_build_config(&mut self) -> Option<VerificationConfig> {
        let mut cmds = Vec::new();
        for (idx, row) in self.commands.iter().enumerate() {
            let cmd_str = row.command.trim();
            if cmd_str.is_empty() {
                continue;
            }
            let timeout_secs = match row.timeout_secs_str.trim().parse::<u64>() {
                Ok(v) if v >= 1 => v,
                _ => {
                    self.validation_error = Some(format!(
                        "Command #{} timeout must be a positive integer (seconds).",
                        idx + 1
                    ));
                    return None;
                }
            };
            let name = if row.name.trim().is_empty() {
                format!("check-{}", idx + 1)
            } else {
                row.name.trim().to_string()
            };
            cmds.push(VerificationCommand {
                name,
                command: cmd_str.to_string(),
                timeout_secs,
            });
        }

        let max_rounds = match self.pre_review_max_rounds_str.trim().parse::<u32>() {
            Ok(v) if (1..=10).contains(&v) => v,
            _ => {
                self.validation_error =
                    Some("Pre-review max rounds must be between 1 and 10.".to_string());
                return None;
            }
        };

        let harness = {
            let h = self.pre_review_harness.trim();
            if h.is_empty() || h.eq_ignore_ascii_case("inherit") {
                None
            } else {
                Some(h.to_string())
            }
        };
        let role = if self.pre_review_role.trim().is_empty() {
            "qa-breaker".to_string()
        } else {
            self.pre_review_role.trim().to_string()
        };

        self.validation_error = None;
        Some(VerificationConfig {
            require_clean_worktree: self.require_clean_worktree,
            commands: cmds,
            pre_review: PreReviewConfig {
                enabled: self.pre_review_enabled,
                harness,
                role,
                instructions: self.pre_review_instructions.trim().to_string(),
                max_rounds,
            },
        })
    }
}

/// Active drag-and-drop state while reordering a card vertically within its column.
#[derive(Debug, Clone, PartialEq)]
pub struct KanbanCardDrag {
    pub card_id: String,
    pub status: CardStatus,
    pub origin_index: usize,
    pub target_index: usize,
    pub insertion_slot: usize,
    /// Offset from the dragged card's top-left corner to the initial press position.
    pub grab_offset: Vec2,
    /// Size of the dragged card used to render the floating drag ghost.
    pub card_size: Vec2,
}

/// Compute the insertion gap index in `0..=card_rects.len()` for a vertical drag at `pointer_y`.
/// Gap `0` is above the first card, gap `k` is between card `k-1` and card `k`, and
/// gap `card_rects.len()` is below the last card.
pub fn compute_insertion_slot(pointer_y: f32, card_rects: &[Rect]) -> usize {
    for (idx, rect) in card_rects.iter().enumerate() {
        if pointer_y <= rect.center().y {
            return idx;
        }
    }
    card_rects.len()
}

/// Convert `(origin_index, insertion_slot)` into the final 0-based `target_index`
/// after removing the card from `origin_index` and re-inserting it at `insertion_slot`.
pub fn target_index_from_insertion_slot(
    origin_index: usize,
    insertion_slot: usize,
    len: usize,
) -> usize {
    if len == 0 {
        return 0;
    }
    let slot = insertion_slot.min(len);
    let raw = if slot > origin_index { slot - 1 } else { slot };
    raw.min(len - 1)
}

/// Compute the screen-space Y coordinate at which to draw the horizontal drop indicator bar.
pub fn insertion_indicator_y(
    insertion_slot: usize,
    card_rects: &[Rect],
    card_gap: f32,
) -> Option<f32> {
    if card_rects.is_empty() {
        return None;
    }
    let slot = insertion_slot.min(card_rects.len());
    let y = if slot == 0 {
        card_rects[0].top() - card_gap * 0.45
    } else if slot >= card_rects.len() {
        card_rects[card_rects.len() - 1].bottom() + card_gap * 0.45
    } else {
        (card_rects[slot - 1].bottom() + card_rects[slot].top()) * 0.5
    };
    Some(y)
}

/// Keyboard scroll commands routed to the hovered or active Kanban pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KanbanScrollCommand {
    PageUp,
    PageDown,
    Home,
    End,
}

/// Persistent UI state for the full-screen inspected Wall Kanban Board overlay.
#[derive(Debug, Clone, Default)]
pub struct KanbanUiState {
    pub selected_card_id: Option<String>,
    pub create_modal_open: bool,
    pub create_form: CreateCardForm,
    pub guardrails_modal_open: bool,
    pub guardrails_runtime_mins_input: String,
    pub guardrails_idle_mins_input: String,
    pub guardrails_tokens_input: String,
    pub guardrails_cost_usd_input: String,
    pub guardrails_error: Option<String>,
    pub gate_config_modal_open: bool,
    pub gate_config_form: GateConfigForm,
    pub planner_modal_open: bool,
    pub planner_config_form: PlannerConfigForm,
    pub plan_edit_card_id: Option<String>,
    pub plan_edit_deps_text: String,
    pub plan_edit_scopes_text: String,
    pub plan_edit_parent_epic: String,
    pub plan_edit_branch_off_dep: bool,
    pub confirm_delete_card_id: Option<String>,
    pub review_surface_open: bool,
    pub review_selected_commit: Option<String>,
    pub review_selected_file: Option<String>,
    pub review_expanded_verify_step: Option<usize>,
    pub wip_edit_active: bool,
    pub wip_edit_just_opened: bool,
    pub wip_limit_input: String,
    pub approve_note: String,
    pub reject_note: String,
    pub reject_validation_error: Option<String>,
    pub last_status_banner: Option<String>,
    pub active_drag: Option<KanbanCardDrag>,
    pub scroll_selected_into_view: bool,
    pub repo_dropdown_open: bool,
    pub repo_picker_in_flight: bool,
    pub recent_repo_paths: Vec<String>,
    pub repo_path_manually_set: bool,
    #[cfg(test)]
    pub last_card_rects: std::collections::HashMap<String, Rect>,
    #[cfg(test)]
    pub last_column_rects: std::collections::HashMap<CardStatus, Rect>,
    #[cfg(test)]
    pub last_column_scroll_offsets: std::collections::HashMap<CardStatus, f32>,
    #[cfg(test)]
    pub last_column_viewport_rects: std::collections::HashMap<CardStatus, Rect>,
    #[cfg(test)]
    pub last_delete_btn_rects: std::collections::HashMap<String, Rect>,
    #[cfg(test)]
    pub last_repo_text_rect: Option<Rect>,
    #[cfg(test)]
    pub last_repo_dropdown_toggle_rect: Option<Rect>,
    #[cfg(test)]
    pub last_repo_dropdown_item_rects: Vec<(String, Rect)>,
    #[cfg(test)]
    pub last_repo_browse_rect: Option<Rect>,
}

impl KanbanUiState {
    /// Open the Create New Factory Card modal, seeding `repo_path` from the board's most recent
    /// repository folder unless the user has already chosen one in this session.
    pub fn open_create_modal(&mut self, snapshot: Option<&BoardSnapshot>) {
        self.create_modal_open = true;
        self.repo_dropdown_open = false;
        self.create_form.validation_error = None;
        if !self.repo_path_manually_set
            && let Some(most_recent) =
                collect_recent_repo_folders(snapshot, &self.recent_repo_paths, "")
                    .into_iter()
                    .next()
        {
            self.create_form.repo_path = most_recent;
        }
    }

    /// Close the Create New Factory Card modal and any open repository dropdown.
    pub fn close_create_modal(&mut self) {
        self.create_modal_open = false;
        self.repo_dropdown_open = false;
    }

    /// Prepend `repo_path` into the in-session recent repository folder list (deduplicated, max 5).
    pub fn record_recent_repo_path(&mut self, repo_path: &str) {
        let Some(norm) = normalize_recent_repo_path(repo_path) else {
            return;
        };
        self.recent_repo_paths.retain(|p| p != &norm);
        self.recent_repo_paths.insert(0, norm);
        self.recent_repo_paths.truncate(MAX_RECENT_REPO_PATHS);
    }
}

/// Collect up to `MAX_RECENT_REPO_PATHS` (5) distinct recent repository folders (newest first),
/// merging in-session selections, board-persisted history, existing cards, and current form fallback.
pub fn collect_recent_repo_folders(
    snapshot: Option<&BoardSnapshot>,
    session_recent: &[String],
    current_repo_path: &str,
) -> Vec<String> {
    fn push_unique(
        out: &mut Vec<String>,
        seen: &mut std::collections::HashSet<String>,
        raw: &str,
    ) {
        if out.len() >= MAX_RECENT_REPO_PATHS {
            return;
        }
        if let Some(norm) = normalize_recent_repo_path(raw)
            && seen.insert(norm.clone())
        {
            out.push(norm);
        }
    }

    let mut out: Vec<String> = Vec::with_capacity(MAX_RECENT_REPO_PATHS);
    let mut seen: std::collections::HashSet<String> =
        std::collections::HashSet::with_capacity(MAX_RECENT_REPO_PATHS);

    for path in session_recent {
        push_unique(&mut out, &mut seen, path);
    }

    if let Some(snap) = snapshot {
        for path in &snap.recent_repo_paths {
            push_unique(&mut out, &mut seen, path);
        }
        if out.len() < MAX_RECENT_REPO_PATHS {
            let mut cards: Vec<&Card> = snap.cards.iter().collect();
            cards.sort_by(|a, b| {
                let a_ts = a.updated_at.max(a.created_at);
                let b_ts = b.updated_at.max(b.created_at);
                b_ts.cmp(&a_ts)
                    .then_with(|| b.created_at.cmp(&a.created_at))
                    .then_with(|| b.id.cmp(&a.id))
            });
            for card in cards {
                push_unique(&mut out, &mut seen, &card.repo_path);
            }
        }
    }

    push_unique(&mut out, &mut seen, current_repo_path);
    out
}

/// Left-truncate a long filesystem path with a leading `…` so the folder basename remains visible.
pub fn truncate_path_left(path: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = path.chars().count();
    if count <= max_chars {
        return path.to_string();
    }
    if max_chars == 1 {
        return "…".to_string();
    }
    let keep = max_chars - 1;
    let tail: String = path.chars().skip(count - keep).collect();
    format!("…{tail}")
}

/// Summary tab for one machine's exclusive Kanban board shown in the workspace switcher.
#[derive(Debug, Clone)]
pub struct MachineBoardTab {
    pub host_name: String,
    pub is_local: bool,
    pub connected: bool,
    pub accent_color: Color32,
    pub total_cards: usize,
    pub alerts: usize,
    pub is_active: bool,
}

/// Find a live `AgentSession` in `sessions` matching a card's `herdr_session_id`
/// while respecting machine exclusivity (suffix matches never cross hosts).
pub fn find_live_terminal_session<'a>(
    card: &Card,
    sessions: &'a [AgentSession],
) -> Option<&'a AgentSession> {
    let raw = card.herdr_session_id.as_deref()?.trim();
    if raw.is_empty() || raw.starts_with("direct:") {
        return None;
    }
    let card_host = mid_kanban::sanitize_host_id(&card.host_id);
    // Prefer an exact address match on the card's own machine.
    if let Some(same_host_exact) = sessions
        .iter()
        .find(|s| s.id == raw && mid_kanban::sanitize_host_id(&s.host) == card_host)
    {
        return Some(same_host_exact);
    }
    if let Some(exact) = sessions.iter().find(|s| s.id == raw) {
        return Some(exact);
    }
    // Suffix match (`<host>/<raw>`) is strictly scoped to the card's own machine so `t1` on
    // one host can never falsely attach to `other-host/t1`.
    let suffix = format!("/{raw}");
    sessions.iter().find(|s| {
        s.id.ends_with(&suffix) && mid_kanban::sanitize_host_id(&s.host) == card_host
    })
}

/// Find a live terminal session ID in `sessions` matching a card's `herdr_session_id`.
pub fn match_live_terminal_session<'a>(
    card: &Card,
    sessions: &'a [AgentSession],
) -> Option<&'a str> {
    find_live_terminal_session(card, sessions).map(|s| s.id.as_str())
}

/// Render the full-screen retro corporate-slate Kanban Software Factory workspace.
#[allow(clippy::too_many_arguments)]
pub fn draw_fullscreen_kanban_workspace(
    ctx: &Context,
    viewport_w: f32,
    viewport_h: f32,
    snapshot: Option<&BoardSnapshot>,
    machine_tabs: &[MachineBoardTab],
    selected_card_events: &[CardEvent],
    review_preview: Option<&ReviewPreview>,
    review_loading: bool,
    verify_running: bool,
    sessions: &[AgentSession],
    ui_state: &mut KanbanUiState,
    actions: &mut Vec<HudAction>,
) {
    let screen_rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(viewport_w, viewport_h));
    let now_epoch = now_epoch_secs();
    #[cfg(test)]
    {
        ui_state.last_card_rects.clear();
        ui_state.last_column_rects.clear();
        ui_state.last_column_scroll_offsets.clear();
        ui_state.last_column_viewport_rects.clear();
        ui_state.last_delete_btn_rects.clear();
        ui_state.last_repo_text_rect = None;
        ui_state.last_repo_dropdown_toggle_rect = None;
        ui_state.last_repo_dropdown_item_rects.clear();
        ui_state.last_repo_browse_rect = None;
    }

    egui::Area::new(egui::Id::unique("fullscreen_kanban_workspace"))
        .fade_in(false)
        .fixed_pos(Pos2::ZERO)
        .default_size(screen_rect.size())
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            // Ensure the Area reports its full viewport bounds to egui's layer hit-testing so
            // `ScrollArea` wheel scrolling and hover detection work across every column and pane.
            ui.set_min_size(screen_rect.size());
            ui.set_max_size(screen_rect.size());
            ui.painter()
                .rect_filled(screen_rect, CornerRadius::ZERO, CHROME_BG);

            let gutter = if viewport_w < 960.0 { 8.0 } else { 12.0 };
            let inner = screen_rect.shrink2(Vec2::new(gutter, gutter));

            // If full-width Review Surface is active and we have a selected card, render it!
            if ui_state.review_surface_open
                && let Some(snap) = snapshot
                && let Some(card) = ui_state
                    .selected_card_id
                    .as_deref()
                    .and_then(|id| snap.cards.iter().find(|c| c.id == id))
            {
                let mut rev_ui = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(inner)
                        .layout(egui::Layout::top_down(egui::Align::LEFT)),
                );
                rev_ui.set_clip_rect(inner);
                draw_full_review_surface(
                    &mut rev_ui,
                    inner,
                    card,
                    review_preview.filter(|p| p.card_id == card.id),
                    review_loading,
                    verify_running,
                    sessions,
                    now_epoch,
                    ui_state,
                    actions,
                );
                return;
            }

            let has_planner_strip = snapshot.is_some_and(|s| {
                s.planner_run.active
                    || s.planner_run.last_error.is_some()
                    || s.planner_run.last_summary.is_some()
            });
            let mut header_h = if machine_tabs.len() > 1 { 108.0 } else { 80.0 };
            if has_planner_strip {
                header_h += 24.0;
            }
            let header_rect = Rect::from_min_size(inner.min, Vec2::new(inner.width(), header_h));
            let body_rect = Rect::from_min_max(
                Pos2::new(inner.left(), header_rect.bottom() + gutter),
                inner.max,
            );

            // 1. Top Factory Header Bar
            let mut hdr_ui = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(header_rect)
                    .layout(egui::Layout::top_down(egui::Align::LEFT)),
            );
            hdr_ui.set_clip_rect(header_rect);
            draw_kanban_header(
                &mut hdr_ui,
                header_rect,
                snapshot,
                machine_tabs,
                ui_state,
                actions,
            );

            let Some(snap) = snapshot else {
                ui_state.active_drag = None;
                let mut empty_ui = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(body_rect)
                        .layout(egui::Layout::centered_and_justified(egui::Direction::TopDown)),
                );
                empty_ui.label(
                    RichText::new("KANBAN DATABASE UNAVAILABLE — CHECK PERMISSIONS OR STATE DIR")
                        .font(FontId::monospace(14.0))
                        .color(COL_RED),
                );
                return;
            };

            // Clear pending delete confirmation if the card vanished or moved to a non-deletable status.
            if let Some(del_id) = ui_state.confirm_delete_card_id.as_deref()
                && !snap.cards.iter().any(|c| {
                    c.id == del_id
                        && matches!(c.status, CardStatus::Todo | CardStatus::InProgress)
                })
            {
                ui_state.confirm_delete_card_id = None;
            }

            // Validate any active drag against the current board snapshot and Escape/modal state.
            if ui_state.create_modal_open
                || ui_state.guardrails_modal_open
                || ui_state.gate_config_modal_open
                || ui_state.planner_modal_open
                || ui_state.confirm_delete_card_id.is_some()
                || ui_state.review_surface_open
                || ctx.input(|i| i.key_pressed(egui::Key::Escape))
            {
                ui_state.active_drag = None;
            } else if let Some(drag) = ui_state.active_drag.as_mut() {
                let col_pos = snap
                    .cards
                    .iter()
                    .filter(|c| c.status == drag.status)
                    .position(|c| c.id == drag.card_id);
                let col_len = snap
                    .cards
                    .iter()
                    .filter(|c| c.status == drag.status)
                    .count();
                match col_pos {
                    Some(idx) if col_len >= 2 => {
                        drag.origin_index = idx;
                    }
                    _ => {
                        ui_state.active_drag = None;
                    }
                }
            }

            // Auto-select first available card if nothing is selected or selection vanished.
            if ui_state
                .selected_card_id
                .as_deref()
                .is_none_or(|id| !snap.cards.iter().any(|c| c.id == id))
            {
                let preferred = snap
                    .cards
                    .iter()
                    .find(|c| c.is_blocked)
                    .or_else(|| snap.cards.iter().find(|c| c.status == CardStatus::InReview))
                    .or_else(|| snap.cards.iter().find(|c| c.needs_human_attention))
                    .or_else(|| snap.cards.iter().find(|c| c.status == CardStatus::InProgress))
                    .or_else(|| snap.cards.first())
                    .map(|c| c.id.clone());
                if preferred != ui_state.selected_card_id {
                    ui_state.selected_card_id = preferred.clone();
                    if let Some(cid) = preferred {
                        actions.push(HudAction::KanbanSelectCard(cid));
                    }
                }
            }

            // 2. Main Body Split: 4 Strict Columns (Left ~68%) + Selected Card Inspector (Right ~32%)
            let inspector_w = (body_rect.width() * 0.32).clamp(320.0, 440.0);
            let columns_rect = Rect::from_min_max(
                body_rect.min,
                Pos2::new(
                    (body_rect.right() - inspector_w - gutter).max(body_rect.left() + 360.0),
                    body_rect.bottom(),
                ),
            );
            let inspector_rect = Rect::from_min_max(
                Pos2::new(columns_rect.right() + gutter, body_rect.top()),
                body_rect.max,
            );

            // Render 4 equal columns: TODO | IN_PROGRESS | IN_REVIEW | DONE
            let col_gap = 8.0;
            let col_w = ((columns_rect.width() - col_gap * 3.0) / 4.0).max(110.0);
            let col_rects: [(CardStatus, Rect); 4] = std::array::from_fn(|idx| {
                let status = CardStatus::ALL[idx];
                let cx0 = columns_rect.left() + (idx as f32) * (col_w + col_gap);
                let col_rect = Rect::from_min_size(
                    Pos2::new(cx0, columns_rect.top()),
                    Vec2::new(col_w, columns_rect.height()),
                );
                (status, col_rect)
            });

            // Keyboard vertical scrolling & card navigation (disabled while modals/inputs are active).
            let mut col_scroll_target: Option<(CardStatus, KanbanScrollCommand)> = None;
            let mut insp_scroll_cmd: Option<KanbanScrollCommand> = None;
            let board_kb_active = !ui_state.create_modal_open
                && !ui_state.guardrails_modal_open
                && !ui_state.gate_config_modal_open
                && ui_state.confirm_delete_card_id.is_none()
                && !ui_state.wip_edit_active
                && !ui_state.review_surface_open
                && ui_state.active_drag.is_none()
                && !ctx.egui_wants_keyboard_input();

            if board_kb_active {
                let (no_mods, up, down, page_up, page_down, home, end, pointer_pos) =
                    ctx.input(|i| {
                        let no_mods = !i.modifiers.ctrl
                            && !i.modifiers.alt
                            && !i.modifiers.command;
                        (
                            no_mods,
                            i.key_pressed(egui::Key::ArrowUp),
                            i.key_pressed(egui::Key::ArrowDown),
                            i.key_pressed(egui::Key::PageUp),
                            i.key_pressed(egui::Key::PageDown),
                            i.key_pressed(egui::Key::Home),
                            i.key_pressed(egui::Key::End),
                            i.pointer.latest_pos(),
                        )
                    });

                if no_mods {
                    if up || down {
                        let active_status = ui_state
                            .selected_card_id
                            .as_deref()
                            .and_then(|id| snap.cards.iter().find(|c| c.id == id))
                            .map(|c| c.status)
                            .or_else(|| {
                                pointer_pos.and_then(|p| {
                                    col_rects
                                        .iter()
                                        .find(|(_, r)| r.contains(p))
                                        .map(|(st, _)| *st)
                                })
                            });
                        if let Some(st) = active_status {
                            let col_ids: Vec<&str> = snap
                                .cards
                                .iter()
                                .filter(|c| c.status == st)
                                .map(|c| c.id.as_str())
                                .collect();
                            if !col_ids.is_empty() {
                                let cur = ui_state
                                    .selected_card_id
                                    .as_deref()
                                    .and_then(|id| col_ids.iter().position(|&cid| cid == id))
                                    .unwrap_or(0);
                                let next = if down {
                                    (cur + 1).min(col_ids.len() - 1)
                                } else {
                                    cur.saturating_sub(1)
                                };
                                let next_id = col_ids[next].to_string();
                                if ui_state.selected_card_id.as_deref() != Some(next_id.as_str()) {
                                    ui_state.selected_card_id = Some(next_id.clone());
                                    ui_state.reject_validation_error = None;
                                    ui_state.review_selected_commit = None;
                                    ui_state.review_selected_file = None;
                                    actions.push(HudAction::KanbanSelectCard(next_id));
                                }
                                ui_state.scroll_selected_into_view = true;
                            }
                        }
                    }

                    let kb_scroll_cmd = if page_down {
                        Some(KanbanScrollCommand::PageDown)
                    } else if page_up {
                        Some(KanbanScrollCommand::PageUp)
                    } else if end {
                        Some(KanbanScrollCommand::End)
                    } else if home {
                        Some(KanbanScrollCommand::Home)
                    } else {
                        None
                    };

                    if let Some(cmd) = kb_scroll_cmd {
                        if pointer_pos.is_some_and(|p| inspector_rect.contains(p)) {
                            insp_scroll_cmd = Some(cmd);
                        } else {
                            let hovered_col = pointer_pos.and_then(|p| {
                                col_rects
                                    .iter()
                                    .find(|(_, r)| r.contains(p))
                                    .map(|(st, _)| *st)
                            });
                            let target_col = hovered_col
                                .or_else(|| {
                                    ui_state
                                        .selected_card_id
                                        .as_deref()
                                        .and_then(|id| snap.cards.iter().find(|c| c.id == id))
                                        .map(|c| c.status)
                                })
                                .or_else(|| {
                                    CardStatus::ALL
                                        .into_iter()
                                        .find(|st| snap.cards.iter().any(|c| c.status == *st))
                                })
                                .unwrap_or(CardStatus::Todo);
                            col_scroll_target = Some((target_col, cmd));
                        }
                    }
                }
            }

            for (status, col_rect) in col_rects {
                let scroll_cmd = col_scroll_target
                    .filter(|(st, _)| *st == status)
                    .map(|(_, cmd)| cmd);
                let mut col_ui = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(col_rect)
                        .layout(egui::Layout::top_down(egui::Align::LEFT)),
                );
                col_ui.set_clip_rect(col_rect);
                draw_kanban_column(
                    &mut col_ui,
                    col_rect,
                    status,
                    &snap.cards,
                    &snap.guardrails,
                    snap.planner.auto_plan,
                    now_epoch,
                    scroll_cmd,
                    ui_state,
                    actions,
                );
            }

            // Render Right Detail Inspector Pane
            let selected_card = ui_state
                .selected_card_id
                .as_deref()
                .and_then(|id| snap.cards.iter().find(|c| c.id == id));
            let selected_column_order = selected_card.and_then(|sel| {
                let col_ids: Vec<&str> = snap
                    .cards
                    .iter()
                    .filter(|c| c.status == sel.status)
                    .map(|c| c.id.as_str())
                    .collect();
                col_ids
                    .iter()
                    .position(|&id| id == sel.id.as_str())
                    .map(|idx| (idx, col_ids.len()))
            });
            let mut insp_ui = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(inspector_rect)
                    .layout(egui::Layout::top_down(egui::Align::LEFT)),
            );
            insp_ui.set_clip_rect(inspector_rect);
            draw_card_inspector(
                &mut insp_ui,
                inspector_rect,
                selected_card,
                &snap.cards,
                snap.planner.auto_plan,
                selected_column_order,
                selected_card_events,
                selected_card
                    .and_then(|c| review_preview.filter(|p| p.card_id == c.id)),
                review_loading,
                verify_running,
                sessions,
                &snap.guardrails,
                now_epoch,
                insp_scroll_cmd,
                ui_state,
                actions,
            );

            // Finalize drop when the primary button is released, or draw floating drag ghost.
            if ui_state.active_drag.is_some() {
                if !ctx.input(|i| i.pointer.primary_down()) {
                    if let Some(drag) = ui_state.active_drag.take()
                        && drag.target_index != drag.origin_index
                    {
                        actions.push(HudAction::KanbanReorderCard {
                            card_id: drag.card_id,
                            target_index: drag.target_index,
                        });
                    }
                } else if let Some(drag) = ui_state.active_drag.as_ref() {
                    ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
                    draw_drag_ghost(ctx, snap, drag);
                }
            }
        });

    if ui_state.create_modal_open {
        draw_create_card_modal(ctx, snapshot, ui_state, actions);
    }
    if ui_state.guardrails_modal_open
        && let Some(snap) = snapshot
    {
        draw_guardrails_modal(ctx, &snap.guardrails, ui_state, actions);
    }
    if ui_state.gate_config_modal_open {
        draw_gate_config_modal(ctx, ui_state, actions);
    }
    if ui_state.planner_modal_open {
        draw_planner_config_modal(ctx, ui_state, actions);
    }
    if let Some(del_id) = ui_state.confirm_delete_card_id.clone()
        && let Some(snap) = snapshot
        && let Some(card) = snap
            .cards
            .iter()
            .find(|c| c.id == del_id && c.status == CardStatus::Todo)
    {
        draw_delete_card_modal(ctx, card, ui_state, actions);
    }
}

fn status_accent(status: CardStatus) -> Color32 {
    match status {
        CardStatus::Todo => COL_TODO,
        CardStatus::InProgress => COL_PROG,
        CardStatus::InReview => COL_REV,
        CardStatus::Done => COL_DONE,
    }
}

fn draw_kanban_header(
    ui: &mut egui::Ui,
    rect: Rect,
    snapshot: Option<&BoardSnapshot>,
    machine_tabs: &[MachineBoardTab],
    ui_state: &mut KanbanUiState,
    actions: &mut Vec<HudAction>,
) {
    let active_accent = machine_tabs
        .iter()
        .find(|t| t.is_active)
        .map(|t| t.accent_color)
        .unwrap_or(COL_TODO);

    Frame::new()
        .fill(HEADER_BG)
        .stroke(Stroke::new(1.2, BORDER_SLATE))
        .corner_radius(CornerRadius::same(3))
        .inner_margin(Margin::symmetric(12, 6))
        .show(ui, |ui| {
            ui.set_min_size(Vec2::new(rect.width() - 24.0, rect.height() - 12.0));
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("FACTORY KANBAN BOARD")
                        .font(FontId::monospace(16.0))
                        .strong()
                        .color(TEXT_BRIGHT),
                );
                ui.add_space(8.0);
                if let Some(snap) = snapshot {
                    badge_pill(
                        ui,
                        &format!("HOST: {}", snap.host_id.to_ascii_uppercase()),
                        active_accent,
                    );
                    wip_limit_control(ui, snap, ui_state, actions);
                    guardrails_header_control(ui, &snap.guardrails, ui_state);
                    if let Some(reason) = snap.resource_gate_denial() {
                        badge_pill_with_hover(
                            ui,
                            "RES CAP",
                            COL_RED,
                            &format!(
                                "{reason} — host resource gate caps new claims regardless of WIP limit"
                            ),
                        );
                    }
                    if snap.summary.blocked > 0 {
                        badge_pill(
                            ui,
                            &format!("! BLOCKED: {}", snap.summary.blocked),
                            COL_RED,
                        );
                    }
                    if snap.summary.needs_attention > 0 {
                        badge_pill(
                            ui,
                            &format!("! ATTN: {}", snap.summary.needs_attention),
                            COL_RED,
                        );
                    }
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if header_btn(ui, "[OFFICE (ESC)]", TEXT_SECONDARY, BORDER_SLATE) {
                        actions.push(HudAction::CloseKanbanBoard);
                    }
                    if header_btn(ui, "[CFO (O)]", COL_PROG, BORDER_SLATE) {
                        actions.push(HudAction::OpenCfoOffice);
                    }
                    if header_btn(ui, "[SWEEP]", COL_PROG, COL_PROG) {
                        actions.push(HudAction::KanbanSweep);
                    }
                    if header_btn(ui, "[DISPATCH NEXT]", COL_PHOSPHOR, COL_PHOSPHOR) {
                        actions.push(HudAction::KanbanDispatchNext);
                    }
                    if header_btn(ui, "[+ NEW CARD]", COL_TODO, COL_TODO) {
                        ui_state.open_create_modal(snapshot);
                    }
                });
            });

            ui.add_space(3.0);
            ui.horizontal(|ui| {
                if let Some(snap) = snapshot {
                    auto_dispatch_toggle(ui, snap.auto_dispatch, actions);
                    auto_approve_toggle(ui, snap.auto_approve, actions);
                    let planner_cfg_col = if snap.planner.auto_plan {
                        COL_EPIC
                    } else {
                        TEXT_SECONDARY
                    };
                    let planner_cfg_lbl = if snap.planner.auto_plan {
                        "[AUTO-PLAN: ON]"
                    } else {
                        "[AUTO-PLAN: OFF]"
                    };
                    if header_btn(ui, planner_cfg_lbl, planner_cfg_col, planner_cfg_col) {
                        ui_state.planner_config_form =
                            PlannerConfigForm::from_config(&snap.planner);
                        ui_state.planner_modal_open = true;
                    }
                    if snap.planner_run.active {
                        if header_btn(ui, "[CANCEL PLANNER]", COL_RED, COL_RED) {
                            actions.push(HudAction::KanbanCancelPlanner);
                        }
                    } else if header_btn(ui, "[PLAN BOARD]", COL_EPIC, COL_EPIC) {
                        actions.push(HudAction::KanbanPlanBoard);
                    }
                    let gate_lbl = format_gates_button_label(&snap.verification);
                    let gate_col = if snap.verification.pre_review.enabled {
                        COL_REV
                    } else if !snap.verification.commands.is_empty() {
                        COL_DONE
                    } else {
                        TEXT_SECONDARY
                    };
                    if header_btn(ui, &gate_lbl, gate_col, gate_col) {
                        ui_state.gate_config_form =
                            GateConfigForm::from_config(&snap.verification);
                        ui_state.gate_config_modal_open = true;
                    }
                }

                if let Some(banner) = &ui_state.last_status_banner {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new(banner)
                                .font(FontId::monospace(10.0))
                                .color(COL_PROG),
                        );
                    });
                }
            });

            ui.add_space(3.0);
            ui.horizontal(|ui| {
                if let Some(snap) = snapshot {
                    let r = &snap.resources;
                    let cpu_col = if r.cpu_pct > snap.max_cpu_pct {
                        COL_RED
                    } else {
                        COL_DONE
                    };
                    let ram_col = if r.free_ram_gb < snap.min_free_ram_gb {
                        COL_RED
                    } else {
                        COL_DONE
                    };
                    ui.label(
                        RichText::new(format!(
                            "CPU: {:.1}% (max {:.0}%)",
                            r.cpu_pct, snap.max_cpu_pct
                        ))
                        .font(FontId::monospace(10.5))
                        .color(cpu_col),
                    );
                    ui.label(RichText::new(" | ").font(FontId::monospace(10.5)).color(BORDER_SLATE));
                    ui.label(
                        RichText::new(format!(
                            "RAM FREE: {:.1}/{:.1} GB (floor {:.1} GB)",
                            r.free_ram_gb, r.total_ram_gb, snap.min_free_ram_gb
                        ))
                        .font(FontId::monospace(10.5))
                        .color(ram_col),
                    );
                    ui.label(RichText::new(" | ").font(FontId::monospace(10.5)).color(BORDER_SLATE));
                    let vram_str = match (r.free_vram_gb, r.total_vram_gb) {
                        (Some(f), Some(t)) => format!("VRAM FREE: {f:.1}/{t:.1} GB"),
                        _ => "VRAM: N/A".to_string(),
                    };
                    ui.label(
                        RichText::new(vram_str)
                            .font(FontId::monospace(10.5))
                            .color(TEXT_SECONDARY),
                    );
                    ui.label(RichText::new(" | ").font(FontId::monospace(10.5)).color(BORDER_SLATE));

                    let db_full = snap.db_path.to_string_lossy().to_string();
                    let db_short = truncate_left(&db_full, 44);
                    ui.label(
                        RichText::new(format!("DB: {db_short}"))
                            .font(FontId::monospace(10.0))
                            .color(TEXT_MUTED),
                    )
                    .on_hover_text(db_full);
                }
            });

            if let Some(snap) = snapshot
                && (snap.planner_run.active
                    || snap.planner_run.last_error.is_some()
                    || snap.planner_run.last_summary.is_some())
            {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if snap.planner_run.active {
                        badge_pill(ui, "PLANNER ACTIVE", COL_EPIC);
                        ui.label(
                            RichText::new(format!(
                                "mode={} | session={}",
                                snap.planner_run.mode,
                                snap.planner_run.session_id.as_deref().unwrap_or("launching")
                            ))
                            .font(FontId::monospace(10.0))
                            .color(COL_EPIC),
                        );
                        if let Some(sid) = snap
                            .planner_run
                            .session_id
                            .as_deref()
                            .filter(|s| !s.is_empty() && !s.starts_with("direct:"))
                            && header_btn(ui, "[ATTACH PLANNER]", COL_EPIC, COL_EPIC)
                        {
                            actions.push(HudAction::KanbanAttachTerminal(sid.to_string()));
                        }
                    } else if let Some(ref err) = snap.planner_run.last_error {
                        badge_pill(ui, "PLANNER ERR", COL_RED);
                        ui.label(
                            RichText::new(truncate_right(err, 110))
                                .font(FontId::monospace(10.0))
                                .color(COL_RED_SOFT),
                        );
                    } else if let Some(ref sum) = snap.planner_run.last_summary {
                        badge_pill(ui, "LAST PLAN", COL_EPIC);
                        ui.label(
                            RichText::new(truncate_right(sum, 110))
                                .font(FontId::monospace(10.0))
                                .color(TEXT_SECONDARY),
                        );
                    }
                });
            }

            if machine_tabs.len() > 1 {
                ui.add_space(5.0);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("MACHINE BOARDS:")
                            .font(FontId::monospace(10.0))
                            .strong()
                            .color(TEXT_MUTED),
                    );
                    for tab in machine_tabs {
                        let tag = if tab.is_local {
                            " [LOCAL]"
                        } else if !tab.connected {
                            " [OFFLINE]"
                        } else {
                            ""
                        };
                        let alert_suffix = if tab.alerts > 0 {
                            format!(" !{}", tab.alerts)
                        } else {
                            String::new()
                        };
                        let label = format!(
                            "{}{tag} ({}){alert_suffix}",
                            tab.host_name.to_ascii_uppercase(),
                            tab.total_cards,
                        );
                        let stroke_col = if tab.alerts > 0 {
                            COL_RED
                        } else if tab.is_active {
                            tab.accent_color
                        } else {
                            BORDER_SUBTLE
                        };
                        let fill_col = if tab.is_active {
                            Color32::from_rgb(24, 38, 48)
                        } else {
                            Color32::from_rgb(15, 21, 28)
                        };
                        let text_col = if tab.is_active {
                            TEXT_BRIGHT
                        } else if tab.alerts > 0 {
                            COL_RED_SOFT
                        } else if tab.connected {
                            tab.accent_color
                        } else {
                            TEXT_MUTED
                        };
                        let btn = egui::Button::new(
                            RichText::new(label)
                                .font(FontId::monospace(10.0))
                                .strong()
                                .color(text_col),
                        )
                        .fill(fill_col)
                        .stroke(Stroke::new(if tab.is_active { 1.5 } else { 1.0 }, stroke_col))
                        .corner_radius(CornerRadius::same(2));
                        if ui
                            .add(btn)
                            .on_hover_text(format!(
                                "Switch to {}'s exclusive Kanban board",
                                tab.host_name
                            ))
                            .clicked()
                            && !tab.is_active
                        {
                            actions.push(HudAction::OpenKanbanBoard {
                                host_name: Some(tab.host_name.clone()),
                                open_create_modal: false,
                            });
                        }
                    }
                });
            }
        });
}

fn configure_solid_kanban_scrollbar(ui: &mut egui::Ui) {
    let mut scroll = egui::style::ScrollStyle::solid();
    scroll.bar_width = 7.0;
    scroll.bar_inner_margin = 4.0;
    scroll.bar_outer_margin = 1.0;
    scroll.handle_min_length = 24.0;
    scroll.foreground_color = false;
    ui.spacing_mut().scroll = scroll;
}

#[allow(clippy::too_many_arguments)]
fn draw_kanban_column(
    ui: &mut egui::Ui,
    rect: Rect,
    status: CardStatus,
    all_cards: &[Card],
    board_guardrails: &GuardrailPolicy,
    auto_plan_enabled: bool,
    now_epoch: i64,
    scroll_cmd: Option<KanbanScrollCommand>,
    ui_state: &mut KanbanUiState,
    actions: &mut Vec<HudAction>,
) {
    let accent = status_accent(status);
    let col_cards: Vec<&Card> = all_cards.iter().filter(|c| c.status == status).collect();
    let _ = rect;
    #[cfg(test)]
    ui_state.last_column_rects.insert(status, rect);

    Frame::new()
        .fill(COLUMN_BG)
        .stroke(Stroke::new(1.1, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(3))
        .inner_margin(Margin::same(8))
        .show(ui, |ui| {
            let avail = ui.available_size();
            ui.set_min_size(avail);

            // Top accent bar & column title + count
            let (bar_r, _) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), 3.0), egui::Sense::hover());
            ui.painter().rect_filled(bar_r, CornerRadius::same(1), accent);
            ui.add_space(5.0);

            ui.horizontal(|ui| {
                let col_title = ui.label(
                    RichText::new(status.display_label())
                        .font(FontId::monospace(12.0))
                        .strong()
                        .color(accent),
                );
                if status == CardStatus::Todo {
                    col_title.on_hover_text(
                        "Drag cards up/down to set priority (top card is dispatched first); scroll to view all cards",
                    );
                } else if col_cards.len() >= 2 {
                    col_title.on_hover_text(
                        "Drag cards up/down to reorder; scroll to view all cards",
                    );
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    badge_pill(ui, &col_cards.len().to_string(), accent);
                    if status == CardStatus::Todo && col_cards.len() >= 2 {
                        ui.label(
                            RichText::new("DRAG ↕")
                                .font(FontId::monospace(9.0))
                                .color(TEXT_MUTED),
                        )
                        .on_hover_text(
                            "Drag cards up/down to change priority — top items are picked first",
                        );
                    }
                });
            });
            ui.add_space(4.0);
            ui.separator();
            ui.add_space(4.0);

            let can_reorder = col_cards.len() >= 2;
            let scroll_max_h = ui.available_height().max(40.0);
            ui.scope(|ui| {
                configure_solid_kanban_scrollbar(ui);
                let visuals = ui.visuals_mut();
                visuals.extreme_bg_color = Color32::from_rgb(10, 14, 19);
                visuals.widgets.inactive.bg_fill = BORDER_SLATE;
                visuals.widgets.hovered.bg_fill = TEXT_SECONDARY;
                visuals.widgets.active.bg_fill = accent;

                let scroll_out = ScrollArea::vertical()
                    .id_salt(("kanban_col_scroll", status.as_str()))
                    .max_height(scroll_max_h)
                    .auto_shrink([false, false])
                    .scroll_bar_visibility(
                        egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded,
                    )
                    .scroll_source(egui::scroll_area::ScrollSource {
                        drag: egui::scroll_area::DragScroll::Never,
                        ..egui::scroll_area::ScrollSource::default()
                    })
                    .show(ui, |ui| {
                    if col_cards.is_empty() {
                        ui.add_space(12.0);
                        ui.label(
                            RichText::new("(empty)")
                                .font(FontId::monospace(10.5))
                                .color(TEXT_MUTED),
                        );
                        return;
                    }

                    let scroll_viewport = ui.clip_rect();
                    let mut card_rects: Vec<Rect> = Vec::with_capacity(col_cards.len());

                    for (card_idx, card) in col_cards.iter().enumerate() {
                        let is_selected =
                            ui_state.selected_card_id.as_deref() == Some(card.id.as_str());
                        let is_being_dragged = ui_state
                            .active_drag
                            .as_ref()
                            .is_some_and(|d| d.card_id == card.id);
                        let fill_col = if is_being_dragged {
                            Color32::from_rgb(13, 18, 24)
                        } else {
                            match (card.is_blocked, is_selected) {
                                (true, true) => CARD_BG_BLOCKED_SELECTED,
                                (true, false) => CARD_BG_BLOCKED,
                                (false, true) => CARD_BG_SELECTED,
                                (false, false) => CARD_BG,
                            }
                        };
                        let stroke_col = if is_being_dragged {
                            BORDER_SLATE
                        } else if card.is_blocked || card.needs_human_attention {
                            COL_RED
                        } else if is_selected {
                            accent
                        } else {
                            BORDER_SUBTLE
                        };
                        let stroke_w = if is_being_dragged {
                            1.2
                        } else if card.is_blocked {
                            if is_selected { 2.2 } else { 1.6 }
                        } else if is_selected {
                            1.8
                        } else {
                            1.0
                        };

                        let mut delete_btn_rect: Option<Rect> = None;
                        let frame_resp = Frame::new()
                            .fill(fill_col)
                            .stroke(Stroke::new(stroke_w, stroke_col))
                            .corner_radius(CornerRadius::same(3))
                            .inner_margin(Margin::symmetric(8, 7))
                            .show(ui, |ui| {
                                ui.set_width((ui.available_width() - 2.0).max(80.0));
                                ui.horizontal(|ui| {
                                    if can_reorder {
                                        ui.label(
                                            RichText::new("::")
                                                .font(FontId::monospace(10.0))
                                                .strong()
                                                .color(if is_selected {
                                                    accent
                                                } else {
                                                    BORDER_SLATE
                                                }),
                                        );
                                    }
                                    if status == CardStatus::Todo {
                                        let rank_col = if is_being_dragged {
                                            TEXT_MUTED
                                        } else if card_idx == 0 && !card.needs_human_attention {
                                            COL_PHOSPHOR
                                        } else {
                                            COL_TODO
                                        };
                                        ui.label(
                                            RichText::new(format!("#{}", card_idx + 1))
                                                .font(FontId::monospace(9.5))
                                                .strong()
                                                .color(rank_col),
                                        );
                                    }
                                    ui.label(
                                        RichText::new(short_card_id(&card.id))
                                            .font(FontId::monospace(9.5))
                                            .color(if is_being_dragged {
                                                BORDER_SLATE
                                            } else if card.is_blocked {
                                                COL_RED_SOFT
                                            } else {
                                                TEXT_MUTED
                                            }),
                                    );
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if matches!(
                                                status,
                                                CardStatus::Todo | CardStatus::InProgress
                                            ) && !is_being_dragged
                                            {
                                                let (del_r, _) = ui.allocate_exact_size(
                                                    Vec2::new(16.0, 15.0),
                                                    egui::Sense::hover(),
                                                );
                                                delete_btn_rect = Some(del_r);
                                            }
                                            if card.is_blocked {
                                                let blk_tag = match card.blocked_kind.as_deref() {
                                                    Some(k) if !k.is_empty() && k != "blocked" => {
                                                        format!(
                                                            "BLOCKED:{}",
                                                            k.to_ascii_uppercase()
                                                        )
                                                    }
                                                    _ => "BLOCKED".to_string(),
                                                };
                                                mini_tag(ui, &blk_tag, COL_RED);
                                            }
                                            if card.guardrail_kind.is_some() {
                                                let g_tag = match card.guardrail_kind.as_deref() {
                                                    Some(k) if !k.trim().is_empty() => {
                                                        format!("CAP:{}", k.to_ascii_uppercase())
                                                    }
                                                    _ => "GUARDRAIL".to_string(),
                                                };
                                                mini_tag(ui, &g_tag, COL_RED);
                                            }
                                            if card.needs_human_attention {
                                                mini_tag(ui, "! ATTN", COL_RED);
                                            }
                                            if card.retry_count > 0 {
                                                mini_tag(
                                                    ui,
                                                    &format!(
                                                        "R:{}/{}",
                                                        card.retry_count, card.max_retries
                                                    ),
                                                    COL_PROG,
                                                );
                                            }
                                        },
                                    );
                                });
                                ui.add_space(2.0);
                                ui.label(
                                    RichText::new(&card.title)
                                        .font(FontId::proportional(12.5))
                                        .strong()
                                        .color(if is_being_dragged {
                                            TEXT_MUTED
                                        } else {
                                            TEXT_BRIGHT
                                        }),
                                );
                                if card.is_blocked
                                    && let Some(reason) = card
                                        .blocked_reason
                                        .as_deref()
                                        .filter(|r| !r.trim().is_empty())
                                {
                                    ui.add_space(2.0);
                                    ui.label(
                                        RichText::new(truncate_right(reason, 68))
                                            .font(FontId::monospace(9.5))
                                            .color(COL_RED_SOFT),
                                    );
                                }
                                ui.add_space(4.0);
                                ui.horizontal_wrapped(|ui| {
                                    if card.is_epic {
                                        let prog = compute_epic_progress(&card.id, all_cards);
                                        mini_tag(
                                            ui,
                                            &format!("EPIC {}/{}", prog.done, prog.total),
                                            COL_EPIC,
                                        );
                                    } else if let Some(ref epic_id) = card.parent_epic_id {
                                        mini_tag(
                                            ui,
                                            &format!("↳ {}", short_card_id(epic_id)),
                                            COL_EPIC,
                                        );
                                    }
                                    if card.status == CardStatus::Todo {
                                        match evaluate_card_schedule(
                                            card,
                                            all_cards,
                                            auto_plan_enabled,
                                            true,
                                        ) {
                                            ScheduleReadiness::WaitingOnDependencies {
                                                unfinished,
                                            } => {
                                                mini_tag(
                                                    ui,
                                                    &format!("WAIT {} DEP", unfinished.len()),
                                                    COL_PROG,
                                                );
                                            }
                                            ScheduleReadiness::ScopeLocked { conflicts } => {
                                                let holder = conflicts
                                                    .first()
                                                    .map(|c| short_card_id(&c.other_card_id))
                                                    .unwrap_or("?");
                                                mini_tag(
                                                    ui,
                                                    &format!("LOCKED:{holder}"),
                                                    COL_LOCKED,
                                                );
                                            }
                                            ScheduleReadiness::AwaitingPlan => {
                                                mini_tag(ui, "UNPLANNED", TEXT_MUTED);
                                            }
                                            ScheduleReadiness::Ready {
                                                stacked_base_branch: Some(_),
                                            } => {
                                                mini_tag(ui, "STACKED", COL_EPIC);
                                            }
                                            _ => {}
                                        }
                                    } else if card.branch_off_dep {
                                        mini_tag(ui, "STACKED", COL_EPIC);
                                    }
                                    if !card.scope_hints.is_empty() {
                                        let scope_lbl = if card.scope_hints.len() == 1 {
                                            truncate_left(&card.scope_hints[0], 22)
                                        } else {
                                            format!("{} SCOPES", card.scope_hints.len())
                                        };
                                        mini_tag(ui, &scope_lbl, TEXT_SECONDARY);
                                    }
                                    mini_tag(ui, &card.harness, COL_TODO);
                                    if card.use_worktree {
                                        mini_tag(ui, "WT", COL_DONE);
                                    } else {
                                        mini_tag(ui, "IN-PLACE", TEXT_MUTED);
                                    }
                                    match card.review_stage {
                                        ReviewStage::PendingAutoReview => {
                                            mini_tag(ui, "QA QUEUED", COL_REV);
                                        }
                                        ReviewStage::AutoReviewing => {
                                            mini_tag(ui, "QA REVIEWING", COL_REV);
                                        }
                                        ReviewStage::AutoRejected => {
                                            mini_tag(
                                                ui,
                                                &format!("QA BOUNCED R{}", card.pre_review_rounds),
                                                COL_RED,
                                            );
                                        }
                                        ReviewStage::ReadyForHuman
                                            if card.pre_review_summary.is_some() =>
                                        {
                                            mini_tag(ui, "QA PASS", COL_DONE);
                                        }
                                        ReviewStage::ResolvingConflicts => {
                                            if card.has_pending_approval() {
                                                mini_tag(ui, "AUTO-MERGE: RESOLVING", COL_PROG);
                                            } else {
                                                mini_tag(ui, "RESOLVING CONFLICTS", COL_PROG);
                                            }
                                        }
                                        _ => {}
                                    }
                                    if card.status == CardStatus::InProgress {
                                        if card.herdr_session_id.is_some() {
                                            if !card.is_blocked {
                                                mini_tag(ui, "LIVE", COL_PHOSPHOR);
                                            }
                                        } else if let Some(rem) = card.lease_remaining_secs(now_epoch)
                                            && rem <= 0
                                        {
                                            mini_tag(ui, "STALE", COL_RED);
                                        }
                                    }
                                    let eff = board_guardrails.resolve_for_overrides(&card.guardrails);
                                    if card.status == CardStatus::InProgress {
                                        if let Some(cap) = eff.max_runtime_secs {
                                            let run = card.telemetry.run_active_secs;
                                            let pct = if cap > 0 {
                                                (run as f64 / cap as f64) * 100.0
                                            } else {
                                                0.0
                                            };
                                            let col = if pct >= 85.0 {
                                                COL_RED
                                            } else if pct >= 60.0 {
                                                COL_PROG
                                            } else {
                                                TEXT_SECONDARY
                                            };
                                            mini_tag(
                                                ui,
                                                &format!(
                                                    "RUN {}/{}",
                                                    format_guardrail_duration(run),
                                                    format_guardrail_duration(cap)
                                                ),
                                                col,
                                            );
                                        } else if card.telemetry.active_secs > 0 {
                                            mini_tag(
                                                ui,
                                                &format!(
                                                    "RUN {}",
                                                    format_guardrail_duration(
                                                        card.telemetry.active_secs
                                                    )
                                                ),
                                                TEXT_SECONDARY,
                                            );
                                        }
                                    } else if card.telemetry.total_tracked_secs() > 0 {
                                        mini_tag(
                                            ui,
                                            &format!(
                                                "ACT {}",
                                                format_guardrail_duration(
                                                    card.telemetry.active_secs
                                                )
                                            ),
                                            TEXT_SECONDARY,
                                        );
                                    }
                                    let wait_secs = card
                                        .telemetry
                                        .idle_secs
                                        .saturating_add(card.telemetry.blocked_secs);
                                    if wait_secs > 0 {
                                        mini_tag(
                                            ui,
                                            &format!("IDL {}", format_guardrail_duration(wait_secs)),
                                            TEXT_MUTED,
                                        );
                                    }
                                    if let Some(cost) = card.telemetry.cost_usd {
                                        let cost_col = if let Some(cap) = eff.max_cost_usd
                                            && cap > 0.0
                                        {
                                            let pct = (cost / cap) * 100.0;
                                            if pct >= 85.0 {
                                                COL_RED
                                            } else if pct >= 60.0 {
                                                COL_PROG
                                            } else {
                                                COL_DONE
                                            }
                                        } else {
                                            COL_DONE
                                        };
                                        let cost_lbl = if let Some(cap) = eff.max_cost_usd {
                                            format!("${cost:.2}/${cap:.2}")
                                        } else if cost < 0.01 {
                                            format!("${cost:.4}")
                                        } else {
                                            format!("${cost:.2}")
                                        };
                                        mini_tag(ui, &cost_lbl, cost_col);
                                    } else if let Some(tok) = card.telemetry.total_tokens() {
                                        let tok_col = if let Some(cap) = eff.max_tokens
                                            && cap > 0
                                        {
                                            let pct = (tok as f64 / cap as f64) * 100.0;
                                            if pct >= 85.0 {
                                                COL_RED
                                            } else if pct >= 60.0 {
                                                COL_PROG
                                            } else {
                                                TEXT_SECONDARY
                                            }
                                        } else {
                                            TEXT_SECONDARY
                                        };
                                        mini_tag(ui, &format!("{tok} tok"), tok_col);
                                    }
                                });
                            })
                            .response;

                        let card_rect = frame_resp.rect;
                        card_rects.push(card_rect);
                        #[cfg(test)]
                        ui_state.last_card_rects.insert(card.id.clone(), card_rect);
                        if is_selected && ui_state.scroll_selected_into_view {
                            ui.scroll_to_rect(card_rect.expand(4.0), None);
                            ui_state.scroll_selected_into_view = false;
                        }

                        let drag_id = ui.make_persistent_id(("kanban_card_dnd", &card.id));
                        let sense = if can_reorder {
                            egui::Sense::click_and_drag()
                        } else {
                            egui::Sense::click()
                        };
                        let resp = ui.interact(card_rect, drag_id, sense).on_hover_cursor(
                            if ui_state.active_drag.is_some() {
                                egui::CursorIcon::Grabbing
                            } else if can_reorder {
                                egui::CursorIcon::Grab
                            } else {
                                egui::CursorIcon::PointingHand
                            },
                        );

                        // Interactive quick-delete [×] button on TODO and IN_PROGRESS cards
                        // (registered after `card_rect` so clicks hit the button without triggering card drag).
                        let mut delete_btn_interacted = false;
                        if let Some(del_rect) = delete_btn_rect {
                            #[cfg(test)]
                            ui_state
                                .last_delete_btn_rects
                                .insert(card.id.clone(), del_rect);

                            let hover_tip = if status == CardStatus::InProgress {
                                "Stop agent & delete card"
                            } else {
                                "Delete card from TODO"
                            };
                            let hovered = if ui_state.active_drag.is_none() {
                                let del_id =
                                    ui.make_persistent_id(("kanban_card_delete_btn", &card.id));
                                let del_resp = ui
                                    .interact(del_rect, del_id, egui::Sense::click())
                                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                                    .on_hover_text(hover_tip);
                                delete_btn_interacted = del_resp.hovered()
                                    || del_resp.is_pointer_button_down_on()
                                    || del_resp.clicked();
                                if del_resp.clicked() {
                                    ui_state.selected_card_id = Some(card.id.clone());
                                    ui_state.confirm_delete_card_id = Some(card.id.clone());
                                    ui_state.reject_validation_error = None;
                                    actions.push(HudAction::KanbanSelectCard(card.id.clone()));
                                }
                                del_resp.hovered()
                            } else {
                                false
                            };

                            let (btn_bg, btn_border, btn_fg) = if hovered {
                                (Color32::from_rgb(76, 22, 24), COL_RED, COL_RED_SOFT)
                            } else {
                                (Color32::from_rgb(24, 30, 38), BORDER_SUBTLE, TEXT_MUTED)
                            };
                            let painter = ui.painter();
                            painter.rect_filled(del_rect, CornerRadius::same(2), btn_bg);
                            painter.rect_stroke(
                                del_rect,
                                CornerRadius::same(2),
                                Stroke::new(0.8, btn_border),
                                egui::StrokeKind::Inside,
                            );
                            painter.text(
                                del_rect.center(),
                                Align2::CENTER_CENTER,
                                "×",
                                FontId::monospace(10.5),
                                btn_fg,
                            );
                        }

                        if can_reorder
                            && !delete_btn_interacted
                            && ui_state.active_drag.is_none()
                            && resp.dragged_by(egui::PointerButton::Primary)
                        {
                            let (press_origin, interact_pos) = ui.input(|i| {
                                (
                                    i.pointer.press_origin(),
                                    i.pointer.interact_pos().or_else(|| i.pointer.latest_pos()),
                                )
                            });
                            if let (Some(origin), Some(pos)) = (press_origin, interact_pos)
                                && origin.distance(pos) >= DRAG_START_THRESHOLD
                            {
                                ui_state.active_drag = Some(KanbanCardDrag {
                                    card_id: card.id.clone(),
                                    status,
                                    origin_index: card_idx,
                                    target_index: card_idx,
                                    insertion_slot: card_idx,
                                    grab_offset: origin - card_rect.min,
                                    card_size: card_rect.size(),
                                });
                                ui_state.selected_card_id = Some(card.id.clone());
                                ui_state.reject_validation_error = None;
                                ui_state.review_selected_commit = None;
                                ui_state.review_selected_file = None;
                                actions.push(HudAction::KanbanSelectCard(card.id.clone()));
                            }
                        }

                        if !delete_btn_interacted
                            && resp.double_clicked()
                            && ui_state.active_drag.is_none()
                        {
                            ui_state.selected_card_id = Some(card.id.clone());
                            ui_state.reject_validation_error = None;
                            ui_state.review_selected_commit = None;
                            ui_state.review_selected_file = None;
                            actions.push(HudAction::KanbanOpenReviewSurface(card.id.clone()));
                        } else if !delete_btn_interacted
                            && resp.clicked()
                            && ui_state.active_drag.is_none()
                        {
                            ui_state.selected_card_id = Some(card.id.clone());
                            ui_state.reject_validation_error = None;
                            ui_state.review_selected_commit = None;
                            ui_state.review_selected_file = None;
                            actions.push(HudAction::KanbanSelectCard(card.id.clone()));
                        }
                        ui.add_space(CARD_GAP);
                    }

                    // While dragging a card in this column, compute target slot, auto-scroll near edges,
                    // and paint the horizontal insertion indicator bar.
                    if let Some(drag) = ui_state.active_drag.as_mut()
                        && drag.status == status
                        && !card_rects.is_empty()
                    {
                        if let Some(pointer_pos) = ui.input(|i| i.pointer.latest_pos()) {
                            let slot = compute_insertion_slot(pointer_pos.y, &card_rects);
                            let target = target_index_from_insertion_slot(
                                drag.origin_index,
                                slot,
                                card_rects.len(),
                            );
                            drag.insertion_slot = slot;
                            drag.target_index = target;

                            let edge_margin = 28.0;
                            if ui.input(|i| i.pointer.primary_down()) {
                                if pointer_pos.y < scroll_viewport.top() + edge_margin {
                                    let frac = ((scroll_viewport.top() + edge_margin
                                        - pointer_pos.y)
                                        / edge_margin)
                                        .clamp(0.0, 1.0);
                                    ui.scroll_with_delta(Vec2::new(0.0, 8.0 * frac + 2.0));
                                    ui.ctx().request_repaint();
                                } else if pointer_pos.y > scroll_viewport.bottom() - edge_margin {
                                    let frac = ((pointer_pos.y
                                        - (scroll_viewport.bottom() - edge_margin))
                                        / edge_margin)
                                        .clamp(0.0, 1.0);
                                    ui.scroll_with_delta(Vec2::new(0.0, -(8.0 * frac + 2.0)));
                                    ui.ctx().request_repaint();
                                }
                            }
                        }

                        if drag.target_index != drag.origin_index
                            && let Some(line_y) =
                                insertion_indicator_y(drag.insertion_slot, &card_rects, CARD_GAP)
                        {
                            let painter = ui.painter().with_clip_rect(scroll_viewport.expand(4.0));
                            let x0 = card_rects[0].left() + 2.0;
                            let x1 = card_rects[0].right() - 2.0;
                            let glow = Color32::from_rgba_unmultiplied(
                                accent.r(),
                                accent.g(),
                                accent.b(),
                                84,
                            );
                            painter.line_segment(
                                [Pos2::new(x0, line_y), Pos2::new(x1, line_y)],
                                Stroke::new(6.0, glow),
                            );
                            painter.line_segment(
                                [Pos2::new(x0, line_y), Pos2::new(x1, line_y)],
                                Stroke::new(2.5, accent),
                            );
                            painter.circle_filled(Pos2::new(x0, line_y), 3.5, accent);
                            painter.circle_filled(Pos2::new(x1, line_y), 3.5, accent);
                        }
                    }

                    if let Some(cmd) = scroll_cmd {
                        let page_step = (scroll_viewport.height() * 0.85).max(80.0);
                        match cmd {
                            KanbanScrollCommand::PageUp => {
                                ui.scroll_with_delta(Vec2::new(0.0, page_step));
                            }
                            KanbanScrollCommand::PageDown => {
                                ui.scroll_with_delta(Vec2::new(0.0, -page_step));
                            }
                            KanbanScrollCommand::Home => {
                                if let Some(first) = card_rects.first() {
                                    ui.scroll_to_rect(first.expand(4.0), Some(egui::Align::TOP));
                                }
                            }
                            KanbanScrollCommand::End => {
                                if let Some(last) = card_rects.last() {
                                    ui.scroll_to_rect(last.expand(4.0), Some(egui::Align::BOTTOM));
                                }
                            }
                        }
                    }
                });

                #[cfg(test)]
                {
                    ui_state
                        .last_column_scroll_offsets
                        .insert(status, scroll_out.state.clamped_offset().y);
                    ui_state
                        .last_column_viewport_rects
                        .insert(status, scroll_out.inner_rect);
                }
                let _ = scroll_out;
            });
        });
}

fn draw_drag_ghost(ctx: &Context, snap: &BoardSnapshot, drag: &KanbanCardDrag) {
    let Some(pointer_pos) = ctx.input(|i| i.pointer.latest_pos()) else {
        return;
    };
    let Some(card) = snap.cards.iter().find(|c| c.id == drag.card_id) else {
        return;
    };
    let accent = status_accent(drag.status);
    let ghost_pos = pointer_pos - drag.grab_offset;
    let ghost_w = drag.card_size.x.clamp(140.0, 320.0);

    egui::Area::new(egui::Id::unique("kanban_card_drag_ghost"))
        .fade_in(false)
        .interactable(false)
        .fixed_pos(ghost_pos)
        .order(egui::Order::Tooltip)
        .show(ctx, |ui| {
            Frame::new()
                .fill(Color32::from_rgba_unmultiplied(24, 38, 54, 240))
                .stroke(Stroke::new(2.0, accent))
                .corner_radius(CornerRadius::same(3))
                .inner_margin(Margin::symmetric(8, 7))
                .show(ui, |ui| {
                    ui.set_width((ghost_w - 16.0).max(110.0));
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("::")
                                .font(FontId::monospace(10.0))
                                .strong()
                                .color(accent),
                        );
                        let move_txt = if drag.target_index != drag.origin_index {
                            format!("#{} -> #{}", drag.origin_index + 1, drag.target_index + 1)
                        } else {
                            format!("#{}", drag.origin_index + 1)
                        };
                        let move_col = if drag.target_index == 0 && drag.status == CardStatus::Todo
                        {
                            COL_PHOSPHOR
                        } else {
                            accent
                        };
                        ui.label(
                            RichText::new(move_txt)
                                .font(FontId::monospace(9.5))
                                .strong()
                                .color(move_col),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(
                                RichText::new(short_card_id(&card.id))
                                    .font(FontId::monospace(9.0))
                                    .color(TEXT_MUTED),
                            );
                        });
                    });
                    ui.add_space(2.0);
                    ui.label(
                        RichText::new(&card.title)
                            .font(FontId::proportional(12.5))
                            .strong()
                            .color(TEXT_BRIGHT),
                    );
                });
        });
}

#[allow(clippy::too_many_arguments)]
fn draw_card_inspector(
    ui: &mut egui::Ui,
    _rect: Rect,
    card: Option<&Card>,
    all_cards: &[Card],
    auto_plan_enabled: bool,
    column_order: Option<(usize, usize)>,
    card_events: &[CardEvent],
    review_preview: Option<&ReviewPreview>,
    review_loading: bool,
    verify_running: bool,
    sessions: &[AgentSession],
    board_guardrails: &GuardrailPolicy,
    now_epoch: i64,
    scroll_cmd: Option<KanbanScrollCommand>,
    ui_state: &mut KanbanUiState,
    actions: &mut Vec<HudAction>,
) {
    Frame::new()
        .fill(INSPECTOR_BG)
        .stroke(Stroke::new(1.2, BORDER_SLATE))
        .corner_radius(CornerRadius::same(3))
        .inner_margin(Margin::same(10))
        .show(ui, |ui| {
            let avail = ui.available_size();
            ui.set_min_size(avail);

            let Some(card) = card else {
                ui.label(
                    RichText::new("CARD INSPECTOR")
                        .font(FontId::monospace(12.5))
                        .strong()
                        .color(TEXT_BRIGHT),
                );
                ui.separator();
                ui.add_space(10.0);
                ui.label(
                    RichText::new(
                        "Select a card in any column or click [+ NEW CARD] to add work.",
                    )
                    .font(FontId::monospace(11.0))
                    .color(TEXT_MUTED),
                );
                return;
            };

            let accent = status_accent(card.status);
            ui.scope(|ui| {
                configure_solid_kanban_scrollbar(ui);
                let orig_extreme = ui.visuals().extreme_bg_color;
                let orig_inactive = ui.visuals().widgets.inactive.bg_fill;
                let orig_hovered = ui.visuals().widgets.hovered.bg_fill;
                let orig_active = ui.visuals().widgets.active.bg_fill;
                {
                    let visuals = ui.visuals_mut();
                    visuals.extreme_bg_color = Color32::from_rgb(10, 14, 19);
                    visuals.widgets.inactive.bg_fill = BORDER_SLATE;
                    visuals.widgets.hovered.bg_fill = TEXT_SECONDARY;
                    visuals.widgets.active.bg_fill = accent;
                }

                ScrollArea::vertical()
                    .id_salt("kanban_inspector_scroll")
                    .auto_shrink([false, false])
                    .scroll_bar_visibility(
                        egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded,
                    )
                    .show(ui, |ui| {
                        {
                            let visuals = ui.visuals_mut();
                            visuals.extreme_bg_color = orig_extreme;
                            visuals.widgets.inactive.bg_fill = orig_inactive;
                            visuals.widgets.hovered.bg_fill = orig_hovered;
                            visuals.widgets.active.bg_fill = orig_active;
                        }
                        if let Some(cmd) = scroll_cmd {
                            let page_step = (ui.clip_rect().height() * 0.85).max(80.0);
                            match cmd {
                                KanbanScrollCommand::PageUp => {
                                    ui.scroll_with_delta(Vec2::new(0.0, page_step));
                                }
                                KanbanScrollCommand::PageDown => {
                                    ui.scroll_with_delta(Vec2::new(0.0, -page_step));
                                }
                                KanbanScrollCommand::Home => {
                                    ui.scroll_with_delta_animation(
                                        Vec2::new(0.0, 100_000.0),
                                        egui::style::ScrollAnimation::none(),
                                    );
                                }
                                KanbanScrollCommand::End => {
                                    ui.scroll_with_delta_animation(
                                        Vec2::new(0.0, -100_000.0),
                                        egui::style::ScrollAnimation::none(),
                                    );
                                }
                            }
                        }
                    // Header: Title + Status Badge + Blocked / Attention Banners
                    ui.horizontal(|ui| {
                        badge_pill(ui, card.status.display_label(), accent);
                        if card.is_blocked {
                            badge_pill(ui, "BLOCKED", COL_RED);
                        }
                        ui.label(
                            RichText::new(&card.id)
                                .font(FontId::monospace(10.0))
                                .color(TEXT_MUTED),
                        );
                    });
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(&card.title)
                            .font(FontId::proportional(15.5))
                            .strong()
                            .color(TEXT_BRIGHT),
                    );

                    if card.is_blocked {
                        ui.add_space(4.0);
                        Frame::new()
                            .fill(CARD_BG_BLOCKED)
                            .stroke(Stroke::new(1.4, COL_RED))
                            .corner_radius(CornerRadius::same(2))
                            .inner_margin(Margin::symmetric(8, 6))
                            .show(ui, |ui| {
                                ui.set_width((ui.available_width() - 2.0).max(100.0));
                                let kind_lbl = card
                                    .blocked_kind
                                    .as_deref()
                                    .filter(|k| !k.trim().is_empty())
                                    .map(|k| format!(" [{}]", k.to_ascii_uppercase()))
                                    .unwrap_or_default();
                                let age_lbl = card
                                    .blocked_at
                                    .map(|ts| format!(" ({})", format_age(now_epoch, ts)))
                                    .unwrap_or_default();
                                ui.label(
                                    RichText::new(format!("! AGENT BLOCKED{kind_lbl}{age_lbl}"))
                                        .font(FontId::monospace(10.5))
                                        .strong()
                                        .color(COL_RED),
                                );
                                if let Some(reason) = card
                                    .blocked_reason
                                    .as_deref()
                                    .filter(|r| !r.trim().is_empty())
                                {
                                    ui.add_space(2.0);
                                    ui.label(
                                        RichText::new(reason)
                                            .font(FontId::monospace(10.0))
                                            .color(COL_RED_SOFT),
                                    );
                                }
                            });
                    }

                    if let Some(g_kind) = card
                        .guardrail_kind
                        .as_deref()
                        .filter(|k| !k.trim().is_empty())
                    {
                        ui.add_space(4.0);
                        Frame::new()
                            .fill(Color32::from_rgb(66, 18, 22))
                            .stroke(Stroke::new(1.4, COL_RED))
                            .corner_radius(CornerRadius::same(2))
                            .inner_margin(Margin::symmetric(8, 6))
                            .show(ui, |ui| {
                                ui.set_width((ui.available_width() - 2.0).max(100.0));
                                ui.label(
                                    RichText::new(format!(
                                        "! GUARDRAIL TRIPPED [{}] — NO AUTO-RETRY",
                                        g_kind.to_ascii_uppercase()
                                    ))
                                    .font(FontId::monospace(10.5))
                                    .strong()
                                    .color(COL_RED),
                                );
                                if let Some(reason) = card
                                    .guardrail_reason
                                    .as_deref()
                                    .filter(|r| !r.trim().is_empty())
                                {
                                    ui.add_space(2.0);
                                    ui.label(
                                        RichText::new(reason)
                                            .font(FontId::monospace(10.0))
                                            .color(COL_RED_SOFT),
                                    );
                                }
                            });
                    }

                    if card.needs_human_attention {
                        ui.add_space(4.0);
                        Frame::new()
                            .fill(Color32::from_rgb(56, 18, 20))
                            .stroke(Stroke::new(1.2, COL_RED))
                            .corner_radius(CornerRadius::same(2))
                            .inner_margin(Margin::symmetric(8, 5))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(format!(
                                        "! HUMAN ATTENTION REQUIRED (retries {}/{})",
                                        card.retry_count, card.max_retries
                                    ))
                                    .font(FontId::monospace(10.5))
                                    .strong()
                                    .color(COL_RED),
                                );
                            });
                    }

                    ui.add_space(6.0);
                    ui.separator();
                    ui.add_space(4.0);

                    // Spec Section
                    section_label(ui, "SPECIFICATION");
                    Frame::new()
                        .fill(Color32::from_rgb(10, 14, 19))
                        .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                        .corner_radius(CornerRadius::same(2))
                        .inner_margin(Margin::same(7))
                        .show(ui, |ui| {
                            ui.set_width((ui.available_width() - 2.0).max(100.0));
                            let spec_txt = if card.spec.trim().is_empty() {
                                "(no specification text)"
                            } else {
                                card.spec.as_str()
                            };
                            ui.label(
                                RichText::new(spec_txt)
                                    .font(FontId::monospace(11.0))
                                    .color(TEXT_PRIMARY_SPEC()),
                            );
                        });

                    ui.add_space(8.0);
                    section_label(ui, "TASK DAG, EPIC & SCOPE");
                    if card.status == CardStatus::Todo {
                        let readiness =
                            evaluate_card_schedule(card, all_cards, auto_plan_enabled, true);
                        let r_col = match readiness {
                            ScheduleReadiness::Ready { .. } => COL_DONE,
                            ScheduleReadiness::EpicNeedsDecomposition => COL_EPIC,
                            ScheduleReadiness::WaitingOnDependencies { .. } => COL_PROG,
                            ScheduleReadiness::ScopeLocked { .. } => COL_LOCKED,
                            ScheduleReadiness::AwaitingPlan => TEXT_MUTED,
                            ScheduleReadiness::NeedsHumanAttention => COL_RED,
                        };
                        ui.horizontal(|ui| {
                            badge_pill(ui, readiness.short_label(), r_col);
                            ui.label(
                                RichText::new(readiness.reason_summary())
                                    .font(FontId::monospace(10.0))
                                    .color(TEXT_SECONDARY),
                            );
                        });
                        ui.add_space(3.0);
                    }

                    if card.is_epic {
                        let prog = compute_epic_progress(&card.id, all_cards);
                        kv_row(
                            ui,
                            "EPIC PROGRESS",
                            &format!(
                                "{}/{} DONE (todo={}, prog={}, rev={})",
                                prog.done, prog.total, prog.todo, prog.in_progress, prog.in_review
                            ),
                        );
                        let children: Vec<&Card> = all_cards
                            .iter()
                            .filter(|c| c.parent_epic_id.as_deref() == Some(card.id.as_str()))
                            .collect();
                        for child in &children {
                            ui.horizontal(|ui| {
                                mini_tag(ui, child.status.as_str(), status_accent(child.status));
                                if ui
                                    .link(
                                        RichText::new(format!(
                                            "{} — {}",
                                            short_card_id(&child.id),
                                            truncate_right(&child.title, 34)
                                        ))
                                        .font(FontId::monospace(10.0))
                                        .color(TEXT_BRIGHT),
                                    )
                                    .clicked()
                                {
                                    ui_state.selected_card_id = Some(child.id.clone());
                                    actions.push(HudAction::KanbanSelectCard(child.id.clone()));
                                }
                            });
                        }
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            if card.status != CardStatus::Done
                                && action_btn(ui, "[DECOMPOSE EPIC]", COL_EPIC)
                            {
                                actions.push(HudAction::KanbanDecomposeEpic(card.id.clone()));
                            }
                            if card.status != CardStatus::Done
                                && prog.all_done()
                                && action_btn(ui, "[COMPLETE EPIC -> DONE]", COL_DONE)
                            {
                                actions.push(HudAction::KanbanCompleteEpic(card.id.clone()));
                            }
                        });
                    } else {
                        if let Some(ref epic_id) = card.parent_epic_id {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new("PARENT EPIC:")
                                        .font(FontId::monospace(10.0))
                                        .color(TEXT_MUTED),
                                );
                                if ui
                                    .link(
                                        RichText::new(epic_id)
                                            .font(FontId::monospace(10.0))
                                            .color(COL_EPIC),
                                    )
                                    .clicked()
                                {
                                    ui_state.selected_card_id = Some(epic_id.clone());
                                    actions.push(HudAction::KanbanSelectCard(epic_id.clone()));
                                }
                            });
                        }
                        if card.status == CardStatus::Todo
                            && action_btn(ui, "[PROMOTE & DECOMPOSE AS EPIC]", COL_EPIC)
                        {
                            actions.push(HudAction::KanbanDecomposeEpic(card.id.clone()));
                        }
                    }

                    if !card.depends_on.is_empty() {
                        ui.add_space(3.0);
                        ui.label(
                            RichText::new("DEPENDS ON:")
                                .font(FontId::monospace(9.5))
                                .color(TEXT_MUTED),
                        );
                        for dep_id in &card.depends_on {
                            let dep_card = all_cards.iter().find(|c| &c.id == dep_id);
                            ui.horizontal(|ui| {
                                if let Some(dc) = dep_card {
                                    mini_tag(ui, dc.status.as_str(), status_accent(dc.status));
                                    if ui
                                        .link(
                                            RichText::new(format!(
                                                "{} — {}",
                                                short_card_id(&dc.id),
                                                truncate_right(&dc.title, 30)
                                            ))
                                            .font(FontId::monospace(10.0))
                                            .color(TEXT_BRIGHT),
                                        )
                                        .clicked()
                                    {
                                        ui_state.selected_card_id = Some(dc.id.clone());
                                        actions.push(HudAction::KanbanSelectCard(dc.id.clone()));
                                    }
                                } else {
                                    mini_tag(ui, "MISSING", COL_RED);
                                    ui.label(
                                        RichText::new(dep_id)
                                            .font(FontId::monospace(10.0))
                                            .color(COL_RED_SOFT),
                                    );
                                }
                            });
                        }
                    }

                    let dependents = find_dependents(&card.id, all_cards);
                    if !dependents.is_empty() {
                        ui.add_space(3.0);
                        ui.label(
                            RichText::new("BLOCKS:")
                                .font(FontId::monospace(9.5))
                                .color(TEXT_MUTED),
                        );
                        for child in dependents {
                            ui.horizontal(|ui| {
                                mini_tag(ui, child.status.as_str(), status_accent(child.status));
                                if ui
                                    .link(
                                        RichText::new(format!(
                                            "{} — {}",
                                            short_card_id(&child.id),
                                            truncate_right(&child.title, 30)
                                        ))
                                        .font(FontId::monospace(10.0))
                                        .color(TEXT_SECONDARY),
                                    )
                                    .clicked()
                                {
                                    ui_state.selected_card_id = Some(child.id.clone());
                                    actions.push(HudAction::KanbanSelectCard(child.id.clone()));
                                }
                            });
                        }
                    }

                    // Inline editable DAG/Scope controls for non-DONE cards.
                    if card.status != CardStatus::Done {
                        if ui_state.plan_edit_card_id.as_deref() != Some(card.id.as_str()) {
                            ui_state.plan_edit_card_id = Some(card.id.clone());
                            ui_state.plan_edit_deps_text = card.depends_on.join(", ");
                            ui_state.plan_edit_scopes_text = card.scope_hints.join(", ");
                            ui_state.plan_edit_parent_epic =
                                card.parent_epic_id.clone().unwrap_or_default();
                            ui_state.plan_edit_branch_off_dep = card.branch_off_dep;
                        }
                        ui.add_space(4.0);
                        field_label(ui, "DEPS (COMMA-SEPARATED CARD IDS):");
                        ui.add(
                            TextEdit::singleline(&mut ui_state.plan_edit_deps_text)
                                .desired_width((ui.available_width() - 4.0).max(120.0))
                                .font(FontId::monospace(10.0))
                                .hint_text("card-aaa, card-bbb"),
                        );
                        field_label(ui, "SCOPE HINTS (PATHS / GLOBS, COMMA-SEPARATED):");
                        ui.add(
                            TextEdit::singleline(&mut ui_state.plan_edit_scopes_text)
                                .desired_width((ui.available_width() - 4.0).max(120.0))
                                .font(FontId::monospace(10.0))
                                .hint_text("crates/mid-kanban/src/db.rs, crates/mid-app/src/"),
                        );
                        ui.checkbox(
                            &mut ui_state.plan_edit_branch_off_dep,
                            RichText::new("Stacked branch off upstream dependency")
                                .font(FontId::monospace(10.0))
                                .color(TEXT_SECONDARY),
                        );
                        if action_btn(ui, "[SAVE DAG / SCOPES]", COL_EPIC) {
                            let parent_opt = {
                                let t = ui_state.plan_edit_parent_epic.trim();
                                if t.is_empty() {
                                    None
                                } else {
                                    Some(t.to_string())
                                }
                            };
                            actions.push(HudAction::KanbanPatchCardPlan {
                                card_id: card.id.clone(),
                                patch: CardPlanPatch {
                                    is_epic: None,
                                    parent_epic_id: Some(parent_opt),
                                    depends_on: Some(parse_list_field(
                                        &ui_state.plan_edit_deps_text,
                                    )),
                                    scope_hints: Some(parse_list_field(
                                        &ui_state.plan_edit_scopes_text,
                                    )),
                                    branch_off_dep: Some(ui_state.plan_edit_branch_off_dep),
                                    mark_planned: true,
                                    clear_planned: false,
                                },
                            });
                        }
                    } else if !card.scope_hints.is_empty() {
                        kv_row(ui, "SCOPES", &card.scope_hints.join(", "));
                    }

                    ui.add_space(8.0);
                    section_label(ui, "EXECUTION & RESOURCE PROFILE");
                    kv_row(ui, "REPO", &card.repo_path);
                    kv_row(ui, "BASE BRANCH", &card.base_branch);
                    if let Some(br) = &card.branch_name {
                        kv_row(ui, "BRANCH", br);
                    }
                    kv_row(
                        ui,
                        "WORKTREE",
                        card.worktree_path.as_deref().unwrap_or(if card.use_worktree {
                            "(pending on dispatch)"
                        } else {
                            "(disabled — runs in-place)"
                        }),
                    );
                    kv_row(ui, "HARNESS", &card.harness);
                    let res_str = format!(
                        "weight={} | ram={} | vram={}",
                        card.resource_profile.weight,
                        card.resource_profile
                            .est_ram_gb
                            .map(|v| format!("{v:.1} GB"))
                            .unwrap_or_else(|| "auto".to_string()),
                        card.resource_profile
                            .est_vram_gb
                            .map(|v| format!("{v:.1} GB"))
                            .unwrap_or_else(|| "none".to_string()),
                    );
                    kv_row(ui, "RESOURCES", &res_str);
                    kv_row(
                        ui,
                        "HERDR SESSION",
                        card.herdr_session_id.as_deref().unwrap_or("—"),
                    );
                    kv_row(
                        ui,
                        "HARNESS RESUME",
                        card.harness_session_id.as_deref().unwrap_or("—"),
                    );
                    if let Some(owner) = &card.lease_owner {
                        let sess_state = match_live_terminal_session(card, sessions)
                            .and_then(|sid| sessions.iter().find(|s| s.id == sid))
                            .map(|s| match s.state {
                                mid_core::AgentState::Working => "working",
                                mid_core::AgentState::Blocked => "blocked",
                                mid_core::AgentState::Idle => "idle",
                            })
                            .unwrap_or(if card.herdr_session_id.is_some() {
                                "session tracked"
                            } else {
                                "no session"
                            });
                        kv_row(ui, "OWNER / LIVENESS", &format!("{owner} ({sess_state})"));
                    }
                    kv_row(
                        ui,
                        "RETRIES",
                        &format!("{}/{}", card.retry_count, card.max_retries),
                    );
                    if card.review_stage != ReviewStage::None {
                        kv_row(
                            ui,
                            "REVIEW STAGE",
                            &format!(
                                "{} (QA rounds={}, conflict rounds={})",
                                card.review_stage.display_label(),
                                card.pre_review_rounds,
                                card.conflict_resolution_rounds
                            ),
                        );
                    }
                    if let Some(pending_actor) = &card.pending_approval_actor {
                        kv_row(
                            ui,
                            "AUTO-MERGE",
                            &format!(
                                "QUEUED by {pending_actor} -> {}",
                                card.base_branch
                            ),
                        );
                    }
                    if let Some(rsid) = &card.reviewer_session_id {
                        kv_row(ui, "QA SESSION", rsid);
                    }

                    // Compact Code Review, Verification & Pre-Human QA Summary Panel
                    ui.add_space(8.0);
                    ui.separator();
                    ui.add_space(6.0);
                    draw_inspector_review_preview(
                        ui,
                        card,
                        review_preview,
                        review_loading,
                        verify_running,
                        sessions,
                        actions,
                    );

                    ui.add_space(8.0);
                    section_label(ui, "DURATION TELEMETRY & GUARDRAILS");
                    let eff_g = board_guardrails.resolve_for_overrides(&card.guardrails);
                    let run_cap_lbl = eff_g
                        .max_runtime_secs
                        .map(format_guardrail_duration)
                        .unwrap_or_else(|| "unlimited".to_string());
                    let run_src = if card.guardrails.max_runtime_secs.is_some() {
                        "card override"
                    } else {
                        "board default"
                    };
                    kv_row(
                        ui,
                        "ACTIVE TIME",
                        &format!(
                            "{} total (run: {} / {}, {run_src})",
                            format_guardrail_duration(card.telemetry.active_secs),
                            format_guardrail_duration(card.telemetry.run_active_secs),
                            run_cap_lbl
                        ),
                    );
                    let idle_cap_lbl = eff_g
                        .max_idle_secs
                        .map(format_guardrail_duration)
                        .unwrap_or_else(|| "unlimited".to_string());
                    let idle_src = if card.guardrails.max_idle_secs.is_some() {
                        "card override"
                    } else {
                        "board default"
                    };
                    kv_row(
                        ui,
                        "IDLE / BLOCKED",
                        &format!(
                            "{} idle, {} blocked (streak: {} / {}, {idle_src})",
                            format_guardrail_duration(card.telemetry.idle_secs),
                            format_guardrail_duration(card.telemetry.blocked_secs),
                            format_guardrail_duration(card.telemetry.run_idle_secs),
                            idle_cap_lbl
                        ),
                    );
                    let tok_cap_lbl = eff_g
                        .max_tokens
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| "unlimited".to_string());
                    let tok_src = if card.guardrails.max_tokens.is_some() {
                        "card override"
                    } else {
                        "board default"
                    };
                    let tok_str = match (
                        card.telemetry.input_tokens,
                        card.telemetry.output_tokens,
                        card.telemetry.total_tokens(),
                    ) {
                        (Some(i), Some(o), Some(t)) => {
                            format!("{t} total ({i} in / {o} out; cap: {tok_cap_lbl}, {tok_src})")
                        }
                        (_, _, Some(t)) => format!("{t} total (cap: {tok_cap_lbl}, {tok_src})"),
                        _ => format!("awaiting telemetry (cap: {tok_cap_lbl}, {tok_src})"),
                    };
                    kv_row(ui, "TOKENS", &tok_str);

                    let cost_cap_lbl = eff_g
                        .max_cost_usd
                        .map(|v| format!("${v:.2}"))
                        .unwrap_or_else(|| "unlimited".to_string());
                    let cost_src = if card.guardrails.max_cost_usd.is_some() {
                        "card override"
                    } else {
                        "board default"
                    };
                    let cost_str = match card.telemetry.cost_usd {
                        Some(c) => format!("${c:.4} (cap: {cost_cap_lbl}, {cost_src})"),
                        None => format!("awaiting telemetry (cap: {cost_cap_lbl}, {cost_src})"),
                    };
                    kv_row(ui, "EST. COST", &cost_str);

                    ui.add_space(8.0);
                    ui.separator();
                    ui.add_space(6.0);
                    section_label(ui, "ACTIONS");

                    // Priority / Column Order quick controls (in addition to board drag-and-drop).
                    if let Some((idx, total)) = column_order
                        && total >= 2
                    {
                        ui.horizontal(|ui| {
                            let rank_label = if card.status == CardStatus::Todo {
                                format!("PRIORITY: #{} / {}", idx + 1, total)
                            } else {
                                format!("ORDER: #{} / {}", idx + 1, total)
                            };
                            ui.label(
                                RichText::new(rank_label)
                                    .font(FontId::monospace(10.0))
                                    .strong()
                                    .color(if idx == 0 && card.status == CardStatus::Todo {
                                        COL_PHOSPHOR
                                    } else {
                                        TEXT_SECONDARY
                                    }),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if small_order_btn(ui, "DOWN", idx + 1 < total, TEXT_BRIGHT) {
                                        actions.push(HudAction::KanbanReorderCard {
                                            card_id: card.id.clone(),
                                            target_index: idx + 1,
                                        });
                                    }
                                    if small_order_btn(ui, "UP", idx > 0, TEXT_BRIGHT) {
                                        actions.push(HudAction::KanbanReorderCard {
                                            card_id: card.id.clone(),
                                            target_index: idx.saturating_sub(1),
                                        });
                                    }
                                    if card.status == CardStatus::Todo
                                        && small_order_btn(ui, "TOP", idx > 0, COL_PHOSPHOR)
                                    {
                                        actions.push(HudAction::KanbanReorderCard {
                                            card_id: card.id.clone(),
                                            target_index: 0,
                                        });
                                    }
                                },
                            );
                        });
                        ui.add_space(5.0);
                    }

                    // Attach Live Terminal & manual Ask Status buttons when a live session matches.
                    if let Some(live_sid) = match_live_terminal_session(card, sessions) {
                        let attach_lbl = if card.is_blocked {
                            format!("[ATTACH LIVE TERMINAL TO UNBLOCK: {live_sid}]")
                        } else {
                            format!("[ATTACH LIVE TERMINAL: {live_sid}]")
                        };
                        let attach_col = if card.is_blocked {
                            COL_RED
                        } else {
                            COL_PHOSPHOR
                        };
                        if action_btn(ui, &attach_lbl, attach_col) {
                            actions.push(HudAction::KanbanAttachTerminal(live_sid.to_string()));
                        }
                        if card.status == CardStatus::InProgress
                            && !card.review_stage.is_auto_review_active()
                        {
                            ui.add_space(4.0);
                            if action_btn(ui, "[ASK STATUS]", COL_PROG) {
                                actions.push(HudAction::KanbanAskStatus(card.id.clone()));
                            }
                        }
                        ui.add_space(4.0);
                    }

                    // Manual Block / Unblock toggle for IN_PROGRESS cards.
                    if card.is_blocked {
                        if action_btn(ui, "[CLEAR BLOCKED FLAG]", COL_DONE) {
                            actions.push(HudAction::KanbanUnblockCard(card.id.clone()));
                        }
                        ui.add_space(4.0);
                    } else if card.status == CardStatus::InProgress {
                        if action_btn(ui, "[MARK BLOCKED]", COL_RED) {
                            actions.push(HudAction::KanbanBlockCard {
                                card_id: card.id.clone(),
                                reason: "Marked blocked in Kanban UI".to_string(),
                            });
                        }
                        ui.add_space(4.0);
                    }

                    // TODO card actions: Dispatch or Claim (non-epic worker cards only).
                    if card.status == CardStatus::Todo
                        && !card.needs_human_attention
                        && !card.is_epic
                    {
                        ui.horizontal(|ui| {
                            if action_btn(ui, "[DISPATCH CARD]", COL_PHOSPHOR) {
                                actions.push(HudAction::KanbanDispatchCard(card.id.clone()));
                            }
                            if action_btn(ui, "[CLAIM ONLY]", COL_TODO) {
                                actions.push(HudAction::KanbanClaimCard(card.id.clone()));
                            }
                        });
                        ui.add_space(4.0);
                    }

                    // Clear Attention / Requeue when flagged.
                    if card.needs_human_attention {
                        if action_btn(ui, "[CLEAR ATTENTION & REQUEUE -> TODO]", COL_PROG) {
                            actions.push(HudAction::KanbanClearAttention(card.id.clone()));
                        }
                        ui.add_space(4.0);
                    }

                    // Permanent Delete (TODO and IN_PROGRESS cards; opens confirmation modal).
                    if matches!(card.status, CardStatus::Todo | CardStatus::InProgress) {
                        let del_label = if card.status == CardStatus::InProgress {
                            "[STOP & DELETE CARD]"
                        } else {
                            "[DELETE CARD]"
                        };
                        if action_btn(ui, del_label, COL_RED) {
                            ui_state.confirm_delete_card_id = Some(card.id.clone());
                        }
                        ui.add_space(4.0);
                    }

                    // Active Automated Pre-Human QA Controls
                    if card.status == CardStatus::InProgress
                        && card.review_stage.is_auto_review_active()
                    {
                        if action_btn(ui, "[ESCALATE TO HUMAN REVIEW NOW]", COL_REV) {
                            actions.push(HudAction::KanbanEscalatePreReview(card.id.clone()));
                        }
                        ui.add_space(4.0);
                    }

                    // Conflict-resolution status panel (with option to cancel queued auto-merge).
                    if card.status == CardStatus::InProgress
                        && (card.review_stage == ReviewStage::ResolvingConflicts
                            || card.has_pending_approval())
                    {
                        Frame::new()
                            .fill(Color32::from_rgb(30, 24, 14))
                            .stroke(Stroke::new(1.1, COL_PROG))
                            .corner_radius(CornerRadius::same(3))
                            .inner_margin(Margin::same(8))
                            .show(ui, |ui| {
                                let heading = if card.has_pending_approval() {
                                    format!(
                                        "AUTO-MERGE QUEUED -> {} (RESOLVING CONFLICTS)",
                                        card.base_branch
                                    )
                                } else {
                                    format!(
                                        "RESOLVING MERGE CONFLICTS WITH {}",
                                        card.base_branch
                                    )
                                };
                                ui.label(
                                    RichText::new(heading)
                                        .font(FontId::monospace(10.0))
                                        .strong()
                                        .color(COL_PROG),
                                );
                                let detail = if let Some(ref who) = card.pending_approval_actor {
                                    format!(
                                        "Approved by {who}. Once the agent merges {}, resolves conflicts, and passes verification, this card will auto-merge to DONE.",
                                        card.base_branch
                                    )
                                } else {
                                    format!(
                                        "Agent is merging {} into the card branch and resolving conflicts. Card will return to IN_REVIEW once verified.",
                                        card.base_branch
                                    )
                                };
                                ui.label(
                                    RichText::new(detail)
                                        .font(FontId::monospace(9.5))
                                        .color(TEXT_SECONDARY),
                                );
                                if card.has_pending_approval() {
                                    ui.add_space(4.0);
                                    if action_btn(ui, "[CANCEL AUTO-MERGE]", COL_RED) {
                                        actions.push(HudAction::KanbanCancelAutoMerge(
                                            card.id.clone(),
                                        ));
                                    }
                                }
                            });
                        ui.add_space(6.0);
                    }

                    // Mandatory Human Review Gate (`IN_REVIEW` -> `DONE` or `IN_PROGRESS` with note).
                    if card.status == CardStatus::InReview {
                        let has_merge_conflict = review_preview.is_some_and(|p| {
                            matches!(p.merge_readiness, MergeReadiness::Conflict { .. })
                        });
                        ui.horizontal(|ui| {
                            if action_btn(ui, "[OPEN DIFF & COMMIT REVIEW]", COL_REV) {
                                actions.push(HudAction::KanbanOpenReviewSurface(card.id.clone()));
                            }
                            if action_btn(ui, "[RUN QA AGENT]", COL_TODO) {
                                actions.push(HudAction::KanbanDispatchPreReview(card.id.clone()));
                            }
                        });
                        ui.add_space(6.0);
                        Frame::new()
                            .fill(Color32::from_rgb(20, 24, 34))
                            .stroke(Stroke::new(1.2, COL_REV))
                            .corner_radius(CornerRadius::same(3))
                            .inner_margin(Margin::same(8))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new("HUMAN REVIEW GATE (REQUIRED)")
                                        .font(FontId::monospace(10.5))
                                        .strong()
                                        .color(COL_REV),
                                );
                                ui.add_space(4.0);

                                if has_merge_conflict {
                                    ui.label(
                                        RichText::new(format!(
                                            "! Merge conflict against `{}` detected — Approve will auto-dispatch the agent to resolve conflicts and finish merging to DONE, or resolve first for re-review.",
                                            card.base_branch
                                        ))
                                        .font(FontId::monospace(9.5))
                                        .color(COL_PROG),
                                    );
                                    ui.add_space(4.0);
                                }

                                ui.label(
                                    RichText::new("Approval note (optional):")
                                        .font(FontId::monospace(9.5))
                                        .color(TEXT_MUTED),
                                );
                                ui.add(
                                    TextEdit::singleline(&mut ui_state.approve_note)
                                        .desired_width(ui.available_width())
                                        .font(FontId::monospace(11.0))
                                        .hint_text("e.g. LGTM, tests verified"),
                                );
                                ui.add_space(4.0);
                                let approve_label = if card.branch_name.is_some() {
                                    if has_merge_conflict {
                                        format!("[APPROVE, RESOLVE & AUTO-MERGE -> {}]", card.base_branch)
                                    } else {
                                        format!("[APPROVE & MERGE -> {}]", card.base_branch)
                                    }
                                } else {
                                    "[APPROVE -> DONE]".to_string()
                                };
                                if action_btn(ui, &approve_label, COL_DONE) {
                                    let note = ui_state.approve_note.trim();
                                    actions.push(HudAction::KanbanApproveCard {
                                        card_id: card.id.clone(),
                                        note: (!note.is_empty()).then(|| note.to_string()),
                                    });
                                    ui_state.approve_note.clear();
                                }
                                if has_merge_conflict && card.branch_name.is_some() {
                                    ui.add_space(4.0);
                                    if action_btn(
                                        ui,
                                        "[RESOLVE CONFLICTS WITH AGENT]",
                                        COL_PROG,
                                    ) {
                                        actions.push(HudAction::KanbanResolveConflicts(
                                            card.id.clone(),
                                        ));
                                    }
                                }

                                ui.add_space(8.0);
                                ui.separator();
                                ui.add_space(6.0);

                                ui.label(
                                    RichText::new("Rejection review note (required for resume):")
                                        .font(FontId::monospace(9.5))
                                        .color(TEXT_MUTED),
                                );
                                ui.add(
                                    TextEdit::multiline(&mut ui_state.reject_note)
                                        .desired_rows(2)
                                        .desired_width(ui.available_width())
                                        .font(FontId::monospace(11.0))
                                        .hint_text("Explain what must be fixed before resuming..."),
                                );
                                if let Some(err) = &ui_state.reject_validation_error {
                                    ui.label(
                                        RichText::new(err)
                                            .font(FontId::monospace(10.0))
                                            .color(COL_RED),
                                    );
                                }
                                ui.add_space(4.0);
                                if action_btn(ui, "[REJECT & RESUME -> IN_PROGRESS]", COL_RED) {
                                    let note = ui_state.reject_note.trim();
                                    if note.is_empty() {
                                        ui_state.reject_validation_error = Some(
                                            "Enter a review note before rejecting.".to_string(),
                                        );
                                    } else {
                                        ui_state.reject_validation_error = None;
                                        actions.push(HudAction::KanbanRejectAndResume {
                                            card_id: card.id.clone(),
                                            note: note.to_string(),
                                        });
                                        ui_state.reject_note.clear();
                                    }
                                }
                            });
                        ui.add_space(6.0);
                    }

                    // Cleanup Worktree when DONE and worktree exists.
                    if card.status == CardStatus::Done && card.worktree_path.is_some() {
                        if action_btn(ui, "[CLEANUP WORKTREE]", COL_PROG) {
                            actions.push(HudAction::KanbanCleanupWorktree(card.id.clone()));
                        }
                        ui.add_space(6.0);
                    }

                    // Append-only `card_events` Audit Timeline (filter out legacy `heartbeat` spam rows)
                    let visible_events: Vec<&CardEvent> = card_events
                        .iter()
                        .filter(|ev| ev.event_type != "heartbeat")
                        .collect();
                    ui.separator();
                    ui.add_space(6.0);
                    section_label(ui, &format!("AUDIT LOG ({} EVENTS)", visible_events.len()));

                    if visible_events.is_empty() {
                        ui.label(
                            RichText::new("No recorded events.")
                                .font(FontId::monospace(10.0))
                                .color(TEXT_MUTED),
                        );
                    } else {
                        for ev in visible_events.into_iter().rev() {
                            let ev_col = match ev.event_type.as_str() {
                                "approved"
                                | "branch_merged"
                                | "auto_merge_completed"
                                | "worktree_cleaned"
                                | "card_unblocked"
                                | "session_closed"
                                | "verification_passed"
                                | "pre_review_passed" => COL_DONE,
                                "rejected"
                                | "failed"
                                | "execution_failed"
                                | "lease_expired"
                                | "guardrail_tripped"
                                | "needs_human_attention"
                                | "resume_attempt_failed"
                                | "card_blocked"
                                | "session_close_failed"
                                | "merge_failed"
                                | "auto_merge_failed"
                                | "verification_failed"
                                | "pre_review_rejected"
                                | "pre_review_failed" => COL_RED,
                                "conflict_resolution_requested"
                                | "pending_approval_cancelled" => COL_PROG,
                                "submitted_for_review"
                                | "review_submitted"
                                | "pre_review_queued"
                                | "pre_review_started"
                                | "pre_review_escalated" => COL_REV,
                                "claimed"
                                | "card_claimed"
                                | "dispatched"
                                | "session_resumed"
                                | "resume_fallback"
                                | "status_check_sent" => COL_PROG,
                                _ => COL_TODO,
                            };
                            Frame::new()
                                .fill(Color32::from_rgb(11, 15, 20))
                                .stroke(Stroke::new(0.8, BORDER_SUBTLE))
                                .corner_radius(CornerRadius::same(2))
                                .inner_margin(Margin::symmetric(7, 4))
                                .show(ui, |ui| {
                                    ui.set_width((ui.available_width() - 2.0).max(100.0));
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new(format!("#{} {}", ev.id, ev.event_type))
                                                .font(FontId::monospace(10.0))
                                                .strong()
                                                .color(ev_col),
                                        );
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                ui.label(
                                                    RichText::new(format_age(
                                                        now_epoch,
                                                        ev.created_at,
                                                    ))
                                                    .font(FontId::monospace(9.5))
                                                    .color(TEXT_MUTED),
                                                );
                                            },
                                        );
                                    });
                                    ui.label(
                                        RichText::new(format!("by {}", ev.actor))
                                            .font(FontId::monospace(9.5))
                                            .color(TEXT_SECONDARY),
                                    );
                                    if !ev.payload_json.is_empty() && ev.payload_json != "{}" {
                                        ui.label(
                                            RichText::new(&ev.payload_json)
                                                .font(FontId::monospace(9.5))
                                                .color(TEXT_MUTED),
                                        );
                                    }
                                });
                            ui.add_space(4.0);
                        }
                    }
                });
            });
        });
}

fn repo_dropdown_row(
    ui: &mut egui::Ui,
    width: f32,
    label: RichText,
    selected: bool,
    base_fill: Color32,
    hover_fill: Color32,
    border: Stroke,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 22.0), egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let fill = if resp.hovered() {
            hover_fill
        } else if selected {
            CARD_BG_SELECTED
        } else {
            base_fill
        };
        let stroke = if resp.hovered() {
            Stroke::new(1.0, COL_PHOSPHOR)
        } else {
            border
        };
        ui.painter().rect(
            rect,
            CornerRadius::same(2),
            fill,
            stroke,
            egui::StrokeKind::Inside,
        );
        let galley = egui::WidgetText::from(label).into_galley(
            ui,
            Some(egui::TextWrapMode::Truncate),
            (width - 12.0).max(20.0),
            egui::TextStyle::Monospace,
        );
        let text_pos = Pos2::new(rect.left() + 6.0, rect.center().y - galley.size().y * 0.5);
        ui.painter().galley(text_pos, galley, TEXT_BRIGHT);
    }
    resp
}

fn draw_create_card_modal(
    ctx: &Context,
    snapshot: Option<&BoardSnapshot>,
    ui_state: &mut KanbanUiState,
    actions: &mut Vec<HudAction>,
) {
    let was_dropdown_open = ui_state.repo_dropdown_open;
    let mut repo_combo_rect: Option<Rect> = None;

    egui::Area::new(egui::Id::unique("kanban_create_card_modal"))
        .fade_in(false)
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .order(egui::Order::Tooltip)
        .show(ctx, |ui| {
            Frame::new()
                .fill(MODAL_BG)
                .stroke(Stroke::new(1.6, COL_PHOSPHOR))
                .corner_radius(CornerRadius::same(3))
                .inner_margin(Margin::same(14))
                .show(ui, |ui| {
                    ui.set_width(470.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("CREATE NEW FACTORY CARD")
                                .font(FontId::monospace(13.5))
                                .strong()
                                .color(COL_PHOSPHOR),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .button(
                                    RichText::new("[×]")
                                        .font(FontId::monospace(11.0))
                                        .color(TEXT_MUTED),
                                )
                                .clicked()
                            {
                                ui_state.close_create_modal();
                            }
                        });
                    });
                    ui.separator();
                    ui.add_space(4.0);

                    field_label(ui, "TITLE:");
                    ui.add(
                        TextEdit::singleline(&mut ui_state.create_form.title)
                            .desired_width(440.0)
                            .font(FontId::monospace(12.0))
                            .hint_text("e.g. Implement rate limiter middleware"),
                    );
                    ui.add_space(5.0);

                    field_label(ui, "SPECIFICATION / ACCEPTANCE CRITERIA:");
                    ui.add(
                        TextEdit::multiline(&mut ui_state.create_form.spec)
                            .desired_rows(3)
                            .desired_width(440.0)
                            .font(FontId::monospace(11.5))
                            .hint_text("Describe scope, files, tests, and done criteria..."),
                    );
                    ui.add_space(5.0);

                    if ui_state.repo_picker_in_flight {
                        field_label(
                            ui,
                            "REPOSITORY PATH: (waiting for native folder selector...)",
                        );
                    } else {
                        field_label(ui, "REPOSITORY PATH:");
                    }
                    let combo_row = ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        let text_resp = ui.add(
                            TextEdit::singleline(&mut ui_state.create_form.repo_path)
                                .desired_width(406.0)
                                .font(FontId::monospace(11.5))
                                .hint_text("Select recent folder or enter path..."),
                        );
                        if text_resp.clicked() && !ui_state.repo_dropdown_open {
                            ui_state.repo_dropdown_open = true;
                        }
                        if text_resp.changed() {
                            ui_state.repo_path_manually_set = true;
                            ui_state.repo_dropdown_open = false;
                        }
                        if text_resp.has_focus()
                            && ui.input(|i| i.key_pressed(egui::Key::ArrowDown))
                        {
                            ui_state.repo_dropdown_open = true;
                        }

                        let toggle_glyph = if ui_state.repo_dropdown_open {
                            "▴"
                        } else {
                            "▾"
                        };
                        let toggle_btn = ui
                            .add_sized(
                                Vec2::new(30.0, text_resp.rect.height()),
                                egui::Button::new(
                                    RichText::new(toggle_glyph)
                                        .font(FontId::monospace(12.0))
                                        .color(if ui_state.repo_dropdown_open {
                                            COL_PHOSPHOR
                                        } else {
                                            TEXT_BRIGHT
                                        }),
                                )
                                .fill(if ui_state.repo_dropdown_open {
                                    CARD_BG_SELECTED
                                } else {
                                    Color32::from_rgb(18, 26, 34)
                                })
                                .stroke(Stroke::new(
                                    1.0,
                                    if ui_state.repo_dropdown_open {
                                        COL_PHOSPHOR
                                    } else {
                                        BORDER_SLATE
                                    },
                                ))
                                .corner_radius(CornerRadius::same(2)),
                            )
                            .on_hover_text("Recent folders & native directory picker");
                        if toggle_btn.clicked() {
                            ui_state.repo_dropdown_open = !ui_state.repo_dropdown_open;
                        }
                        #[cfg(test)]
                        {
                            ui_state.last_repo_text_rect = Some(text_resp.rect);
                            ui_state.last_repo_dropdown_toggle_rect = Some(toggle_btn.rect);
                        }
                    });
                    repo_combo_rect = Some(combo_row.response.rect);
                    ui.add_space(5.0);

                    let form = &mut ui_state.create_form;

                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            field_label(ui, "BASE BRANCH:");
                            ui.add(
                                TextEdit::singleline(&mut form.base_branch)
                                    .desired_width(170.0)
                                    .font(FontId::monospace(11.5)),
                            );
                        });
                        ui.add_space(12.0);
                        ui.vertical(|ui| {
                            field_label(ui, "HARNESS:");
                            ui.horizontal(|ui| {
                                for preset in HARNESS_PRESETS {
                                    let active = form.harness.eq_ignore_ascii_case(preset);
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new(preset)
                                                    .font(FontId::monospace(10.5))
                                                    .color(if active {
                                                        COL_TODO
                                                    } else {
                                                        TEXT_MUTED
                                                    }),
                                            )
                                            .fill(if active {
                                                Color32::from_rgb(24, 38, 56)
                                            } else {
                                                Color32::from_rgb(16, 22, 28)
                                            })
                                            .stroke(Stroke::new(
                                                1.0,
                                                if active { COL_TODO } else { BORDER_SUBTLE },
                                            )),
                                        )
                                        .clicked()
                                    {
                                        form.harness = preset.to_string();
                                    }
                                }
                            });
                        });
                    });

                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.checkbox(
                            &mut form.use_worktree,
                            RichText::new("Dedicated git worktree (recommended)")
                                .font(FontId::monospace(10.5))
                                .color(TEXT_BRIGHT),
                        );
                        ui.add_space(10.0);
                        ui.checkbox(
                            &mut form.is_epic,
                            RichText::new("Parent Epic / PRD")
                                .font(FontId::monospace(10.5))
                                .color(COL_EPIC),
                        );
                    });

                    ui.add_space(4.0);
                    egui::CollapsingHeader::new(
                        RichText::new("DAG, EPIC & SCOPE HINTS (OPTIONAL)")
                            .font(FontId::monospace(10.0))
                            .strong()
                            .color(COL_EPIC),
                    )
                    .id_salt("create_card_dag_scope_section")
                    .default_open(false)
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                field_label(ui, "PARENT EPIC ID:");
                                ui.add(
                                    TextEdit::singleline(&mut form.parent_epic_id)
                                        .desired_width(200.0)
                                        .font(FontId::monospace(10.5))
                                        .hint_text("card-epic..."),
                                );
                            });
                            ui.add_space(10.0);
                            ui.vertical(|ui| {
                                field_label(ui, "DEPENDS ON (COMMA-SEP):");
                                ui.add(
                                    TextEdit::singleline(&mut form.depends_on_text)
                                        .desired_width(210.0)
                                        .font(FontId::monospace(10.5))
                                        .hint_text("card-aaa, card-bbb"),
                                );
                            });
                        });
                        ui.add_space(4.0);
                        field_label(ui, "SCOPE HINTS (COMMA-SEP FILE/DIR/GLOBS):");
                        ui.add(
                            TextEdit::singleline(&mut form.scope_hints_text)
                                .desired_width(420.0)
                                .font(FontId::monospace(10.5))
                                .hint_text("crates/mid-kanban/src/db.rs, crates/mid-app/src/"),
                        );
                        ui.checkbox(
                            &mut form.branch_off_dep,
                            RichText::new("Stacked branch off upstream dependency")
                                .font(FontId::monospace(10.0))
                                .color(TEXT_SECONDARY),
                        );
                    });

                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            field_label(ui, "WEIGHT:");
                            ui.add(
                                TextEdit::singleline(&mut form.weight_str)
                                    .desired_width(80.0)
                                    .font(FontId::monospace(11.5)),
                            );
                        });
                        ui.add_space(12.0);
                        ui.vertical(|ui| {
                            field_label(ui, "EST RAM GB (OPT):");
                            ui.add(
                                TextEdit::singleline(&mut form.est_ram_gb_str)
                                    .desired_width(120.0)
                                    .font(FontId::monospace(11.5))
                                    .hint_text("auto"),
                            );
                        });
                        ui.add_space(12.0);
                        ui.vertical(|ui| {
                            field_label(ui, "EST VRAM GB (OPT):");
                            ui.add(
                                TextEdit::singleline(&mut form.est_vram_gb_str)
                                    .desired_width(120.0)
                                    .font(FontId::monospace(11.5))
                                    .hint_text("none"),
                            );
                        });
                    });

                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            field_label(ui, "MAX ACTIVE (m):");
                            ui.add(
                                TextEdit::singleline(&mut form.max_runtime_mins_str)
                                    .desired_width(98.0)
                                    .font(FontId::monospace(11.0))
                                    .hint_text("def (0=off)"),
                            );
                        });
                        ui.add_space(8.0);
                        ui.vertical(|ui| {
                            field_label(ui, "MAX IDLE (m):");
                            ui.add(
                                TextEdit::singleline(&mut form.max_idle_mins_str)
                                    .desired_width(98.0)
                                    .font(FontId::monospace(11.0))
                                    .hint_text("def (0=off)"),
                            );
                        });
                        ui.add_space(8.0);
                        ui.vertical(|ui| {
                            field_label(ui, "MAX TOKENS:");
                            ui.add(
                                TextEdit::singleline(&mut form.max_tokens_str)
                                    .desired_width(106.0)
                                    .font(FontId::monospace(11.0))
                                    .hint_text("def (0=off)"),
                            );
                        });
                        ui.add_space(8.0);
                        ui.vertical(|ui| {
                            field_label(ui, "MAX COST ($):");
                            ui.add(
                                TextEdit::singleline(&mut form.max_cost_usd_str)
                                    .desired_width(98.0)
                                    .font(FontId::monospace(11.0))
                                    .hint_text("e.g. 2.50"),
                            );
                        });
                    });

                    ui.add_space(6.0);
                    field_label(
                        ui,
                        "VERIFY COMMANDS OVERRIDE (OPT, ONE PER LINE: `cargo test` OR `lint=cargo clippy`):",
                    );
                    ui.add(
                        TextEdit::multiline(&mut form.verify_commands_text)
                            .desired_rows(2)
                            .desired_width(440.0)
                            .font(FontId::monospace(10.5))
                            .hint_text("Leave blank to inherit board / .mid-factory.json checks"),
                    );

                    if let Some(err) = &form.validation_error {
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(err)
                                .font(FontId::monospace(10.5))
                                .color(COL_RED),
                        );
                    }

                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if action_btn(ui, "[CREATE CARD]", COL_DONE)
                            && let Some(req) = ui_state.create_form.try_build_request()
                        {
                            actions.push(HudAction::KanbanCreateCard(req));
                            ui_state.create_form.reset_keeping_repo();
                            ui_state.close_create_modal();
                        }
                        if action_btn(ui, "[CANCEL]", TEXT_MUTED) {
                            ui_state.close_create_modal();
                        }
                    });
                });
        });

    if ui_state.create_modal_open
        && ui_state.repo_dropdown_open
        && let Some(combo_rect) = repo_combo_rect
    {
        let opened_this_frame = !was_dropdown_open;
        let recent_folders = collect_recent_repo_folders(
            snapshot,
            &ui_state.recent_repo_paths,
            &ui_state.create_form.repo_path,
        );
        let current_norm = normalize_recent_repo_path(&ui_state.create_form.repo_path);
        let mut item_activated = false;

        let dropdown_pos = Pos2::new(combo_rect.left(), combo_rect.bottom() + 2.0);
        let dropdown_width = combo_rect.width().max(440.0);
        let inner_width = (dropdown_width - 12.0).max(200.0);

        let area_resp = egui::Area::new(egui::Id::unique("kanban_create_repo_dropdown"))
            .fade_in(false)
            .fixed_pos(dropdown_pos)
            .order(egui::Order::Tooltip)
            .interactable(true)
            .show(ctx, |ui| {
                Frame::new()
                    .fill(Color32::from_rgb(15, 22, 30))
                    .stroke(Stroke::new(1.2, COL_PHOSPHOR))
                    .corner_radius(CornerRadius::same(3))
                    .inner_margin(Margin::symmetric(6, 5))
                    .show(ui, |ui| {
                        ui.set_width(inner_width);
                        ui.spacing_mut().item_spacing.y = 2.0;

                        ui.label(
                            RichText::new("RECENT FOLDERS")
                                .font(FontId::monospace(9.0))
                                .strong()
                                .color(TEXT_MUTED),
                        );

                        if recent_folders.is_empty() {
                            ui.label(
                                RichText::new("  No recent folders yet")
                                    .font(FontId::monospace(10.5))
                                    .color(TEXT_MUTED),
                            );
                        } else {
                            for folder in &recent_folders {
                                let is_current = current_norm.as_deref() == Some(folder.as_str());
                                let display = truncate_path_left(folder, 54);
                                let prefix = if is_current { "▸ " } else { "  " };
                                let row_resp = repo_dropdown_row(
                                    ui,
                                    inner_width,
                                    RichText::new(format!("{prefix}{display}"))
                                        .font(FontId::monospace(11.0))
                                        .color(if is_current {
                                            COL_PHOSPHOR
                                        } else {
                                            TEXT_BRIGHT
                                        }),
                                    is_current,
                                    Color32::TRANSPARENT,
                                    Color32::from_rgb(24, 38, 54),
                                    if is_current {
                                        Stroke::new(1.0, BORDER_SLATE)
                                    } else {
                                        Stroke::NONE
                                    },
                                );
                                #[cfg(test)]
                                ui_state
                                    .last_repo_dropdown_item_rects
                                    .push((folder.clone(), row_resp.rect));
                                let row_resp = if display != *folder {
                                    row_resp.on_hover_text(folder)
                                } else {
                                    row_resp
                                };
                                if row_resp.clicked() {
                                    ui_state.create_form.repo_path = folder.clone();
                                    ui_state.create_form.validation_error = None;
                                    ui_state.repo_path_manually_set = true;
                                    ui_state.repo_dropdown_open = false;
                                    item_activated = true;
                                }
                            }
                        }

                        ui.add_space(2.0);
                        ui.separator();
                        ui.add_space(2.0);

                        let browse_label = if ui_state.repo_picker_in_flight {
                            "...  Waiting for native folder selector..."
                        } else {
                            "...  Browse folder..."
                        };
                        let browse_resp = ui
                            .add_enabled_ui(!ui_state.repo_picker_in_flight, |ui| {
                                repo_dropdown_row(
                                    ui,
                                    inner_width,
                                    RichText::new(browse_label)
                                        .font(FontId::monospace(11.0))
                                        .strong()
                                        .color(if ui_state.repo_picker_in_flight {
                                            COL_PROG
                                        } else {
                                            COL_TODO
                                        }),
                                    false,
                                    Color32::from_rgb(18, 28, 40),
                                    Color32::from_rgb(26, 44, 62),
                                    Stroke::new(1.0, BORDER_SUBTLE),
                                )
                            })
                            .inner;
                        #[cfg(test)]
                        {
                            ui_state.last_repo_browse_rect = Some(browse_resp.rect);
                        }
                        if browse_resp.clicked() {
                            ui_state.repo_dropdown_open = false;
                            item_activated = true;
                            actions.push(HudAction::KanbanPickRepoFolder {
                                starting_dir: ui_state.create_form.repo_path.trim().to_string(),
                            });
                        }
                    });
            });
        ctx.move_to_top(area_resp.response.layer_id);

        if !opened_this_frame && !item_activated {
            let dropdown_rect = area_resp.response.rect;
            let clicked_outside = ctx.input(|i| {
                i.pointer.any_pressed()
                    && i.pointer.interact_pos().is_some_and(|pos| {
                        !combo_rect.contains(pos) && !dropdown_rect.contains(pos)
                    })
            });
            if clicked_outside {
                ui_state.repo_dropdown_open = false;
            }
        }
    }
}

fn draw_planner_config_modal(
    ctx: &Context,
    ui_state: &mut KanbanUiState,
    actions: &mut Vec<HudAction>,
) {
    egui::Area::new(egui::Id::unique("kanban_planner_config_modal"))
        .fade_in(false)
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .order(egui::Order::Tooltip)
        .show(ctx, |ui| {
            Frame::new()
                .fill(MODAL_BG)
                .stroke(Stroke::new(1.6, COL_EPIC))
                .corner_radius(CornerRadius::same(3))
                .inner_margin(Margin::same(14))
                .show(ui, |ui| {
                    ui.set_width(480.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("PLANNER & DECOMPOSER STAGE CONFIG")
                                .font(FontId::monospace(13.5))
                                .strong()
                                .color(COL_EPIC),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .button(
                                    RichText::new("[×]")
                                        .font(FontId::monospace(11.0))
                                        .color(TEXT_MUTED),
                                )
                                .clicked()
                            {
                                ui_state.planner_modal_open = false;
                            }
                        });
                    });
                    ui.separator();
                    ui.add_space(6.0);

                    let form = &mut ui_state.planner_config_form;
                    ui.checkbox(
                        &mut form.auto_plan,
                        RichText::new(
                            "Auto-Plan new TODO tickets before auto-dispatch (assigns DAG deps, scopes & order)",
                        )
                        .font(FontId::monospace(10.5))
                        .color(TEXT_BRIGHT),
                    );
                    ui.add_space(8.0);

                    field_label(ui, "PLANNER HARNESS (INHERIT OR PRESET):");
                    ui.horizontal(|ui| {
                        for preset in ["inherit", "agy", "claude", "codex", "mock"] {
                            let active = form.harness.eq_ignore_ascii_case(preset);
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new(preset)
                                            .font(FontId::monospace(10.5))
                                            .color(if active { COL_EPIC } else { TEXT_MUTED }),
                                    )
                                    .fill(if active {
                                        Color32::from_rgb(18, 40, 48)
                                    } else {
                                        Color32::from_rgb(16, 22, 28)
                                    })
                                    .stroke(Stroke::new(
                                        1.0,
                                        if active { COL_EPIC } else { BORDER_SUBTLE },
                                    )),
                                )
                                .clicked()
                            {
                                form.harness = preset.to_string();
                            }
                        }
                    });
                    ui.add_space(8.0);

                    field_label(ui, "CUSTOM PLANNING / DECOMPOSITION INSTRUCTIONS (OPT):");
                    ui.add(
                        TextEdit::multiline(&mut form.instructions)
                            .desired_rows(4)
                            .desired_width(450.0)
                            .font(FontId::monospace(10.5))
                            .hint_text("e.g. Keep each card under 3 files; always serialize edits to db.rs..."),
                    );

                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if action_btn(ui, "[SAVE PLANNER CONFIG]", COL_EPIC) {
                            let cfg = form.build_config();
                            actions.push(HudAction::KanbanSavePlannerConfig(cfg));
                            ui_state.planner_modal_open = false;
                        }
                        if action_btn(ui, "[RUN PLANNER NOW]", COL_DONE) {
                            let cfg = form.build_config();
                            actions.push(HudAction::KanbanSavePlannerConfig(cfg));
                            actions.push(HudAction::KanbanPlanBoard);
                            ui_state.planner_modal_open = false;
                        }
                        if action_btn(ui, "[CANCEL]", TEXT_MUTED) {
                            ui_state.planner_modal_open = false;
                        }
                    });
                });
        });
}

fn draw_delete_card_modal(
    ctx: &Context,
    card: &Card,
    ui_state: &mut KanbanUiState,
    actions: &mut Vec<HudAction>,
) {
    let is_in_progress = card.status == CardStatus::InProgress;
    let heading = if is_in_progress {
        "DELETE IN-PROGRESS CARD"
    } else {
        "DELETE TODO CARD"
    };
    let status_col = if is_in_progress { COL_PROG } else { COL_TODO };
    let confirm_label = if is_in_progress {
        "[STOP AGENT & DELETE]"
    } else {
        "[DELETE CARD]"
    };

    egui::Area::new(egui::Id::unique("kanban_delete_card_modal"))
        .fade_in(false)
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .order(egui::Order::Tooltip)
        .show(ctx, |ui| {
            Frame::new()
                .fill(MODAL_BG)
                .stroke(Stroke::new(1.6, COL_RED))
                .corner_radius(CornerRadius::same(3))
                .inner_margin(Margin::same(14))
                .show(ui, |ui| {
                    ui.set_width(450.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(heading)
                                .font(FontId::monospace(13.5))
                                .strong()
                                .color(COL_RED),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .button(
                                    RichText::new("[×]")
                                        .font(FontId::monospace(11.0))
                                        .color(TEXT_MUTED),
                                )
                                .clicked()
                            {
                                ui_state.confirm_delete_card_id = None;
                            }
                        });
                    });
                    ui.separator();
                    ui.add_space(6.0);

                    ui.horizontal(|ui| {
                        badge_pill(ui, card.status.display_label(), status_col);
                        ui.label(
                            RichText::new(&card.id)
                                .font(FontId::monospace(10.5))
                                .color(TEXT_MUTED),
                        );
                    });
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(&card.title)
                            .font(FontId::proportional(14.0))
                            .strong()
                            .color(TEXT_BRIGHT),
                    );
                    ui.add_space(8.0);
                    if is_in_progress {
                        ui.label(
                            RichText::new(
                                "This permanently deletes the in-progress card and its event log, stops any running agent session(s), and removes its git worktree, branch, and prompt/log files. Any uncommitted or unmerged changes in the worktree will be lost. This action cannot be undone.",
                            )
                            .font(FontId::monospace(10.5))
                            .color(COL_RED_SOFT),
                        );
                        let mut active_sessions = Vec::new();
                        if let Some(sid) = card
                            .herdr_session_id
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            active_sessions.push(format!("agent:{sid}"));
                        }
                        if let Some(rsid) = card
                            .reviewer_session_id
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            active_sessions.push(format!("qa:{rsid}"));
                        }
                        if !active_sessions.is_empty() {
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(format!(
                                    "Sessions to stop: {}",
                                    active_sessions.join(", ")
                                ))
                                .font(FontId::monospace(10.0))
                                .color(COL_PROG),
                            );
                        }
                        if let Some(wt) = card
                            .worktree_path
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            ui.add_space(2.0);
                            ui.label(
                                RichText::new(format!("Worktree to remove: {wt}"))
                                    .font(FontId::monospace(10.0))
                                    .color(TEXT_SECONDARY),
                            );
                        }
                        if let Some(br) = card
                            .branch_name
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            ui.add_space(2.0);
                            ui.label(
                                RichText::new(format!("Branch to delete: {br}"))
                                    .font(FontId::monospace(10.0))
                                    .color(TEXT_SECONDARY),
                            );
                        }
                    } else {
                        ui.label(
                            RichText::new(
                                "This permanently removes the card and its event log from TODO. This action cannot be undone.",
                            )
                            .font(FontId::monospace(10.5))
                            .color(COL_RED_SOFT),
                        );
                        if card.worktree_path.is_some() || card.branch_name.is_some() {
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(
                                    "Any leftover git worktree directory, factory branch, and prompt/log files attached to this card will also be cleaned up.",
                                )
                                .font(FontId::monospace(10.0))
                                .color(TEXT_SECONDARY),
                            );
                        }
                    }

                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        if action_btn(ui, confirm_label, COL_RED) {
                            actions.push(HudAction::KanbanDeleteCard(card.id.clone()));
                            ui_state.confirm_delete_card_id = None;
                        }
                        if action_btn(ui, "[CANCEL]", TEXT_MUTED) {
                            ui_state.confirm_delete_card_id = None;
                        }
                    });
                });
        });
}

fn format_gates_button_label(cfg: &VerificationConfig) -> String {
    let n = cfg.commands.len();
    match (n > 0, cfg.pre_review.enabled) {
        (true, true) => format!("[GATES: {n} CMD + QA]"),
        (true, false) => format!("[GATES: {n} CMD]"),
        (false, true) => "[GATES: QA]".to_string(),
        (false, false) => {
            if cfg.require_clean_worktree {
                "[GATES: CLEAN]".to_string()
            } else {
                "[GATES: OFF]".to_string()
            }
        }
    }
}

fn find_live_reviewer_session<'a>(
    card: &Card,
    sessions: &'a [AgentSession],
) -> Option<&'a str> {
    let raw = card.reviewer_session_id.as_deref()?.trim();
    if raw.is_empty() || raw.starts_with("direct:") {
        return None;
    }
    if let Some(exact) = sessions.iter().find(|s| s.id == raw) {
        return Some(exact.id.as_str());
    }
    let suffix = format!("/{raw}");
    sessions
        .iter()
        .find(|s| s.id.ends_with(&suffix))
        .map(|s| s.id.as_str())
}

fn merge_readiness_color(mr: &MergeReadiness) -> Color32 {
    match mr {
        MergeReadiness::FastForward | MergeReadiness::CleanMerge | MergeReadiness::AlreadyMerged => {
            COL_DONE
        }
        MergeReadiness::Conflict { .. } | MergeReadiness::DirtyWorktree { .. } => COL_RED,
        MergeReadiness::Unknown { .. } => TEXT_MUTED,
    }
}

fn file_status_color(status: &str) -> Color32 {
    match status {
        "A" => COL_DONE,
        "D" => COL_RED,
        "R" => COL_REV,
        _ => COL_PROG,
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_inspector_review_preview(
    ui: &mut egui::Ui,
    card: &Card,
    review_preview: Option<&ReviewPreview>,
    review_loading: bool,
    verify_running: bool,
    sessions: &[AgentSession],
    actions: &mut Vec<HudAction>,
) {
    ui.horizontal(|ui| {
        section_label(ui, "CODE REVIEW & VERIFICATION");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let ver_lbl = if verify_running {
                "[VERIFYING...]"
            } else {
                "[RUN VERIFY]"
            };
            if ui
                .add_enabled(
                    !verify_running,
                    egui::Button::new(
                        RichText::new(ver_lbl)
                            .font(FontId::monospace(9.5))
                            .strong()
                            .color(COL_PHOSPHOR),
                    )
                    .fill(Color32::from_rgb(16, 26, 30))
                    .stroke(Stroke::new(0.9, COL_PHOSPHOR)),
                )
                .clicked()
            {
                actions.push(HudAction::KanbanRunVerification(card.id.clone()));
            }
            if ui
                .add(
                    egui::Button::new(
                        RichText::new(if review_loading { "[...]" } else { "[REFRESH]" })
                            .font(FontId::monospace(9.5))
                            .color(TEXT_SECONDARY),
                    )
                    .fill(Color32::from_rgb(18, 24, 30))
                    .stroke(Stroke::new(0.8, BORDER_SLATE)),
                )
                .clicked()
            {
                actions.push(HudAction::KanbanRefreshReviewPreview(card.id.clone()));
            }
        });
    });

    Frame::new()
        .fill(Color32::from_rgb(11, 16, 22))
        .stroke(Stroke::new(1.0, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(2))
        .inner_margin(Margin::same(7))
        .show(ui, |ui| {
            ui.set_width((ui.available_width() - 2.0).max(100.0));

            if let Some(preview) = review_preview {
                // Status pills row: Merge Readiness + Ahead/Behind + Diff stats
                ui.horizontal_wrapped(|ui| {
                    let mr_col = merge_readiness_color(&preview.merge_readiness);
                    mini_tag(ui, preview.merge_readiness.short_label(), mr_col);
                    if preview.ahead_count > 0 {
                        mini_tag(
                            ui,
                            &format!("+{} COMMIT{}", preview.ahead_count, if preview.ahead_count == 1 { "" } else { "S" }),
                            COL_TODO,
                        );
                    }
                    if preview.behind_count > 0 {
                        mini_tag(ui, &format!("{} BEHIND", preview.behind_count), COL_PROG);
                    }
                    if !preview.files.is_empty() {
                        mini_tag(
                            ui,
                            &format!(
                                "{} FILES +{} -{}",
                                preview.files.len(),
                                preview.total_additions,
                                preview.total_deletions
                            ),
                            TEXT_SECONDARY,
                        );
                    }
                });

                if let Some(err) = &preview.error {
                    ui.add_space(3.0);
                    ui.label(
                        RichText::new(err)
                            .font(FontId::monospace(9.5))
                            .color(TEXT_MUTED),
                    );
                }

                // Latest agent summary
                if let Some(summary) = &preview.latest_submission_summary {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(format!("SUMMARY: {}", truncate_right(summary, 140)))
                            .font(FontId::monospace(10.0))
                            .color(TEXT_BRIGHT),
                    );
                }

                // Latest verification gate report badges
                if let Some(report) = &preview.latest_verification {
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        let (lbl, col) = if report.passed {
                            (
                                format!("VERIFY PASS {}/{}", report.passed_count(), report.steps.len()),
                                COL_DONE,
                            )
                        } else {
                            (
                                format!("VERIFY FAIL {}/{}", report.passed_count(), report.steps.len()),
                                COL_RED,
                            )
                        };
                        mini_tag(ui, &lbl, col);
                        for step in &report.steps {
                            let scol = if step.passed { COL_DONE } else { COL_RED };
                            mini_tag(ui, &format!("{}: {}ms", step.name, step.duration_ms), scol);
                        }
                    });
                }

                // Automated Pre-Human QA/Breaker verdict
                if let Some(qa) = &preview.latest_pre_review_summary {
                    ui.add_space(4.0);
                    let qa_col = match card.review_stage {
                        ReviewStage::AutoRejected => COL_RED,
                        ReviewStage::ReadyForHuman => COL_DONE,
                        _ => COL_REV,
                    };
                    ui.label(
                        RichText::new(format!("QA VERDICT: {}", truncate_right(qa, 140)))
                            .font(FontId::monospace(9.8))
                            .color(qa_col),
                    );
                }

                if let Some(qa_sid) = find_live_reviewer_session(card, sessions) {
                    ui.add_space(4.0);
                    if action_btn(ui, &format!("[ATTACH QA REVIEWER TERMINAL: {qa_sid}]"), COL_REV) {
                        actions.push(HudAction::KanbanAttachTerminal(qa_sid.to_string()));
                    }
                }

                // Compact recent commits preview (up to 3)
                if !preview.commits.is_empty() {
                    ui.add_space(4.0);
                    for commit in preview.commits.iter().take(3) {
                        ui.label(
                            RichText::new(format!(
                                "• {} {}",
                                commit.short_sha,
                                truncate_right(&commit.subject, 48)
                            ))
                            .font(FontId::monospace(9.5))
                            .color(TEXT_SECONDARY),
                        );
                    }
                    if preview.commits.len() > 3 {
                        ui.label(
                            RichText::new(format!("  (+{} more commits)", preview.commits.len() - 3))
                                .font(FontId::monospace(9.0))
                                .color(TEXT_MUTED),
                        );
                    }
                }
            } else if review_loading {
                ui.label(
                    RichText::new("Loading git commits, diff, and merge check...")
                        .font(FontId::monospace(10.0))
                        .color(TEXT_MUTED),
                );
            } else {
                ui.label(
                    RichText::new("Click [OPEN REVIEW SURFACE] or [REFRESH] to inspect diff.")
                        .font(FontId::monospace(10.0))
                        .color(TEXT_MUTED),
                );
            }

            ui.add_space(6.0);
            if action_btn(ui, "[OPEN REVIEW SURFACE (DIFF & COMMITS)]", COL_REV) {
                actions.push(HudAction::KanbanOpenReviewSurface(card.id.clone()));
            }
        });
}

#[allow(clippy::too_many_arguments)]
fn draw_full_review_surface(
    ui: &mut egui::Ui,
    rect: Rect,
    card: &Card,
    review_preview: Option<&ReviewPreview>,
    review_loading: bool,
    verify_running: bool,
    sessions: &[AgentSession],
    now_epoch: i64,
    ui_state: &mut KanbanUiState,
    actions: &mut Vec<HudAction>,
) {
    let gutter = 8.0;
    let top_bar_h = 62.0;
    let top_rect = Rect::from_min_size(rect.min, Vec2::new(rect.width(), top_bar_h));
    let body_rect = Rect::from_min_max(
        Pos2::new(rect.left(), top_rect.bottom() + gutter),
        rect.max,
    );

    // 1. Top Review Surface Bar
    let mut top_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(top_rect)
            .layout(egui::Layout::top_down(egui::Align::LEFT)),
    );
    top_ui.set_clip_rect(top_rect);
    Frame::new()
        .fill(HEADER_BG)
        .stroke(Stroke::new(1.2, COL_REV))
        .corner_radius(CornerRadius::same(3))
        .inner_margin(Margin::symmetric(12, 7))
        .show(&mut top_ui, |ui| {
            ui.set_min_size(Vec2::new(top_rect.width() - 24.0, top_rect.height() - 14.0));
            ui.horizontal(|ui| {
                if header_btn(ui, "[← BOARD (ESC)]", TEXT_BRIGHT, BORDER_SLATE) {
                    actions.push(HudAction::KanbanCloseReviewSurface);
                }
                ui.add_space(6.0);
                badge_pill(ui, card.status.display_label(), status_accent(card.status));
                ui.label(
                    RichText::new(format!("{}  {}", short_card_id(&card.id), card.title))
                        .font(FontId::monospace(13.5))
                        .strong()
                        .color(TEXT_BRIGHT),
                );

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if let Some(live_sid) = match_live_terminal_session(card, sessions)
                        && header_btn(ui, &format!("[AGENT: {live_sid}]"), COL_PHOSPHOR, COL_PHOSPHOR)
                    {
                        actions.push(HudAction::KanbanAttachTerminal(live_sid.to_string()));
                    }
                    if let Some(qa_sid) = find_live_reviewer_session(card, sessions)
                        && header_btn(ui, &format!("[QA: {qa_sid}]"), COL_REV, COL_REV)
                    {
                        actions.push(HudAction::KanbanAttachTerminal(qa_sid.to_string()));
                    }
                    if card.status == CardStatus::InReview {
                        if header_btn(ui, "[RUN QA AGENT]", COL_REV, COL_REV) {
                            actions.push(HudAction::KanbanDispatchPreReview(card.id.clone()));
                        }
                    } else if card.status == CardStatus::InProgress
                        && card.review_stage.is_auto_review_active()
                        && header_btn(ui, "[ESCALATE TO HUMAN]", COL_PROG, COL_PROG)
                    {
                        actions.push(HudAction::KanbanEscalatePreReview(card.id.clone()));
                    }
                    let ver_lbl = if verify_running {
                        "[VERIFYING...]"
                    } else {
                        "[RUN VERIFY]"
                    };
                    if ui
                        .add_enabled(
                            !verify_running,
                            egui::Button::new(
                                RichText::new(ver_lbl)
                                    .font(FontId::monospace(10.5))
                                    .strong()
                                    .color(COL_DONE),
                            )
                            .fill(Color32::from_rgb(20, 29, 36))
                            .stroke(Stroke::new(1.0, COL_DONE)),
                        )
                        .clicked()
                    {
                        actions.push(HudAction::KanbanRunVerification(card.id.clone()));
                    }
                    if header_btn(
                        ui,
                        if review_loading { "[LOADING...]" } else { "[REFRESH DIFF]" },
                        COL_TODO,
                        COL_TODO,
                    ) {
                        actions.push(HudAction::KanbanRefreshReviewPreview(card.id.clone()));
                    }
                });
            });

            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let branch = card.branch_name.as_deref().unwrap_or("HEAD");
                let head_sha = review_preview
                    .and_then(|p| p.head_sha.as_deref())
                    .unwrap_or("—");
                ui.label(
                    RichText::new(format!("{branch} -> {}  @ {head_sha}", card.base_branch))
                        .font(FontId::monospace(10.5))
                        .color(COL_TODO),
                );

                if let Some(preview) = review_preview {
                    ui.add_space(8.0);
                    badge_pill(
                        ui,
                        preview.merge_readiness.short_label(),
                        merge_readiness_color(&preview.merge_readiness),
                    );
                    badge_pill(
                        ui,
                        &format!("+{} / -{} COMMITS", preview.ahead_count, preview.behind_count),
                        if preview.behind_count > 0 { COL_PROG } else { COL_TODO },
                    );
                    badge_pill(
                        ui,
                        &format!(
                            "{} FILES  +{} -{}",
                            preview.files.len(),
                            preview.total_additions,
                            preview.total_deletions
                        ),
                        TEXT_SECONDARY,
                    );
                    if let Some(report) = &preview.latest_verification {
                        let (lbl, col) = if report.passed {
                            (
                                format!("VERIFIED {}/{}", report.passed_count(), report.steps.len()),
                                COL_DONE,
                            )
                        } else {
                            (
                                format!("VERIFY FAILED {}/{}", report.passed_count(), report.steps.len()),
                                COL_RED,
                            )
                        };
                        badge_pill(ui, &lbl, col);
                    }
                }
                if card.review_stage != ReviewStage::None {
                    let st_col = match card.review_stage {
                        ReviewStage::ReadyForHuman => COL_DONE,
                        ReviewStage::AutoRejected => COL_RED,
                        ReviewStage::ResolvingConflicts => COL_PROG,
                        _ => COL_REV,
                    };
                    let lbl = if card.review_stage == ReviewStage::ResolvingConflicts
                        && card.has_pending_approval()
                    {
                        "AUTO-MERGE: RESOLVING"
                    } else {
                        card.review_stage.display_label()
                    };
                    badge_pill(ui, lbl, st_col);
                }

                if let Some(banner) = &ui_state.last_status_banner {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new(banner)
                                .font(FontId::monospace(10.0))
                                .color(COL_PROG),
                        );
                    });
                }
            });
        });

    // 2. Main Split: Left Sidebar (28%: Summary, Verification, QA, Commits, Files) + Right Diff & Decision Bar (72%)
    let sidebar_w = (body_rect.width() * 0.28).clamp(280.0, 390.0);
    let left_rect = Rect::from_min_size(body_rect.min, Vec2::new(sidebar_w, body_rect.height()));
    let right_rect = Rect::from_min_max(
        Pos2::new(left_rect.right() + gutter, body_rect.top()),
        body_rect.max,
    );

    // Left Sidebar
    let mut left_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(left_rect)
            .layout(egui::Layout::top_down(egui::Align::LEFT)),
    );
    left_ui.set_clip_rect(left_rect);
    Frame::new()
        .fill(INSPECTOR_BG)
        .stroke(Stroke::new(1.1, BORDER_SLATE))
        .corner_radius(CornerRadius::same(3))
        .inner_margin(Margin::same(8))
        .show(&mut left_ui, |ui| {
            let avail = ui.available_size();
            ui.set_min_size(avail);
            configure_solid_kanban_scrollbar(ui);
            ScrollArea::vertical()
                .id_salt("review_surface_left_scroll")
                .auto_shrink([false, false])
                .scroll_bar_visibility(
                    egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded,
                )
                .show(ui, |ui| {
                    // Agent Submission Summary
                    section_label(ui, "SUBMISSION SUMMARY");
                    Frame::new()
                        .fill(Color32::from_rgb(10, 14, 19))
                        .stroke(Stroke::new(0.9, BORDER_SUBTLE))
                        .corner_radius(CornerRadius::same(2))
                        .inner_margin(Margin::same(6))
                        .show(ui, |ui| {
                            ui.set_width((ui.available_width() - 2.0).max(80.0));
                            let summary_txt = review_preview
                                .and_then(|p| p.latest_submission_summary.as_deref())
                                .or(card.pending_review_summary.as_deref())
                                .unwrap_or("(no submission summary recorded yet)");
                            ui.label(
                                RichText::new(summary_txt)
                                    .font(FontId::monospace(10.5))
                                    .color(TEXT_BRIGHT),
                            );
                            if let Some(dref) = review_preview
                                .and_then(|p| p.latest_diff_ref.as_deref())
                                .or(card.pending_review_diff_ref.as_deref())
                            {
                                ui.add_space(3.0);
                                ui.label(
                                    RichText::new(format!("DIFF REF: {dref}"))
                                        .font(FontId::monospace(9.5))
                                        .color(COL_TODO),
                                );
                            }
                        });

                    // Verification Gate Checklist (expandable stderr/stdout per step!)
                    ui.add_space(8.0);
                    section_label(ui, "VERIFICATION GATE");
                    if let Some(report) = review_preview.and_then(|p| p.latest_verification.as_ref())
                    {
                        draw_verification_report_panel(ui, report, ui_state);
                    } else {
                        ui.label(
                            RichText::new("No verification run recorded. Click [RUN VERIFY] above.")
                                .font(FontId::monospace(9.5))
                                .color(TEXT_MUTED),
                        );
                    }

                    // Pre-Human QA/Breaker Stage
                    if card.review_stage != ReviewStage::None
                        || review_preview.is_some_and(|p| p.latest_pre_review_summary.is_some())
                    {
                        ui.add_space(8.0);
                        section_label(
                            ui,
                            &format!(
                                "PRE-HUMAN QA REVIEW (ROUNDS: {})",
                                card.pre_review_rounds
                            ),
                        );
                        let qa_col = match card.review_stage {
                            ReviewStage::ReadyForHuman => COL_DONE,
                            ReviewStage::AutoRejected => COL_RED,
                            _ => COL_REV,
                        };
                        Frame::new()
                            .fill(Color32::from_rgb(16, 18, 28))
                            .stroke(Stroke::new(1.0, qa_col))
                            .corner_radius(CornerRadius::same(2))
                            .inner_margin(Margin::same(6))
                            .show(ui, |ui| {
                                ui.set_width((ui.available_width() - 2.0).max(80.0));
                                ui.label(
                                    RichText::new(card.review_stage.display_label())
                                        .font(FontId::monospace(10.0))
                                        .strong()
                                        .color(qa_col),
                                );
                                if let Some(qa_txt) = review_preview
                                    .and_then(|p| p.latest_pre_review_summary.as_deref())
                                    .or(card.pre_review_summary.as_deref())
                                {
                                    ui.add_space(3.0);
                                    ui.label(
                                        RichText::new(qa_txt)
                                            .font(FontId::monospace(10.0))
                                            .color(TEXT_BRIGHT),
                                    );
                                }
                            });
                    }

                    // Commits Selector
                    ui.add_space(8.0);
                    ui.separator();
                    ui.add_space(5.0);
                    let commit_count = review_preview.map(|p| p.commits.len()).unwrap_or(0);
                    section_label(ui, &format!("COMMITS ({commit_count})"));
                    if let Some(preview) = review_preview {
                        let all_active = ui_state.review_selected_commit.is_none();
                        if selectable_row(
                            ui,
                            &format!("ALL CHANGES ({}..HEAD)", preview.base_branch),
                            all_active,
                            COL_TODO,
                        ) {
                            ui_state.review_selected_commit = None;
                            ui_state.review_selected_file = None;
                            actions.push(HudAction::KanbanSelectReviewCommit {
                                card_id: card.id.clone(),
                                commit: None,
                            });
                        }
                        for c in &preview.commits {
                            let is_sel = ui_state.review_selected_commit.as_deref()
                                == Some(c.sha.as_str());
                            let lbl = format!(
                                "{} {} ({})",
                                c.short_sha,
                                truncate_right(&c.subject, 30),
                                format_age(now_epoch, c.timestamp)
                            );
                            if selectable_row(ui, &lbl, is_sel, COL_REV) {
                                ui_state.review_selected_commit = Some(c.sha.clone());
                                ui_state.review_selected_file = None;
                                actions.push(HudAction::KanbanSelectReviewCommit {
                                    card_id: card.id.clone(),
                                    commit: Some(c.sha.clone()),
                                });
                            }
                        }
                        if preview.commits.is_empty() {
                            ui.label(
                                RichText::new("No commits ahead of base branch.")
                                    .font(FontId::monospace(9.5))
                                    .color(TEXT_MUTED),
                            );
                        }
                    }

                    // Changed Files Selector
                    ui.add_space(8.0);
                    ui.separator();
                    ui.add_space(5.0);
                    let file_count = review_preview.map(|p| p.files.len()).unwrap_or(0);
                    section_label(ui, &format!("CHANGED FILES ({file_count})"));
                    if let Some(preview) = review_preview {
                        if !preview.files.is_empty() {
                            let all_files = ui_state.review_selected_file.is_none();
                            if selectable_row(
                                ui,
                                &format!(
                                    "ALL FILES (+{} -{})",
                                    preview.total_additions, preview.total_deletions
                                ),
                                all_files,
                                COL_PHOSPHOR,
                            ) {
                                ui_state.review_selected_file = None;
                            }
                            for f in &preview.files {
                                let is_sel = ui_state.review_selected_file.as_deref()
                                    == Some(f.path.as_str());
                                let stat_txt = if f.is_binary {
                                    "bin".to_string()
                                } else {
                                    format!("+{} -{}", f.additions, f.deletions)
                                };
                                let lbl = format!(
                                    "[{}] {} ({})",
                                    f.status,
                                    truncate_left(&f.path, 28),
                                    stat_txt
                                );
                                if selectable_row(ui, &lbl, is_sel, file_status_color(&f.status)) {
                                    if is_sel {
                                        ui_state.review_selected_file = None;
                                    } else {
                                        ui_state.review_selected_file = Some(f.path.clone());
                                    }
                                }
                            }
                        } else {
                            ui.label(
                                RichText::new("No file changes.")
                                    .font(FontId::monospace(9.5))
                                    .color(TEXT_MUTED),
                            );
                        }
                    }
                });
        });

    // Right Pane: Unified Diff Viewer + Sticky Bottom Human Decision Bar
    let decision_h = if card.status == CardStatus::InReview {
        118.0
    } else {
        0.0
    };
    let diff_rect = if decision_h > 0.0 {
        Rect::from_min_max(
            right_rect.min,
            Pos2::new(right_rect.right(), right_rect.bottom() - decision_h - gutter),
        )
    } else {
        right_rect
    };

    let mut diff_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(diff_rect)
            .layout(egui::Layout::top_down(egui::Align::LEFT)),
    );
    diff_ui.set_clip_rect(diff_rect);
    Frame::new()
        .fill(COLUMN_BG)
        .stroke(Stroke::new(1.1, BORDER_SLATE))
        .corner_radius(CornerRadius::same(3))
        .inner_margin(Margin::same(8))
        .show(&mut diff_ui, |ui| {
            ui.set_min_size(Vec2::new(diff_rect.width() - 16.0, diff_rect.height() - 16.0));
            draw_diff_viewer_pane(ui, review_preview, review_loading, ui_state);
        });

    // Sticky Bottom Human Decision Bar for `IN_REVIEW` cards
    if decision_h > 0.0 {
        let dec_rect = Rect::from_min_max(
            Pos2::new(right_rect.left(), diff_rect.bottom() + gutter),
            right_rect.max,
        );
        let mut dec_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(dec_rect)
                .layout(egui::Layout::top_down(egui::Align::LEFT)),
        );
        dec_ui.set_clip_rect(dec_rect);
        Frame::new()
            .fill(Color32::from_rgb(18, 22, 32))
            .stroke(Stroke::new(1.3, COL_REV))
            .corner_radius(CornerRadius::same(3))
            .inner_margin(Margin::symmetric(10, 7))
            .show(&mut dec_ui, |ui| {
                ui.set_min_size(Vec2::new(dec_rect.width() - 20.0, dec_rect.height() - 14.0));
                let has_merge_conflict = review_preview.is_some_and(|p| {
                    matches!(p.merge_readiness, MergeReadiness::Conflict { .. })
                });
                let conflict_or_dirty = review_preview
                    .is_some_and(|p| p.merge_readiness.is_conflict_or_dirty());

                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("HUMAN REVIEW DECISION GATE")
                            .font(FontId::monospace(10.5))
                            .strong()
                            .color(COL_REV),
                    );
                    if conflict_or_dirty {
                        ui.add_space(8.0);
                        mini_tag(
                            ui,
                            if has_merge_conflict {
                                "CONFLICT DETECTED — APPROVE WILL AUTO-RESOLVE & MERGE"
                            } else {
                                "WARNING: DIRTY WORKTREE DETECTED"
                            },
                            if has_merge_conflict { COL_PROG } else { COL_RED },
                        );
                    }
                });
                ui.add_space(4.0);

                ui.columns(2, |cols| {
                    // Left: Approve & Merge (or Auto-Resolve & Merge + 1-click Resolve)
                    cols[0].label(
                        RichText::new("Approval note (optional):")
                            .font(FontId::monospace(9.5))
                            .color(TEXT_MUTED),
                    );
                    cols[0].add(
                        TextEdit::singleline(&mut ui_state.approve_note)
                            .desired_width(cols[0].available_width() - 8.0)
                            .font(FontId::monospace(10.5))
                            .hint_text("e.g. LGTM, diff & tests verified"),
                    );
                    cols[0].add_space(4.0);
                    let approve_lbl = if card.branch_name.is_some() {
                        if has_merge_conflict {
                            format!("[APPROVE, RESOLVE & AUTO-MERGE -> {}]", card.base_branch)
                        } else {
                            format!("[APPROVE & MERGE -> {}]", card.base_branch)
                        }
                    } else {
                        "[APPROVE -> DONE]".to_string()
                    };
                    cols[0].horizontal(|ui| {
                        if action_btn(ui, &approve_lbl, COL_DONE) {
                            let note = ui_state.approve_note.trim();
                            actions.push(HudAction::KanbanApproveCard {
                                card_id: card.id.clone(),
                                note: (!note.is_empty()).then(|| note.to_string()),
                            });
                            ui_state.approve_note.clear();
                        }
                        if has_merge_conflict && card.branch_name.is_some()
                            && action_btn(ui, "[RESOLVE CONFLICTS]", COL_PROG)
                        {
                            actions.push(HudAction::KanbanResolveConflicts(card.id.clone()));
                            ui_state.review_surface_open = false;
                        }
                    });

                    // Right: Reject & Resume
                    cols[1].label(
                        RichText::new("Rejection note (required to bounce back to agent):")
                            .font(FontId::monospace(9.5))
                            .color(TEXT_MUTED),
                    );
                    cols[1].add(
                        TextEdit::singleline(&mut ui_state.reject_note)
                            .desired_width(cols[1].available_width() - 4.0)
                            .font(FontId::monospace(10.5))
                            .hint_text("Explain required fixes..."),
                    );
                    cols[1].add_space(4.0);
                    cols[1].horizontal(|ui| {
                        if action_btn(ui, "[REJECT & RESUME -> IN_PROGRESS]", COL_RED) {
                            let note = ui_state.reject_note.trim();
                            if note.is_empty() {
                                ui_state.reject_validation_error =
                                    Some("Enter a review note before rejecting.".to_string());
                            } else {
                                ui_state.reject_validation_error = None;
                                actions.push(HudAction::KanbanRejectAndResume {
                                    card_id: card.id.clone(),
                                    note: note.to_string(),
                                });
                                ui_state.reject_note.clear();
                                ui_state.review_surface_open = false;
                            }
                        }
                        if let Some(err) = &ui_state.reject_validation_error {
                            ui.label(
                                RichText::new(err)
                                    .font(FontId::monospace(9.5))
                                    .color(COL_RED),
                            );
                        }
                    });
                });
            });
    }
}

fn draw_verification_report_panel(
    ui: &mut egui::Ui,
    report: &VerificationReport,
    ui_state: &mut KanbanUiState,
) {
    let overall_col = if report.passed { COL_DONE } else { COL_RED };
    Frame::new()
        .fill(Color32::from_rgb(10, 14, 19))
        .stroke(Stroke::new(1.0, overall_col))
        .corner_radius(CornerRadius::same(2))
        .inner_margin(Margin::same(6))
        .show(ui, |ui| {
            ui.set_width((ui.available_width() - 2.0).max(80.0));
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(if report.passed {
                        format!(
                            "PASSED ({}/{})",
                            report.passed_count(),
                            report.steps.len()
                        )
                    } else {
                        format!(
                            "FAILED ({}/{})",
                            report.passed_count(),
                            report.steps.len()
                        )
                    })
                    .font(FontId::monospace(10.0))
                    .strong()
                    .color(overall_col),
                );
                if let Some(sha) = &report.head_commit {
                    ui.label(
                        RichText::new(format!("@ {sha}"))
                            .font(FontId::monospace(9.5))
                            .color(TEXT_MUTED),
                    );
                }
            });
            if !report.protected_paths_touched.is_empty() {
                ui.add_space(2.0);
                ui.label(
                    RichText::new(format!(
                        "! PROTECTED PATHS MODIFIED: {}",
                        report.protected_paths_touched.join(", ")
                    ))
                    .font(FontId::monospace(9.2))
                    .strong()
                    .color(COL_PROG),
                );
            }
            ui.add_space(3.0);

            for (idx, step) in report.steps.iter().enumerate() {
                let scol = if step.passed { COL_DONE } else { COL_RED };
                let tag = if step.passed {
                    "PASS"
                } else if step.timed_out {
                    "TIME"
                } else {
                    "FAIL"
                };
                let expanded = ui_state.review_expanded_verify_step == Some(idx);
                let has_output =
                    !step.stderr.trim().is_empty() || !step.stdout.trim().is_empty();
                let header = format!(
                    "{}[{tag}] {} ({}ms)",
                    if has_output {
                        if expanded { "▼ " } else { "▶ " }
                    } else {
                        "  "
                    },
                    step.name,
                    step.duration_ms
                );
                let resp = ui
                    .add(
                        egui::Label::new(
                            RichText::new(header)
                                .font(FontId::monospace(9.8))
                                .color(scol),
                        )
                        .sense(egui::Sense::click()),
                    )
                    .on_hover_text(&step.command);
                if has_output && resp.clicked() {
                    ui_state.review_expanded_verify_step = if expanded { None } else { Some(idx) };
                }

                if expanded || (!step.passed && ui_state.review_expanded_verify_step.is_none()) {
                    let snippet = if !step.stderr.trim().is_empty() {
                        step.stderr.trim()
                    } else {
                        step.stdout.trim()
                    };
                    if !snippet.is_empty() {
                        Frame::new()
                            .fill(Color32::from_rgb(16, 12, 14))
                            .stroke(Stroke::new(0.7, BORDER_SUBTLE))
                            .inner_margin(Margin::same(4))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(truncate_right(snippet, 420))
                                        .font(FontId::monospace(9.0))
                                        .color(if step.passed {
                                            TEXT_SECONDARY
                                        } else {
                                            COL_RED_SOFT
                                        }),
                                );
                            });
                    }
                }
            }
        });
}

fn draw_diff_viewer_pane(
    ui: &mut egui::Ui,
    review_preview: Option<&ReviewPreview>,
    review_loading: bool,
    ui_state: &mut KanbanUiState,
) {
    let Some(preview) = review_preview else {
        ui.centered_and_justified(|ui| {
            ui.label(
                RichText::new(if review_loading {
                    "COMPUTING GIT DIFF, COMMITS, AND DRY-RUN MERGE CHECK..."
                } else {
                    "NO REVIEW PREVIEW LOADED YET"
                })
                .font(FontId::monospace(12.0))
                .color(TEXT_MUTED),
            );
        });
        return;
    };

    // Scope Header + Filter pill
    ui.horizontal(|ui| {
        let scope_label = if let Some(sha) = &preview.selected_commit {
            let subj = preview
                .commits
                .iter()
                .find(|c| &c.sha == sha)
                .map(|c| format!("{} — {}", c.short_sha, c.subject))
                .unwrap_or_else(|| sha.clone());
            format!("COMMIT DIFF: {subj}")
        } else if preview.showing_uncommitted_diff {
            "UNCOMMITTED WORKING TREE DIFF (HEAD)".to_string()
        } else {
            format!("BRANCH DIFF ({}...HEAD)", preview.base_branch)
        };
        ui.label(
            RichText::new(scope_label)
                .font(FontId::monospace(11.0))
                .strong()
                .color(TEXT_BRIGHT),
        );
        if let Some(sel_file) = ui_state.review_selected_file.clone() {
            ui.add_space(6.0);
            mini_tag(ui, &format!("FILE: {sel_file}"), COL_PHOSPHOR);
            if ui
                .button(
                    RichText::new("[ALL FILES]")
                        .font(FontId::monospace(9.5))
                        .color(TEXT_SECONDARY),
                )
                .clicked()
            {
                ui_state.review_selected_file = None;
            }
        }
    });

    // Conflict or Dirty alerts right above the diff!
    match &preview.merge_readiness {
        MergeReadiness::Conflict { files, detail } => {
            ui.add_space(4.0);
            Frame::new()
                .fill(CARD_BG_BLOCKED)
                .stroke(Stroke::new(1.2, COL_RED))
                .corner_radius(CornerRadius::same(2))
                .inner_margin(Margin::symmetric(8, 5))
                .show(ui, |ui| {
                    ui.set_width((ui.available_width() - 2.0).max(100.0));
                    ui.label(
                        RichText::new(format!(
                            "! MERGE CONFLICT PREDICTED AGAINST `{}`: {}",
                            preview.base_branch,
                            if files.is_empty() {
                                detail.clone()
                            } else {
                                files.join(", ")
                            }
                        ))
                        .font(FontId::monospace(10.0))
                        .strong()
                        .color(COL_RED_SOFT),
                    );
                });
        }
        MergeReadiness::DirtyWorktree { files } => {
            ui.add_space(4.0);
            Frame::new()
                .fill(Color32::from_rgb(56, 36, 14))
                .stroke(Stroke::new(1.1, COL_PROG))
                .corner_radius(CornerRadius::same(2))
                .inner_margin(Margin::symmetric(8, 5))
                .show(ui, |ui| {
                    ui.set_width((ui.available_width() - 2.0).max(100.0));
                    ui.label(
                        RichText::new(format!(
                            "! WORKTREE HAS {} UNCOMMITTED FILE(S): {}",
                            files.len(),
                            files.iter().take(6).cloned().collect::<Vec<_>>().join(", ")
                        ))
                        .font(FontId::monospace(10.0))
                        .color(COL_PROG),
                    );
                });
        }
        _ => {}
    }

    if let Some(err) = &preview.error {
        ui.add_space(4.0);
        ui.label(
            RichText::new(format!("Git preview notice: {err}"))
                .font(FontId::monospace(10.5))
                .color(COL_PROG),
        );
    }

    ui.add_space(4.0);
    ui.separator();
    ui.add_space(4.0);

    let visible_diffs: Vec<&ReviewFileDiff> = preview
        .diff_files
        .iter()
        .filter(|d| {
            ui_state
                .review_selected_file
                .as_deref()
                .is_none_or(|f| d.path == f)
        })
        .collect();

    if visible_diffs.is_empty() {
        ui.add_space(16.0);
        ui.label(
            RichText::new("No diff hunks to display for the selected scope.")
                .font(FontId::monospace(11.0))
                .color(TEXT_MUTED),
        );
        return;
    }

    configure_solid_kanban_scrollbar(ui);
    ScrollArea::both()
        .id_salt("review_surface_diff_scroll")
        .auto_shrink([false, false])
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded)
        .show(ui, |ui| {
            for file_diff in visible_diffs {
                draw_diff_file_block(ui, file_diff);
                ui.add_space(8.0);
            }
            if preview.diff_truncated {
                ui.label(
                    RichText::new(
                        "[diff truncated for UI responsiveness — select individual files or commits on the left]",
                    )
                    .font(FontId::monospace(10.0))
                    .color(COL_PROG),
                );
            }
        });
}

fn draw_diff_file_block(ui: &mut egui::Ui, file_diff: &ReviewFileDiff) {
    let st_col = file_status_color(&file_diff.status);
    Frame::new()
        .fill(Color32::from_rgb(10, 14, 19))
        .stroke(Stroke::new(1.0, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(2))
        .inner_margin(Margin::same(0))
        .show(ui, |ui| {
            // File header strip
            Frame::new()
                .fill(Color32::from_rgb(18, 25, 34))
                .inner_margin(Margin::symmetric(8, 4))
                .show(ui, |ui| {
                    ui.set_min_width((ui.available_width() - 4.0).max(200.0));
                    ui.horizontal(|ui| {
                        mini_tag(ui, &file_diff.status, st_col);
                        ui.label(
                            RichText::new(&file_diff.path)
                                .font(FontId::monospace(10.8))
                                .strong()
                                .color(TEXT_BRIGHT),
                        );
                        if !file_diff.is_binary {
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new(format!("+{}", file_diff.additions))
                                    .font(FontId::monospace(10.0))
                                    .color(DIFF_ADD_FG),
                            );
                            ui.label(
                                RichText::new(format!("-{}", file_diff.deletions))
                                    .font(FontId::monospace(10.0))
                                    .color(DIFF_DEL_FG),
                            );
                        } else {
                            ui.label(
                                RichText::new("(binary)")
                                    .font(FontId::monospace(10.0))
                                    .color(TEXT_MUTED),
                            );
                        }
                    });
                });

            // Unified diff lines
            Frame::new()
                .inner_margin(Margin::symmetric(6, 4))
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.5;
                    for line in &file_diff.lines {
                        let (fg, bg) = if line.starts_with("@@") {
                            (DIFF_HUNK_FG, Some(DIFF_HUNK_BG))
                        } else if line.starts_with("diff --git")
                            || line.starts_with("index ")
                            || line.starts_with("--- ")
                            || line.starts_with("+++ ")
                        {
                            (DIFF_META_FG, None)
                        } else if line.starts_with('+') {
                            (DIFF_ADD_FG, Some(DIFF_ADD_BG))
                        } else if line.starts_with('-') {
                            (DIFF_DEL_FG, Some(DIFF_DEL_BG))
                        } else {
                            (TEXT_SECONDARY, None)
                        };

                        let mut rt = RichText::new(line).font(FontId::monospace(10.5)).color(fg);
                        if let Some(bg_col) = bg {
                            rt = rt.background_color(bg_col);
                        }
                        ui.add(egui::Label::new(rt).extend());
                    }
                    if file_diff.truncated {
                        ui.label(
                            RichText::new("... (file diff truncated) ...")
                                .font(FontId::monospace(9.5))
                                .color(COL_PROG),
                        );
                    }
                });
        });
}

fn selectable_row(ui: &mut egui::Ui, label: &str, active: bool, accent: Color32) -> bool {
    let fill = if active {
        Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 36)
    } else {
        Color32::from_rgb(14, 19, 25)
    };
    let stroke = if active { accent } else { BORDER_SUBTLE };
    let text_col = if active { TEXT_BRIGHT } else { TEXT_SECONDARY };
    let resp = Frame::new()
        .fill(fill)
        .stroke(Stroke::new(if active { 1.1 } else { 0.7 }, stroke))
        .corner_radius(CornerRadius::same(2))
        .inner_margin(Margin::symmetric(6, 3))
        .show(ui, |ui| {
            ui.set_width((ui.available_width() - 2.0).max(80.0));
            ui.label(
                RichText::new(label)
                    .font(FontId::monospace(9.8))
                    .color(text_col),
            );
        })
        .response
        .interact(egui::Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    ui.add_space(3.0);
    resp.clicked()
}

fn draw_gate_config_modal(
    ctx: &Context,
    ui_state: &mut KanbanUiState,
    actions: &mut Vec<HudAction>,
) {
    egui::Area::new(egui::Id::unique("kanban_gate_config_modal"))
        .fade_in(false)
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .order(egui::Order::Tooltip)
        .show(ctx, |ui| {
            Frame::new()
                .fill(MODAL_BG)
                .stroke(Stroke::new(1.6, COL_REV))
                .corner_radius(CornerRadius::same(3))
                .inner_margin(Margin::same(14))
                .show(ui, |ui| {
                    ui.set_width(560.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("VERIFICATION GATE & PRE-HUMAN QA CONFIG")
                                .font(FontId::monospace(13.0))
                                .strong()
                                .color(COL_REV),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .button(
                                    RichText::new("[×]")
                                        .font(FontId::monospace(11.0))
                                        .color(TEXT_MUTED),
                                )
                                .clicked()
                            {
                                ui_state.gate_config_modal_open = false;
                            }
                        });
                    });
                    ui.separator();
                    ui.add_space(4.0);

                    let form = &mut ui_state.gate_config_form;

                    ui.checkbox(
                        &mut form.require_clean_worktree,
                        RichText::new(
                            "Require clean git working tree before review (bounce uncommitted changes)",
                        )
                        .font(FontId::monospace(10.8))
                        .color(TEXT_BRIGHT),
                    );

                    ui.add_space(6.0);
                    field_label(
                        ui,
                        "VERIFICATION COMMANDS (run sequentially on `board review`; failures bounce stderr to agent):",
                    );
                    ui.add_space(3.0);

                    let mut remove_idx: Option<usize> = None;
                    for (idx, row) in form.commands.iter_mut().enumerate() {
                        ui.horizontal(|ui| {
                            ui.add(
                                TextEdit::singleline(&mut row.name)
                                    .desired_width(95.0)
                                    .font(FontId::monospace(10.5))
                                    .hint_text("name"),
                            );
                            ui.add(
                                TextEdit::singleline(&mut row.command)
                                    .desired_width(345.0)
                                    .font(FontId::monospace(10.5))
                                    .hint_text("e.g. cargo test --workspace"),
                            );
                            ui.add(
                                TextEdit::singleline(&mut row.timeout_secs_str)
                                    .desired_width(48.0)
                                    .font(FontId::monospace(10.5))
                                    .hint_text("300"),
                            )
                            .on_hover_text("Timeout in seconds");
                            if ui
                                .button(
                                    RichText::new("×")
                                        .font(FontId::monospace(10.5))
                                        .color(COL_RED),
                                )
                                .clicked()
                            {
                                remove_idx = Some(idx);
                            }
                        });
                    }
                    if let Some(idx) = remove_idx {
                        form.commands.remove(idx);
                    }

                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        let presets = [
                            ("+ cargo check", "check", "cargo check --workspace"),
                            ("+ cargo test", "test", "cargo test --workspace"),
                            (
                                "+ cargo clippy",
                                "clippy",
                                "cargo clippy --workspace --all-targets -- -D warnings",
                            ),
                            ("+ custom", "", ""),
                        ];
                        for (lbl, name, cmd) in presets {
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new(lbl)
                                            .font(FontId::monospace(9.8))
                                            .color(COL_PHOSPHOR),
                                    )
                                    .fill(Color32::from_rgb(16, 26, 30))
                                    .stroke(Stroke::new(0.8, COL_PHOSPHOR)),
                                )
                                .clicked()
                            {
                                form.commands.push(GateCommandDraft {
                                    name: name.to_string(),
                                    command: cmd.to_string(),
                                    timeout_secs_str: "300".to_string(),
                                });
                            }
                        }
                    });

                    ui.add_space(8.0);
                    ui.separator();
                    ui.add_space(6.0);

                    ui.checkbox(
                        &mut form.pre_review_enabled,
                        RichText::new(
                            "Enable Automated Pre-Human Reviewer / QA / Breaker Agent Stage",
                        )
                        .font(FontId::monospace(11.0))
                        .strong()
                        .color(COL_REV),
                    );
                    ui.label(
                        RichText::new(
                            "After verification passes, launches an independent second-pass QA/breaker agent before escalating to a human.",
                        )
                        .font(FontId::monospace(9.5))
                        .color(TEXT_MUTED),
                    );
                    ui.add_space(4.0);

                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            field_label(ui, "QA ROLE:");
                            ui.add(
                                TextEdit::singleline(&mut form.pre_review_role)
                                    .desired_width(140.0)
                                    .font(FontId::monospace(10.5)),
                            );
                        });
                        ui.add_space(10.0);
                        ui.vertical(|ui| {
                            field_label(ui, "MAX BOUNCE ROUNDS:");
                            ui.add(
                                TextEdit::singleline(&mut form.pre_review_max_rounds_str)
                                    .desired_width(60.0)
                                    .font(FontId::monospace(10.5)),
                            );
                        });
                        ui.add_space(10.0);
                        ui.vertical(|ui| {
                            field_label(ui, "REVIEWER HARNESS:");
                            ui.horizontal(|ui| {
                                for preset in ["inherit", "agy", "claude", "codex", "mock"] {
                                    let active = form
                                        .pre_review_harness
                                        .eq_ignore_ascii_case(preset);
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new(preset)
                                                    .font(FontId::monospace(9.5))
                                                    .color(if active {
                                                        COL_REV
                                                    } else {
                                                        TEXT_MUTED
                                                    }),
                                            )
                                            .fill(if active {
                                                Color32::from_rgb(28, 22, 42)
                                            } else {
                                                Color32::from_rgb(16, 22, 28)
                                            })
                                            .stroke(Stroke::new(
                                                0.9,
                                                if active { COL_REV } else { BORDER_SUBTLE },
                                            )),
                                        )
                                        .clicked()
                                    {
                                        form.pre_review_harness = preset.to_string();
                                    }
                                }
                            });
                        });
                    });

                    ui.add_space(5.0);
                    field_label(ui, "CUSTOM QA / BREAKER INSTRUCTIONS (OPTIONAL):");
                    ui.add(
                        TextEdit::multiline(&mut form.pre_review_instructions)
                            .desired_rows(2)
                            .desired_width(530.0)
                            .font(FontId::monospace(10.5))
                            .hint_text(
                                "e.g. Try to break edge cases, check error handling, verify test coverage...",
                            ),
                    );

                    if let Some(err) = &form.validation_error {
                        ui.add_space(5.0);
                        ui.label(
                            RichText::new(err)
                                .font(FontId::monospace(10.0))
                                .color(COL_RED),
                        );
                    }

                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if action_btn(ui, "[SAVE GATE CONFIG]", COL_DONE)
                            && let Some(cfg) = form.try_build_config()
                        {
                            actions.push(HudAction::KanbanSaveVerificationConfig(cfg));
                            ui_state.gate_config_modal_open = false;
                        }
                        if action_btn(ui, "[CANCEL]", TEXT_MUTED) {
                            ui_state.gate_config_modal_open = false;
                        }
                    });
                });
        });
}

#[allow(non_snake_case)]
fn TEXT_PRIMARY_SPEC() -> Color32 {
    Color32::from_rgb(218, 228, 230)
}

fn section_label(ui: &mut egui::Ui, label: &str) {
    ui.label(
        RichText::new(label)
            .font(FontId::monospace(10.0))
            .strong()
            .color(TEXT_MUTED),
    );
    ui.add_space(3.0);
}

fn field_label(ui: &mut egui::Ui, label: &str) {
    ui.label(
        RichText::new(label)
            .font(FontId::monospace(10.0))
            .color(TEXT_SECONDARY),
    );
}

fn kv_row(ui: &mut egui::Ui, key: &str, val: &str) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!("{key:<14}"))
                .font(FontId::monospace(10.0))
                .color(TEXT_MUTED),
        );
        ui.add(
            egui::Label::new(
                RichText::new(val)
                    .font(FontId::monospace(10.0))
                    .color(TEXT_BRIGHT),
            )
            .wrap(),
        );
    });
}

fn badge_pill(ui: &mut egui::Ui, text: &str, color: Color32) {
    Frame::new()
        .fill(Color32::from_rgba_unmultiplied(
            color.r(),
            color.g(),
            color.b(),
            28,
        ))
        .stroke(Stroke::new(1.0, color))
        .corner_radius(CornerRadius::same(2))
        .inner_margin(Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.label(
                RichText::new(text)
                    .font(FontId::monospace(10.0))
                    .strong()
                    .color(color),
            );
        });
}

fn badge_pill_with_hover(ui: &mut egui::Ui, text: &str, color: Color32, hover: &str) {
    Frame::new()
        .fill(Color32::from_rgba_unmultiplied(
            color.r(),
            color.g(),
            color.b(),
            28,
        ))
        .stroke(Stroke::new(1.0, color))
        .corner_radius(CornerRadius::same(2))
        .inner_margin(Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.label(
                RichText::new(text)
                    .font(FontId::monospace(10.0))
                    .strong()
                    .color(color),
            )
            .on_hover_text(hover);
        });
}

fn guardrails_header_control(
    ui: &mut egui::Ui,
    policy: &GuardrailPolicy,
    ui_state: &mut KanbanUiState,
) {
    let run_str = policy
        .max_runtime_secs
        .map(format_guardrail_duration)
        .unwrap_or_else(|| "OFF".to_string());
    let idle_str = policy
        .max_idle_secs
        .map(format_guardrail_duration)
        .unwrap_or_else(|| "OFF".to_string());
    let mut parts = vec![format!("RUN {run_str}"), format!("IDL {idle_str}")];
    if let Some(tok) = policy.max_tokens {
        parts.push(format!("TOK {tok}"));
    }
    if let Some(cost) = policy.max_cost_usd {
        parts.push(format!("${cost:.2}"));
    }
    let lbl = format!("CAP: {}", parts.join(" · "));
    let accent = if policy.max_runtime_secs.is_some()
        || policy.max_idle_secs.is_some()
        || policy.max_tokens.is_some()
        || policy.max_cost_usd.is_some()
    {
        COL_PHOSPHOR
    } else {
        TEXT_MUTED
    };
    if ui
        .add(
            egui::Button::new(
                RichText::new(lbl)
                    .font(FontId::monospace(9.5))
                    .strong()
                    .color(accent),
            )
            .fill(Color32::from_rgb(16, 24, 30))
            .stroke(Stroke::new(0.9, accent))
            .corner_radius(CornerRadius::same(2)),
        )
        .on_hover_text(
            "Configure board-wide active runtime, idle, token, and USD spend guardrails (click to edit). Tripped guardrails terminate the session and pause for human review with zero auto-retry.",
        )
        .clicked()
    {
        ui_state.guardrails_modal_open = true;
        ui_state.guardrails_error = None;
        ui_state.guardrails_runtime_mins_input = policy
            .max_runtime_secs
            .map(|s| s.div_ceil(60).to_string())
            .unwrap_or_else(|| "0".to_string());
        ui_state.guardrails_idle_mins_input = policy
            .max_idle_secs
            .map(|s| s.div_ceil(60).to_string())
            .unwrap_or_else(|| "0".to_string());
        ui_state.guardrails_tokens_input = policy
            .max_tokens
            .map(|t| t.to_string())
            .unwrap_or_else(|| "0".to_string());
        ui_state.guardrails_cost_usd_input = policy
            .max_cost_usd
            .map(|c| format!("{c:.2}"))
            .unwrap_or_else(|| "0".to_string());
    }
}

fn draw_guardrails_modal(
    ctx: &Context,
    current: &GuardrailPolicy,
    ui_state: &mut KanbanUiState,
    actions: &mut Vec<HudAction>,
) {
    egui::Area::new(egui::Id::unique("kanban_guardrails_modal"))
        .fade_in(false)
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .order(egui::Order::Tooltip)
        .show(ctx, |ui| {
            Frame::new()
                .fill(MODAL_BG)
                .stroke(Stroke::new(1.6, COL_PROG))
                .corner_radius(CornerRadius::same(3))
                .inner_margin(Margin::same(14))
                .show(ui, |ui| {
                    ui.set_width(430.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("BOARD GUARDRAILS POLICY")
                                .font(FontId::monospace(13.0))
                                .strong()
                                .color(COL_PROG),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .button(
                                    RichText::new("[×]")
                                        .font(FontId::monospace(11.0))
                                        .color(TEXT_MUTED),
                                )
                                .clicked()
                            {
                                ui_state.guardrails_modal_open = false;
                            }
                        });
                    });
                    ui.separator();
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(
                            "Active runtime caps ONLY Running time (idle/blocked time never counts). Tripped caps terminate the session and flag needs_human_attention with zero auto-retry.",
                        )
                        .font(FontId::monospace(10.0))
                        .color(TEXT_SECONDARY),
                    );
                    ui.add_space(8.0);

                    field_label(ui, "MAX ACTIVE RUNTIME (MINUTES, 0 OR BLANK = OFF):");
                    ui.add(
                        TextEdit::singleline(&mut ui_state.guardrails_runtime_mins_input)
                            .desired_width(200.0)
                            .font(FontId::monospace(11.5))
                            .hint_text("e.g. 60"),
                    );
                    ui.add_space(6.0);

                    field_label(ui, "MAX CONTINUOUS IDLE/BLOCKED (MINUTES, 0 OR BLANK = OFF):");
                    ui.add(
                        TextEdit::singleline(&mut ui_state.guardrails_idle_mins_input)
                            .desired_width(200.0)
                            .font(FontId::monospace(11.5))
                            .hint_text("0 (recommended for idle agents)"),
                    );
                    ui.add_space(6.0);

                    field_label(ui, "MAX TOTAL TOKENS PER CARD (0 OR BLANK = OFF):");
                    ui.add(
                        TextEdit::singleline(&mut ui_state.guardrails_tokens_input)
                            .desired_width(200.0)
                            .font(FontId::monospace(11.5))
                            .hint_text("e.g. 500000"),
                    );
                    ui.add_space(6.0);

                    field_label(ui, "MAX ESTIMATED USD SPEND PER CARD (0 OR BLANK = OFF):");
                    ui.add(
                        TextEdit::singleline(&mut ui_state.guardrails_cost_usd_input)
                            .desired_width(200.0)
                            .font(FontId::monospace(11.5))
                            .hint_text("e.g. 5.00"),
                    );

                    if let Some(err) = &ui_state.guardrails_error {
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(err)
                                .font(FontId::monospace(10.0))
                                .color(COL_RED),
                        );
                    }

                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if action_btn(ui, "[SAVE GUARDRAILS]", COL_DONE) {
                            let rt = parse_optional_minutes_override(
                                &ui_state.guardrails_runtime_mins_input,
                            );
                            let idl = parse_optional_minutes_override(
                                &ui_state.guardrails_idle_mins_input,
                            );
                            let tok =
                                parse_optional_u64_override(&ui_state.guardrails_tokens_input);
                            let cost =
                                parse_optional_cost_override(&ui_state.guardrails_cost_usd_input);
                            match (rt, idl, tok, cost) {
                                (Ok(r), Ok(i), Ok(t), Ok(c)) => {
                                    let mut next = current.clone();
                                    next.max_runtime_secs = r.filter(|&v| v > 0);
                                    next.max_idle_secs = i.filter(|&v| v > 0);
                                    next.max_tokens = t.filter(|&v| v > 0);
                                    next.max_cost_usd = c.filter(|&v| v.is_finite() && v > 0.0);
                                    actions.push(HudAction::KanbanSetGuardrails(next));
                                    ui_state.guardrails_error = None;
                                    ui_state.guardrails_modal_open = false;
                                }
                                (Err(e), _, _, _) => {
                                    ui_state.guardrails_error =
                                        Some(format!("Max active runtime: {e}"));
                                }
                                (_, Err(e), _, _) => {
                                    ui_state.guardrails_error = Some(format!("Max idle: {e}"));
                                }
                                (_, _, Err(e), _) => {
                                    ui_state.guardrails_error = Some(format!("Max tokens: {e}"));
                                }
                                (_, _, _, Err(e)) => {
                                    ui_state.guardrails_error = Some(format!("Max cost USD: {e}"));
                                }
                            }
                        }
                        if action_btn(ui, "[CANCEL]", TEXT_MUTED) {
                            ui_state.guardrails_modal_open = false;
                        }
                    });
                });
        });
}

fn wip_limit_control(
    ui: &mut egui::Ui,
    snap: &BoardSnapshot,
    ui_state: &mut KanbanUiState,
    actions: &mut Vec<HudAction>,
) {
    let res_gated = snap.resource_gate_denial().is_some();
    let wip_full = snap.summary.in_progress >= snap.max_wip;
    let accent = if res_gated {
        COL_RED
    } else if wip_full {
        COL_PROG
    } else {
        COL_DONE
    };
    let tooltip = "Edit max concurrent IN_PROGRESS cards (use -/+ or click number to type). Does not override host CPU/RAM/VRAM safety limits.";

    Frame::new()
        .fill(Color32::from_rgba_unmultiplied(
            accent.r(),
            accent.g(),
            accent.b(),
            26,
        ))
        .stroke(Stroke::new(1.0, accent))
        .corner_radius(CornerRadius::same(2))
        .inner_margin(Margin::symmetric(6, 1))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                ui.label(
                    RichText::new(format!("WIP: {}/", snap.summary.in_progress))
                        .font(FontId::monospace(10.0))
                        .strong()
                        .color(accent),
                )
                .on_hover_text(tooltip);

                if ui_state.wip_edit_active {
                    let edit_resp = ui
                        .add(
                            TextEdit::singleline(&mut ui_state.wip_limit_input)
                                .desired_width(28.0)
                                .font(FontId::monospace(10.0)),
                        )
                        .on_hover_text("Enter WIP limit (1-99), Enter to apply, Esc to cancel");
                    if ui_state.wip_edit_just_opened {
                        edit_resp.request_focus();
                        ui_state.wip_edit_just_opened = false;
                    }
                    let ok_clicked = ui
                        .add(
                            egui::Button::new(
                                RichText::new("OK")
                                    .font(FontId::monospace(9.5))
                                    .strong()
                                    .color(COL_DONE),
                            )
                            .fill(Color32::from_rgb(20, 29, 36))
                            .stroke(Stroke::new(0.8, COL_DONE))
                            .min_size(Vec2::new(22.0, 16.0)),
                        )
                        .clicked();

                    let esc_pressed = ui.input(|i| i.key_pressed(egui::Key::Escape));
                    let enter_pressed =
                        edit_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));

                    if esc_pressed {
                        ui_state.wip_edit_active = false;
                    } else if ok_clicked || enter_pressed || edit_resp.lost_focus() {
                        match parse_wip_limit_input(&ui_state.wip_limit_input) {
                            Ok(val) => {
                                if val != snap.max_wip {
                                    actions.push(HudAction::KanbanSetMaxWip(val));
                                }
                            }
                            Err(err) => {
                                ui_state.last_status_banner = Some(err);
                            }
                        }
                        ui_state.wip_edit_active = false;
                    }
                } else {
                    if ui
                        .add_enabled(
                            snap.max_wip > 1,
                            egui::Button::new(
                                RichText::new("-")
                                    .font(FontId::monospace(10.0))
                                    .strong()
                                    .color(TEXT_BRIGHT),
                            )
                            .fill(Color32::from_rgb(18, 26, 33))
                            .stroke(Stroke::new(0.8, BORDER_SLATE))
                            .min_size(Vec2::new(16.0, 16.0)),
                        )
                        .on_hover_text("Decrease WIP limit (does not override CPU/RAM/VRAM limits)")
                        .clicked()
                    {
                        actions.push(HudAction::KanbanSetMaxWip(
                            snap.max_wip.saturating_sub(1).max(1),
                        ));
                    }

                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new(format!("{}", snap.max_wip))
                                    .font(FontId::monospace(10.0))
                                    .strong()
                                    .color(accent),
                            )
                            .fill(Color32::from_rgb(16, 23, 30))
                            .stroke(Stroke::new(0.8, accent))
                            .min_size(Vec2::new(20.0, 16.0)),
                        )
                        .on_hover_text(tooltip)
                        .clicked()
                    {
                        ui_state.wip_edit_active = true;
                        ui_state.wip_edit_just_opened = true;
                        ui_state.wip_limit_input = snap.max_wip.to_string();
                    }

                    if ui
                        .add_enabled(
                            snap.max_wip < MAX_UI_WIP_LIMIT,
                            egui::Button::new(
                                RichText::new("+")
                                    .font(FontId::monospace(10.0))
                                    .strong()
                                    .color(TEXT_BRIGHT),
                            )
                            .fill(Color32::from_rgb(18, 26, 33))
                            .stroke(Stroke::new(0.8, BORDER_SLATE))
                            .min_size(Vec2::new(16.0, 16.0)),
                        )
                        .on_hover_text("Increase WIP limit (does not override CPU/RAM/VRAM limits)")
                        .clicked()
                    {
                        actions.push(HudAction::KanbanSetMaxWip(
                            snap.max_wip.saturating_add(1),
                        ));
                    }
                }
            });
        });
}

fn mini_tag(ui: &mut egui::Ui, text: &str, color: Color32) {
    Frame::new()
        .fill(Color32::from_rgba_unmultiplied(
            color.r(),
            color.g(),
            color.b(),
            24,
        ))
        .stroke(Stroke::new(0.8, color))
        .corner_radius(CornerRadius::same(2))
        .inner_margin(Margin::symmetric(4, 1))
        .show(ui, |ui| {
            ui.label(
                RichText::new(text)
                    .font(FontId::monospace(9.0))
                    .strong()
                    .color(color),
            );
        });
}

fn auto_dispatch_toggle(ui: &mut egui::Ui, enabled: bool, actions: &mut Vec<HudAction>) {
    let mut checked = enabled;
    let (fill, border, text_col) = if checked {
        (
            Color32::from_rgb(18, 40, 30),
            COL_PHOSPHOR,
            COL_PHOSPHOR,
        )
    } else {
        (
            Color32::from_rgb(20, 29, 36),
            BORDER_SLATE,
            TEXT_SECONDARY,
        )
    };
    Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, border))
        .corner_radius(CornerRadius::same(2))
        .inner_margin(Margin::symmetric(7, 2))
        .show(ui, |ui| {
            let resp = ui
                .checkbox(
                    &mut checked,
                    RichText::new("AUTO-DISPATCH")
                        .font(FontId::monospace(10.5))
                        .strong()
                        .color(text_col),
                )
                .on_hover_text(
                    "Automatically dispatch eligible TODO cards whenever WIP slots and host resources allow",
                );
            if resp.changed() {
                actions.push(HudAction::KanbanSetAutoDispatch(checked));
            }
        });
}

fn auto_approve_toggle(ui: &mut egui::Ui, enabled: bool, actions: &mut Vec<HudAction>) {
    let mut checked = enabled;
    let (fill, border, text_col) = if checked {
        (
            Color32::from_rgb(44, 34, 14),
            COL_PROG,
            COL_PROG,
        )
    } else {
        (
            Color32::from_rgb(20, 29, 36),
            BORDER_SLATE,
            TEXT_SECONDARY,
        )
    };
    Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, border))
        .corner_radius(CornerRadius::same(2))
        .inner_margin(Margin::symmetric(7, 2))
        .show(ui, |ui| {
            let resp = ui
                .checkbox(
                    &mut checked,
                    RichText::new("AUTO-APPROVE")
                        .font(FontId::monospace(10.5))
                        .strong()
                        .color(text_col),
                )
                .on_hover_text(
                    "Automatically approve and merge verified IN_REVIEW cards into base_branch -> DONE without manual review (skips cards flagged for attention)",
                );
            if resp.changed() {
                actions.push(HudAction::KanbanSetAutoApprove(checked));
            }
        });
}

fn header_btn(ui: &mut egui::Ui, text: &str, color: Color32, border: Color32) -> bool {
    ui.add(
        egui::Button::new(
            RichText::new(text)
                .font(FontId::monospace(10.5))
                .strong()
                .color(color),
        )
        .fill(Color32::from_rgb(20, 29, 36))
        .stroke(Stroke::new(1.0, border)),
    )
    .clicked()
}

fn action_btn(ui: &mut egui::Ui, text: &str, color: Color32) -> bool {
    ui.add(
        egui::Button::new(
            RichText::new(text)
                .font(FontId::monospace(11.0))
                .strong()
                .color(color),
        )
        .fill(Color32::from_rgb(20, 29, 36))
        .stroke(Stroke::new(1.1, color)),
    )
    .clicked()
}

fn small_order_btn(ui: &mut egui::Ui, text: &str, enabled: bool, color: Color32) -> bool {
    ui.add_enabled(
        enabled,
        egui::Button::new(
            RichText::new(text)
                .font(FontId::monospace(9.5))
                .strong()
                .color(if enabled { color } else { TEXT_MUTED }),
        )
        .fill(Color32::from_rgb(18, 26, 33))
        .stroke(Stroke::new(
            0.9,
            if enabled { BORDER_SLATE } else { BORDER_SUBTLE },
        )),
    )
    .clicked()
}

fn short_card_id(id: &str) -> &str {
    if id.len() > 14 { &id[..14] } else { id }
}

fn truncate_left(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        s.to_string()
    } else {
        let skip = count.saturating_sub(max_chars.saturating_sub(3));
        let tail: String = s.chars().skip(skip).collect();
        format!("...{tail}")
    }
}

fn truncate_right(s: &str, max_chars: usize) -> String {
    let single_line: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let count = single_line.chars().count();
    if count <= max_chars {
        single_line
    } else {
        let head: String = single_line
            .chars()
            .take(max_chars.saturating_sub(3))
            .collect();
        format!("{head}...")
    }
}

fn format_age(now: i64, ts: i64) -> String {
    let diff = (now - ts).max(0);
    if diff < 60 {
        format!("{diff}s ago")
    } else if diff < 3600 {
        format!("{}m ago", diff / 60)
    } else if diff < 86400 {
        format!("{}h ago", diff / 3600)
    } else {
        format!("{}d ago", diff / 86400)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_card_form_validates_fields_and_builds_request() {
        let mut form = CreateCardForm::default();
        assert!(form.try_build_request().is_none());
        assert!(form.validation_error.is_some());

        form.title = "Add metrics endpoint".to_string();
        form.spec = "Expose /metrics".to_string();
        form.repo_path = "/tmp/repo".to_string();
        form.weight_str = "2".to_string();
        form.est_ram_gb_str = "3.5".to_string();
        form.est_vram_gb_str = "".to_string();

        let req = form.try_build_request().expect("valid request");
        assert_eq!(req.title, "Add metrics endpoint");
        assert_eq!(req.use_worktree, Some(true));
        assert_eq!(req.resource_profile.weight, 2);
        assert_eq!(req.resource_profile.est_ram_gb, Some(3.5));
        assert_eq!(req.resource_profile.est_vram_gb, None);

        form.est_vram_gb_str = "not-a-number".to_string();
        assert!(form.try_build_request().is_none());
        assert!(form.validation_error.is_some());
    }

    #[test]
    fn parse_wip_limit_input_validates_bounds_and_format() {
        assert_eq!(parse_wip_limit_input("1"), Ok(1));
        assert_eq!(parse_wip_limit_input(" 4 "), Ok(4));
        assert_eq!(parse_wip_limit_input("99"), Ok(99));
        assert!(parse_wip_limit_input("0").is_err());
        assert!(parse_wip_limit_input("-1").is_err());
        assert!(parse_wip_limit_input("100").is_err());
        assert!(parse_wip_limit_input("").is_err());
        assert!(parse_wip_limit_input("abc").is_err());
    }

    #[test]
    fn parse_optional_minutes_override_and_form_guardrails_work() {
        assert_eq!(parse_optional_minutes_override(""), Ok(None));
        assert_eq!(parse_optional_minutes_override("  "), Ok(None));
        assert_eq!(parse_optional_minutes_override("0"), Ok(Some(0)));
        assert_eq!(parse_optional_minutes_override("30"), Ok(Some(1800)));
        assert!(parse_optional_minutes_override("-5").is_err());
        assert!(parse_optional_minutes_override("abc").is_err());

        assert_eq!(parse_optional_u64_override(""), Ok(None));
        assert_eq!(parse_optional_u64_override("0"), Ok(Some(0)));
        assert_eq!(parse_optional_u64_override("250,000"), Ok(Some(250_000)));
        assert!(parse_optional_u64_override("-1").is_err());

        assert_eq!(parse_optional_cost_override(""), Ok(None));
        assert_eq!(parse_optional_cost_override("0"), Ok(Some(0.0)));
        assert_eq!(parse_optional_cost_override("$2.50"), Ok(Some(2.5)));
        assert!(parse_optional_cost_override("-1.0").is_err());
        assert!(parse_optional_cost_override("nan").is_err());

        let mut form = CreateCardForm {
            title: "Guarded card".into(),
            repo_path: "/tmp/repo".into(),
            max_runtime_mins_str: "45".into(),
            max_idle_mins_str: "0".into(),
            max_tokens_str: "500,000".into(),
            max_cost_usd_str: "$3.25".into(),
            ..Default::default()
        };
        let req = form.try_build_request().expect("valid guardrail form");
        assert_eq!(req.guardrails.max_runtime_secs, Some(2700));
        assert_eq!(req.guardrails.max_idle_secs, Some(0));
        assert_eq!(req.guardrails.max_tokens, Some(500_000));
        assert_eq!(req.guardrails.max_cost_usd, Some(3.25));

        form.max_idle_mins_str = "bad".into();
        assert!(form.try_build_request().is_none());
        assert!(form.validation_error.is_some());
    }

    #[test]
    fn drag_insertion_slot_and_target_index_math() {
        let rects = vec![
            Rect::from_min_size(Pos2::new(10.0, 100.0), Vec2::new(200.0, 60.0)), // center 130
            Rect::from_min_size(Pos2::new(10.0, 166.0), Vec2::new(200.0, 60.0)), // center 196
            Rect::from_min_size(Pos2::new(10.0, 232.0), Vec2::new(200.0, 60.0)), // center 262
            Rect::from_min_size(Pos2::new(10.0, 298.0), Vec2::new(200.0, 60.0)), // center 328
        ];

        assert_eq!(compute_insertion_slot(90.0, &rects), 0);
        assert_eq!(compute_insertion_slot(130.0, &rects), 0);
        assert_eq!(compute_insertion_slot(131.0, &rects), 1);
        assert_eq!(compute_insertion_slot(196.0, &rects), 1);
        assert_eq!(compute_insertion_slot(210.0, &rects), 2);
        assert_eq!(compute_insertion_slot(280.0, &rects), 3);
        assert_eq!(compute_insertion_slot(350.0, &rects), 4);

        // Dragging card 2 (C) across all 5 gaps:
        assert_eq!(target_index_from_insertion_slot(2, 0, 4), 0); // above A
        assert_eq!(target_index_from_insertion_slot(2, 1, 4), 1); // between A and B
        assert_eq!(target_index_from_insertion_slot(2, 2, 4), 2); // no-op (top half of C)
        assert_eq!(target_index_from_insertion_slot(2, 3, 4), 2); // no-op (bottom half of C)
        assert_eq!(target_index_from_insertion_slot(2, 4, 4), 3); // below D

        // Dragging card 0 (A) across all 5 gaps:
        assert_eq!(target_index_from_insertion_slot(0, 0, 4), 0); // no-op
        assert_eq!(target_index_from_insertion_slot(0, 1, 4), 0); // no-op
        assert_eq!(target_index_from_insertion_slot(0, 2, 4), 1); // below B
        assert_eq!(target_index_from_insertion_slot(0, 3, 4), 2); // below C
        assert_eq!(target_index_from_insertion_slot(0, 4, 4), 3); // below D
    }

    #[test]
    fn insertion_indicator_y_places_bar_at_expected_gaps() {
        let rects = vec![
            Rect::from_min_size(Pos2::new(10.0, 100.0), Vec2::new(200.0, 60.0)), // 100..160
            Rect::from_min_size(Pos2::new(10.0, 166.0), Vec2::new(200.0, 60.0)), // 166..226
        ];
        assert_eq!(insertion_indicator_y(0, &[], 6.0), None);
        let top_y = insertion_indicator_y(0, &rects, 6.0).unwrap();
        assert!(top_y < 100.0);
        let mid_y = insertion_indicator_y(1, &rects, 6.0).unwrap();
        assert!((mid_y - 163.0).abs() < 0.01);
        let bot_y = insertion_indicator_y(2, &rects, 6.0).unwrap();
        assert!(bot_y > 226.0);
    }

    #[test]
    fn gate_config_form_roundtrips_and_validates_inputs() {
        let mut form = GateConfigForm::default();
        assert!(form.require_clean_worktree);
        assert!(!form.pre_review_enabled);

        form.commands.push(GateCommandDraft {
            name: "test".to_string(),
            command: "cargo test --workspace".to_string(),
            timeout_secs_str: "180".to_string(),
        });
        form.pre_review_enabled = true;
        form.pre_review_harness = "claude".to_string();
        form.pre_review_role = "security-qa".to_string();
        form.pre_review_max_rounds_str = "3".to_string();
        form.pre_review_instructions = "Try breaking edge cases".to_string();

        let cfg = form.try_build_config().expect("valid gate config");
        assert_eq!(cfg.commands.len(), 1);
        assert_eq!(cfg.commands[0].timeout_secs, 180);
        assert!(cfg.pre_review.enabled);
        assert_eq!(cfg.pre_review.harness.as_deref(), Some("claude"));
        assert_eq!(cfg.pre_review.role, "security-qa");
        assert_eq!(cfg.pre_review.max_rounds, 3);

        let rt = GateConfigForm::from_config(&cfg);
        assert_eq!(rt.commands.len(), 1);
        assert_eq!(rt.pre_review_harness, "claude");

        form.pre_review_max_rounds_str = "0".to_string();
        assert!(form.try_build_config().is_none());
        assert!(form.validation_error.is_some());
    }

    #[test]
    fn collect_recent_repo_folders_merges_dedupes_and_caps_at_five() {
        let session = vec![
            "/work/alpha/".to_string(),
            "/work/beta".to_string(),
            "/work/alpha".to_string(),
        ];
        let mut ui = KanbanUiState::default();
        for p in &session {
            ui.record_recent_repo_path(p);
        }
        assert_eq!(ui.recent_repo_paths, vec!["/work/alpha", "/work/beta"]);

        let merged = collect_recent_repo_folders(
            None,
            &[
                "/work/one/".to_string(),
                "/work/two".to_string(),
                "/work/one".to_string(),
                "/work/three".to_string(),
                "/work/four".to_string(),
                "/work/five".to_string(),
                "/work/six".to_string(),
            ],
            "/work/fallback",
        );
        assert_eq!(
            merged,
            vec![
                "/work/one",
                "/work/two",
                "/work/three",
                "/work/four",
                "/work/five",
            ]
        );

        let with_fallback = collect_recent_repo_folders(
            None,
            &["/work/one".to_string()],
            "/work/current/",
        );
        assert_eq!(with_fallback, vec!["/work/one", "/work/current"]);
    }

    #[test]
    fn truncate_path_left_preserves_basename_and_handles_unicode() {
        assert_eq!(truncate_path_left("/short/repo", 20), "/short/repo");
        assert_eq!(
            truncate_path_left("/home/davor/Work/MidMngmnt", 14),
            "…ork/MidMngmnt"
        );
        assert_eq!(truncate_path_left("/tmp/日本語/プロジェクト", 10), "…本語/プロジェクト");
    }
}
