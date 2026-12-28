use crate::cfo_metrics::{
    CfoReport, DailyVelocityPoint, InsightTone, format_duration_compact, format_wow_delta,
};
use crate::hud::HudAction;
use egui::{
    Align2, Color32, Context, CornerRadius, FontId, Frame, Margin, Pos2, Rect, RichText,
    ScrollArea, Stroke, Vec2,
};
use mid_core::{
    AdapterStatus, AgentCounts, AgentSession, AgentState, HostInfo, WorkerBreakPhase,
    WorkerBreakSim,
};
use mid_kanban::{BoardSnapshot, format_guardrail_duration, now_epoch_secs};

// Retro corporate-slate & executive gold/emerald palette matching `kanban_view.rs` & `hud.rs`.
const CHROME_BG: Color32 = Color32::from_rgb(9, 12, 16);
const HEADER_BG: Color32 = Color32::from_rgb(13, 18, 24);
const PANEL_BG: Color32 = Color32::from_rgb(14, 20, 26);
const CARD_BG: Color32 = Color32::from_rgb(18, 26, 34);
const ROW_ALT_BG: Color32 = Color32::from_rgb(16, 23, 30);
const BORDER_SUBTLE: Color32 = Color32::from_rgb(38, 50, 62);
const BORDER_SLATE: Color32 = Color32::from_rgb(76, 98, 112);
const TEXT_BRIGHT: Color32 = Color32::from_rgb(234, 241, 240);
const TEXT_SECONDARY: Color32 = Color32::from_rgb(174, 190, 196);
const TEXT_MUTED: Color32 = Color32::from_rgb(120, 138, 148);

const COL_GOLD: Color32 = Color32::from_rgb(242, 202, 92);
const COL_EMERALD: Color32 = Color32::from_rgb(82, 224, 134);
const COL_PHOSPHOR: Color32 = Color32::from_rgb(126, 246, 168);
const COL_CYAN: Color32 = Color32::from_rgb(96, 165, 250);
const COL_VIOLET: Color32 = Color32::from_rgb(176, 132, 248);
const COL_AMBER: Color32 = Color32::from_rgb(242, 180, 72);
const COL_RED: Color32 = Color32::from_rgb(244, 96, 86);
const COL_COFFEE: Color32 = Color32::from_rgb(226, 178, 114);

/// Tabs inside the full-screen CFO Executive Analytics workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CfoTab {
    #[default]
    Overview,
    DeliveryQuality,
    FleetCapacity,
}

impl CfoTab {
    pub const ALL: [CfoTab; 3] = [
        CfoTab::Overview,
        CfoTab::DeliveryQuality,
        CfoTab::FleetCapacity,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            CfoTab::Overview => "[1] OVERVIEW",
            CfoTab::DeliveryQuality => "[2] DELIVERY & QUALITY",
            CfoTab::FleetCapacity => "[3] FLEET & CAPACITY",
        }
    }

    pub const fn next(self) -> Self {
        match self {
            CfoTab::Overview => CfoTab::DeliveryQuality,
            CfoTab::DeliveryQuality => CfoTab::FleetCapacity,
            CfoTab::FleetCapacity => CfoTab::Overview,
        }
    }

    pub const fn prev(self) -> Self {
        match self {
            CfoTab::Overview => CfoTab::FleetCapacity,
            CfoTab::DeliveryQuality => CfoTab::Overview,
            CfoTab::FleetCapacity => CfoTab::DeliveryQuality,
        }
    }
}

/// Persistent UI state for the full-screen CFO Analytics Dashboard.
#[derive(Debug, Clone)]
pub struct CfoUiState {
    pub active_tab: CfoTab,
    pub refreshing: bool,
    /// Number of trailing days displayed in the Overview velocity bar chart (`7` or `14`).
    pub chart_days: usize,
}

impl Default for CfoUiState {
    fn default() -> Self {
        Self {
            active_tab: CfoTab::Overview,
            refreshing: false,
            chart_days: 14,
        }
    }
}

/// Render the full-screen CFO Executive Analytics Briefing overlay.
#[allow(clippy::too_many_arguments)]
pub fn draw_fullscreen_cfo_workspace(
    ctx: &Context,
    viewport_w: f32,
    viewport_h: f32,
    adapter_status: &AdapterStatus,
    report: Option<&CfoReport>,
    kanban_snapshot: Option<&BoardSnapshot>,
    hosts: &[HostInfo],
    sessions: &[AgentSession],
    worker_sim: &WorkerBreakSim,
    ui_state: &mut CfoUiState,
    actions: &mut Vec<HudAction>,
) {
    let screen_rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(viewport_w, viewport_h));
    let now_epoch = now_epoch_secs();

    egui::Area::new(egui::Id::unique("fullscreen_cfo_workspace"))
        .fade_in(false)
        .fixed_pos(Pos2::ZERO)
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            ui.painter()
                .rect_filled(screen_rect, CornerRadius::ZERO, CHROME_BG);

            let gutter = if viewport_w < 960.0 { 8.0 } else { 12.0 };
            let inner = screen_rect.shrink2(Vec2::new(gutter, gutter));

            let header_h = 68.0;
            let header_rect = Rect::from_min_size(inner.min, Vec2::new(inner.width(), header_h));
            let body_rect = Rect::from_min_max(
                Pos2::new(inner.left(), header_rect.bottom() + gutter),
                inner.max,
            );

            // 1. Top Executive Header Bar with Tabs & Controls
            let mut hdr_ui = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(header_rect)
                    .layout(egui::Layout::top_down(egui::Align::LEFT)),
            );
            hdr_ui.set_clip_rect(header_rect);
            draw_cfo_header(
                &mut hdr_ui,
                header_rect,
                adapter_status,
                report,
                now_epoch,
                ui_state,
                actions,
            );

            // 2. Active Tab Body
            let mut body_ui = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(body_rect)
                    .layout(egui::Layout::top_down(egui::Align::LEFT)),
            );
            body_ui.set_clip_rect(body_rect);

            let default_report = CfoReport::default();
            let rep = report.unwrap_or(&default_report);

            match ui_state.active_tab {
                CfoTab::Overview => {
                    draw_overview_tab(
                        &mut body_ui,
                        body_rect,
                        rep,
                        kanban_snapshot,
                        sessions,
                        worker_sim,
                        ui_state,
                        actions,
                    );
                }
                CfoTab::DeliveryQuality => {
                    draw_delivery_quality_tab(&mut body_ui, body_rect, rep, now_epoch, actions);
                }
                CfoTab::FleetCapacity => {
                    draw_fleet_capacity_tab(
                        &mut body_ui,
                        body_rect,
                        rep,
                        kanban_snapshot,
                        hosts,
                        sessions,
                        worker_sim,
                        actions,
                    );
                }
            }
        });
}

#[allow(clippy::too_many_arguments)]
fn draw_cfo_header(
    ui: &mut egui::Ui,
    rect: Rect,
    adapter_status: &AdapterStatus,
    report: Option<&CfoReport>,
    now_epoch: i64,
    ui_state: &mut CfoUiState,
    actions: &mut Vec<HudAction>,
) {
    Frame::new()
        .fill(HEADER_BG)
        .stroke(Stroke::new(1.2, COL_GOLD.gamma_multiply(0.55)))
        .corner_radius(CornerRadius::same(3))
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_min_size(Vec2::new(rect.width() - 24.0, rect.height() - 16.0));
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("CFO OFFICE // AGENT ANALYTICS")
                        .font(FontId::monospace(15.5))
                        .strong()
                        .color(COL_GOLD),
                );
                ui.add_space(6.0);
                if let Some(rep) = report {
                    badge_pill(
                        ui,
                        &format!("HOST: {}", rep.host_id.to_ascii_uppercase()),
                        COL_EMERALD,
                    );
                    let age = if rep.computed_at_epoch > 0 {
                        format_age(now_epoch, rep.computed_at_epoch)
                    } else {
                        "PENDING".to_string()
                    };
                    badge_pill(ui, &format!("SYNC: {age}"), TEXT_MUTED);
                    if let Some(spend) = rep.tickets.total_cost_usd {
                        let spend_lbl = if let Some(avg) = rep.tickets.avg_cost_per_done {
                            format!(
                                "SPEND: {} ({}/DONE)",
                                format_usd_compact(spend),
                                format_usd_compact(avg)
                            )
                        } else {
                            format!("SPEND: {}", format_usd_compact(spend))
                        };
                        badge_pill(ui, &spend_lbl, COL_EMERALD);
                    }
                }
                if !adapter_status.is_live() {
                    badge_pill(ui, "MOCK FLEET", COL_AMBER);
                }
                if ui_state.refreshing {
                    badge_pill(ui, "REFRESHING...", COL_CYAN);
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if header_btn(ui, "[OFFICE (ESC)]", TEXT_SECONDARY, BORDER_SLATE) {
                        actions.push(HudAction::CloseCfoOffice);
                    }
                    if header_btn(ui, "[REFRESH (R)]", COL_PHOSPHOR, COL_PHOSPHOR) {
                        actions.push(HudAction::CfoRefreshMetrics);
                    }
                    if header_btn(ui, "[KANBAN (B)]", COL_CYAN, BORDER_SLATE) {
                        actions.push(HudAction::OpenKanbanBoard {
                            host_name: None,
                            open_create_modal: false,
                        });
                    }
                });
            });

            ui.add_space(5.0);
            ui.horizontal(|ui| {
                for tab in CfoTab::ALL {
                    let active = ui_state.active_tab == tab;
                    let fill = if active {
                        Color32::from_rgb(28, 42, 40)
                    } else {
                        Color32::from_rgb(16, 22, 28)
                    };
                    let stroke = if active { COL_GOLD } else { BORDER_SUBTLE };
                    let txt_col = if active { COL_GOLD } else { TEXT_SECONDARY };
                    let resp = ui
                        .add(
                            egui::Button::new(
                                RichText::new(tab.label())
                                    .font(FontId::monospace(11.0))
                                    .strong()
                                    .color(txt_col),
                            )
                            .fill(fill)
                            .stroke(Stroke::new(if active { 1.5 } else { 1.0 }, stroke))
                            .corner_radius(CornerRadius::same(2)),
                        )
                        .on_hover_cursor(egui::CursorIcon::PointingHand);
                    if resp.clicked() {
                        ui_state.active_tab = tab;
                    }
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new(
                            "KEYS: [1-3 / TAB] SWITCH TAB  |  [R] REFRESH  |  [B] KANBAN  |  [ESC] FLOOR",
                        )
                        .font(FontId::monospace(9.5))
                        .color(TEXT_MUTED),
                    );
                });
            });
        });
}

