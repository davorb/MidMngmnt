use crate::hud::HudAction;
use egui::{
    Align2, Color32, Context, CornerRadius, FontId, Frame, Margin, Pos2, Rect, RichText,
    ScrollArea, Stroke, TextEdit, Vec2,
};
use mid_core::AgentSession;
use mid_kanban::{
    BoardSnapshot, Card, CardEvent, CardStatus, NewCardRequest, ResourceProfile, now_epoch_secs,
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

/// Persistent UI state for the full-screen inspected Wall Kanban Board overlay.
#[derive(Debug, Clone, Default)]
pub struct KanbanUiState {
    pub selected_card_id: Option<String>,
    pub create_modal_open: bool,
    pub create_form: CreateCardForm,
    pub wip_edit_active: bool,
    pub wip_edit_just_opened: bool,
    pub wip_limit_input: String,
    pub approve_note: String,
    pub reject_note: String,
    pub reject_validation_error: Option<String>,
    pub last_status_banner: Option<String>,
    pub active_drag: Option<KanbanCardDrag>,
    #[cfg(test)]
    pub last_card_rects: std::collections::HashMap<String, Rect>,
}

/// Find a live `AgentSession` in `sessions` matching a card's `herdr_session_id`.
pub fn find_live_terminal_session<'a>(
    card: &Card,
    sessions: &'a [AgentSession],
) -> Option<&'a AgentSession> {
    let raw = card.herdr_session_id.as_deref()?.trim();
    if raw.is_empty() || raw.starts_with("direct:") {
        return None;
    }
    if let Some(exact) = sessions.iter().find(|s| s.id == raw) {
        return Some(exact);
    }
    let suffix = format!("/{raw}");
    sessions.iter().find(|s| s.id.ends_with(&suffix))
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
    selected_card_events: &[CardEvent],
    sessions: &[AgentSession],
    ui_state: &mut KanbanUiState,
    actions: &mut Vec<HudAction>,
) {
    let screen_rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(viewport_w, viewport_h));
    let now_epoch = now_epoch_secs();
    #[cfg(test)]
    ui_state.last_card_rects.clear();

    egui::Area::new(egui::Id::unique("fullscreen_kanban_workspace"))
        .fade_in(false)
        .fixed_pos(Pos2::ZERO)
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            ui.painter()
                .rect_filled(screen_rect, CornerRadius::ZERO, CHROME_BG);

            let gutter = if viewport_w < 960.0 { 8.0 } else { 12.0 };
            let inner = screen_rect.shrink2(Vec2::new(gutter, gutter));

            let header_h = 66.0;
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
            draw_kanban_header(&mut hdr_ui, header_rect, snapshot, ui_state, actions);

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

            // Validate any active drag against the current board snapshot and Escape/modal state.
            if ui_state.create_modal_open || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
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
            for (idx, status) in CardStatus::ALL.iter().enumerate() {
                let cx0 = columns_rect.left() + (idx as f32) * (col_w + col_gap);
                let col_rect =
                    Rect::from_min_size(Pos2::new(cx0, columns_rect.top()), Vec2::new(col_w, columns_rect.height()));
                let mut col_ui = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(col_rect)
                        .layout(egui::Layout::top_down(egui::Align::LEFT)),
                );
                col_ui.set_clip_rect(col_rect);
                draw_kanban_column(
                    &mut col_ui,
                    col_rect,
                    *status,
                    &snap.cards,
                    now_epoch,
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
                selected_column_order,
                selected_card_events,
                sessions,
                now_epoch,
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
        draw_create_card_modal(ctx, ui_state, actions);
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
    ui_state: &mut KanbanUiState,
    actions: &mut Vec<HudAction>,
) {
    Frame::new()
        .fill(HEADER_BG)
        .stroke(Stroke::new(1.2, BORDER_SLATE))
        .corner_radius(CornerRadius::same(3))
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_min_size(Vec2::new(rect.width() - 24.0, rect.height() - 16.0));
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
                        COL_TODO,
                    );
                    wip_limit_control(ui, snap, ui_state, actions);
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
                    if let Some(snap) = snapshot {
                        auto_dispatch_toggle(ui, snap.auto_dispatch, actions);
                    }
                    if header_btn(ui, "[DISPATCH NEXT]", COL_PHOSPHOR, COL_PHOSPHOR) {
                        actions.push(HudAction::KanbanDispatchNext);
                    }
                    if header_btn(ui, "[+ NEW CARD]", COL_TODO, COL_TODO) {
                        ui_state.create_modal_open = true;
                        ui_state.create_form.validation_error = None;
                    }
                });
            });

            ui.add_space(4.0);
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
}