#[allow(clippy::too_many_arguments)]
fn draw_overview_tab(
    ui: &mut egui::Ui,
    body_rect: Rect,
    report: &CfoReport,
    kanban_snapshot: Option<&BoardSnapshot>,
    sessions: &[AgentSession],
    worker_sim: &WorkerBreakSim,
    ui_state: &mut CfoUiState,
    actions: &mut Vec<HudAction>,
) {
    let gap = 10.0;
    let total_w = body_rect.width();
    let total_h = body_rect.height();

    let kpi_h = 104.0;
    let memo_h = 128.0_f32.min((total_h * 0.22).max(96.0));
    let mid_h = (total_h - kpi_h - memo_h - gap * 2.0).max(200.0);

    // --- ROW 1: 5 Hero KPI Cards ---
    let t = &report.tickets;
    let g = &report.git;
    let counts = AgentCounts::from_sessions(sessions);
    let total_agents = sessions.len();
    let util_pct = if total_agents > 0 {
        (counts.working as f64 / total_agents as f64) * 100.0
    } else {
        0.0
    };
    let on_break = worker_sim.active_break_room_count();

    let ticket_wow = format_wow_delta(t.completed_7d, t.completed_prev_7d);
    let commit_wow = format_wow_delta(g.commits_7d, g.commits_prev_7d);
    let cycle_p50 = t
        .cycle_time_p50_secs
        .map(format_duration_compact)
        .unwrap_or_else(|| "--".to_string());
    let cycle_p90 = t
        .cycle_time_p90_secs
        .map(format_duration_compact)
        .unwrap_or_else(|| "--".to_string());
    let lead_p50 = t
        .lead_time_p50_secs
        .map(format_duration_compact)
        .unwrap_or_else(|| "--".to_string());
    let fp_str = t
        .first_pass_approval_pct
        .map(|v| format!("{v:.0}%"))
        .unwrap_or_else(|| "--".to_string());
    let fp_col = match t.first_pass_approval_pct {
        Some(v) if v >= 85.0 => COL_EMERALD,
        Some(v) if v >= 60.0 => COL_AMBER,
        Some(_) => COL_RED,
        None => TEXT_MUTED,
    };

    let kpi_w = (total_w - gap * 4.0) / 5.0;
    let kpi_specs = [
        (
            "TICKETS SHIPPED (7D)",
            format!("{}", t.completed_7d),
            format!("TODAY: {}  |  {:.1}/DAY", t.completed_today, t.throughput_per_day_7d),
            format!("WoW: {ticket_wow}  |  ALL: {}", t.done),
            COL_GOLD,
        ),
        (
            "COMMITS SHIPPED (7D)",
            format!("{}", g.commits_7d),
            format!("TODAY: {}  |  30D: {}", g.commits_today, g.commits_30d),
            format!(
                "WoW: {commit_wow}  |  +{} / -{}",
                compact_count(g.lines_added_7d),
                compact_count(g.lines_deleted_7d)
            ),
            COL_EMERALD,
        ),
        (
            "CYCLE TIME (P50)",
            cycle_p50,
            format!("P90: {cycle_p90}  |  LEAD P50: {lead_p50}"),
            format!(
                "REVIEW P50: {}",
                t.review_wait_p50_secs
                    .map(format_duration_compact)
                    .unwrap_or_else(|| "--".to_string())
            ),
            COL_CYAN,
        ),
        (
            "FIRST-PASS APPROVAL",
            fp_str,
            format!(
                "RETRIES/DONE: {:.2}  |  REJ: {}",
                t.avg_retries_per_done, t.total_rejections
            ),
            format!(
                "BLOCKS: {}  |  FAILS: {}",
                t.total_block_incidents, t.total_failures
            ),
            fp_col,
        ),
        (
            "LIVE FLEET UTILIZATION",
            format!("{util_pct:.0}%"),
            format!(
                "WORK: {}  |  BLK: {}  |  IDLE: {}",
                counts.working, counts.blocked, counts.idle
            ),
            format!("AGENTS: {total_agents}  |  ON BREAK: {on_break}"),
            if counts.blocked > 0 { COL_AMBER } else { COL_PHOSPHOR },
        ),
    ];

    let row1_rect = Rect::from_min_size(body_rect.min, Vec2::new(total_w, kpi_h));
    for (idx, (title, hero, line1, line2, accent)) in kpi_specs.iter().enumerate() {
        let x0 = row1_rect.left() + (idx as f32) * (kpi_w + gap);
        let card_rect = Rect::from_min_size(Pos2::new(x0, row1_rect.top()), Vec2::new(kpi_w, kpi_h));
        let mut c_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(card_rect)
                .layout(egui::Layout::top_down(egui::Align::LEFT)),
        );
        c_ui.set_clip_rect(card_rect);
        draw_kpi_card(&mut c_ui, card_rect, title, hero, line1, line2, *accent);
    }

    // --- ROW 2: Velocity Chart (Left 59%) + Pipeline & Additive Latency (Right 41%) ---
    let row2_top = row1_rect.bottom() + gap;
    let left_w = ((total_w - gap) * 0.59).max(360.0);
    let right_w = (total_w - gap - left_w).max(280.0);

    let chart_rect = Rect::from_min_size(Pos2::new(body_rect.left(), row2_top), Vec2::new(left_w, mid_h));
    let mut chart_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(chart_rect)
            .layout(egui::Layout::top_down(egui::Align::LEFT)),
    );
    chart_ui.set_clip_rect(chart_rect);
    draw_daily_velocity_panel(&mut chart_ui, chart_rect, &report.daily_series, ui_state);

    let pipe_rect = Rect::from_min_size(
        Pos2::new(chart_rect.right() + gap, row2_top),
        Vec2::new(right_w, mid_h),
    );
    let mut pipe_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(pipe_rect)
            .layout(egui::Layout::top_down(egui::Align::LEFT)),
    );
    pipe_ui.set_clip_rect(pipe_rect);
    draw_pipeline_and_latency_panel(&mut pipe_ui, pipe_rect, report, kanban_snapshot, actions);

    // --- ROW 3: Executive Insights & Actionable Memo ---
    let row3_top = row2_top + mid_h + gap;
    let memo_rect = Rect::from_min_size(Pos2::new(body_rect.left(), row3_top), Vec2::new(total_w, memo_h));
    let mut memo_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(memo_rect)
            .layout(egui::Layout::top_down(egui::Align::LEFT)),
    );
    memo_ui.set_clip_rect(memo_rect);
    draw_executive_insights_panel(&mut memo_ui, memo_rect, report, actions);
}

fn draw_kpi_card(
    ui: &mut egui::Ui,
    rect: Rect,
    title: &str,
    hero: &str,
    line1: &str,
    line2: &str,
    accent: Color32,
) {
    Frame::new()
        .fill(CARD_BG)
        .stroke(Stroke::new(1.1, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(3))
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_min_size(Vec2::new(rect.width() - 20.0, rect.height() - 16.0));
            let (bar_r, _) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), 3.0), egui::Sense::hover());
            ui.painter().rect_filled(bar_r, CornerRadius::same(1), accent);
            ui.add_space(4.0);
            ui.label(
                RichText::new(title)
                    .font(FontId::monospace(9.5))
                    .strong()
                    .color(TEXT_MUTED),
            );
            ui.add_space(2.0);
            ui.label(
                RichText::new(hero)
                    .font(FontId::monospace(24.0))
                    .strong()
                    .color(accent),
            );
            ui.add_space(2.0);
            ui.add(
                egui::Label::new(
                    RichText::new(line1)
                        .font(FontId::monospace(9.5))
                        .color(TEXT_BRIGHT),
                )
                .truncate(),
            );
            ui.add(
                egui::Label::new(
                    RichText::new(line2)
                        .font(FontId::monospace(9.0))
                        .color(TEXT_MUTED),
                )
                .truncate(),
            );
        });
}

fn draw_daily_velocity_panel(
    ui: &mut egui::Ui,
    rect: Rect,
    full_series: &[DailyVelocityPoint],
    ui_state: &mut CfoUiState,
) {
    let window = if ui_state.chart_days <= 7 { 7 } else { 14 };
    let series = if full_series.len() > window {
        &full_series[full_series.len() - window..]
    } else {
        full_series
    };

    Frame::new()
        .fill(PANEL_BG)
        .stroke(Stroke::new(1.1, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(3))
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.set_min_size(Vec2::new(rect.width() - 24.0, rect.height() - 24.0));
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("{window}-DAY VELOCITY // COMMITS & TICKETS"))
                        .font(FontId::monospace(11.5))
                        .strong()
                        .color(TEXT_BRIGHT),
                );
                ui.add_space(8.0);
                for &days in &[7usize, 14] {
                    let active = window == days;
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new(format!("{days}D"))
                                    .font(FontId::monospace(9.0))
                                    .strong()
                                    .color(if active { COL_GOLD } else { TEXT_MUTED }),
                            )
                            .fill(if active {
                                Color32::from_rgb(30, 38, 36)
                            } else {
                                Color32::from_rgb(16, 22, 28)
                            })
                            .stroke(Stroke::new(
                                1.0,
                                if active { COL_GOLD } else { BORDER_SUBTLE },
                            ))
                            .corner_radius(CornerRadius::same(2)),
                        )
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        ui_state.chart_days = days;
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    legend_chip(ui, "TICKETS DONE", COL_GOLD);
                    ui.add_space(8.0);
                    legend_chip(ui, "COMMITS", COL_EMERALD);
                });
            });
            ui.add_space(4.0);
            ui.separator();
            ui.add_space(6.0);

            if series.is_empty() {
                ui.label(
                    RichText::new("No daily telemetry collected yet.")
                        .font(FontId::monospace(11.0))
                        .color(TEXT_MUTED),
                );
                return;
            }

            let chart_h = (ui.available_height() - 6.0).max(120.0);
            let chart_w = ui.available_width().max(200.0);
            let (plot_outer, response) =
                ui.allocate_exact_size(Vec2::new(chart_w, chart_h), egui::Sense::hover());
            let painter = ui.painter_at(plot_outer);

            let pad_left = 34.0;
            let pad_right = 10.0;
            // Generous top headroom so peak numeric labels above bars never clip!
            let pad_top = 24.0;
            let pad_bottom = 26.0;
            let plot = Rect::from_min_max(
                Pos2::new(plot_outer.left() + pad_left, plot_outer.top() + pad_top),
                Pos2::new(
                    (plot_outer.right() - pad_right).max(plot_outer.left() + pad_left + 40.0),
                    (plot_outer.bottom() - pad_bottom).max(plot_outer.top() + pad_top + 40.0),
                ),
            );

            let max_val = series
                .iter()
                .map(|p| p.commits_merged.max(p.tickets_done))
                .max()
                .unwrap_or(0)
                .max(4);
            let y_max = if max_val <= 4 {
                4
            } else if max_val <= 10 {
                max_val.div_ceil(2) * 2
            } else {
                max_val.div_ceil(4) * 4
            };

            // Horizontal gridlines & Y-axis labels (0, 25%, 50%, 75%, 100%)
            for step in 0..=4 {
                let frac = step as f32 / 4.0;
                let y = plot.bottom() - frac * plot.height();
                let col = if step == 0 {
                    BORDER_SLATE
                } else {
                    Color32::from_rgb(28, 38, 48)
                };
                painter.line_segment(
                    [Pos2::new(plot.left(), y), Pos2::new(plot.right(), y)],
                    Stroke::new(1.0, col),
                );
                let tick_val = ((y_max as f32) * frac).round() as usize;
                painter.text(
                    Pos2::new(plot.left() - 6.0, y),
                    Align2::RIGHT_CENTER,
                    format!("{tick_val}"),
                    FontId::monospace(9.5),
                    TEXT_MUTED,
                );
            }

            let count = series.len();
            let slot_w = plot.width() / (count as f32);
            let hover_pos = response.hover_pos();
            let mut hovered_idx: Option<usize> = None;

            for (i, pt) in series.iter().enumerate() {
                let sx0 = plot.left() + (i as f32) * slot_w;
                let sx1 = sx0 + slot_w;
                let mid_x = (sx0 + sx1) * 0.5;
                let slot_rect = Rect::from_min_max(
                    Pos2::new(sx0, plot.top()),
                    Pos2::new(sx1, plot.bottom()),
                );

                let is_hovered = hover_pos.is_some_and(|p| slot_rect.contains(p));
                if is_hovered {
                    hovered_idx = Some(i);
                    painter.rect_filled(
                        slot_rect,
                        CornerRadius::same(2),
                        Color32::from_rgba_unmultiplied(120, 160, 180, 22),
                    );
                } else if pt.is_today {
                    painter.rect_filled(
                        slot_rect,
                        CornerRadius::same(2),
                        Color32::from_rgba_unmultiplied(242, 202, 92, 16),
                    );
                }

                // Clean X-axis baseline tick mark for every day
                painter.line_segment(
                    [
                        Pos2::new(mid_x, plot.bottom()),
                        Pos2::new(mid_x, plot.bottom() + 3.0),
                    ],
                    Stroke::new(1.0, BORDER_SUBTLE),
                );

                let bar_group_w = (slot_w * 0.68).clamp(10.0, 38.0);
                let bar_gap = 2.0;
                let single_w = ((bar_group_w - bar_gap) * 0.5).max(4.0);
                let gx0 = mid_x - bar_group_w * 0.5;

                // Emerald bar: Commits Shipped
                let c_h = (pt.commits_merged as f32 / y_max as f32) * plot.height();
                if pt.commits_merged > 0 {
                    let br = Rect::from_min_max(
                        Pos2::new(gx0, (plot.bottom() - c_h).min(plot.bottom() - 3.0)),
                        Pos2::new(gx0 + single_w, plot.bottom()),
                    );
                    painter.rect_filled(br, CornerRadius::same(1), COL_EMERALD);
                }

                // Gold bar: Tickets Shipped
                let t_h = (pt.tickets_done as f32 / y_max as f32) * plot.height();
                let tx0 = gx0 + single_w + bar_gap;
                if pt.tickets_done > 0 {
                    let br = Rect::from_min_max(
                        Pos2::new(tx0, (plot.bottom() - t_h).min(plot.bottom() - 3.0)),
                        Pos2::new(tx0 + single_w, plot.bottom()),
                    );
                    painter.rect_filled(br, CornerRadius::same(1), COL_GOLD);
                }

                if pt.is_today || is_hovered {
                    if pt.commits_merged > 0 {
                        painter.text(
                            Pos2::new(gx0 + single_w * 0.5, plot.bottom() - c_h - 4.0),
                            Align2::CENTER_BOTTOM,
                            format!("{}", pt.commits_merged),
                            FontId::monospace(9.5),
                            COL_EMERALD,
                        );
                    }
                    if pt.tickets_done > 0 {
                        painter.text(
                            Pos2::new(tx0 + single_w * 0.5, plot.bottom() - t_h - 4.0),
                            Align2::CENTER_BOTTOM,
                            format!("{}", pt.tickets_done),
                            FontId::monospace(9.5),
                            COL_GOLD,
                        );
                    }
                }

                // Clean X-axis labels: show all days in 7D mode; every 2nd day in 14D mode
                // while skipping the immediate neighbor before TODAY so labels never crowd!
                let show_tick = if count <= 7 {
                    true
                } else {
                    pt.is_today || (i % 2 == 0 && i + 1 < count.saturating_sub(1))
                };
                if show_tick {
                    let lbl = if pt.is_today {
                        "TODAY"
                    } else {
                        pt.date_label.as_str()
                    };
                    painter.text(
                        Pos2::new(mid_x, plot.bottom() + 6.0),
                        Align2::CENTER_TOP,
                        lbl,
                        FontId::monospace(9.0),
                        if pt.is_today { COL_GOLD } else { TEXT_MUTED },
                    );
                }
            }

            if let Some(idx) = hovered_idx {
                let pt = &series[idx];
                response.on_hover_text(format!(
                    "{}{}\nCommits shipped: {}\nTickets completed: {}\nTickets created: {}",
                    pt.date_label,
                    if pt.is_today { " (Today)" } else { "" },
                    pt.commits_merged,
                    pt.tickets_done,
                    pt.tickets_created,
                ));
            }
        });
}