#[allow(clippy::too_many_arguments)]
fn draw_kanban_column(
    ui: &mut egui::Ui,
    rect: Rect,
    status: CardStatus,
    all_cards: &[Card],
    now_epoch: i64,
    ui_state: &mut KanbanUiState,
    actions: &mut Vec<HudAction>,
) {
    let accent = status_accent(status);
    let col_cards: Vec<&Card> = all_cards.iter().filter(|c| c.status == status).collect();

    Frame::new()
        .fill(COLUMN_BG)
        .stroke(Stroke::new(1.1, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(3))
        .inner_margin(Margin::same(8))
        .show(ui, |ui| {
            ui.set_min_size(Vec2::new(rect.width() - 16.0, rect.height() - 16.0));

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
                        "Drag cards up/down to set priority (top card is dispatched first)",
                    );
                } else if col_cards.len() >= 2 {
                    col_title.on_hover_text("Drag cards up/down to reorder this column");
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
            ScrollArea::vertical()
                .id_salt(("kanban_col_scroll", status.as_str()))
                .auto_shrink([false, false])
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
                                    mini_tag(ui, &card.harness, COL_TODO);
                                    if card.use_worktree {
                                        mini_tag(ui, "WT", COL_DONE);
                                    } else {
                                        mini_tag(ui, "IN-PLACE", TEXT_MUTED);
                                    }
                                    if card.status == CardStatus::InProgress
                                        && let Some(rem) = card.lease_remaining_secs(now_epoch)
                                    {
                                        let (l_txt, l_col) = if rem <= 0 {
                                            ("LEASE EXPIRED".to_string(), COL_RED)
                                        } else if rem < 20 {
                                            (format!("LEASE {rem}s"), COL_PROG)
                                        } else {
                                            (format!("LEASE {rem}s"), COL_PHOSPHOR)
                                        };
                                        mini_tag(ui, &l_txt, l_col);
                                    }
                                });
                            })
                            .response;

                        let card_rect = frame_resp.rect;
                        card_rects.push(card_rect);
                        #[cfg(test)]
                        ui_state.last_card_rects.insert(card.id.clone(), card_rect);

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

                        if can_reorder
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
                                actions.push(HudAction::KanbanSelectCard(card.id.clone()));
                            }
                        }

                        if resp.clicked() && ui_state.active_drag.is_none() {
                            ui_state.selected_card_id = Some(card.id.clone());
                            ui_state.reject_validation_error = None;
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
    rect: Rect,
    card: Option<&Card>,
    column_order: Option<(usize, usize)>,
    card_events: &[CardEvent],
    sessions: &[AgentSession],
    now_epoch: i64,
    ui_state: &mut KanbanUiState,
    actions: &mut Vec<HudAction>,
) {
    Frame::new()
        .fill(INSPECTOR_BG)
        .stroke(Stroke::new(1.2, BORDER_SLATE))
        .corner_radius(CornerRadius::same(3))
        .inner_margin(Margin::same(10))
        .show(ui, |ui| {
            ui.set_min_size(Vec2::new(rect.width() - 20.0, rect.height() - 20.0));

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

            ScrollArea::vertical()
                .id_salt("kanban_inspector_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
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
                        let rem = card
                            .lease_remaining_secs(now_epoch)
                            .map(|s| {
                                if s <= 0 {
                                    "EXPIRED".to_string()
                                } else {
                                    format!("{s}s left")
                                }
                            })
                            .unwrap_or_else(|| "—".to_string());
                        kv_row(ui, "LEASE", &format!("{owner} ({rem})"));
                    }
                    kv_row(
                        ui,
                        "RETRIES",
                        &format!("{}/{}", card.retry_count, card.max_retries),
                    );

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

                    // Attach Live Terminal button when `herdr_session_id` matches a live session.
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

                    // TODO card actions: Dispatch or Claim.
                    if card.status == CardStatus::Todo && !card.needs_human_attention {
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

                    // Mandatory Human Review Gate (`IN_REVIEW` -> `DONE` or `IN_PROGRESS` with note).
                    if card.status == CardStatus::InReview {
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
                                    format!("[APPROVE & MERGE -> {}]", card.base_branch)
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

                    // Append-only `card_events` Audit Timeline
                    ui.separator();
                    ui.add_space(6.0);
                    section_label(ui, &format!("AUDIT LOG ({} EVENTS)", card_events.len()));

                    if card_events.is_empty() {
                        ui.label(
                            RichText::new("No recorded events.")
                                .font(FontId::monospace(10.0))
                                .color(TEXT_MUTED),
                        );
                    } else {
                        for ev in card_events.iter().rev() {
                            let ev_col = match ev.event_type.as_str() {
                                "approved"
                                | "branch_merged"
                                | "worktree_cleaned"
                                | "card_unblocked"
                                | "session_closed" => COL_DONE,
                                "rejected"
                                | "failed"
                                | "execution_failed"
                                | "lease_expired"
                                | "needs_human_attention"
                                | "resume_attempt_failed"
                                | "card_blocked"
                                | "session_close_failed"
                                | "merge_failed" => COL_RED,
                                "submitted_for_review" | "review_submitted" => COL_REV,
                                "claimed"
                                | "card_claimed"
                                | "dispatched"
                                | "session_resumed"
                                | "resume_fallback" => COL_PROG,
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
}

fn draw_create_card_modal(
    ctx: &Context,
    ui_state: &mut KanbanUiState,
    actions: &mut Vec<HudAction>,
) {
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
                                ui_state.create_modal_open = false;
                            }
                        });
                    });
                    ui.separator();
                    ui.add_space(4.0);

                    let form = &mut ui_state.create_form;

                    field_label(ui, "TITLE:");
                    ui.add(
                        TextEdit::singleline(&mut form.title)
                            .desired_width(440.0)
                            .font(FontId::monospace(12.0))
                            .hint_text("e.g. Implement rate limiter middleware"),
                    );
                    ui.add_space(5.0);

                    field_label(ui, "SPECIFICATION / ACCEPTANCE CRITERIA:");
                    ui.add(
                        TextEdit::multiline(&mut form.spec)
                            .desired_rows(4)
                            .desired_width(440.0)
                            .font(FontId::monospace(11.5))
                            .hint_text("Describe scope, files, tests, and done criteria..."),
                    );
                    ui.add_space(5.0);

                    field_label(ui, "REPOSITORY PATH:");
                    ui.add(
                        TextEdit::singleline(&mut form.repo_path)
                            .desired_width(440.0)
                            .font(FontId::monospace(11.5)),
                    );
                    ui.add_space(5.0);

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
                    ui.checkbox(
                        &mut form.use_worktree,
                        RichText::new("Isolate in dedicated git worktree (recommended)")
                            .font(FontId::monospace(11.0))
                            .color(TEXT_BRIGHT),
                    );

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
                            && let Some(req) = form.try_build_request()
                        {
                            actions.push(HudAction::KanbanCreateCard(req));
                            form.reset_keeping_repo();
                            ui_state.create_modal_open = false;
                        }
                        if action_btn(ui, "[CANCEL]", TEXT_MUTED) {
                            ui_state.create_modal_open = false;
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
}