fn draw_pipeline_and_latency_panel(
    ui: &mut egui::Ui,
    rect: Rect,
    report: &CfoReport,
    kanban_snapshot: Option<&BoardSnapshot>,
    actions: &mut Vec<HudAction>,
) {
    let t = &report.tickets;
    Frame::new()
        .fill(PANEL_BG)
        .stroke(Stroke::new(1.1, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(3))
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.set_min_size(Vec2::new(rect.width() - 24.0, rect.height() - 24.0));
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("FACTORY PIPELINE & FLOW LATENCY")
                        .font(FontId::monospace(11.5))
                        .strong()
                        .color(TEXT_BRIGHT),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    badge_pill(
                        ui,
                        &format!("DONE RATE: {:.0}%", t.completion_rate_pct),
                        COL_EMERALD,
                    );
                });
            });
            ui.add_space(4.0);
            ui.separator();
            ui.add_space(6.0);

            // 1. Clickable Kanban Stage Funnel
            let total = t.total.max(1) as f32;
            let stages = [
                ("TODO", t.todo, COL_CYAN),
                ("IN PROGRESS", t.in_progress, COL_AMBER),
                ("IN REVIEW", t.in_review, COL_VIOLET),
                ("DONE", t.done, COL_EMERALD),
            ];
            for (lbl, count, col) in stages {
                let frac = (count as f32 / total).clamp(0.0, 1.0);
                if draw_labeled_bar_clickable(
                    ui,
                    lbl,
                    &format!("{count:>2} ({:.0}%)", frac * 100.0),
                    frac,
                    col,
                    "Click to open Wall Kanban Board",
                ) {
                    actions.push(HudAction::OpenKanbanBoard {
                        host_name: None,
                        open_create_modal: false,
                    });
                }
                ui.add_space(4.0);
            }

            ui.add_space(8.0);
            let lead_mean_str = t
                .lead_time_mean_secs
                .map(format_duration_compact)
                .unwrap_or_else(|| "--".into());
            ui.horizontal(|ui| {
                section_heading(ui, "LEAD TIME BREAKDOWN (MEAN)");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!("TOTAL MEAN: {lead_mean_str}"))
                            .font(FontId::monospace(9.5))
                            .color(COL_GOLD),
                    );
                });
            });
            ui.add_space(4.0);

            // Strictly additive decomposition: queue_mean + exec_mean + review_mean == lead_mean!
            let q_s = t.queue_wait_mean_secs.unwrap_or(0.0);
            let e_s = t.exec_time_mean_secs.unwrap_or(0.0);
            let r_s = t.review_wait_mean_secs.unwrap_or(0.0);
            let sum_s = (q_s + e_s + r_s).max(1.0);

            let (seg_rect, _) = ui.allocate_exact_size(
                Vec2::new(ui.available_width(), 16.0),
                egui::Sense::hover(),
            );
            let p = ui.painter_at(seg_rect);
            p.rect_filled(seg_rect, CornerRadius::same(2), Color32::from_rgb(22, 30, 38));
            if t.lead_time_mean_secs.is_some() {
                let mut cur_x = seg_rect.left();
                for (val, col) in [(q_s, COL_CYAN), (e_s, COL_AMBER), (r_s, COL_VIOLET)] {
                    let w = ((val / sum_s) as f32) * seg_rect.width();
                    if w >= 1.5 {
                        p.rect_filled(
                            Rect::from_min_max(
                                Pos2::new(cur_x, seg_rect.top()),
                                Pos2::new((cur_x + w).min(seg_rect.right()), seg_rect.bottom()),
                            ),
                            CornerRadius::same(1),
                            col,
                        );
                        cur_x += w;
                    }
                }
            }
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                legend_kv(
                    ui,
                    "QUEUE",
                    &t.queue_wait_mean_secs
                        .map(format_duration_compact)
                        .unwrap_or_else(|| "--".into()),
                    COL_CYAN,
                );
                ui.add_space(8.0);
                legend_kv(
                    ui,
                    "EXEC",
                    &t.exec_time_mean_secs
                        .map(format_duration_compact)
                        .unwrap_or_else(|| "--".into()),
                    COL_AMBER,
                );
                ui.add_space(8.0);
                legend_kv(
                    ui,
                    "REVIEW",
                    &t.review_wait_mean_secs
                        .map(format_duration_compact)
                        .unwrap_or_else(|| "--".into()),
                    COL_VIOLET,
                );
            });

            ui.add_space(10.0);
            section_heading(ui, "LATENCY PERCENTILES");
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                stat_chip(
                    ui,
                    "QUEUE P50",
                    &t.queue_wait_p50_secs
                        .map(format_duration_compact)
                        .unwrap_or_else(|| "--".into()),
                    COL_CYAN,
                );
                stat_chip(
                    ui,
                    "CYCLE P50",
                    &t.cycle_time_p50_secs
                        .map(format_duration_compact)
                        .unwrap_or_else(|| "--".into()),
                    COL_AMBER,
                );
                stat_chip(
                    ui,
                    "CYCLE P90",
                    &t.cycle_time_p90_secs
                        .map(format_duration_compact)
                        .unwrap_or_else(|| "--".into()),
                    COL_GOLD,
                );
                stat_chip(
                    ui,
                    "LEAD P50",
                    &t.lead_time_p50_secs
                        .map(format_duration_compact)
                        .unwrap_or_else(|| "--".into()),
                    COL_VIOLET,
                );
            });

            ui.add_space(8.0);
            ui.separator();
            ui.add_space(6.0);

            if let Some(snap) = kanban_snapshot {
                let r = &snap.resources;
                ui.horizontal_wrapped(|ui| {
                    badge_pill(
                        ui,
                        &format!("WIP {}/{}", snap.summary.in_progress, snap.max_wip),
                        if snap.summary.in_progress >= snap.max_wip {
                            COL_AMBER
                        } else {
                            COL_EMERALD
                        },
                    );
                    badge_pill(
                        ui,
                        &format!("CPU {:.0}%", r.cpu_pct),
                        if r.cpu_pct > snap.max_cpu_pct {
                            COL_RED
                        } else {
                            COL_CYAN
                        },
                    );
                    badge_pill(
                        ui,
                        &format!("RAM FREE {:.1}G", r.free_ram_gb),
                        if r.free_ram_gb < snap.min_free_ram_gb {
                            COL_RED
                        } else {
                            COL_EMERALD
                        },
                    );
                    badge_pill(
                        ui,
                        &format!("FACTORY MERGES: {}", t.factory_merges_7d),
                        COL_GOLD,
                    );
                    if t.total_guardrail_trips > 0 {
                        badge_pill(
                            ui,
                            &format!("GUARDRAIL TRIPS: {}", t.total_guardrail_trips),
                            COL_RED,
                        );
                    }
                    let tracked_total = t
                        .total_active_secs
                        .saturating_add(t.total_idle_secs)
                        .saturating_add(t.total_blocked_secs);
                    if tracked_total > 0 {
                        badge_pill(
                            ui,
                            &format!(
                                "ACT {} · IDL {}",
                                format_guardrail_duration(t.total_active_secs),
                                format_guardrail_duration(
                                    t.total_idle_secs.saturating_add(t.total_blocked_secs)
                                )
                            ),
                            COL_CYAN,
                        );
                    }
                });
            }
        });
}

fn draw_executive_insights_panel(
    ui: &mut egui::Ui,
    rect: Rect,
    report: &CfoReport,
    actions: &mut Vec<HudAction>,
) {
    Frame::new()
        .fill(PANEL_BG)
        .stroke(Stroke::new(1.1, COL_GOLD.gamma_multiply(0.45)))
        .corner_radius(CornerRadius::same(3))
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_min_size(Vec2::new(rect.width() - 24.0, rect.height() - 16.0));
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("CFO EXECUTIVE BRIEFING // AUTOMATED SIGNALS")
                        .font(FontId::monospace(11.0))
                        .strong()
                        .color(COL_GOLD),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if (report.tickets.in_review > 0 || report.tickets.blocked > 0)
                        && header_btn(ui, "[OPEN KANBAN BOARD ->]", COL_AMBER, COL_AMBER)
                    {
                        actions.push(HudAction::OpenKanbanBoard {
                            host_name: None,
                            open_create_modal: false,
                        });
                    }
                });
            });
            ui.add_space(4.0);
            for insight in &report.executive_insights {
                let col = match insight.tone {
                    InsightTone::Positive => COL_EMERALD,
                    InsightTone::Neutral => COL_CYAN,
                    InsightTone::Warning => COL_AMBER,
                    InsightTone::Alert => COL_RED,
                };
                ui.horizontal(|ui| {
                    badge_pill(ui, &insight.tag, col);
                    ui.add(
                        egui::Label::new(
                            RichText::new(&insight.message)
                                .font(FontId::monospace(10.5))
                                .color(TEXT_BRIGHT),
                        )
                        .truncate(),
                    );
                });
                ui.add_space(2.0);
            }
        });
}

fn draw_delivery_quality_tab(
    ui: &mut egui::Ui,
    body_rect: Rect,
    report: &CfoReport,
    now_epoch: i64,
    actions: &mut Vec<HudAction>,
) {
    let gap = 10.0;
    let total_w = body_rect.width();
    let total_h = body_rect.height();
    // Rebalanced ~30% / ~70% vertical split so dense commit & ticket ledgers shine!
    let top_h = (total_h * 0.30).clamp(164.0, 214.0);
    let bot_h = (total_h - top_h - gap).max(200.0);
    let left_w = (total_w - gap) * 0.56;
    let right_w = total_w - gap - left_w;

    // Top-Left: Harness Performance Comparison
    let tl_rect = Rect::from_min_size(body_rect.min, Vec2::new(left_w, top_h));
    let mut tl_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(tl_rect)
            .layout(egui::Layout::top_down(egui::Align::LEFT)),
    );
    tl_ui.set_clip_rect(tl_rect);
    Frame::new()
        .fill(PANEL_BG)
        .stroke(Stroke::new(1.1, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(3))
        .inner_margin(Margin::same(12))
        .show(&mut tl_ui, |ui| {
            ui.set_min_size(Vec2::new(tl_rect.width() - 24.0, tl_rect.height() - 24.0));
            section_heading(ui, "HARNESS PERFORMANCE MATRIX");
            ui.add_space(4.0);
            ui.separator();
            ui.add_space(4.0);

            if report.tickets.harness_stats.is_empty() {
                ui.label(
                    RichText::new("No Kanban cards recorded yet.")
                        .font(FontId::monospace(10.5))
                        .color(TEXT_MUTED),
                );
            } else {
                ScrollArea::vertical()
                    .id_salt("cfo_harness_table")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        egui::Grid::new("harness_perf_grid")
                            .num_columns(12)
                            .spacing([10.0, 6.0])
                            .striped(true)
                            .show(ui, |ui| {
                                for h in [
                                    "HARNESS",
                                    "TOTAL",
                                    "DONE",
                                    "DONE %",
                                    "ACTIVE",
                                    "CYCLE P50",
                                    "ACT TIME",
                                    "SPEND",
                                    "RETRIES/DONE",
                                    "1ST-PASS",
                                    "BLOCKS",
                                    "TRIPS",
                                ] {
                                    ui.label(
                                        RichText::new(h)
                                            .font(FontId::monospace(9.5))
                                            .strong()
                                            .color(TEXT_MUTED),
                                    );
                                }
                                ui.end_row();

                                for row in &report.tickets.harness_stats {
                                    let done_pct = if row.total > 0 {
                                        (row.done as f64 / row.total as f64) * 100.0
                                    } else {
                                        0.0
                                    };
                                    ui.label(
                                        RichText::new(&row.harness)
                                            .font(FontId::monospace(11.0))
                                            .strong()
                                            .color(COL_CYAN),
                                    );
                                    ui.label(mono_bright(&row.total.to_string()));
                                    ui.label(
                                        RichText::new(row.done.to_string())
                                            .font(FontId::monospace(10.5))
                                            .color(COL_EMERALD),
                                    );
                                    ui.label(mono_bright(&format!("{done_pct:.0}%")));
                                    ui.label(
                                        RichText::new((row.in_progress + row.in_review).to_string())
                                            .font(FontId::monospace(10.5))
                                            .color(COL_AMBER),
                                    );
                                    ui.label(mono_bright(
                                        &row.median_cycle_secs
                                            .map(format_duration_compact)
                                            .unwrap_or_else(|| "--".into()),
                                    ));
                                    ui.label(mono_bright(&if row.active_secs > 0 {
                                        format_guardrail_duration(row.active_secs)
                                    } else {
                                        "--".into()
                                    }));
                                    ui.label(
                                        RichText::new(
                                            row.total_cost_usd
                                                .map(format_usd_compact)
                                                .unwrap_or_else(|| "--".into()),
                                        )
                                        .font(FontId::monospace(10.5))
                                        .color(if row.total_cost_usd.is_some() {
                                            COL_EMERALD
                                        } else {
                                            TEXT_MUTED
                                        }),
                                    );
                                    ui.label(
                                        RichText::new(format!("{:.2}", row.avg_retries))
                                            .font(FontId::monospace(10.5))
                                            .color(if row.avg_retries > 0.5 {
                                                COL_AMBER
                                            } else {
                                                TEXT_SECONDARY
                                            }),
                                    );
                                    let fp_lbl = row
                                        .first_pass_pct
                                        .map(|v| format!("{v:.0}%"))
                                        .unwrap_or_else(|| "--".into());
                                    let fp_col = match row.first_pass_pct {
                                        Some(v) if v >= 85.0 => COL_EMERALD,
                                        Some(v) if v >= 60.0 => COL_AMBER,
                                        Some(_) => COL_RED,
                                        None => TEXT_MUTED,
                                    };
                                    ui.label(
                                        RichText::new(fp_lbl)
                                            .font(FontId::monospace(10.5))
                                            .strong()
                                            .color(fp_col),
                                    );
                                    ui.label(
                                        RichText::new(row.block_incidents.to_string())
                                            .font(FontId::monospace(10.5))
                                            .color(if row.block_incidents > 0 {
                                                COL_RED
                                            } else {
                                                TEXT_MUTED
                                            }),
                                    );
                                    ui.label(
                                        RichText::new(row.guardrail_trips.to_string())
                                            .font(FontId::monospace(10.5))
                                            .color(if row.guardrail_trips > 0 {
                                                COL_RED
                                            } else {
                                                TEXT_MUTED
                                            }),
                                    );
                                    ui.end_row();
                                }
                            });
                    });
            }
        });

    // Top-Right: Reliability & Friction Breakdown
    let tr_rect = Rect::from_min_size(Pos2::new(tl_rect.right() + gap, body_rect.top()), Vec2::new(right_w, top_h));
    let mut tr_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(tr_rect)
            .layout(egui::Layout::top_down(egui::Align::LEFT)),
    );
    tr_ui.set_clip_rect(tr_rect);
    Frame::new()
        .fill(PANEL_BG)
        .stroke(Stroke::new(1.1, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(3))
        .inner_margin(Margin::same(12))
        .show(&mut tr_ui, |ui| {
            ui.set_min_size(Vec2::new(tr_rect.width() - 24.0, tr_rect.height() - 24.0));
            section_heading(ui, "QUALITY & FRICTION DIAGNOSTICS");
            ui.add_space(4.0);
            ui.separator();
            ui.add_space(6.0);

            let t = &report.tickets;
            ui.horizontal_wrapped(|ui| {
                stat_chip(
                    ui,
                    "CYCLE MEAN",
                    &t.cycle_time_mean_secs
                        .map(format_duration_compact)
                        .unwrap_or_else(|| "--".into()),
                    COL_CYAN,
                );
                stat_chip(
                    ui,
                    "LEAD P90",
                    &t.lead_time_p90_secs
                        .map(format_duration_compact)
                        .unwrap_or_else(|| "--".into()),
                    COL_GOLD,
                );
                stat_chip(
                    ui,
                    "REJECTIONS",
                    &t.total_rejections.to_string(),
                    if t.total_rejections > 0 { COL_AMBER } else { COL_EMERALD },
                );
                stat_chip(
                    ui,
                    "FAILURES",
                    &t.total_failures.to_string(),
                    if t.total_failures > 0 { COL_RED } else { COL_EMERALD },
                );
                stat_chip(
                    ui,
                    "LEASE SWEEPS",
                    &t.total_lease_expirations.to_string(),
                    if t.total_lease_expirations > 0 { COL_AMBER } else { TEXT_SECONDARY },
                );
                stat_chip(
                    ui,
                    "GUARDRAIL TRIPS",
                    &t.total_guardrail_trips.to_string(),
                    if t.total_guardrail_trips > 0 { COL_RED } else { COL_EMERALD },
                );
                if t.total_active_secs > 0 || t.total_idle_secs > 0 || t.total_blocked_secs > 0 {
                    stat_chip(
                        ui,
                        "ACTIVE TIME",
                        &format_guardrail_duration(t.total_active_secs),
                        COL_CYAN,
                    );
                    stat_chip(
                        ui,
                        "IDLE/BLK TIME",
                        &format_guardrail_duration(
                            t.total_idle_secs.saturating_add(t.total_blocked_secs),
                        ),
                        TEXT_SECONDARY,
                    );
                }
                if let Some(spend) = t.total_cost_usd {
                    stat_chip(ui, "TOTAL SPEND", &format_usd_compact(spend), COL_EMERALD);
                }
                if let Some(avg_cost) = t.avg_cost_per_done {
                    stat_chip(ui, "COST / DONE", &format_usd_compact(avg_cost), COL_GOLD);
                }
                if let Some(tok) = t.total_tokens {
                    stat_chip(ui, "TOKENS", &compact_count(tok), COL_CYAN);
                }
            });

            ui.add_space(8.0);
            ui.label(
                RichText::new("BLOCK INCIDENTS BY CATEGORY (SHARE OF TOTAL CARDS)")
                    .font(FontId::monospace(9.5))
                    .strong()
                    .color(TEXT_MUTED),
            );
            ui.add_space(4.0);
            if t.blocked_by_kind.is_empty() {
                ui.label(
                    RichText::new("Zero block incidents logged — smooth autonomous execution.")
                        .font(FontId::monospace(10.0))
                        .color(COL_EMERALD),
                );
            } else {
                let denom = t.total.max(1) as f32;
                for (kind, cnt) in t.blocked_by_kind.iter().take(3) {
                    let ratio = (*cnt as f32 / denom).clamp(0.0, 1.0);
                    draw_labeled_bar(
                        ui,
                        &kind.to_ascii_uppercase(),
                        &format!(
                            "{cnt} event{} ({:.0}% of cards)",
                            if *cnt == 1 { "" } else { "s" },
                            ratio * 100.0
                        ),
                        ratio,
                        COL_RED,
                        None,
                    );
                    ui.add_space(3.0);
                }
            }
        });

    // Bottom-Left: Repository Git Velocity & Recent Commits
    let bl_rect = Rect::from_min_size(Pos2::new(body_rect.left(), tl_rect.bottom() + gap), Vec2::new(left_w, bot_h));
    let mut bl_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(bl_rect)
            .layout(egui::Layout::top_down(egui::Align::LEFT)),
    );
    bl_ui.set_clip_rect(bl_rect);
    Frame::new()
        .fill(PANEL_BG)
        .stroke(Stroke::new(1.1, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(3))
        .inner_margin(Margin::same(12))
        .show(&mut bl_ui, |ui| {
            ui.set_min_size(Vec2::new(bl_rect.width() - 24.0, bl_rect.height() - 24.0));
            ui.horizontal(|ui| {
                section_heading(ui, "GIT VELOCITY & AUTHORED COMMITS");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    badge_pill(
                        ui,
                        &format!(
                            "7D CODE CHURN: +{} / -{}",
                            compact_count(report.git.lines_added_7d),
                            compact_count(report.git.lines_deleted_7d)
                        ),
                        COL_EMERALD,
                    );
                });
            });
            ui.add_space(4.0);
            ui.separator();
            ui.add_space(4.0);

            ScrollArea::vertical()
                .id_salt("cfo_git_velocity_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    if !report.git.repos.is_empty() {
                        egui::Grid::new("repo_velocity_grid")
                            .num_columns(7)
                            .spacing([12.0, 4.0])
                            .striped(true)
                            .show(ui, |ui| {
                                for h in [
                                    "REPO",
                                    "BRANCH",
                                    "TODAY",
                                    "7D",
                                    "30D",
                                    "MERGES",
                                    "LOC (NO LOCKS)",
                                ] {
                                    ui.label(
                                        RichText::new(h)
                                            .font(FontId::monospace(9.5))
                                            .strong()
                                            .color(TEXT_MUTED),
                                    );
                                }
                                ui.end_row();
                                for r in &report.git.repos {
                                    ui.label(
                                        RichText::new(&r.repo_name)
                                            .font(FontId::monospace(10.5))
                                            .strong()
                                            .color(TEXT_BRIGHT),
                                    );
                                    ui.label(
                                        RichText::new(&r.branch)
                                            .font(FontId::monospace(10.0))
                                            .color(COL_CYAN),
                                    );
                                    ui.label(
                                        RichText::new(r.commits_today.to_string())
                                            .font(FontId::monospace(10.5))
                                            .color(COL_GOLD),
                                    );
                                    ui.label(
                                        RichText::new(r.commits_7d.to_string())
                                            .font(FontId::monospace(10.5))
                                            .strong()
                                            .color(COL_EMERALD),
                                    );
                                    ui.label(mono_bright(&r.commits_30d.to_string()));
                                    ui.label(
                                        RichText::new(r.factory_merges_7d.to_string())
                                            .font(FontId::monospace(10.5))
                                            .color(COL_VIOLET),
                                    );
                                    ui.label(
                                        RichText::new(format!(
                                            "+{}/-{}",
                                            compact_count(r.lines_added_7d),
                                            compact_count(r.lines_deleted_7d)
                                        ))
                                        .font(FontId::monospace(9.5))
                                        .color(TEXT_SECONDARY),
                                    );
                                    ui.end_row();
                                }
                            });
                        ui.add_space(8.0);
                    }

                    if report.git.recent_commits.is_empty() {
                        ui.label(
                            RichText::new("No authored commits discovered in the last 30 days.")
                                .font(FontId::monospace(10.5))
                                .color(TEXT_MUTED),
                        );
                    } else {
                        for (idx, c) in report.git.recent_commits.iter().enumerate() {
                            let bg = if idx % 2 == 0 { ROW_ALT_BG } else { PANEL_BG };
                            Frame::new()
                                .fill(bg)
                                .inner_margin(Margin::symmetric(6, 4))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new(&c.short_sha)
                                                .font(FontId::monospace(9.5))
                                                .strong()
                                                .color(COL_EMERALD),
                                        );
                                        if c.is_factory_merge {
                                            badge_pill(ui, "FACTORY", COL_GOLD);
                                        }
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(&c.subject)
                                                    .font(FontId::monospace(10.5))
                                                    .color(TEXT_BRIGHT),
                                            )
                                            .truncate(),
                                        );
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                ui.label(
                                                    RichText::new(format_age(
                                                        now_epoch,
                                                        c.timestamp,
                                                    ))
                                                    .font(FontId::monospace(9.0))
                                                    .color(TEXT_MUTED),
                                                );
                                                if c.lines_added > 0 || c.lines_deleted > 0 {
                                                    ui.label(
                                                        RichText::new(format!(
                                                            "+{}/-{}",
                                                            c.lines_added, c.lines_deleted
                                                        ))
                                                        .font(FontId::monospace(9.0))
                                                        .color(TEXT_SECONDARY),
                                                    );
                                                }
                                            },
                                        );
                                    });
                                });
                        }
                    }
                });
        });

    // Bottom-Right: Recently Shipped Tickets Ledger (clickable to jump straight to card!)
    let br_rect = Rect::from_min_size(Pos2::new(bl_rect.right() + gap, tl_rect.bottom() + gap), Vec2::new(right_w, bot_h));
    let mut br_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(br_rect)
            .layout(egui::Layout::top_down(egui::Align::LEFT)),
    );
    br_ui.set_clip_rect(br_rect);
    Frame::new()
        .fill(PANEL_BG)
        .stroke(Stroke::new(1.1, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(3))
        .inner_margin(Margin::same(12))
        .show(&mut br_ui, |ui| {
            ui.set_min_size(Vec2::new(br_rect.width() - 24.0, br_rect.height() - 24.0));
            ui.horizontal(|ui| {
                section_heading(ui, "RECENTLY SHIPPED TICKETS");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new("CLICK ROW TO INSPECT IN KANBAN")
                            .font(FontId::monospace(9.0))
                            .color(TEXT_MUTED),
                    );
                });
            });
            ui.add_space(4.0);
            ui.separator();
            ui.add_space(4.0);

            ScrollArea::vertical()
                .id_salt("cfo_recent_done_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    if report.tickets.recent_completed.is_empty() {
                        ui.label(
                            RichText::new("No completed DONE tickets yet.")
                                .font(FontId::monospace(10.5))
                                .color(TEXT_MUTED),
                        );
                        return;
                    }
                    for (idx, row) in report.tickets.recent_completed.iter().enumerate() {
                        let bg = if idx % 2 == 0 { ROW_ALT_BG } else { PANEL_BG };
                        let resp = Frame::new()
                            .fill(bg)
                            .inner_margin(Margin::symmetric(6, 5))
                            .show(ui, |ui| {
                                ui.set_width((ui.available_width() - 2.0).max(120.0));
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(short_id(&row.id))
                                            .font(FontId::monospace(9.5))
                                            .color(TEXT_MUTED),
                                    );
                                    badge_pill(ui, &row.harness, COL_CYAN);
                                    if row.first_pass {
                                        badge_pill(ui, "1ST-PASS", COL_EMERALD);
                                    } else {
                                        badge_pill(ui, "REWORK", COL_AMBER);
                                    }
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            ui.label(
                                                RichText::new(format_age(
                                                    now_epoch,
                                                    row.completed_at,
                                                ))
                                                .font(FontId::monospace(9.0))
                                                .color(TEXT_MUTED),
                                            );
                                            let cyc = row
                                                .cycle_secs
                                                .map(format_duration_compact)
                                                .unwrap_or_else(|| "--".into());
                                            ui.label(
                                                RichText::new(format!("CYC {cyc}"))
                                                    .font(FontId::monospace(9.5))
                                                    .color(COL_GOLD),
                                            );
                                            if row.active_secs > 0 || row.idle_secs > 0 {
                                                let mut dur_txt = format!(
                                                    "ACT {}",
                                                    format_guardrail_duration(row.active_secs)
                                                );
                                                if row.idle_secs > 0 {
                                                    dur_txt.push_str(&format!(
                                                        " · IDL {}",
                                                        format_guardrail_duration(row.idle_secs)
                                                    ));
                                                }
                                                ui.label(
                                                    RichText::new(dur_txt)
                                                        .font(FontId::monospace(9.0))
                                                        .color(COL_CYAN),
                                                );
                                            }
                                            if let Some(cost) = row.cost_usd {
                                                let lbl = if let Some(tok) = row.total_tokens {
                                                    format!(
                                                        "{} · {} tok",
                                                        format_usd_compact(cost),
                                                        compact_count(tok)
                                                    )
                                                } else {
                                                    format_usd_compact(cost)
                                                };
                                                ui.label(
                                                    RichText::new(lbl)
                                                        .font(FontId::monospace(9.0))
                                                        .color(COL_EMERALD),
                                                );
                                            } else if let Some(tok) = row.total_tokens {
                                                ui.label(
                                                    RichText::new(format!(
                                                        "{} tok",
                                                        compact_count(tok)
                                                    ))
                                                    .font(FontId::monospace(9.0))
                                                    .color(COL_CYAN),
                                                );
                                            }
                                        },
                                    );
                                });
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&row.title)
                                            .font(FontId::monospace(10.5))
                                            .color(TEXT_BRIGHT),
                                    )
                                    .truncate(),
                                );
                            })
                            .response
                            .interact(egui::Sense::click())
                            .on_hover_cursor(egui::CursorIcon::PointingHand);
                        if resp.clicked() {
                            actions.push(HudAction::KanbanSelectCard(row.id.clone()));
                            actions.push(HudAction::OpenKanbanBoard {
                                host_name: None,
                                open_create_modal: false,
                            });
                        }
                    }
                });
        });
}

#[allow(clippy::too_many_arguments)]
fn draw_fleet_capacity_tab(
    ui: &mut egui::Ui,
    body_rect: Rect,
    report: &CfoReport,
    kanban_snapshot: Option<&BoardSnapshot>,
    hosts: &[HostInfo],
    sessions: &[AgentSession],
    worker_sim: &WorkerBreakSim,
    actions: &mut Vec<HudAction>,
) {
    let gap = 10.0;
    let total_w = body_rect.width();
    let total_h = body_rect.height();
    let top_h = (total_h * 0.44).clamp(200.0, 290.0);
    let bot_h = (total_h - top_h - gap).max(180.0);
    let left_w = (total_w - gap) * 0.56;
    let right_w = total_w - gap - left_w;

    // Top-Left: Live Fleet & Host Pod Utilization
    let tl_rect = Rect::from_min_size(body_rect.min, Vec2::new(left_w, top_h));
    let mut tl_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(tl_rect)
            .layout(egui::Layout::top_down(egui::Align::LEFT)),
    );
    tl_ui.set_clip_rect(tl_rect);
    Frame::new()
        .fill(PANEL_BG)
        .stroke(Stroke::new(1.1, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(3))
        .inner_margin(Margin::same(12))
        .show(&mut tl_ui, |ui| {
            ui.set_min_size(Vec2::new(tl_rect.width() - 24.0, tl_rect.height() - 24.0));
            let counts = AgentCounts::from_sessions(sessions);
            let on_break = worker_sim.active_break_room_count();
            let total_turns: u64 = sessions.iter().map(|s| s.turn).sum();
            ui.horizontal(|ui| {
                section_heading(ui, "LIVE AGENT FLEET & HOST BREAKDOWN");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    badge_pill(ui, &format!("TOTAL TURNS: {total_turns}"), COL_GOLD);
                    badge_pill(
                        ui,
                        &format!("BREAK: {on_break}"),
                        if on_break > 0 { COL_COFFEE } else { TEXT_MUTED },
                    );
                });
            });
            ui.add_space(6.0);

            // Stacked fleet status bar + explicit inline legend
            let (bar_rect, _) = ui.allocate_exact_size(
                Vec2::new(ui.available_width(), 16.0),
                egui::Sense::hover(),
            );
            let p = ui.painter_at(bar_rect);
            p.rect_filled(bar_rect, CornerRadius::same(2), Color32::from_rgb(22, 30, 38));
            let n = sessions.len().max(1) as f32;
            let mut cur_x = bar_rect.left();
            for (cnt, col) in [
                (counts.working, COL_AMBER),
                (counts.blocked, COL_RED),
                (counts.idle, COL_EMERALD),
            ] {
                let w = (cnt as f32 / n) * bar_rect.width();
                if w >= 1.5 {
                    p.rect_filled(
                        Rect::from_min_max(
                            Pos2::new(cur_x, bar_rect.top()),
                            Pos2::new((cur_x + w).min(bar_rect.right()), bar_rect.bottom()),
                        ),
                        CornerRadius::same(1),
                        col,
                    );
                    cur_x += w;
                }
            }
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                let total_f = sessions.len().max(1) as f64;
                legend_kv(
                    ui,
                    "WORKING",
                    &format!(
                        "{} ({:.0}%)",
                        counts.working,
                        (counts.working as f64 / total_f) * 100.0
                    ),
                    COL_AMBER,
                );
                ui.add_space(10.0);
                legend_kv(
                    ui,
                    "BLOCKED",
                    &format!(
                        "{} ({:.0}%)",
                        counts.blocked,
                        (counts.blocked as f64 / total_f) * 100.0
                    ),
                    COL_RED,
                );
                ui.add_space(10.0);
                legend_kv(
                    ui,
                    "IDLE",
                    &format!(
                        "{} ({:.0}%)",
                        counts.idle,
                        (counts.idle as f64 / total_f) * 100.0
                    ),
                    COL_EMERALD,
                );
            });
            ui.add_space(4.0);
            ui.separator();
            ui.add_space(4.0);

            ScrollArea::vertical()
                .id_salt("cfo_hosts_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    egui::Grid::new("cfo_host_grid")
                        .num_columns(6)
                        .spacing([14.0, 5.0])
                        .striped(true)
                        .show(ui, |ui| {
                            for h in ["HOST / POD", "TYPE", "WORK", "BLK", "IDLE", "UTIL %"] {
                                ui.label(
                                    RichText::new(h)
                                        .font(FontId::monospace(9.5))
                                        .strong()
                                        .color(TEXT_MUTED),
                                );
                            }
                            ui.end_row();

                            for host in hosts {
                                let hs: Vec<&AgentSession> =
                                    sessions.iter().filter(|s| s.host == host.name).collect();
                                let w = hs.iter().filter(|s| s.state == AgentState::Working).count();
                                let b = hs.iter().filter(|s| s.state == AgentState::Blocked).count();
                                let i = hs.iter().filter(|s| s.state == AgentState::Idle).count();
                                let util = if hs.is_empty() {
                                    0.0
                                } else {
                                    (w as f64 / hs.len() as f64) * 100.0
                                };
                                let is_swarm = mid_core::is_swarm_host_name(&host.name);
                                let kind_lbl = if is_swarm {
                                    "SWARM"
                                } else if host.is_local {
                                    "LOCAL"
                                } else {
                                    "REMOTE"
                                };
                                let kind_col = if is_swarm {
                                    COL_VIOLET
                                } else if host.is_local {
                                    COL_EMERALD
                                } else {
                                    COL_CYAN
                                };

                                ui.label(
                                    RichText::new(&host.name)
                                        .font(FontId::monospace(10.5))
                                        .strong()
                                        .color(TEXT_BRIGHT),
                                );
                                ui.label(
                                    RichText::new(kind_lbl)
                                        .font(FontId::monospace(9.5))
                                        .color(kind_col),
                                );
                                ui.label(
                                    RichText::new(w.to_string())
                                        .font(FontId::monospace(10.5))
                                        .color(COL_AMBER),
                                );
                                ui.label(
                                    RichText::new(b.to_string())
                                        .font(FontId::monospace(10.5))
                                        .color(if b > 0 { COL_RED } else { TEXT_MUTED }),
                                );
                                ui.label(
                                    RichText::new(i.to_string())
                                        .font(FontId::monospace(10.5))
                                        .color(COL_EMERALD),
                                );
                                ui.label(
                                    RichText::new(format!("{util:.0}%"))
                                        .font(FontId::monospace(10.5))
                                        .strong()
                                        .color(COL_GOLD),
                                );
                                ui.end_row();
                            }
                        });
                });
        });

    // Top-Right: Local Host Compute & Factory WIP Capacity Gauges (with safety threshold ticks)
    let tr_rect = Rect::from_min_size(Pos2::new(tl_rect.right() + gap, body_rect.top()), Vec2::new(right_w, top_h));
    let mut tr_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(tr_rect)
            .layout(egui::Layout::top_down(egui::Align::LEFT)),
    );
    tr_ui.set_clip_rect(tr_rect);
    Frame::new()
        .fill(PANEL_BG)
        .stroke(Stroke::new(1.1, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(3))
        .inner_margin(Margin::same(12))
        .show(&mut tr_ui, |ui| {
            ui.set_min_size(Vec2::new(tr_rect.width() - 24.0, tr_rect.height() - 24.0));
            ui.horizontal(|ui| {
                section_heading(
                    ui,
                    &format!("LOCAL HOST HEADROOM ({})", report.host_id.to_ascii_uppercase()),
                );
                if let Some(snap) = kanban_snapshot {
                    let r = &snap.resources;
                    let throttled = snap.summary.in_progress >= snap.max_wip
                        || r.cpu_pct > snap.max_cpu_pct
                        || r.free_ram_gb < snap.min_free_ram_gb
                        || r.free_vram_gb.is_some_and(|v| v < snap.min_free_vram_gb);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        badge_pill(
                            ui,
                            if throttled { "GATE: THROTTLED" } else { "GATE: OPEN" },
                            if throttled { COL_AMBER } else { COL_EMERALD },
                        );
                    });
                }
            });
            ui.add_space(4.0);
            ui.separator();
            ui.add_space(8.0);

            if let Some(snap) = kanban_snapshot {
                let wip_frac = (snap.summary.in_progress as f32 / snap.max_wip.max(1) as f32)
                    .clamp(0.0, 1.0);
                draw_labeled_bar(
                    ui,
                    "WIP CAPACITY",
                    &format!("{}/{} slots", snap.summary.in_progress, snap.max_wip),
                    wip_frac,
                    if wip_frac >= 1.0 { COL_AMBER } else { COL_EMERALD },
                    None,
                );
                ui.add_space(8.0);

                let r = &snap.resources;
                let cpu_frac = (r.cpu_pct as f32 / 100.0).clamp(0.0, 1.0);
                let cpu_cap = (snap.max_cpu_pct as f32 / 100.0).clamp(0.05, 0.99);
                draw_labeled_bar(
                    ui,
                    "CPU LOAD",
                    &format!("{:.1}% (cap {:.0}%)", r.cpu_pct, snap.max_cpu_pct),
                    cpu_frac,
                    if r.cpu_pct > snap.max_cpu_pct {
                        COL_RED
                    } else {
                        COL_CYAN
                    },
                    Some(cpu_cap),
                );
                ui.add_space(8.0);

                let ram_used = (r.total_ram_gb - r.free_ram_gb).max(0.0);
                let ram_frac = (ram_used / r.total_ram_gb.max(0.1)) as f32;
                let ram_cap = ((r.total_ram_gb - snap.min_free_ram_gb).max(0.0)
                    / r.total_ram_gb.max(0.1)) as f32;
                draw_labeled_bar(
                    ui,
                    "RAM USED",
                    &format!(
                        "{:.1}/{:.1} GB (floor {:.1}G free)",
                        ram_used, r.total_ram_gb, snap.min_free_ram_gb
                    ),
                    ram_frac.clamp(0.0, 1.0),
                    if r.free_ram_gb < snap.min_free_ram_gb {
                        COL_RED
                    } else {
                        COL_EMERALD
                    },
                    Some(ram_cap.clamp(0.05, 0.99)),
                );
                ui.add_space(8.0);

                if let (Some(free_v), Some(tot_v)) = (r.free_vram_gb, r.total_vram_gb) {
                    let used_v = (tot_v - free_v).max(0.0);
                    let v_frac = (used_v / tot_v.max(0.1)) as f32;
                    let v_cap = ((tot_v - snap.min_free_vram_gb).max(0.0) / tot_v.max(0.1)) as f32;
                    draw_labeled_bar(
                        ui,
                        "GPU VRAM",
                        &format!(
                            "{:.1}/{:.1} GB (floor {:.1}G free)",
                            used_v, tot_v, snap.min_free_vram_gb
                        ),
                        v_frac.clamp(0.0, 1.0),
                        if free_v < snap.min_free_vram_gb {
                            COL_RED
                        } else {
                            COL_VIOLET
                        },
                        Some(v_cap.clamp(0.05, 0.99)),
                    );
                } else {
                    draw_labeled_bar(ui, "GPU VRAM", "N/A", 0.0, TEXT_MUTED, None);
                }

                ui.add_space(8.0);
                let run_cap = snap
                    .guardrails
                    .max_runtime_secs
                    .map(format_guardrail_duration)
                    .unwrap_or_else(|| "OFF".to_string());
                let idle_cap = snap
                    .guardrails
                    .max_idle_secs
                    .map(format_guardrail_duration)
                    .unwrap_or_else(|| "OFF".to_string());
                ui.horizontal_wrapped(|ui| {
                    badge_pill(ui, &format!("RUN CAP: {run_cap}"), COL_CYAN);
                    badge_pill(
                        ui,
                        &format!("IDLE CAP: {idle_cap}"),
                        if snap.guardrails.max_idle_secs.is_some() {
                            COL_AMBER
                        } else {
                            TEXT_MUTED
                        },
                    );
                });
            } else {
                ui.label(
                    RichText::new("Host Kanban telemetry unavailable.")
                        .font(FontId::monospace(10.5))
                        .color(TEXT_MUTED),
                );
            }
        });

    // Bottom Full-Width: Live Agent Roster sorted by urgency (BLOCKED first) with Status column
    let bot_rect = Rect::from_min_size(Pos2::new(body_rect.left(), tl_rect.bottom() + gap), Vec2::new(total_w, bot_h));
    let mut bot_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(bot_rect)
            .layout(egui::Layout::top_down(egui::Align::LEFT)),
    );
    bot_ui.set_clip_rect(bot_rect);
    Frame::new()
        .fill(PANEL_BG)
        .stroke(Stroke::new(1.1, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(3))
        .inner_margin(Margin::same(12))
        .show(&mut bot_ui, |ui| {
            ui.set_min_size(Vec2::new(bot_rect.width() - 24.0, bot_rect.height() - 24.0));
            section_heading(ui, "LIVE AGENT ROSTER (BLOCKED FIRST — CLICK [INSPECT] TO ATTACH)");
            ui.add_space(4.0);
            ui.separator();
            ui.add_space(4.0);

            ScrollArea::vertical()
                .id_salt("cfo_agent_roster_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    if sessions.is_empty() {
                        ui.label(
                            RichText::new("No active agent sessions detected.")
                                .font(FontId::monospace(10.5))
                                .color(TEXT_MUTED),
                        );
                        return;
                    }
                    let mut sorted: Vec<&AgentSession> = sessions.iter().collect();
                    sorted.sort_by_key(|s| match s.state {
                        AgentState::Blocked => 0u8,
                        AgentState::Working => 1u8,
                        AgentState::Idle => 2u8,
                    });

                    egui::Grid::new("cfo_agent_roster_grid")
                        .num_columns(8)
                        .spacing([14.0, 5.0])
                        .striped(true)
                        .show(ui, |ui| {
                            for h in [
                                "AGENT",
                                "HOST",
                                "STATE",
                                "LOC",
                                "APP / MODEL",
                                "TURNS",
                                "CURRENT ACTIVITY / STATUS",
                                "ACTION",
                            ] {
                                ui.label(
                                    RichText::new(h)
                                        .font(FontId::monospace(9.5))
                                        .strong()
                                        .color(TEXT_MUTED),
                                );
                            }
                            ui.end_row();

                            for s in sorted {
                                let st_col = match s.state {
                                    AgentState::Working => COL_AMBER,
                                    AgentState::Blocked => COL_RED,
                                    AgentState::Idle => COL_EMERALD,
                                };
                                let loc = match worker_sim.get(&s.id).map(|m| m.phase) {
                                    Some(WorkerBreakPhase::AtDesk) | None => ("DESK", TEXT_MUTED),
                                    Some(WorkerBreakPhase::BrewingCoffee) => ("BREWING", COL_COFFEE),
                                    Some(WorkerBreakPhase::DrinkingCoffee) => ("BREAK RM", COL_COFFEE),
                                    Some(_) => ("TRANSIT", COL_COFFEE),
                                };
                                let activity = if !s.status_msg.trim().is_empty() {
                                    s.status_msg.trim().to_string()
                                } else if !s.title.trim().is_empty() {
                                    s.title.trim().to_string()
                                } else {
                                    s.cwd.clone()
                                };
                                let activity_short = truncate_chars(&activity, 78);

                                ui.label(
                                    RichText::new(&s.display_name)
                                        .font(FontId::monospace(10.5))
                                        .strong()
                                        .color(TEXT_BRIGHT),
                                );
                                ui.label(
                                    RichText::new(&s.host)
                                        .font(FontId::monospace(10.0))
                                        .color(if s.is_swarm() { COL_VIOLET } else { COL_CYAN }),
                                );
                                ui.label(
                                    RichText::new(s.state.label_short())
                                        .font(FontId::monospace(10.0))
                                        .strong()
                                        .color(st_col),
                                );
                                ui.label(
                                    RichText::new(loc.0)
                                        .font(FontId::monospace(9.5))
                                        .color(loc.1),
                                );
                                ui.label(
                                    RichText::new(&s.foreground_app)
                                        .font(FontId::monospace(10.0))
                                        .color(TEXT_SECONDARY),
                                );
                                ui.label(mono_bright(&s.turn.to_string()));
                                ui.label(
                                    RichText::new(activity_short)
                                        .font(FontId::monospace(10.0))
                                        .color(if s.state == AgentState::Blocked {
                                            COL_RED
                                        } else {
                                            TEXT_SECONDARY
                                        }),
                                );
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new("[INSPECT]")
                                                .font(FontId::monospace(9.5))
                                                .color(COL_PHOSPHOR),
                                        )
                                        .fill(Color32::from_rgb(20, 32, 34))
                                        .stroke(Stroke::new(1.0, BORDER_SLATE)),
                                    )
                                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                                    .clicked()
                                {
                                    actions.push(HudAction::InspectAgent(s.id.clone()));
                                }
                                ui.end_row();
                            }
                        });
                });
        });
}

fn draw_labeled_bar(
    ui: &mut egui::Ui,
    label: &str,
    right_text: &str,
    fraction: f32,
    color: Color32,
    threshold_tick: Option<f32>,
) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(label)
                .font(FontId::monospace(10.0))
                .strong()
                .color(TEXT_SECONDARY),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(
                RichText::new(right_text)
                    .font(FontId::monospace(10.0))
                    .color(TEXT_BRIGHT),
            );
        });
    });
    let (r, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 9.0), egui::Sense::hover());
    let p = ui.painter_at(r);
    p.rect_filled(r, CornerRadius::same(2), Color32::from_rgb(24, 32, 40));
    let fw = (r.width() * fraction.clamp(0.0, 1.0)).max(if fraction > 0.0 { 3.0 } else { 0.0 });
    if fw > 0.0 {
        p.rect_filled(
            Rect::from_min_size(r.min, Vec2::new(fw, r.height())),
            CornerRadius::same(2),
            color,
        );
    }
    if let Some(tick) = threshold_tick {
        let tx = r.left() + r.width() * tick.clamp(0.0, 1.0);
        p.line_segment(
            [Pos2::new(tx, r.top() - 1.0), Pos2::new(tx, r.bottom() + 1.0)],
            Stroke::new(1.5, COL_GOLD),
        );
    }
}

fn draw_labeled_bar_clickable(
    ui: &mut egui::Ui,
    label: &str,
    right_text: &str,
    fraction: f32,
    color: Color32,
    hover_tip: &str,
) -> bool {
    let resp = ui
        .vertical(|ui| {
            draw_labeled_bar(ui, label, right_text, fraction, color, None);
        })
        .response
        .interact(egui::Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(hover_tip);
    resp.clicked()
}

fn section_heading(ui: &mut egui::Ui, title: &str) {
    ui.label(
        RichText::new(title)
            .font(FontId::monospace(11.0))
            .strong()
            .color(TEXT_BRIGHT),
    );
}

fn mono_bright(s: &str) -> RichText {
    RichText::new(s)
        .font(FontId::monospace(10.5))
        .color(TEXT_BRIGHT)
}

fn badge_pill(ui: &mut egui::Ui, text: &str, color: Color32) {
    Frame::new()
        .fill(Color32::from_rgba_unmultiplied(
            color.r(),
            color.g(),
            color.b(),
            26,
        ))
        .stroke(Stroke::new(1.0, color.gamma_multiply(0.75)))
        .corner_radius(CornerRadius::same(2))
        .inner_margin(Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.label(
                RichText::new(text)
                    .font(FontId::monospace(9.5))
                    .strong()
                    .color(color),
            );
        });
}

fn stat_chip(ui: &mut egui::Ui, label: &str, val: &str, color: Color32) {
    Frame::new()
        .fill(CARD_BG)
        .stroke(Stroke::new(1.0, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(2))
        .inner_margin(Margin::symmetric(8, 4))
        .show(ui, |ui| {
            ui.vertical(|ui| {
                ui.label(
                    RichText::new(label)
                        .font(FontId::monospace(8.5))
                        .color(TEXT_MUTED),
                );
                ui.label(
                    RichText::new(val)
                        .font(FontId::monospace(12.5))
                        .strong()
                        .color(color),
                );
            });
        });
}

fn legend_chip(ui: &mut egui::Ui, label: &str, color: Color32) {
    // Called inside a right-to-left header layout: emit label first, then the colored swatch
    // so visually left-to-right each legend entry renders cleanly as `[■] LABEL` with zero overlap.
    ui.label(
        RichText::new(label)
            .font(FontId::monospace(9.5))
            .color(TEXT_SECONDARY),
    );
    let (sq, _) = ui.allocate_exact_size(Vec2::new(8.0, 8.0), egui::Sense::hover());
    ui.painter().rect_filled(sq, CornerRadius::same(1), color);
}

fn legend_kv(ui: &mut egui::Ui, key: &str, val: &str, color: Color32) {
    ui.horizontal(|ui| {
        let (sq, _) = ui.allocate_exact_size(Vec2::new(7.0, 7.0), egui::Sense::hover());
        ui.painter().rect_filled(sq, CornerRadius::same(1), color);
        ui.label(
            RichText::new(format!("{key}: {val}"))
                .font(FontId::monospace(9.5))
                .color(TEXT_BRIGHT),
        );
    });
}

fn header_btn(ui: &mut egui::Ui, label: &str, text_col: Color32, border_col: Color32) -> bool {
    ui.add(
        egui::Button::new(
            RichText::new(label)
                .font(FontId::monospace(10.5))
                .strong()
                .color(text_col),
        )
        .fill(Color32::from_rgb(19, 27, 34))
        .stroke(Stroke::new(1.0, border_col)),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
    .clicked()
}

fn short_id(id: &str) -> &str {
    id.strip_prefix("card-").unwrap_or(id)
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let head: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{head}…")
    }
}

fn compact_count(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

fn format_usd_compact(cost: f64) -> String {
    if !cost.is_finite() || cost <= 0.0 {
        "$0.00".to_string()
    } else if cost < 0.01 {
        format!("${cost:.4}")
    } else if cost < 100.0 {
        format!("${cost:.2}")
    } else {
        format!("${cost:.0}")
    }
}

fn format_age(now_epoch: i64, ts: i64) -> String {
    let diff = now_epoch.saturating_sub(ts);
    if diff < 60 {
        format!("{diff}s ago")
    } else if diff < 3_600 {
        format!("{}m ago", diff / 60)
    } else if diff < 86_400 {
        format!("{}h ago", diff / 3_600)
    } else {
        format!("{}d ago", diff / 86_400)
    }
}
