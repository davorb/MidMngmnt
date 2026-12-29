use crate::camera::{CameraMode, OfficeCamera};
use crate::cfo_metrics::{CfoReport, format_duration_compact};
use crate::cfo_view::{CfoUiState, draw_fullscreen_cfo_workspace};
use crate::kanban_view::{KanbanUiState, MachineBoardTab, draw_fullscreen_kanban_workspace};
use crate::terminal_view::{
    FullscreenTerminalUiState, TerminalRenderSnapshot, draw_fullscreen_terminal_workspace,
};
use egui::{
    Align2, Color32, Context, CornerRadius, FontId, Frame, Margin, Pos2, RichText, Stroke, Vec2,
};
use glam::Vec3;
use mid_core::{
    AdapterStatus, AgentCounts, AgentSession, AgentState, HostInfo, OfficeLayout, PlayerState,
    WorkerBreakPhase, WorkerBreakSim,
};
use mid_kanban::{
    BoardSnapshot, CardEvent, CardPlanPatch, GuardrailPolicy, NewCardRequest, PlannerConfig,
    ReviewPreview, VerificationConfig,
};
use mid_voice::VoiceState;
use std::collections::HashMap;

/// UI commands emitted by clickable HUD buttons and forms back to the app controller.
#[derive(Debug, Clone)]
pub enum HudAction {
    SelectAgent(String),
    SelectHost {
        host_name: String,
        cubicle_slot: Option<usize>,
    },
    ClearSelection,
    InspectAgent(String),
    CloseInspect,
    HurryUp(String),
    SendRawTerminalBytes(Vec<u8>),
    ResizeTerminal { cols: usize, rows: usize },
    SetTerminalFocus(bool),
    ScrollTerminal(i32),
    ScrollTerminalToBottom,
    CopySelection,
    PasteClipboard { primary: bool },
    CopyTerminalId(String),
    ToggleSidebar,
    SetFontSize(f32),
    RefreshTerminal(String),
    ToggleVoicePtt,
    ToggleCamera,
    ToggleHum,
    ToggleTts,
    ToggleSwarm,
    ToggleAdapterMode,
    OpenSpawnModal { host: Option<String> },
    SpawnNewAgent {
        name: String,
        command: String,
        host: Option<String>,
    },
    SelectKanbanBoard(Option<String>),
    OpenKanbanBoard {
        host_name: Option<String>,
        open_create_modal: bool,
    },
    CloseKanbanBoard,
    KanbanSelectCard(String),
    KanbanCreateCard(NewCardRequest),
    KanbanPickRepoFolder {
        starting_dir: String,
    },
    KanbanDispatchNext,
    KanbanDispatchCard(String),
    KanbanSetAutoDispatch(bool),
    KanbanSetAutoApprove(bool),
    KanbanSetMaxWip(usize),
    KanbanSetGuardrails(GuardrailPolicy),
    KanbanReorderCard {
        card_id: String,
        target_index: usize,
    },
    KanbanDeleteCard(String),
    KanbanClaimCard(String),
    KanbanApproveCard {
        card_id: String,
        note: Option<String>,
    },
    KanbanResolveConflicts(String),
    KanbanCancelAutoMerge(String),
    KanbanRejectAndResume {
        card_id: String,
        note: String,
    },
    KanbanClearAttention(String),
    KanbanBlockCard {
        card_id: String,
        reason: String,
    },
    KanbanUnblockCard(String),
    KanbanAskStatus(String),
    KanbanCleanupWorktree(String),
    KanbanSweep,
    KanbanAttachTerminal(String),
    KanbanOpenReviewSurface(String),
    KanbanCloseReviewSurface,
    KanbanSelectReviewCommit {
        card_id: String,
        commit: Option<String>,
    },
    KanbanRefreshReviewPreview(String),
    KanbanRunVerification(String),
    KanbanSaveVerificationConfig(VerificationConfig),
    KanbanDispatchPreReview(String),
    KanbanEscalatePreReview(String),
    KanbanPlanBoard,
    KanbanDecomposeEpic(String),
    KanbanSetAutoPlan(bool),
    KanbanSavePlannerConfig(PlannerConfig),
    KanbanCancelPlanner,
    KanbanPatchCardPlan {
        card_id: String,
        patch: CardPlanPatch,
    },
    KanbanCompleteEpic(String),
    SelectCfoOffice,
    OpenCfoOffice,
    CloseCfoOffice,
    CfoRefreshMetrics,
}

/// Active speech bubble shown above a cubicle after a nudge or voice reply.
#[derive(Debug, Clone)]
pub struct SpeechBubble {
    pub text: String,
    pub ttl: f32,
}

/// Complete read/write HUD state passed to `draw_hud` each frame.
pub struct HudState<'a> {
    pub viewport_w: f32,
    pub viewport_h: f32,
    pub adapter_status: &'a AdapterStatus,
    pub hosts: &'a [HostInfo],
    pub sessions: &'a [AgentSession],
    pub worker_sim: &'a WorkerBreakSim,
    pub layout: &'a OfficeLayout,
    pub player: &'a PlayerState,
    pub camera: &'a OfficeCamera,
    pub selected_agent_id: Option<&'a str>,
    pub selected_host: Option<&'a str>,
    pub selected_cubicle_slot: Option<usize>,
    pub selected_kanban_host: Option<&'a str>,
    pub selected_cfo_office: bool,
    pub inspect_open: bool,
    pub kanban_open: bool,
    pub cfo_open: bool,
    pub cfo_report: Option<&'a CfoReport>,
    pub cfo_ui: &'a mut CfoUiState,
    pub kanban_snapshots: &'a HashMap<String, BoardSnapshot>,
    pub kanban_snapshot: Option<&'a BoardSnapshot>,
    pub kanban_selected_events: &'a [CardEvent],
    pub kanban_review_preview: Option<&'a ReviewPreview>,
    pub kanban_review_loading: bool,
    pub kanban_verify_running: bool,
    pub kanban_ui: &'a mut KanbanUiState,
    pub terminal_snapshot: Option<&'a TerminalRenderSnapshot>,
    pub terminal_focused: bool,
    pub term_ui: &'a mut FullscreenTerminalUiState,
    pub spawn_open: &'a mut bool,
    pub spawn_name: &'a mut String,
    pub spawn_cmd: &'a mut String,
    pub spawn_host: &'a mut String,
    pub voice_state: VoiceState,
    pub waveform_bars: &'a [f32; 32],
    pub stt_backend: &'a str,
    pub tts_backend: &'a str,
    pub hum_enabled: bool,
    pub tts_enabled: bool,
    pub swarm_enabled: bool,
    pub memo_toast: Option<&'a str>,
    pub speech_bubbles: &'a HashMap<String, SpeechBubble>,
    pub time_secs: f32,
}

// Retro corporate-terminal HUD color palette (Severance / 90s CRT-slate).
const BG_PANEL: Color32 = from_rgba_unmultiplied_const(15, 22, 28, 238);
const BG_PANEL_DEEP: Color32 = from_rgba_unmultiplied_const(11, 17, 22, 246);
const BORDER_SLATE: Color32 = Color32::from_rgb(92, 118, 128);
const TEXT_PRIMARY: Color32 = Color32::from_rgb(232, 240, 236);
const TEXT_MUTED: Color32 = Color32::from_rgb(156, 176, 178);
const COL_WORKING: Color32 = Color32::from_rgb(242, 194, 78);
const COL_BLOCKED: Color32 = Color32::from_rgb(238, 86, 76);
const COL_IDLE: Color32 = Color32::from_rgb(82, 224, 134);
const COL_COFFEE: Color32 = Color32::from_rgb(226, 178, 114);
const COL_PHOSPHOR: Color32 = Color32::from_rgb(126, 246, 168);
const COL_SWARM: Color32 = Color32::from_rgb(176, 132, 248);
const COL_SWARM_SOFT: Color32 = Color32::from_rgb(206, 178, 255);
const COL_CFO_GOLD: Color32 = Color32::from_rgb(242, 202, 92);

const fn from_rgba_unmultiplied_const(r: u8, g: u8, b: u8, a: u8) -> Color32 {
    let rf = (r as u16 * a as u16 / 255) as u8;
    let gf = (g as u16 * a as u16 / 255) as u8;
    let bf = (b as u16 * a as u16 / 255) as u8;
    Color32::from_rgba_premultiplied(rf, gf, bf, a)
}

fn accent_to_color32(accent: [f32; 4]) -> Color32 {
    Color32::from_rgb(
        (accent[0].clamp(0.0, 1.0) * 255.0) as u8,
        (accent[1].clamp(0.0, 1.0) * 255.0) as u8,
        (accent[2].clamp(0.0, 1.0) * 255.0) as u8,
    )
}

pub fn configure_retro_style(ctx: &Context) {
    let mut style = (*ctx.style_of(egui::Theme::Dark)).clone();
    style.visuals.dark_mode = true;
    style.visuals.panel_fill = BG_PANEL;
    style.visuals.window_fill = BG_PANEL_DEEP;
    style.visuals.window_stroke = Stroke::new(1.2, BORDER_SLATE);
    style.visuals.widgets.noninteractive.bg_fill = BG_PANEL;
    style.visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT_PRIMARY);
    style.visuals.widgets.inactive.bg_fill = Color32::from_rgb(24, 34, 41);
    style.visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, BORDER_SLATE);
    style.visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, TEXT_PRIMARY);
    style.visuals.widgets.hovered.bg_fill = Color32::from_rgb(36, 52, 60);
    style.visuals.widgets.hovered.bg_stroke = Stroke::new(1.2, COL_PHOSPHOR);
    style.visuals.widgets.active.bg_fill = Color32::from_rgb(44, 68, 72);
    style.visuals.extreme_bg_color = Color32::from_rgb(9, 14, 16);
    style.visuals.override_text_color = Some(TEXT_PRIMARY);
    ctx.set_style_of(egui::Theme::Dark, style);
    ctx.set_theme(egui::Theme::Dark);
}

pub fn draw_hud(ctx: &Context, state: &mut HudState<'_>) -> Vec<HudAction> {
    let mut actions = Vec::new();

    // When full-screen CFO Analytics Briefing is open, render cleanly without 3D HUD bleed.
    if state.cfo_open {
        draw_fullscreen_cfo_workspace(
            ctx,
            state.viewport_w,
            state.viewport_h,
            state.adapter_status,
            state.cfo_report,
            state.kanban_snapshot,
            state.hosts,
            state.sessions,
            state.worker_sim,
            state.cfo_ui,
            &mut actions,
        );
        return actions;
    }

    // When full-screen Kanban overlay is open, render the corporate-slate board workspace
    // cleanly without any 3D office HUD clutter bleeding through.
    if state.kanban_open {
        let active_host = state
            .selected_kanban_host
            .or_else(|| state.kanban_snapshot.map(|s| s.host_id.as_str()));
        let machine_tabs: Vec<MachineBoardTab> = state
            .layout
            .kanban_boards()
            .map(|(pod, _)| {
                let snap = state.kanban_snapshots.get(&pod.host_name);
                let total_cards = snap.map(|s| s.cards.len()).unwrap_or(0);
                let alerts = snap
                    .map(|s| s.summary.blocked + s.summary.needs_attention)
                    .unwrap_or(0);
                MachineBoardTab {
                    host_name: pod.host_name.clone(),
                    is_local: pod.is_local,
                    connected: pod.connected,
                    accent_color: accent_to_color32(pod.accent_color),
                    total_cards,
                    alerts,
                    is_active: active_host == Some(pod.host_name.as_str()),
                }
            })
            .collect();
        draw_fullscreen_kanban_workspace(
            ctx,
            state.viewport_w,
            state.viewport_h,
            state.kanban_snapshot,
            &machine_tabs,
            state.kanban_selected_events,
            state.kanban_review_preview,
            state.kanban_review_loading,
            state.kanban_verify_running,
            state.sessions,
            state.kanban_ui,
            &mut actions,
        );
        return actions;
    }

    // When Inspect is open, switch cleanly into the full-screen herdr-inspired terminal workspace
    // with zero 3D world HUD clutter bleeding through.
    if state.inspect_open {
        draw_fullscreen_terminal_workspace(ctx, state, &mut actions);

        if *state.spawn_open {
            draw_spawn_modal(ctx, state, &mut actions);
        }
        return actions;
    }

    let counts = AgentCounts::from_sessions(state.sessions);

    // 1. Floating World-Space Host Pod Banners (clickable to select a host/machine).
    draw_host_pod_banners(ctx, state, &mut actions);

    // 1b. Clickable World-Space Wall Kanban Board Nameplates (one exclusive board per machine).
    let kb_rects = draw_kanban_world_labels(ctx, state, &mut actions);

    // 1c. Clickable World-Space CFO Office Nameplate + Greeting Speech Bubble.
    let cfo_rect = draw_cfo_world_label(ctx, state, &mut actions);

    // 2. Diegetic World-Space Cubicle Agent Labels + Speech Bubbles (avoiding Kanban & CFO labels).
    let mut reserved_world_rects = Vec::with_capacity(kb_rects.len() + 1);
    reserved_world_rects.extend(kb_rects);
    if let Some(r) = cfo_rect {
        reserved_world_rects.push(r);
    }
    draw_world_labels(ctx, state, &reserved_world_rects, &mut actions);

    // 3. Top-Left Main Status Header (`MidMngmnt v1.0.0`, `herdr-core // ...`, hosts, live counts).
    draw_top_left_header(ctx, state, counts, &mut actions);

    // 4. Top-Right Manager Context Action Menu (when an agent or host is selected).
    draw_top_right_action_menu(ctx, state, &mut actions);

    // 5. Top-Center Deadpan Memo Toast.
    if let Some(memo) = state.memo_toast {
        draw_memo_toast(ctx, state.viewport_w, memo);
    }

    // 6. Bottom-Left Local Voice Interaction Indicator + Live Waveform.
    draw_bottom_left_voice_bar(ctx, state, &mut actions);

    // 7. Bottom-Right Dynamic Auto-Scaling Isometric Minimap + Quick Toggles.
    draw_bottom_right_minimap(ctx, state, &mut actions);

    // 8. Optional New Terminal Spawn Modal.
    if *state.spawn_open {
        draw_spawn_modal(ctx, state, &mut actions);
    }

    actions
}

fn memo_toast_max_width(viewport_w: f32) -> f32 {
    let available = (viewport_w - 32.0).max(240.0);
    (viewport_w * 0.46).clamp(320.0, 960.0).min(available)
}

fn draw_memo_toast(ctx: &Context, viewport_w: f32, memo: &str) {
    let max_box_w = memo_toast_max_width(viewport_w);
    let frame = Frame::new()
        .fill(BG_PANEL_DEEP)
        .stroke(Stroke::new(1.2, COL_WORKING))
        .corner_radius(CornerRadius::same(2))
        .inner_margin(Margin::symmetric(14, 7));
    let frame_margin_x = frame.total_margin().sum().x;
    let max_text_w = (max_box_w - frame_margin_x).max(160.0);
    let font_id = FontId::monospace(12.5);
    let text_color = Color32::from_rgb(240, 224, 174);

    // Measure the exact text width up to `max_text_w` so the toast hugs short messages,
    // expands cleanly for longer memos without egui's persisted Area size ever trapping it
    // narrow, and stays pixel-centered across resizes.
    let measured_w = ctx.fonts_mut(|fonts| {
        fonts
            .layout(memo.to_owned(), font_id.clone(), text_color, max_text_w)
            .size()
            .x
    });
    let text_w = (measured_w.ceil() + 2.0).min(max_text_w);
    let box_w = (text_w + frame_margin_x).min(max_box_w);

    egui::Area::new(egui::Id::unique("memo_toast"))
        .fade_in(false)
        .interactable(false)
        .constrain(false)
        .fixed_pos(Pos2::new((viewport_w - box_w) * 0.5, 14.0))
        .default_width(box_w)
        .show(ctx, |ui| {
            ui.set_width(box_w);
            frame.show(ui, |ui| {
                ui.set_width(text_w);
                ui.vertical_centered(|ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new(memo)
                                .font(font_id)
                                .color(text_color),
                        )
                        .wrap(),
                    );
                });
            });
        });
}

fn draw_host_pod_banners(ctx: &Context, state: &HudState<'_>, actions: &mut Vec<HudAction>) {
    // Collect projected agent nameplate positions so pod banners never collide with them.
    let agent_anchors: Vec<Pos2> = state
        .sessions
        .iter()
        .filter_map(|a| {
            let anchor = state.worker_sim.worker_label_anchor(a, state.layout);
            state
                .camera
                .world_to_screen(anchor, state.viewport_w, state.viewport_h)
                .map(|p| Pos2::new(p.x, p.y - 24.0))
        })
        .collect();

    let inspect_left = if state.inspect_open {
        let pw = (state.viewport_w - 40.0).clamp(480.0, 620.0);
        state.viewport_w - pw - 36.0
    } else {
        state.viewport_w + 100.0
    };

    for (idx, pod) in state.layout.host_pods.iter().enumerate() {
        // Anchor each host office banner directly above its dedicated connecting corridor
        // wall/doorway so every machine's hallway is unmistakably labeled without colliding
        // with neighboring offices' agent nameplates.
        let world_anchor = Vec3::new(
            pod.corridor.bounds.center().x,
            1.78,
            pod.corridor.bounds.min_z,
        );
        let Some(screen_pos) =
            state
                .camera
                .world_to_screen(world_anchor, state.viewport_w, state.viewport_h)
        else {
            continue;
        };

        if screen_pos.x < 40.0
            || screen_pos.x > state.viewport_w - 40.0
            || screen_pos.y < 18.0
            || screen_pos.y > state.viewport_h - 48.0
        {
            continue;
        }
        if state.inspect_open && screen_pos.x + 95.0 > inspect_left {
            continue;
        }

        let is_swarm_pod = mid_core::is_swarm_host_name(&pod.host_name);
        let accent = if is_swarm_pod {
            COL_SWARM
        } else {
            accent_to_color32(pod.accent_color)
        };
        let label = if is_swarm_pod {
            let short_name = pod
                .host_name
                .strip_prefix("swarm:")
                .unwrap_or(&pod.host_name)
                .to_ascii_uppercase();
            format!("AG SWARM: {short_name}")
        } else if pod.is_local {
            format!("HOST: {} [LOCAL]", pod.host_name.to_ascii_uppercase())
        } else if !pod.connected {
            format!("HOST: {} [OFFLINE]", pod.host_name.to_ascii_uppercase())
        } else {
            format!("HOST: {}", pod.host_name.to_ascii_uppercase())
        };
        let approx_half_w = (label.len() as f32 * 3.4 + 14.0).min(130.0);

        // Nudge slightly up/down if close to any projected agent nameplate.
        let mut y = screen_pos.y - 12.0;
        for ap in &agent_anchors {
            if (ap.x - screen_pos.x).abs() < 110.0 && (ap.y - y).abs() < 32.0 {
                y = ap.y - 34.0;
            }
        }

        let is_selected_host = state.selected_host == Some(pod.host_name.as_str());
        let border_w = if is_selected_host { 2.2 } else { 1.4 };
        let fill_col = if is_selected_host {
            from_rgba_unmultiplied_const(22, 34, 42, 246)
        } else {
            from_rgba_unmultiplied_const(11, 17, 22, 236)
        };

        egui::Area::new(egui::Id::unique(("host_pod_banner", idx, &pod.host_name)))
            .fade_in(false)
            .fixed_pos(Pos2::new(
                (screen_pos.x - approx_half_w).clamp(16.0, state.viewport_w - 220.0),
                y.clamp(16.0, state.viewport_h - 64.0),
            ))
            .order(egui::Order::Background)
            .show(ctx, |ui| {
                let resp = Frame::new()
                    .fill(fill_col)
                    .stroke(Stroke::new(border_w, accent))
                    .corner_radius(CornerRadius::same(2))
                    .inner_margin(Margin::symmetric(8, 3))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let (dot_rect, _) =
                                ui.allocate_exact_size(Vec2::new(7.0, 7.0), egui::Sense::hover());
                            ui.painter().rect_filled(
                                dot_rect,
                                CornerRadius::same(1),
                                if pod.connected {
                                    accent
                                } else {
                                    COL_BLOCKED
                                },
                            );
                            ui.label(
                                RichText::new(&label)
                                    .font(FontId::monospace(10.5))
                                    .strong()
                                    .color(if is_selected_host {
                                        TEXT_PRIMARY
                                    } else if pod.connected {
                                        accent
                                    } else {
                                        TEXT_MUTED
                                    }),
                            );
                        });
                    })
                    .response
                    .interact(egui::Sense::click())
                    .on_hover_cursor(egui::CursorIcon::PointingHand);

                if resp.clicked() {
                    actions.push(HudAction::SelectHost {
                        host_name: pod.host_name.clone(),
                        cubicle_slot: None,
                    });
                }
            });
    }
}

fn draw_kanban_world_labels(
    ctx: &Context,
    state: &HudState<'_>,
    actions: &mut Vec<HudAction>,
) -> Vec<egui::Rect> {
    let hud_exclusions = build_hud_exclusion_rects(
        state.viewport_w,
        state.viewport_h,
        state.selected_agent_id.is_some()
            || state.selected_host.is_some()
            || state.selected_kanban_host.is_some()
            || state.selected_cfo_office,
        state.memo_toast.is_some(),
    );
    let mut placed_rects = Vec::new();

    for (idx, (pod, kb)) in state.layout.kanban_boards().enumerate() {
        let Some(screen_pos) =
            state
                .camera
                .world_to_screen(kb.label_anchor, state.viewport_w, state.viewport_h)
        else {
            continue;
        };
        if screen_pos.x < 40.0
            || screen_pos.x > state.viewport_w - 40.0
            || screen_pos.y < 24.0
            || screen_pos.y > state.viewport_h - 60.0
        {
            continue;
        }

        let is_selected = state.selected_kanban_host == Some(pod.host_name.as_str());
        let snap = state.kanban_snapshots.get(&pod.host_name);
        let summary = snap.map(|s| &s.summary);
        let todo = summary.map(|s| s.todo).unwrap_or(0);
        let prog = summary.map(|s| s.in_progress).unwrap_or(0);
        let rev = summary.map(|s| s.in_review).unwrap_or(0);
        let done = summary.map(|s| s.done).unwrap_or(0);
        let blocked = summary.map(|s| s.blocked).unwrap_or(0);
        let attn = summary.map(|s| s.needs_attention).unwrap_or(0);
        let auto_dispatch = snap.is_some_and(|s| s.auto_dispatch);
        let auto_approve = snap.is_some_and(|s| s.auto_approve);
        let alert = attn > 0 || blocked > 0;
        let host_accent = accent_to_color32(pod.accent_color);

        let border_col = if alert {
            COL_BLOCKED
        } else if is_selected {
            COL_PHOSPHOR
        } else {
            host_accent
        };
        let stroke_w = if is_selected || alert { 2.0 } else { 1.4 };

        let title = format!("{} BOARD", pod.host_name.to_ascii_uppercase());
        let box_w = ((title.len() as f32) * 7.2 + 24.0).clamp(144.0, 224.0);
        let (label_pos, kb_label_rect) = place_world_rect(
            Pos2::new(screen_pos.x, screen_pos.y - 4.0),
            Vec2::new(box_w, 42.0),
            state.viewport_w,
            state.viewport_h,
            &hud_exclusions,
            &placed_rects,
            &[],
            &LABEL_CANDIDATE_OFFSETS,
        );
        placed_rects.push(kb_label_rect);

        egui::Area::new(egui::Id::unique(("kanban_wall_world_label", idx, &pod.host_name)))
            .fade_in(false)
            .pivot(Align2::CENTER_BOTTOM)
            .fixed_pos(label_pos)
            .order(egui::Order::Background)
            .show(ctx, |ui| {
                let resp = Frame::new()
                    .fill(if is_selected {
                        Color32::from_rgba_premultiplied(20, 34, 42, 244)
                    } else {
                        Color32::from_rgba_premultiplied(13, 21, 28, 228)
                    })
                    .stroke(Stroke::new(stroke_w, border_col))
                    .corner_radius(CornerRadius::same(2))
                    .inner_margin(Margin::symmetric(8, 4))
                    .show(ui, |ui| {
                        ui.vertical_centered(|ui| {
                            ui.label(
                                RichText::new(&title)
                                    .font(FontId::monospace(10.0))
                                    .strong()
                                    .color(if is_selected { TEXT_PRIMARY } else { host_accent }),
                            );
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!("T:{todo}"))
                                        .font(FontId::monospace(9.5))
                                        .color(Color32::from_rgb(96, 165, 250)),
                                );
                                ui.label(
                                    RichText::new(format!("P:{prog}"))
                                        .font(FontId::monospace(9.5))
                                        .color(COL_WORKING),
                                );
                                ui.label(
                                    RichText::new(format!("R:{rev}"))
                                        .font(FontId::monospace(9.5))
                                        .color(COL_SWARM),
                                );
                                ui.label(
                                    RichText::new(format!("D:{done}"))
                                        .font(FontId::monospace(9.5))
                                        .color(COL_IDLE),
                                );
                                if blocked > 0 {
                                    ui.label(
                                        RichText::new(format!("BLK:{blocked}"))
                                            .font(FontId::monospace(9.5))
                                            .strong()
                                            .color(COL_BLOCKED),
                                    );
                                }
                                if attn > 0 {
                                    ui.label(
                                        RichText::new(format!("!{attn}"))
                                            .font(FontId::monospace(9.5))
                                            .strong()
                                            .color(COL_BLOCKED),
                                    );
                                }
                                if auto_dispatch {
                                    ui.label(
                                        RichText::new("AUTO")
                                            .font(FontId::monospace(9.5))
                                            .strong()
                                            .color(COL_PHOSPHOR),
                                    );
                                }
                                if auto_approve {
                                    ui.label(
                                        RichText::new("AUTO-MERGE")
                                            .font(FontId::monospace(9.5))
                                            .strong()
                                            .color(COL_WORKING),
                                    );
                                }
                            });
                        });
                    })
                    .response
                    .interact(egui::Sense::click())
                    .on_hover_cursor(egui::CursorIcon::PointingHand);

                if resp.double_clicked() {
                    actions.push(HudAction::OpenKanbanBoard {
                        host_name: Some(pod.host_name.clone()),
                        open_create_modal: false,
                    });
                } else if resp.clicked() {
                    actions.push(HudAction::SelectKanbanBoard(Some(pod.host_name.clone())));
                }
            });
    }
    placed_rects
}

const CFO_BUBBLE_CANDIDATE_OFFSETS: [(f32, f32); 12] = [
    (168.0, 14.0),
    (168.0, -28.0),
    (0.0, -52.0),
    (210.0, 38.0),
    (-168.0, 14.0),
    (0.0, 86.0),
    (168.0, 64.0),
    (240.0, 10.0),
    (-168.0, 64.0),
    (0.0, 132.0),
    (168.0, 114.0),
    (240.0, 74.0),
];

fn draw_cfo_world_label(
    ctx: &Context,
    state: &HudState<'_>,
    actions: &mut Vec<HudAction>,
) -> Option<egui::Rect> {
    let cfo = state.layout.cfo_office;
    let screen_pos =
        state
            .camera
            .world_to_screen(cfo.label_anchor, state.viewport_w, state.viewport_h)?;
    if screen_pos.x < 40.0
        || screen_pos.x > state.viewport_w - 40.0
        || screen_pos.y < 24.0
        || screen_pos.y > state.viewport_h - 60.0
    {
        return None;
    }

    let t7 = state.cfo_report.map(|r| r.tickets.completed_7d).unwrap_or(0);
    let c7 = state.cfo_report.map(|r| r.git.commits_7d).unwrap_or(0);
    let border_col = if state.selected_cfo_office {
        COL_PHOSPHOR
    } else {
        COL_CFO_GOLD
    };
    let stroke_w = if state.selected_cfo_office { 2.2 } else { 1.4 };

    let hud_exclusions = build_hud_exclusion_rects(
        state.viewport_w,
        state.viewport_h,
        state.selected_agent_id.is_some()
            || state.selected_host.is_some()
            || state.selected_kanban_host.is_some()
            || state.selected_cfo_office,
        state.memo_toast.is_some(),
    );
    let (label_pos, label_rect) = place_world_rect(
        Pos2::new(screen_pos.x, screen_pos.y - 4.0),
        Vec2::new(172.0, 42.0),
        state.viewport_w,
        state.viewport_h,
        &hud_exclusions,
        &[],
        &[],
        &LABEL_CANDIDATE_OFFSETS,
    );

    egui::Area::new(egui::Id::unique("cfo_office_world_label"))
        .fade_in(false)
        .pivot(Align2::CENTER_BOTTOM)
        .fixed_pos(label_pos)
        .order(egui::Order::Background)
        .show(ctx, |ui| {
            let resp = Frame::new()
                .fill(if state.selected_cfo_office {
                    Color32::from_rgba_premultiplied(20, 34, 34, 246)
                } else {
                    Color32::from_rgba_premultiplied(15, 22, 24, 232)
                })
                .stroke(Stroke::new(stroke_w, border_col))
                .corner_radius(CornerRadius::same(2))
                .inner_margin(Margin::symmetric(8, 4))
                .show(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new("CFO // ANALYTICS [O]")
                                .font(FontId::monospace(10.5))
                                .strong()
                                .color(COL_CFO_GOLD),
                        );
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!("7D: {t7} TKT"))
                                    .font(FontId::monospace(9.5))
                                    .color(TEXT_PRIMARY),
                            );
                            ui.label(
                                RichText::new("|")
                                    .font(FontId::monospace(9.5))
                                    .color(BORDER_SLATE),
                            );
                            ui.label(
                                RichText::new(format!("{c7} CMT"))
                                    .font(FontId::monospace(9.5))
                                    .color(COL_IDLE),
                            );
                        });
                    });
                })
                .response
                .interact(egui::Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand);

            if resp.double_clicked() {
                actions.push(HudAction::OpenCfoOffice);
            } else if resp.clicked() {
                actions.push(HudAction::SelectCfoOffice);
            }
        });

    if let Some(bubble) = state.speech_bubbles.get("cfo") {
        let est_lines = ((bubble.text.len() + 2) as f32 / 29.0)
            .ceil()
            .clamp(1.0, 4.0);
        let bubble_size = Vec2::new(244.0, 18.0 + est_lines * 15.0);
        // Prefer placing the CFO greeting bubble east of the label over the corridor/north alcove
        // so the CFO NPC, mahogany desk, banker's lamp, and wall chart stay unobstructed!
        let natural_anchor = Pos2::new(label_pos.x, label_rect.bottom());
        let (bubble_pos, _) = place_world_rect(
            natural_anchor,
            bubble_size,
            state.viewport_w,
            state.viewport_h,
            &hud_exclusions,
            &[],
            &[label_rect],
            &CFO_BUBBLE_CANDIDATE_OFFSETS,
        );
        egui::Area::new(egui::Id::unique("cfo_speech_bubble"))
            .fade_in(false)
            .pivot(Align2::CENTER_BOTTOM)
            .fixed_pos(bubble_pos)
            .order(egui::Order::Middle)
            .show(ctx, |ui| {
                Frame::new()
                    .fill(Color32::from_rgba_premultiplied(238, 232, 212, 246))
                    .stroke(Stroke::new(1.5, Color32::from_rgb(122, 98, 44)))
                    .corner_radius(CornerRadius::same(3))
                    .inner_margin(Margin::symmetric(8, 5))
                    .show(ui, |ui| {
                        ui.set_max_width(225.0);
                        ui.label(
                            RichText::new(format!("\"{}\"", bubble.text))
                                .font(FontId::monospace(10.5))
                                .color(Color32::from_rgb(26, 30, 28)),
                        );
                    });
            });
    }
    Some(label_rect)
}

fn draw_top_left_header(
    ctx: &Context,
    state: &HudState<'_>,
    counts: AgentCounts,
    actions: &mut Vec<HudAction>,
) {
    let physical_hosts: Vec<String> = state
        .hosts
        .iter()
        .filter(|h| !mid_core::is_swarm_host_name(&h.name))
        .map(|h| {
            if h.is_local {
                format!("{} (local)", h.name)
            } else if !h.connected {
                format!("{} (offline)", h.name)
            } else {
                h.name.clone()
            }
        })
        .collect();
    let hosts_summary = if physical_hosts.is_empty() {
        "local".to_string()
    } else {
        physical_hosts.join(", ")
    };
    let swarm_count = state.sessions.iter().filter(|s| s.is_swarm()).count();

    egui::Area::new(egui::Id::unique("top_left_hud"))
        .fade_in(false)
        .anchor(Align2::LEFT_TOP, Vec2::new(16.0, 14.0))
        .show(ctx, |ui| {
            Frame::new()
                .fill(BG_PANEL)
                .stroke(Stroke::new(1.5, BORDER_SLATE))
                .corner_radius(CornerRadius::same(2))
                .inner_margin(Margin::symmetric(14, 10))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("MidMngmnt")
                                .font(FontId::monospace(21.0))
                                .strong()
                                .color(TEXT_PRIMARY),
                        );
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new("v1.0.0")
                                .font(FontId::monospace(12.0))
                                .color(TEXT_MUTED),
                        );
                        ui.add_space(12.0);
                        let mode_lbl = if state.adapter_status.is_live() {
                            "[M] LIVE"
                        } else {
                            "[M] MOCK"
                        };
                        let mode_col = if state.adapter_status.is_live() {
                            COL_IDLE
                        } else {
                            COL_WORKING
                        };
                        if ui
                            .button(
                                RichText::new(mode_lbl)
                                    .font(FontId::monospace(10.5))
                                    .color(mode_col),
                            )
                            .clicked()
                        {
                            actions.push(HudAction::ToggleAdapterMode);
                        }
                    });

                    ui.label(
                        RichText::new(state.adapter_status.hud_subtitle())
                            .font(FontId::monospace(12.0))
                            .color(Color32::from_rgb(174, 194, 198)),
                    );

                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!("HOSTS: {hosts_summary}"))
                                .font(FontId::monospace(11.0))
                                .color(Color32::from_rgb(142, 204, 184)),
                        );
                        if swarm_count > 0 {
                            ui.label(
                                RichText::new(" | ")
                                    .font(FontId::monospace(11.0))
                                    .color(BORDER_SLATE),
                            );
                            ui.label(
                                RichText::new(format!("SWARM: {swarm_count}"))
                                    .font(FontId::monospace(11.0))
                                    .strong()
                                    .color(COL_SWARM),
                            );
                        }
                    });

                    ui.add_space(4.0);
                    ui.separator();
                    ui.add_space(2.0);

                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!("WORKING: {}", counts.working))
                                .font(FontId::monospace(13.0))
                                .strong()
                                .color(COL_WORKING),
                        );
                        ui.label(
                            RichText::new(" | ")
                                .font(FontId::monospace(13.0))
                                .color(BORDER_SLATE),
                        );
                        ui.label(
                            RichText::new(format!("BLOCKED: {}", counts.blocked))
                                .font(FontId::monospace(13.0))
                                .strong()
                                .color(COL_BLOCKED),
                        );
                        ui.label(
                            RichText::new(" | ")
                                .font(FontId::monospace(13.0))
                                .color(BORDER_SLATE),
                        );
                        ui.label(
                            RichText::new(format!("IDLE: {}", counts.idle))
                                .font(FontId::monospace(13.0))
                                .strong()
                                .color(COL_IDLE),
                        );
                        let on_break = state.worker_sim.active_break_room_count();
                        if on_break > 0 {
                            ui.label(
                                RichText::new(" | ")
                                    .font(FontId::monospace(13.0))
                                    .color(BORDER_SLATE),
                            );
                            ui.label(
                                RichText::new(format!("BREAK: {on_break}"))
                                    .font(FontId::monospace(13.0))
                                    .strong()
                                    .color(COL_COFFEE),
                            );
                        }
                    });
                });
        });
}

fn draw_world_labels(
    ctx: &Context,
    state: &HudState<'_>,
    reserved_world_rects: &[egui::Rect],
    actions: &mut Vec<HudAction>,
) {
    let inspect_left = if state.inspect_open {
        let pw = (state.viewport_w - 40.0).clamp(480.0, 620.0);
        state.viewport_w - pw - 42.0
    } else {
        state.viewport_w + 100.0
    };

    // Reserved HUD rects that world-space nameplates & speech bubbles must avoid.
    let mut hud_exclusions = build_hud_exclusion_rects(
        state.viewport_w,
        state.viewport_h,
        state.selected_agent_id.is_some()
            || state.selected_host.is_some()
            || state.selected_kanban_host.is_some()
            || state.selected_cfo_office,
        state.memo_toast.is_some(),
    );
    if state.inspect_open {
        hud_exclusions.push(egui::Rect::from_min_max(
            Pos2::new(inspect_left, 0.0),
            Pos2::new(state.viewport_w, state.viewport_h),
        ));
    }

    struct VisibleAgent<'a> {
        agent: &'a AgentSession,
        screen_pos: glam::Vec2,
        label_pos: Pos2,
        label_rect: egui::Rect,
    }

    let mut placed_label_rects: Vec<egui::Rect> =
        Vec::with_capacity(state.sessions.len() + reserved_world_rects.len());
    placed_label_rects.extend_from_slice(reserved_world_rects);
    let mut visible_agents: Vec<VisibleAgent<'_>> = Vec::with_capacity(state.sessions.len());

    // Pass 1: Place every visible agent nameplate cleanly without overlapping earlier labels or HUD.
    for agent in state.sessions {
        let anchor = state.worker_sim.worker_label_anchor(agent, state.layout);
        let Some(screen_pos) =
            state
                .camera
                .world_to_screen(anchor, state.viewport_w, state.viewport_h)
        else {
            continue;
        };

        // Keep labels neatly inside viewport margins and never bleeding behind the inspect panel.
        if screen_pos.x < 40.0
            || screen_pos.x > state.viewport_w - 40.0
            || screen_pos.y < 30.0
            || screen_pos.y > state.viewport_h - 60.0
            || (state.inspect_open && screen_pos.x + 80.0 > inspect_left)
        {
            continue;
        }

        let (label_pos, label_rect) = place_world_rect(
            Pos2::new(screen_pos.x, screen_pos.y - 6.0),
            Vec2::new(178.0, 44.0),
            state.viewport_w,
            state.viewport_h,
            &hud_exclusions,
            &placed_label_rects,
            &[],
            &LABEL_CANDIDATE_OFFSETS,
        );
        placed_label_rects.push(label_rect);
        visible_agents.push(VisibleAgent {
            agent,
            screen_pos,
            label_pos,
            label_rect,
        });
    }

    // Render all placed nameplates.
    for vis in &visible_agents {
        let agent = vis.agent;
        let motion = state.worker_sim.get(&agent.id);
        let is_selected = state.selected_agent_id == Some(agent.id.as_str());
        let state_col = match agent.state {
            AgentState::Working => COL_WORKING,
            AgentState::Blocked => COL_BLOCKED,
            AgentState::Idle => COL_IDLE,
        };
        let (border_col, badge_col, badge_text) = if let Some(m) = motion
            && let Some(break_badge) = m.phase.badge_text()
        {
            if m.hurrying_back {
                (state_col, state_col, break_badge)
            } else {
                (COL_COFFEE, COL_COFFEE, break_badge)
            }
        } else {
            (state_col, state_col, agent.state.badge_text())
        };
        let has_desk_coffee = motion.is_some_and(|m| m.phase.is_seated() && m.has_desk_coffee);
        let is_swarm = agent.is_swarm();
        let host_col = if is_swarm {
            COL_SWARM
        } else {
            state
                .layout
                .pod_for_host(&agent.host)
                .map(|p| accent_to_color32(p.accent_color))
                .unwrap_or(TEXT_MUTED)
        };
        let host_tag = if is_swarm {
            "[AG-SWARM]".to_string()
        } else {
            format!("[{}]", agent.host)
        };
        let stroke_w = if is_selected { 2.2 } else { 1.4 };

        egui::Area::new(egui::Id::unique(("agent_label", &agent.id)))
            .fade_in(false)
            .pivot(Align2::CENTER_BOTTOM)
            .fixed_pos(vis.label_pos)
            .order(egui::Order::Background)
            .show(ctx, |ui| {
                let frame = Frame::new()
                    .fill(if is_selected {
                        Color32::from_rgba_premultiplied(20, 30, 36, 242)
                    } else {
                        Color32::from_rgba_premultiplied(15, 22, 26, 218)
                    })
                    .stroke(Stroke::new(stroke_w, border_col))
                    .corner_radius(CornerRadius::same(2))
                    .inner_margin(Margin::symmetric(8, 4));

                let resp = frame
                    .show(ui, |ui| {
                        ui.vertical_centered(|ui| {
                            ui.label(
                                RichText::new(&agent.display_name)
                                    .font(FontId::monospace(11.0))
                                    .strong()
                                    .color(TEXT_PRIMARY),
                            );
                            ui.horizontal(|ui| {
                                let mut tag_rt =
                                    RichText::new(&host_tag).font(FontId::monospace(9.5)).color(host_col);
                                if is_swarm {
                                    tag_rt = tag_rt.strong();
                                }
                                ui.label(tag_rt);
                                ui.label(
                                    RichText::new(badge_text)
                                        .font(FontId::monospace(10.5))
                                        .strong()
                                        .color(badge_col),
                                );
                                if has_desk_coffee {
                                    ui.label(
                                        RichText::new("[CUP]")
                                            .font(FontId::monospace(9.0))
                                            .color(COL_COFFEE),
                                    );
                                }
                            });
                        });
                    })
                    .response
                    .interact(egui::Sense::click());

                if resp.double_clicked() {
                    actions.push(HudAction::InspectAgent(agent.id.clone()));
                } else if resp.clicked() {
                    actions.push(HudAction::SelectAgent(agent.id.clone()));
                }
            });
    }

    // Pass 2: Place & render deadpan speech bubbles clear of HUD, all nameplates, and each other.
    let mut placed_bubble_rects: Vec<egui::Rect> = Vec::new();
    for vis in &visible_agents {
        let Some(bubble) = state.speech_bubbles.get(&vis.agent.id) else {
            continue;
        };
        let est_lines = ((bubble.text.len() + 2) as f32 / 29.0)
            .ceil()
            .clamp(1.0, 4.0);
        let bubble_size = Vec2::new(244.0, 18.0 + est_lines * 15.0);
        let natural_anchor = Pos2::new(
            vis.label_pos.x,
            vis.label_rect.top() - 6.0,
        );
        let _ = vis.screen_pos;
        let (bubble_pos, bubble_rect) = place_world_rect(
            natural_anchor,
            bubble_size,
            state.viewport_w,
            state.viewport_h,
            &hud_exclusions,
            &placed_bubble_rects,
            &placed_label_rects,
            &BUBBLE_CANDIDATE_OFFSETS,
        );
        placed_bubble_rects.push(bubble_rect);

        egui::Area::new(egui::Id::unique(("speech_bubble", &vis.agent.id)))
            .fade_in(false)
            .pivot(Align2::CENTER_BOTTOM)
            .fixed_pos(bubble_pos)
            .order(egui::Order::Middle)
            .show(ctx, |ui| {
                Frame::new()
                    .fill(Color32::from_rgba_premultiplied(232, 230, 218, 245))
                    .stroke(Stroke::new(1.5, Color32::from_rgb(52, 58, 56)))
                    .corner_radius(CornerRadius::same(3))
                    .inner_margin(Margin::symmetric(8, 5))
                    .show(ui, |ui| {
                        ui.set_max_width(225.0);
                        ui.label(
                            RichText::new(format!("\"{}\"", bubble.text))
                                .font(FontId::monospace(10.5))
                                .color(Color32::from_rgb(26, 30, 28)),
                        );
                    });
            });
    }
}

const LABEL_CANDIDATE_OFFSETS: [(f32, f32); 23] = [
    (0.0, 0.0),
    (0.0, -48.0),
    (0.0, 48.0),
    (0.0, -96.0),
    (0.0, 96.0),
    (96.0, 0.0),
    (-96.0, 0.0),
    (96.0, 48.0),
    (-96.0, 48.0),
    (96.0, -48.0),
    (-96.0, -48.0),
    (0.0, 144.0),
    (0.0, -144.0),
    (186.0, 0.0),
    (186.0, 48.0),
    (186.0, -48.0),
    (-186.0, 48.0),
    (96.0, 96.0),
    (-96.0, 96.0),
    (186.0, 96.0),
    (0.0, 192.0),
    (186.0, 144.0),
    (276.0, 48.0),
];

const BUBBLE_CANDIDATE_OFFSETS: [(f32, f32); 22] = [
    (0.0, 0.0),
    (0.0, -68.0),
    (138.0, 0.0),
    (-138.0, 0.0),
    (0.0, 118.0),
    (138.0, 56.0),
    (-138.0, 56.0),
    (138.0, -62.0),
    (-138.0, -62.0),
    (246.0, 12.0),
    (246.0, 74.0),
    (-246.0, 12.0),
    (0.0, 184.0),
    (138.0, 118.0),
    (-138.0, 118.0),
    (246.0, -56.0),
    (246.0, 136.0),
    (0.0, -134.0),
    (340.0, 24.0),
    (340.0, 92.0),
    (138.0, 184.0),
    (246.0, 198.0),
];

fn build_hud_exclusion_rects(
    viewport_w: f32,
    viewport_h: f32,
    has_selection_menu: bool,
    has_memo_toast: bool,
) -> Vec<egui::Rect> {
    let mut rects = Vec::with_capacity(5);
    // Top-left status header (`MidMngmnt v1.0.0 ... WORKING | BLOCKED | IDLE | BREAK`).
    rects.push(egui::Rect::from_min_max(
        Pos2::new(0.0, 0.0),
        Pos2::new(476.0, 166.0),
    ));
    // Bottom-left voice bar.
    rects.push(egui::Rect::from_min_max(
        Pos2::new(0.0, (viewport_h - 114.0).max(0.0)),
        Pos2::new(384.0, viewport_h),
    ));
    // Bottom-right vertical quick controls stack right above the minimap (flush right).
    rects.push(egui::Rect::from_min_max(
        Pos2::new((viewport_w - 152.0).max(0.0), (viewport_h - 348.0).max(0.0)),
        Pos2::new(viewport_w, (viewport_h - 166.0).max(0.0)),
    ));
    // Bottom-right isometric minimap card.
    rects.push(egui::Rect::from_min_max(
        Pos2::new((viewport_w - 256.0).max(0.0), (viewport_h - 166.0).max(0.0)),
        Pos2::new(viewport_w, viewport_h),
    ));
    if has_selection_menu {
        rects.push(egui::Rect::from_min_max(
            Pos2::new((viewport_w - 296.0).max(0.0), 0.0),
            Pos2::new(viewport_w, 224.0),
        ));
    }
    if has_memo_toast {
        let half_w = memo_toast_max_width(viewport_w) * 0.5 + 8.0;
        rects.push(egui::Rect::from_min_max(
            Pos2::new((viewport_w * 0.5 - half_w).max(0.0), 0.0),
            Pos2::new((viewport_w * 0.5 + half_w).min(viewport_w), 64.0),
        ));
    }
    rects
}

fn rect_overlap_area(a: egui::Rect, b: egui::Rect) -> f32 {
    let inter = a.intersect(b);
    if inter.is_positive() {
        inter.width() * inter.height()
    } else {
        0.0
    }
}

/// Place a bottom-centered world-space UI box (`size`) near `anchor` while avoiding
/// `hard_exclusions` (HUD panels), `peer_rects` (same-layer labels/bubbles), and
/// `soft_rects` (e.g. nameplates when placing speech bubbles).
#[allow(clippy::too_many_arguments)]
fn place_world_rect(
    anchor: Pos2,
    size: Vec2,
    viewport_w: f32,
    viewport_h: f32,
    hard_exclusions: &[egui::Rect],
    peer_rects: &[egui::Rect],
    soft_rects: &[egui::Rect],
    offsets: &[(f32, f32)],
) -> (Pos2, egui::Rect) {
    let half_w = size.x * 0.5;
    let margin = 8.0;
    let min_x = (half_w + margin).min(viewport_w * 0.5);
    let max_x = (viewport_w - half_w - margin).max(min_x);
    let min_bottom_y = (size.y + margin).min(viewport_h);
    let max_bottom_y = (viewport_h - margin).max(min_bottom_y);

    let mut best: Option<(f32, Pos2, egui::Rect)> = None;

    for &(dx, dy) in offsets {
        let cx = (anchor.x + dx).clamp(min_x, max_x);
        let bottom_y = (anchor.y + dy).clamp(min_bottom_y, max_bottom_y);
        let rect = egui::Rect::from_min_max(
            Pos2::new(cx - half_w, bottom_y - size.y),
            Pos2::new(cx + half_w, bottom_y),
        );
        let padded = rect.expand(3.0);

        let mut penalty = 0.0f32;
        for &hud in hard_exclusions {
            penalty += rect_overlap_area(padded, hud) * 16.0;
        }
        for &peer in peer_rects {
            penalty += rect_overlap_area(padded, peer) * 12.0;
        }
        for &soft in soft_rects {
            penalty += rect_overlap_area(padded, soft) * 6.0;
        }

        // Small distance tie-breaker favors staying close to the natural anchor.
        let dist_sq = (cx - anchor.x).powi(2) + (bottom_y - anchor.y).powi(2);
        let score = penalty + dist_sq * 0.002;

        if penalty <= 0.01 && dist_sq < 1.0 {
            return (Pos2::new(cx, bottom_y), rect);
        }
        if best.is_none_or(|(bs, _, _)| score < bs) {
            best = Some((score, Pos2::new(cx, bottom_y), rect));
        }
    }

    best.map(|(_, pos, rect)| (pos, rect)).unwrap_or_else(|| {
        let cx = anchor.x.clamp(min_x, max_x);
        let bottom_y = anchor.y.clamp(min_bottom_y, max_bottom_y);
        let rect = egui::Rect::from_min_max(
            Pos2::new(cx - half_w, bottom_y - size.y),
            Pos2::new(cx + half_w, bottom_y),
        );
        (Pos2::new(cx, bottom_y), rect)
    })
}

/// Top-Right Manager Context Action Menu anchored cleanly in the non-overlapping top-right corner
/// (the same corner expanded by `inspect_overlay` when `[E] INSPECT` is opened).
fn draw_top_right_action_menu(
    ctx: &Context,
    state: &HudState<'_>,
    actions: &mut Vec<HudAction>,
) {
    if state.selected_cfo_office {
        let t_today = state.cfo_report.map(|r| r.tickets.completed_today).unwrap_or(0);
        let t_7d = state.cfo_report.map(|r| r.tickets.completed_7d).unwrap_or(0);
        let c_today = state.cfo_report.map(|r| r.git.commits_today).unwrap_or(0);
        let c_7d = state.cfo_report.map(|r| r.git.commits_7d).unwrap_or(0);
        let cyc = state
            .cfo_report
            .and_then(|r| r.tickets.cycle_time_p50_secs)
            .map(format_duration_compact)
            .unwrap_or_else(|| "--".to_string());
        let fp = state
            .cfo_report
            .and_then(|r| r.tickets.first_pass_approval_pct)
            .map(|v| format!("{v:.0}%"))
            .unwrap_or_else(|| "--".to_string());

        egui::Area::new(egui::Id::unique("context_action_menu"))
            .fade_in(false)
            .anchor(Align2::RIGHT_TOP, Vec2::new(-16.0, 14.0))
            .order(egui::Order::Middle)
            .show(ctx, |ui| {
                Frame::new()
                    .fill(BG_PANEL_DEEP)
                    .stroke(Stroke::new(1.5, COL_CFO_GOLD))
                    .corner_radius(CornerRadius::same(2))
                    .inner_margin(Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.set_width(260.0);
                        ui.horizontal(|ui| {
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new("[×]")
                                                    .font(FontId::monospace(10.5))
                                                    .color(TEXT_MUTED),
                                            )
                                            .fill(Color32::TRANSPARENT)
                                            .stroke(Stroke::NONE),
                                        )
                                        .on_hover_text("Unselect [ESC]")
                                        .clicked()
                                    {
                                        actions.push(HudAction::ClearSelection);
                                    }
                                    ui.with_layout(
                                        egui::Layout::left_to_right(egui::Align::Center),
                                        |ui| {
                                            ui.label(
                                                RichText::new("> CFO // ANALYTICS")
                                                    .font(FontId::monospace(11.0))
                                                    .strong()
                                                    .color(COL_CFO_GOLD),
                                            );
                                        },
                                    );
                                },
                            );
                        });
                        ui.label(
                            RichText::new(format!(
                                "TICKETS: {t_today} TODAY / {t_7d} 7D"
                            ))
                            .font(FontId::monospace(9.5))
                            .color(TEXT_PRIMARY),
                        );
                        ui.label(
                            RichText::new(format!(
                                "COMMITS: {c_today} TODAY / {c_7d} 7D"
                            ))
                            .font(FontId::monospace(9.5))
                            .color(COL_IDLE),
                        );
                        ui.label(
                            RichText::new(format!("CYCLE P50: {cyc} | 1ST-PASS: {fp}"))
                                .font(FontId::monospace(9.5))
                                .color(TEXT_MUTED),
                        );
                        ui.separator();
                        ui.add_space(2.0);

                        if menu_row(ui, "[E] OPEN BRIEFING", COL_CFO_GOLD) {
                            actions.push(HudAction::OpenCfoOffice);
                        }
                        if menu_row(ui, "[R] REFRESH STATS", COL_PHOSPHOR) {
                            actions.push(HudAction::CfoRefreshMetrics);
                        }
                        if menu_row(ui, "[B] WALL KANBAN", Color32::from_rgb(96, 165, 250)) {
                            actions.push(HudAction::OpenKanbanBoard {
                                host_name: None,
                                open_create_modal: false,
                            });
                        }

                        ui.add_space(4.0);
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("[ESC] UNSELECT")
                                        .font(FontId::monospace(9.5))
                                        .color(TEXT_MUTED),
                                )
                                .fill(Color32::TRANSPARENT)
                                .stroke(Stroke::NONE),
                            )
                            .clicked()
                        {
                            actions.push(HudAction::ClearSelection);
                        }
                    });
            });
        return;
    }

    if let Some(kb_host) = state.selected_kanban_host {
        let snap = state
            .kanban_snapshots
            .get(kb_host)
            .or(state.kanban_snapshot);
        let summary = snap.map(|s| &s.summary);
        let max_wip = snap.map(|s| s.max_wip).unwrap_or(2);
        let todo = summary.map(|s| s.todo).unwrap_or(0);
        let prog = summary.map(|s| s.in_progress).unwrap_or(0);
        let rev = summary.map(|s| s.in_review).unwrap_or(0);
        let done = summary.map(|s| s.done).unwrap_or(0);
        let blocked = summary.map(|s| s.blocked).unwrap_or(0);
        let attn = summary.map(|s| s.needs_attention).unwrap_or(0);
        let pod_accent = state
            .layout
            .pod_for_host(kb_host)
            .map(|p| accent_to_color32(p.accent_color))
            .unwrap_or(COL_PHOSPHOR);
        let border_col = if attn > 0 || blocked > 0 {
            COL_BLOCKED
        } else {
            pod_accent
        };

        egui::Area::new(egui::Id::unique("context_action_menu"))
            .fade_in(false)
            .anchor(Align2::RIGHT_TOP, Vec2::new(-16.0, 14.0))
            .order(egui::Order::Middle)
            .show(ctx, |ui| {
                Frame::new()
                    .fill(BG_PANEL_DEEP)
                    .stroke(Stroke::new(1.5, border_col))
                    .corner_radius(CornerRadius::same(2))
                    .inner_margin(Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.set_width(256.0);
                        ui.horizontal(|ui| {
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new("[×]")
                                                    .font(FontId::monospace(10.5))
                                                    .color(TEXT_MUTED),
                                            )
                                            .fill(Color32::TRANSPARENT)
                                            .stroke(Stroke::NONE),
                                        )
                                        .on_hover_text("Unselect [ESC]")
                                        .clicked()
                                    {
                                        actions.push(HudAction::ClearSelection);
                                    }
                                    ui.with_layout(
                                        egui::Layout::left_to_right(egui::Align::Center),
                                        |ui| {
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(format!(
                                                        "> KANBAN: {}",
                                                        kb_host.to_ascii_uppercase()
                                                    ))
                                                    .font(FontId::monospace(11.0))
                                                    .strong()
                                                    .color(border_col),
                                                )
                                                .truncate(),
                                            );
                                        },
                                    );
                                },
                            );
                        });
                        ui.label(
                            RichText::new(format!(
                                "WIP {prog}/{max_wip} | T:{todo} P:{prog} R:{rev} D:{done}"
                            ))
                            .font(FontId::monospace(9.5))
                            .color(TEXT_MUTED),
                        );
                        if blocked > 0 {
                            ui.label(
                                RichText::new(format!("! BLOCKED: {blocked} CARD(S)"))
                                    .font(FontId::monospace(9.5))
                                    .strong()
                                    .color(COL_BLOCKED),
                            );
                        }
                        if attn > 0 {
                            ui.label(
                                RichText::new(format!("! HUMAN ATTENTION: {attn} CARD(S)"))
                                    .font(FontId::monospace(9.5))
                                    .strong()
                                    .color(COL_BLOCKED),
                            );
                        }
                        ui.separator();
                        ui.add_space(2.0);

                        if menu_row(ui, "[E] INSPECT BOARD", COL_PHOSPHOR) {
                            actions.push(HudAction::OpenKanbanBoard {
                                host_name: Some(kb_host.to_string()),
                                open_create_modal: false,
                            });
                        }
                        if menu_row(ui, "[+ NEW CARD]", Color32::from_rgb(96, 165, 250)) {
                            actions.push(HudAction::OpenKanbanBoard {
                                host_name: Some(kb_host.to_string()),
                                open_create_modal: true,
                            });
                        }
                        if menu_row(ui, "[DISPATCH NEXT]", COL_IDLE) {
                            actions.push(HudAction::KanbanDispatchNext);
                        }
                        if let Some(snap) = snap {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new("WIP LIMIT:")
                                        .font(FontId::monospace(10.5))
                                        .strong()
                                        .color(TEXT_MUTED),
                                );
                                if ui
                                    .add_enabled(
                                        snap.max_wip > 1,
                                        egui::Button::new(
                                            RichText::new("-")
                                                .font(FontId::monospace(10.5))
                                                .strong()
                                                .color(TEXT_PRIMARY),
                                        )
                                        .fill(Color32::from_rgb(20, 29, 36))
                                        .stroke(Stroke::new(1.0, BORDER_SLATE))
                                        .min_size(Vec2::new(20.0, 18.0)),
                                    )
                                    .on_hover_text(
                                        "Decrease WIP limit (CPU/RAM/VRAM resource gates still apply)",
                                    )
                                    .clicked()
                                {
                                    actions.push(HudAction::KanbanSetMaxWip(
                                        snap.max_wip.saturating_sub(1).max(1),
                                    ));
                                }
                                ui.label(
                                    RichText::new(format!("{}", snap.max_wip))
                                        .font(FontId::monospace(11.0))
                                        .strong()
                                        .color(COL_PHOSPHOR),
                                )
                                .on_hover_text(
                                    "User WIP limit; never overrides live host CPU/RAM/VRAM safety limits",
                                );
                                if ui
                                    .add_enabled(
                                        snap.max_wip < crate::kanban_view::MAX_UI_WIP_LIMIT,
                                        egui::Button::new(
                                            RichText::new("+")
                                                .font(FontId::monospace(10.5))
                                                .strong()
                                                .color(TEXT_PRIMARY),
                                        )
                                        .fill(Color32::from_rgb(20, 29, 36))
                                        .stroke(Stroke::new(1.0, BORDER_SLATE))
                                        .min_size(Vec2::new(20.0, 18.0)),
                                    )
                                    .on_hover_text(
                                        "Increase WIP limit (CPU/RAM/VRAM resource gates still apply)",
                                    )
                                    .clicked()
                                {
                                    actions.push(HudAction::KanbanSetMaxWip(
                                        snap.max_wip.saturating_add(1),
                                    ));
                                }
                            });
                            if let Some(reason) = snap.resource_gate_denial() {
                                ui.label(
                                    RichText::new(format!("! RES CAP: {reason}"))
                                        .font(FontId::monospace(9.5))
                                        .color(COL_BLOCKED),
                                );
                            }
                            let mut auto_dispatch = snap.auto_dispatch;
                            let lbl_col = if auto_dispatch {
                                COL_PHOSPHOR
                            } else {
                                TEXT_MUTED
                            };
                            let resp = ui
                                .checkbox(
                                    &mut auto_dispatch,
                                    RichText::new("AUTO-DISPATCH")
                                        .font(FontId::monospace(11.0))
                                        .strong()
                                        .color(lbl_col),
                                )
                                .on_hover_text(
                                    "Automatically dispatch eligible TODO cards when WIP slots and host resources allow",
                                );
                            if resp.changed() {
                                actions.push(HudAction::KanbanSetAutoDispatch(auto_dispatch));
                            }
                            let mut auto_approve = snap.auto_approve;
                            let appr_col = if auto_approve {
                                COL_WORKING
                            } else {
                                TEXT_MUTED
                            };
                            let appr_resp = ui
                                .checkbox(
                                    &mut auto_approve,
                                    RichText::new("AUTO-APPROVE")
                                        .font(FontId::monospace(11.0))
                                        .strong()
                                        .color(appr_col),
                                )
                                .on_hover_text(
                                    "Automatically approve and merge verified IN_REVIEW cards to DONE without manual review",
                                );
                            if appr_resp.changed() {
                                actions.push(HudAction::KanbanSetAutoApprove(auto_approve));
                            }
                            let mut auto_plan = snap.planner.auto_plan;
                            let plan_col = if auto_plan {
                                Color32::from_rgb(56, 212, 232)
                            } else {
                                TEXT_MUTED
                            };
                            let plan_resp = ui
                                .checkbox(
                                    &mut auto_plan,
                                    RichText::new("AUTO-PLAN")
                                        .font(FontId::monospace(11.0))
                                        .strong()
                                        .color(plan_col),
                                )
                                .on_hover_text(
                                    "Automatically run the Planner agent on unplanned TODO cards to assign DAG deps, scope hints & order before dispatch",
                                );
                            if plan_resp.changed() {
                                actions.push(HudAction::KanbanSetAutoPlan(auto_plan));
                            }
                        }
                        if menu_row(ui, "[PLAN BOARD]", Color32::from_rgb(56, 212, 232)) {
                            actions.push(HudAction::KanbanPlanBoard);
                        }
                        if menu_row(ui, "[SWEEP]", COL_WORKING) {
                            actions.push(HudAction::KanbanSweep);
                        }

                        ui.add_space(4.0);
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("[ESC] UNSELECT")
                                        .font(FontId::monospace(9.5))
                                        .color(TEXT_MUTED),
                                )
                                .fill(Color32::TRANSPARENT)
                                .stroke(Stroke::NONE),
                            )
                            .clicked()
                        {
                            actions.push(HudAction::ClearSelection);
                        }
                    });
            });
        return;
    }

    if let Some(sel_id) = state.selected_agent_id
        && let Some(agent) = state.sessions.iter().find(|a| a.id == sel_id)
    {
        let border_col = if agent.is_swarm() {
            COL_SWARM
        } else {
            BORDER_SLATE
        };

        egui::Area::new(egui::Id::unique("context_action_menu"))
            .fade_in(false)
            .anchor(Align2::RIGHT_TOP, Vec2::new(-16.0, 14.0))
            .order(egui::Order::Middle)
            .show(ctx, |ui| {
                Frame::new()
                    .fill(BG_PANEL_DEEP)
                    .stroke(Stroke::new(1.5, border_col))
                    .corner_radius(CornerRadius::same(2))
                    .inner_margin(Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.set_width(252.0);
                        ui.horizontal(|ui| {
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new("[×]")
                                                    .font(FontId::monospace(10.5))
                                                    .color(TEXT_MUTED),
                                            )
                                            .fill(Color32::TRANSPARENT)
                                            .stroke(Stroke::NONE),
                                        )
                                        .on_hover_text("Unselect [ESC]")
                                        .clicked()
                                    {
                                        actions.push(HudAction::ClearSelection);
                                    }
                                    ui.with_layout(
                                        egui::Layout::left_to_right(egui::Align::Center),
                                        |ui| {
                                            let header = if agent.is_swarm() {
                                                RichText::new(format!(
                                                    "> {} [AG-SWARM]",
                                                    agent.codename
                                                ))
                                                .font(FontId::monospace(11.0))
                                                .strong()
                                                .color(COL_SWARM)
                                            } else {
                                                RichText::new(format!(
                                                    "> {} [{}]",
                                                    agent.codename, agent.host
                                                ))
                                                .font(FontId::monospace(11.0))
                                                .strong()
                                                .color(TEXT_PRIMARY)
                                            };
                                            ui.add(egui::Label::new(header).truncate());
                                        },
                                    );
                                },
                            );
                        });
                        if let Some(m) = state.worker_sim.get(&agent.id) {
                            let status_line: Option<(String, Color32)> = match m.phase {
                                WorkerBreakPhase::AtDesk if m.has_desk_coffee => Some((
                                    "AT DESK // FRESH COFFEE".to_string(),
                                    COL_COFFEE,
                                )),
                                WorkerBreakPhase::AtDesk => None,
                                WorkerBreakPhase::WalkingToBreakRoom => Some((
                                    "LOC: CORRIDOR // COFFEE RUN".to_string(),
                                    COL_COFFEE,
                                )),
                                WorkerBreakPhase::WaitingForCoffee => Some((
                                    "LOC: BREAK ROOM // COFFEE QUEUE".to_string(),
                                    COL_COFFEE,
                                )),
                                WorkerBreakPhase::BrewingCoffee => Some((
                                    format!(
                                        "LOC: BREAK ROOM // BREWING {:>3}%",
                                        (m.phase_progress * 100.0).round() as u32
                                    ),
                                    COL_COFFEE,
                                )),
                                WorkerBreakPhase::DrinkingCoffee => Some((
                                    "LOC: BREAK ROOM // SIPPING COFFEE".to_string(),
                                    COL_COFFEE,
                                )),
                                WorkerBreakPhase::WalkingToDesk => Some((
                                    if m.hurrying_back {
                                        "LOC: CORRIDOR // HURRYING TO DESK".to_string()
                                    } else if m.holding_coffee {
                                        "LOC: CORRIDOR // RETURNING W/ COFFEE".to_string()
                                    } else {
                                        "LOC: CORRIDOR // RETURNING TO DESK".to_string()
                                    },
                                    if m.hurrying_back {
                                        COL_WORKING
                                    } else {
                                        COL_COFFEE
                                    },
                                )),
                            };
                            if let Some((line, col)) = status_line {
                                ui.label(
                                    RichText::new(line)
                                        .font(FontId::monospace(9.5))
                                        .strong()
                                        .color(col),
                                );
                            }
                        }
                        ui.separator();
                        ui.add_space(2.0);

                        if agent.is_swarm() {
                            if menu_row(ui, "[E] INSPECT FEED", TEXT_PRIMARY) {
                                actions.push(HudAction::InspectAgent(agent.id.clone()));
                            }
                            if menu_row(ui, "[G] TOGGLE SWARM", COL_SWARM_SOFT) {
                                actions.push(HudAction::ToggleSwarm);
                            }
                            ui.add_space(2.0);
                            ui.label(
                                RichText::new("OBSERVE-ONLY WORKER")
                                    .font(FontId::monospace(9.5))
                                    .color(TEXT_MUTED),
                            );
                        } else {
                            if menu_row(ui, "[E] INSPECT", TEXT_PRIMARY) {
                                actions.push(HudAction::InspectAgent(agent.id.clone()));
                            }
                            if menu_row(ui, "[H] HURRY UP", COL_WORKING) {
                                actions.push(HudAction::HurryUp(agent.id.clone()));
                            }
                            if menu_row(ui, "[V] SPEAK (VOICE)", COL_PHOSPHOR) {
                                actions.push(HudAction::ToggleVoicePtt);
                            }
                            if menu_row(ui, "[T] ASSIGN TASK", Color32::from_rgb(164, 210, 232)) {
                                actions.push(HudAction::InspectAgent(agent.id.clone()));
                            }
                        }

                        ui.add_space(4.0);
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("[ESC] UNSELECT")
                                        .font(FontId::monospace(9.5))
                                        .color(TEXT_MUTED),
                                )
                                .fill(Color32::TRANSPARENT)
                                .stroke(Stroke::NONE),
                            )
                            .clicked()
                        {
                            actions.push(HudAction::ClearSelection);
                        }
                    });
            });
        return;
    }

    if let Some(host_name) = state.selected_host {
        let host_info = state.hosts.iter().find(|h| h.name == host_name);
        let pod = state.layout.pod_for_host(host_name);
        let is_swarm = mid_core::is_swarm_host_name(host_name);
        let is_local = host_info
            .map(|h| h.is_local)
            .or_else(|| pod.map(|p| p.is_local))
            .unwrap_or(false);
        let connected = host_info
            .map(|h| h.connected)
            .or_else(|| pod.map(|p| p.connected))
            .unwrap_or(false);
        let active_count = state
            .sessions
            .iter()
            .filter(|s| s.host == host_name)
            .count();
        let total_desks = pod.map(|p| p.cubicle_indices.len()).unwrap_or(0);
        let vacant_desks = total_desks.saturating_sub(active_count);

        let accent = if is_swarm {
            COL_SWARM
        } else if !connected {
            COL_BLOCKED
        } else if let Some(p) = pod {
            accent_to_color32(p.accent_color)
        } else {
            COL_PHOSPHOR
        };

        let (badge_txt, badge_col) = if is_swarm {
            ("SWARM", COL_SWARM)
        } else if !connected {
            ("OFFLINE", COL_BLOCKED)
        } else if is_local {
            ("LOCAL", COL_IDLE)
        } else {
            ("REMOTE", accent)
        };

        let host_display = if is_swarm {
            host_name
                .strip_prefix("swarm:")
                .unwrap_or(host_name)
                .to_ascii_uppercase()
        } else {
            host_name.to_ascii_uppercase()
        };

        let subtitle = if let Some(slot_idx) = state.selected_cubicle_slot
            && !state.layout.is_cubicle_occupied(slot_idx, state.sessions)
        {
            format!(
                "DESK #{:02} VACANT // {} ACTIVE",
                slot_idx + 1,
                active_count
            )
        } else {
            format!(
                "{} ACTIVE // {} VACANT DESK{}",
                active_count,
                vacant_desks,
                if vacant_desks == 1 { "" } else { "S" }
            )
        };

        egui::Area::new(egui::Id::unique("context_action_menu"))
            .fade_in(false)
            .anchor(Align2::RIGHT_TOP, Vec2::new(-16.0, 14.0))
            .order(egui::Order::Middle)
            .show(ctx, |ui| {
                Frame::new()
                    .fill(BG_PANEL_DEEP)
                    .stroke(Stroke::new(1.5, accent))
                    .corner_radius(CornerRadius::same(2))
                    .inner_margin(Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.set_width(252.0);
                        ui.horizontal(|ui| {
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new("[×]")
                                                    .font(FontId::monospace(10.5))
                                                    .color(TEXT_MUTED),
                                            )
                                            .fill(Color32::TRANSPARENT)
                                            .stroke(Stroke::NONE),
                                        )
                                        .on_hover_text("Unselect [ESC]")
                                        .clicked()
                                    {
                                        actions.push(HudAction::ClearSelection);
                                    }
                                    ui.with_layout(
                                        egui::Layout::left_to_right(egui::Align::Center),
                                        |ui| {
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(format!(
                                                        "> HOST: {host_display}"
                                                    ))
                                                    .font(FontId::monospace(11.0))
                                                    .strong()
                                                    .color(accent),
                                                )
                                                .truncate(),
                                            );
                                            ui.label(
                                                RichText::new(format!("[{badge_txt}]"))
                                                    .font(FontId::monospace(9.5))
                                                    .strong()
                                                    .color(badge_col),
                                            );
                                        },
                                    );
                                },
                            );
                        });
                        ui.label(
                            RichText::new(subtitle)
                                .font(FontId::monospace(9.5))
                                .color(TEXT_MUTED),
                        );
                        ui.separator();
                        ui.add_space(2.0);

                        if is_swarm {
                            if menu_row(ui, "[G] TOGGLE SWARM", COL_SWARM_SOFT) {
                                actions.push(HudAction::ToggleSwarm);
                            }
                            ui.label(
                                RichText::new("OBSERVE-ONLY SWARM")
                                    .font(FontId::monospace(9.5))
                                    .color(TEXT_MUTED),
                            );
                        } else {
                            let kb_count = state
                                .kanban_snapshots
                                .get(host_name)
                                .map(|s| s.cards.len())
                                .unwrap_or(0);
                            if menu_row(
                                ui,
                                &format!("[B] KANBAN BOARD ({kb_count})"),
                                Color32::from_rgb(96, 165, 250),
                            ) {
                                actions.push(HudAction::OpenKanbanBoard {
                                    host_name: Some(host_name.to_string()),
                                    open_create_modal: false,
                                });
                            }
                            if !connected {
                                ui.label(
                                    RichText::new("HOST OFFLINE")
                                        .font(FontId::monospace(11.0))
                                        .strong()
                                        .color(COL_BLOCKED),
                                );
                                ui.label(
                                    RichText::new("CONNECT IN HERDR-CORE TO SPAWN")
                                        .font(FontId::monospace(9.5))
                                        .color(TEXT_MUTED),
                                );
                            } else if menu_row(ui, "[N] NEW AGENT", COL_PHOSPHOR) {
                                actions.push(HudAction::OpenSpawnModal {
                                    host: Some(host_name.to_string()),
                                });
                            }
                        }

                        ui.add_space(4.0);
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("[ESC] UNSELECT")
                                        .font(FontId::monospace(9.5))
                                        .color(TEXT_MUTED),
                                )
                                .fill(Color32::TRANSPARENT)
                                .stroke(Stroke::NONE),
                            )
                            .clicked()
                        {
                            actions.push(HudAction::ClearSelection);
                        }
                    });
            });
    }
}

fn menu_row(ui: &mut egui::Ui, label: &str, color: Color32) -> bool {
    ui.add(
        egui::Button::new(RichText::new(label).font(FontId::monospace(12.0)).color(color))
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::NONE),
    )
    .clicked()
}

fn draw_bottom_left_voice_bar(
    ctx: &Context,
    state: &HudState<'_>,
    actions: &mut Vec<HudAction>,
) {
    let status_col = match state.voice_state {
        VoiceState::Ready => COL_IDLE,
        VoiceState::Listening => COL_BLOCKED,
        VoiceState::Transcribing => COL_WORKING,
        VoiceState::Speaking => COL_PHOSPHOR,
    };

    egui::Area::new(egui::Id::unique("bottom_left_voice"))
        .fade_in(false)
        .anchor(Align2::LEFT_BOTTOM, Vec2::new(16.0, -14.0))
        .show(ctx, |ui| {
            Frame::new()
                .fill(BG_PANEL)
                .stroke(Stroke::new(1.4, BORDER_SLATE))
                .corner_radius(CornerRadius::same(2))
                .inner_margin(Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("LOCAL VOICE INTERACTION:")
                                .font(FontId::monospace(12.0))
                                .color(TEXT_PRIMARY),
                        );
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new(state.voice_state.hud_label())
                                        .font(FontId::monospace(12.0))
                                        .strong()
                                        .color(status_col),
                                )
                                .fill(Color32::from_rgb(20, 30, 34))
                                .stroke(Stroke::new(1.0, status_col)),
                            )
                            .clicked()
                        {
                            actions.push(HudAction::ToggleVoicePtt);
                        }
                    });

                    ui.add_space(4.0);

                    // Crisp 32-bar animated audio waveform + quick chat-bubble TTS mute button.
                    ui.horizontal(|ui| {
                        let (rect, _) =
                            ui.allocate_exact_size(Vec2::new(224.0, 26.0), egui::Sense::hover());
                        let painter = ui.painter_at(rect);
                        let mid_y = rect.center().y;
                        painter.line_segment(
                            [
                                Pos2::new(rect.left(), mid_y),
                                Pos2::new(rect.right(), mid_y),
                            ],
                            Stroke::new(1.0, Color32::from_rgb(46, 62, 68)),
                        );

                        let bar_step = rect.width() / state.waveform_bars.len() as f32;
                        for (i, &amp) in state.waveform_bars.iter().enumerate() {
                            let x = rect.left() + (i as f32 + 0.5) * bar_step;
                            let half_h = (amp * rect.height() * 0.48).max(1.2);
                            let col = if state.voice_state == VoiceState::Listening {
                                COL_BLOCKED
                            } else if state.voice_state == VoiceState::Speaking {
                                COL_PHOSPHOR
                            } else if !state.tts_enabled {
                                Color32::from_rgb(96, 114, 118)
                            } else {
                                Color32::from_rgb(154, 186, 182)
                            };
                            painter.line_segment(
                                [Pos2::new(x, mid_y - half_h), Pos2::new(x, mid_y + half_h)],
                                Stroke::new(2.2, col),
                            );
                        }

                        let (tts_btn_text, tts_col, tts_fill, tts_tip) = if state.tts_enabled {
                            (
                                "TTS: ON [X]",
                                COL_PHOSPHOR,
                                Color32::from_rgb(20, 34, 34),
                                "Mute chat bubble TTS [X]",
                            )
                        } else {
                            (
                                "TTS MUTE [X]",
                                COL_WORKING,
                                Color32::from_rgb(36, 28, 20),
                                "Unmute chat bubble TTS [X]",
                            )
                        };
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new(tts_btn_text)
                                        .font(FontId::monospace(10.0))
                                        .strong()
                                        .color(tts_col),
                                )
                                .min_size(Vec2::new(82.0, 24.0))
                                .fill(tts_fill)
                                .stroke(Stroke::new(1.0, tts_col)),
                            )
                            .on_hover_text(tts_tip)
                            .clicked()
                        {
                            actions.push(HudAction::ToggleTts);
                        }
                    });

                    ui.add_space(2.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!(
                                "STT: {} | TTS: {}",
                                state.stt_backend, state.tts_backend
                            ))
                            .font(FontId::monospace(9.5))
                            .color(TEXT_MUTED),
                        );
                        if !state.tts_enabled {
                            ui.label(
                                RichText::new("[MUTED]")
                                    .font(FontId::monospace(9.5))
                                    .strong()
                                    .color(COL_WORKING),
                            );
                        }
                    });
                });
        });
}

fn draw_bottom_right_minimap(
    ctx: &Context,
    state: &mut HudState<'_>,
    actions: &mut Vec<HudAction>,
) {
    // Compact control toggles stack right above the minimap (top-to-bottom, flush right).
    egui::Area::new(egui::Id::unique("bottom_right_controls"))
        .fade_in(false)
        .anchor(Align2::RIGHT_BOTTOM, Vec2::new(-16.0, -168.0))
        .show(ctx, |ui| {
            Frame::new()
                .fill(BG_PANEL)
                .stroke(Stroke::new(1.1, BORDER_SLATE))
                .corner_radius(CornerRadius::same(2))
                .inner_margin(Margin::symmetric(6, 6))
                .show(ui, |ui| {
                    ui.set_width(114.0);
                    ui.spacing_mut().item_spacing.y = 4.0;
                    ui.with_layout(egui::Layout::top_down_justified(egui::Align::LEFT), |ui| {
                        if small_btn(
                            ui,
                            &format!("[C] {}", state.camera.mode.label()),
                            state.camera.mode == CameraMode::ChaseThirdPerson,
                        ) {
                            actions.push(HudAction::ToggleCamera);
                        }
                        if small_btn(ui, "[U] HUM", state.hum_enabled) {
                            actions.push(HudAction::ToggleHum);
                        }
                        let tts_lbl = if state.tts_enabled {
                            "[X] TTS"
                        } else {
                            "[X] TTS MUTE"
                        };
                        if small_btn(ui, tts_lbl, state.tts_enabled) {
                            actions.push(HudAction::ToggleTts);
                        }
                        if small_btn_accent(ui, "[G] SWARM", state.swarm_enabled, COL_SWARM) {
                            actions.push(HudAction::ToggleSwarm);
                        }
                        let kb_alerts: usize = state
                            .kanban_snapshots
                            .values()
                            .map(|s| s.summary.needs_attention + s.summary.blocked)
                            .sum();
                        let kb_lbl = if kb_alerts > 0 {
                            format!("[B] BOARD !{kb_alerts}")
                        } else {
                            "[B] BOARD".to_string()
                        };
                        let kb_accent = if kb_alerts > 0 {
                            COL_BLOCKED
                        } else {
                            COL_PHOSPHOR
                        };
                        if small_btn_accent(
                            ui,
                            &kb_lbl,
                            state.selected_kanban_host.is_some() || kb_alerts > 0,
                            kb_accent,
                        ) {
                            if let Some(host) = state.selected_kanban_host {
                                actions.push(HudAction::OpenKanbanBoard {
                                    host_name: Some(host.to_string()),
                                    open_create_modal: false,
                                });
                            } else {
                                actions.push(HudAction::SelectKanbanBoard(None));
                            }
                        }
                        if small_btn_accent(
                            ui,
                            "[O] CFO",
                            state.selected_cfo_office,
                            COL_CFO_GOLD,
                        ) {
                            if state.selected_cfo_office {
                                actions.push(HudAction::OpenCfoOffice);
                            } else {
                                actions.push(HudAction::SelectCfoOffice);
                            }
                        }
                        if small_btn(ui, "[N] +AGENT", *state.spawn_open) {
                            if *state.spawn_open {
                                *state.spawn_open = false;
                            } else {
                                actions.push(HudAction::OpenSpawnModal { host: None });
                            }
                        }
                    });
                });
        });

    egui::Area::new(egui::Id::unique("bottom_right_minimap"))
        .fade_in(false)
        .anchor(Align2::RIGHT_BOTTOM, Vec2::new(-16.0, -14.0))
        .show(ctx, |ui| {
            // Compact Auto-Scaling Isometric Minimap Card.
            Frame::new()
                    .fill(BG_PANEL_DEEP)
                    .stroke(Stroke::new(1.5, BORDER_SLATE))
                    .corner_radius(CornerRadius::same(2))
                    .inner_margin(Margin::same(6))
                    .show(ui, |ui| {
                        let size = Vec2::new(224.0, 134.0);
                        let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
                        let painter = ui.painter_at(rect);

                        // Auto-scale diamond isometric projection dynamically to encompass the Main
                        // Office Building, Executive Corridor, and separate CFO Executive Building!
                        let world_b = state.layout.world_bounds();
                        let raw_corners = [
                            (world_b.min_x, world_b.min_z),
                            (world_b.max_x, world_b.min_z),
                            (world_b.max_x, world_b.max_z),
                            (world_b.min_x, world_b.max_z),
                        ];
                        let mut min_u = f32::INFINITY;
                        let mut max_u = f32::NEG_INFINITY;
                        let mut min_v = f32::INFINITY;
                        let mut max_v = f32::NEG_INFINITY;
                        for (wx, wz) in raw_corners {
                            let u = wx - wz;
                            let v = (wx + wz) * 0.55;
                            min_u = min_u.min(u);
                            max_u = max_u.max(u);
                            min_v = min_v.min(v);
                            max_v = max_v.max(v);
                        }
                        let span_u = (max_u - min_u).max(1.0);
                        let span_v = (max_v - min_v).max(1.0);
                        let mid_u = (min_u + max_u) * 0.5;
                        let mid_v = (min_v + max_v) * 0.5;
                        let avail_w = (rect.width() - 16.0).max(40.0);
                        let avail_h = (rect.height() - 24.0).max(40.0);
                        let scale = (avail_w / span_u).min(avail_h / span_v);
                        let map_center = Pos2::new(rect.center().x, rect.center().y + 5.0);

                        let project_iso = |wx: f32, wz: f32| -> Pos2 {
                            let u = (wx - wz) - mid_u;
                            let v = (wx + wz) * 0.55 - mid_v;
                            Pos2::new(map_center.x + u * scale, map_center.y + v * scale)
                        };

                        // Discrete room-and-corridor floorplan (common wing + spine + per-host corridors & offices).
                        let draw_zone_poly = |b: mid_core::ColliderAabb, fill: Color32, stroke: Stroke| {
                            let pts = [
                                project_iso(b.min_x, b.min_z),
                                project_iso(b.max_x, b.min_z),
                                project_iso(b.max_x, b.max_z),
                                project_iso(b.min_x, b.max_z),
                            ];
                            painter.add(egui::Shape::convex_polygon(pts.to_vec(), fill, stroke));
                        };

                        // Common hallway zones (Northwest Kanban gallery + Central Spine Corridor).
                        for zone in &state.layout.floor_zones {
                            if zone.kind == mid_core::FloorZoneKind::CommonHallway {
                                draw_zone_poly(
                                    zone.bounds,
                                    Color32::from_rgb(46, 58, 56),
                                    Stroke::new(1.0, Color32::from_rgb(112, 130, 126)),
                                );
                            }
                        }

                        // Break room floor diamond
                        draw_zone_poly(
                            state.layout.break_room_bounds,
                            Color32::from_rgb(84, 82, 74),
                            Stroke::new(0.9, Color32::from_rgb(138, 138, 128)),
                        );

                        // Executive Skybridge Corridor linking Main Hub to separate CFO Building
                        draw_zone_poly(
                            state.layout.cfo_corridor.bounds,
                            Color32::from_rgb(56, 68, 60),
                            Stroke::new(0.9, Color32::from_rgb(174, 148, 86)),
                        );

                        // Separate CFO Executive Building floor diamond + gold CFO marker
                        draw_zone_poly(
                            state.layout.cfo_office.bounds,
                            if state.selected_cfo_office {
                                Color32::from_rgb(56, 74, 58)
                            } else {
                                Color32::from_rgb(48, 62, 52)
                            },
                            Stroke::new(
                                if state.selected_cfo_office { 1.8 } else { 1.1 },
                                COL_CFO_GOLD,
                            ),
                        );
                        let cfo_dot = project_iso(
                            state.layout.cfo_office.chair_pos.x,
                            state.layout.cfo_office.chair_pos.z,
                        );
                        painter.circle_filled(cfo_dot, 3.2, COL_CFO_GOLD);
                        if state.selected_cfo_office {
                            let r = 5.5 + (state.time_secs * 5.0).sin() * 0.9;
                            painter.circle_stroke(cfo_dot, r, Stroke::new(1.3, COL_CFO_GOLD));
                        }

                        // Per-host connecting corridors & separate private offices tinted with each host's accent!
                        for pod in &state.layout.host_pods {
                            let is_swarm_pod = mid_core::is_swarm_host_name(&pod.host_name);
                            let is_selected_pod =
                                state.selected_host == Some(pod.host_name.as_str());
                            let accent = if is_swarm_pod {
                                COL_SWARM
                            } else {
                                accent_to_color32(pod.accent_color)
                            };

                            // Connecting corridor floor + accent guide runner leading from spine into office
                            let cb = pod.corridor.bounds;
                            draw_zone_poly(
                                cb,
                                Color32::from_rgb(56, 68, 66),
                                Stroke::new(
                                    if is_selected_pod { 1.5 } else { 0.85 },
                                    if is_selected_pod {
                                        accent
                                    } else {
                                        Color32::from_rgb(112, 130, 126)
                                    },
                                ),
                            );
                            let c_mid_z = (cb.min_z + cb.max_z) * 0.5;
                            painter.line_segment(
                                [
                                    project_iso(cb.min_x - 0.35, c_mid_z),
                                    project_iso(cb.max_x + 0.15, c_mid_z),
                                ],
                                Stroke::new(if is_selected_pod { 2.0 } else { 1.3 }, accent),
                            );

                            // Private host office room polygon
                            let office_base = Color32::from_rgb(44, 56, 54);
                            draw_zone_poly(
                                pod.bounds,
                                office_base,
                                Stroke::NONE,
                            );
                            let fill = Color32::from_rgba_unmultiplied(
                                accent.r(),
                                accent.g(),
                                accent.b(),
                                if is_selected_pod {
                                    82
                                } else if is_swarm_pod {
                                    44
                                } else {
                                    30
                                },
                            );
                            draw_zone_poly(
                                pod.bounds,
                                fill,
                                Stroke::new(
                                    if is_selected_pod {
                                        2.1
                                    } else if is_swarm_pod {
                                        1.6
                                    } else {
                                        1.3
                                    },
                                    accent,
                                ),
                            );
                        }

                        // Exclusive Wall Kanban Board icons mounted on the West interior wall of every machine office.
                        let mut minimap_kbs: Vec<(&str, Pos2)> = Vec::new();
                        for (pod, kb) in state.layout.kanban_boards() {
                            let right = kb.right_axis();
                            let hw = kb.width * 0.5;
                            let p0 = kb.center - right * hw + kb.normal * 0.12;
                            let p1 = kb.center + right * hw + kb.normal * 0.12;
                            let pm = kb.center + kb.normal * 0.30;
                            let kb_a = project_iso(p0.x, p0.z);
                            let kb_b = project_iso(p1.x, p1.z);
                            let kb_mid = project_iso(pm.x, pm.z);
                            let is_sel_kb =
                                state.selected_kanban_host == Some(pod.host_name.as_str());
                            let kb_alerts = state
                                .kanban_snapshots
                                .get(&pod.host_name)
                                .map(|s| s.summary.needs_attention + s.summary.blocked)
                                .unwrap_or(0);
                            let kb_col = if kb_alerts > 0 {
                                COL_BLOCKED
                            } else if is_sel_kb {
                                COL_PHOSPHOR
                            } else {
                                Color32::from_rgb(96, 165, 250)
                            };
                            painter.line_segment(
                                [kb_a, kb_b],
                                Stroke::new(if is_sel_kb { 3.8 } else { 2.6 }, kb_col),
                            );
                            painter.circle_filled(kb_mid, 2.6, kb_col);
                            if is_sel_kb {
                                let r = 5.0 + (state.time_secs * 5.0).sin() * 0.8;
                                painter.circle_stroke(kb_mid, r, Stroke::new(1.3, kb_col));
                            }
                            minimap_kbs.push((pod.host_name.as_str(), kb_mid));
                        }

                        // Cubicle slots
                        for slot in &state.layout.cubicles {
                            let c = slot.center;
                            let pts = [
                                project_iso(c.x - 1.1, c.z - 1.0),
                                project_iso(c.x + 1.1, c.z - 1.0),
                                project_iso(c.x + 1.1, c.z + 0.75),
                                project_iso(c.x - 1.1, c.z + 0.75),
                            ];
                            let is_sel_vacant = state.selected_agent_id.is_none()
                                && state.selected_cubicle_slot == Some(slot.slot_index);
                            painter.add(egui::Shape::convex_polygon(
                                pts.to_vec(),
                                if is_sel_vacant {
                                    Color32::from_rgb(60, 96, 86)
                                } else {
                                    Color32::from_rgb(76, 86, 84)
                                },
                                Stroke::new(
                                    if is_sel_vacant { 1.4 } else { 0.7 },
                                    if is_sel_vacant {
                                        COL_PHOSPHOR
                                    } else {
                                        Color32::from_rgb(132, 140, 132)
                                    },
                                ),
                            ));
                        }

                        // Active A* click-to-walk route line on minimap
                        if !state.player.walk_path.is_empty() {
                            let mut prev = project_iso(state.player.pos.x, state.player.pos.z);
                            for wp in &state.player.walk_path {
                                let next = project_iso(wp.x, wp.y);
                                painter.line_segment(
                                    [prev, next],
                                    Stroke::new(1.2, Color32::from_rgb(112, 232, 178)),
                                );
                                prev = next;
                            }
                        }

                        // Agent status dots (tracking live world position into the break room!)
                        for agent in state.sessions {
                            let motion = state.worker_sim.get(&agent.id);
                            let away = motion.is_some_and(|m| m.phase.is_away_from_desk());
                            let wpos = state.worker_sim.worker_world_pos(agent, state.layout);
                            let p = project_iso(wpos.x, wpos.z);
                            let col = match agent.state {
                                AgentState::Working => COL_WORKING,
                                AgentState::Blocked => COL_BLOCKED,
                                AgentState::Idle => COL_IDLE,
                            };
                            let is_sel = state.selected_agent_id == Some(agent.id.as_str());
                            if away {
                                painter.circle_stroke(p, 4.6, Stroke::new(1.1, COL_COFFEE));
                            }
                            if is_sel {
                                let r = 5.8 + (state.time_secs * 5.0).sin() * 1.0;
                                painter.circle_stroke(
                                    p,
                                    r,
                                    Stroke::new(1.4, if away { COL_COFFEE } else { col }),
                                );
                            }
                            painter.circle_filled(p, 3.3, col);
                        }

                        // Middle manager player marker + heading tick
                        let pp = project_iso(state.player.pos.x, state.player.pos.z);
                        let look = project_iso(
                            state.player.pos.x + state.player.yaw.sin() * 1.4,
                            state.player.pos.z + state.player.yaw.cos() * 1.4,
                        );
                        painter.line_segment([pp, look], Stroke::new(1.6, Color32::WHITE));
                        painter.circle_filled(pp, 3.5, Color32::WHITE);
                        painter.circle_stroke(
                            pp,
                            4.3,
                            Stroke::new(1.0, Color32::from_rgb(20, 26, 28)),
                        );

                        // Minimap title tag
                        painter.text(
                            Pos2::new(rect.left() + 4.0, rect.top() + 2.0),
                            Align2::LEFT_TOP,
                            format!(
                                "FLOOR 04 // {} OFFICE{}",
                                state.layout.host_pods.len(),
                                if state.layout.host_pods.len() == 1 {
                                    ""
                                } else {
                                    "S"
                                }
                            ),
                            FontId::monospace(9.0),
                            TEXT_MUTED,
                        );

                        // Hover tooltip for CFO room / per-machine Kanban boards on the minimap.
                        let nearest_kb = |p: Pos2| -> Option<(&str, f32)> {
                            minimap_kbs
                                .iter()
                                .map(|&(host, pos)| (host, pos.distance(p)))
                                .filter(|(_, d)| *d < 12.0)
                                .min_by(|a, b| a.1.total_cmp(&b.1))
                        };
                        if let Some(hover_pos) = resp.hover_pos() {
                            let cfo_pos = project_iso(
                                state.layout.cfo_office.desk_pos.x,
                                state.layout.cfo_office.desk_pos.z,
                            );
                            if cfo_pos.distance(hover_pos) < 16.0 {
                                resp.clone().on_hover_text(
                                    "CFO Executive Building [O] — Click to cross corridor, double-click for Analytics Briefing",
                                );
                            } else if let Some((kb_host, _)) = nearest_kb(hover_pos) {
                                resp.clone().on_hover_text(format!(
                                    "{} Kanban Board [B] — Click to visit, double-click to open",
                                    kb_host.to_ascii_uppercase()
                                ));
                            }
                        }

                        // Clicking near a machine's Wall Kanban icon, CFO room, or an agent dot selects them;
                        // double-clicking the CFO room or a machine's Wall Kanban opens its full-screen workspace directly!
                        if resp.double_clicked()
                            && let Some(pos) = resp.interact_pointer_pos()
                        {
                            let cfo_pos = project_iso(
                                state.layout.cfo_office.desk_pos.x,
                                state.layout.cfo_office.desk_pos.z,
                            );
                            if let Some((kb_host, _)) = nearest_kb(pos) {
                                actions.push(HudAction::OpenKanbanBoard {
                                    host_name: Some(kb_host.to_string()),
                                    open_create_modal: false,
                                });
                            } else if cfo_pos.distance(pos) < 16.0 {
                                actions.push(HudAction::OpenCfoOffice);
                            }
                        } else if resp.clicked()
                            && let Some(pos) = resp.interact_pointer_pos()
                        {
                            let cfo_pos = project_iso(
                                state.layout.cfo_office.desk_pos.x,
                                state.layout.cfo_office.desk_pos.z,
                            );
                            if let Some((kb_host, _)) = nearest_kb(pos) {
                                actions.push(HudAction::SelectKanbanBoard(Some(
                                    kb_host.to_string(),
                                )));
                            } else if cfo_pos.distance(pos) < 16.0 {
                                actions.push(HudAction::SelectCfoOffice);
                            } else {
                                let mut best: Option<(&str, f32)> = None;
                                for agent in state.sessions {
                                    let wpos =
                                        state.worker_sim.worker_world_pos(agent, state.layout);
                                    let ap = project_iso(wpos.x, wpos.z);
                                    let d = ap.distance(pos);
                                    if d < 16.0 && best.map(|(_, bd)| d < bd).unwrap_or(true) {
                                        best = Some((agent.id.as_str(), d));
                                    }
                                }
                                if let Some((id, _)) = best {
                                    actions.push(HudAction::SelectAgent(id.to_string()));
                                } else {
                                    // Invert isometric minimap projection back to world `(wx, wz)`.
                                    let u_raw = (pos.x - map_center.x) / scale + mid_u;
                                    let v_raw = ((pos.y - map_center.y) / scale + mid_v) / 0.55;
                                    let wx = 0.5 * (u_raw + v_raw);
                                    let wz = 0.5 * (v_raw - u_raw);
                                    let click_pt = glam::Vec2::new(wx, wz);
                                    if let Some(pod) = state.layout.host_pods.iter().find(|p| {
                                        p.bounds.contains_point(click_pt)
                                            || p.corridor.bounds.contains_point(click_pt)
                                    }) {
                                        actions.push(HudAction::SelectHost {
                                            host_name: pod.host_name.clone(),
                                            cubicle_slot: None,
                                        });
                                    }
                                }
                            }
                        }
                    });
        });
}

fn small_btn(ui: &mut egui::Ui, text: &str, active: bool) -> bool {
    small_btn_accent(ui, text, active, COL_PHOSPHOR)
}

fn small_btn_accent(ui: &mut egui::Ui, text: &str, active: bool, accent: Color32) -> bool {
    let col = if active { accent } else { TEXT_MUTED };
    let active_fill = if accent == COL_SWARM {
        Color32::from_rgb(38, 28, 56)
    } else if accent == COL_CFO_GOLD {
        Color32::from_rgb(44, 38, 22)
    } else {
        Color32::from_rgb(26, 44, 42)
    };
    ui.add(
        egui::Button::new(RichText::new(text).font(FontId::monospace(10.0)).color(col))
            .fill(if active {
                active_fill
            } else {
                Color32::from_rgb(18, 26, 30)
            })
            .stroke(Stroke::new(
                1.0,
                if active { accent } else { BORDER_SLATE },
            )),
    )
    .clicked()
}

fn draw_spawn_modal(ctx: &Context, state: &mut HudState<'_>, actions: &mut Vec<HudAction>) {
    let physical_hosts: Vec<&HostInfo> = state
        .hosts
        .iter()
        .filter(|h| !mid_core::is_swarm_host_name(&h.name))
        .collect();
    let selected_host_info = physical_hosts
        .iter()
        .copied()
        .find(|h| h.name == *state.spawn_host);
    let selected_host_online = selected_host_info.map(|h| h.connected).unwrap_or(true);

    egui::Area::new(egui::Id::unique("spawn_agent_modal"))
        .fade_in(false)
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .order(egui::Order::Tooltip)
        .show(ctx, |ui| {
            Frame::new()
                .fill(BG_PANEL_DEEP)
                .stroke(Stroke::new(1.5, COL_PHOSPHOR))
                .corner_radius(CornerRadius::same(3))
                .inner_margin(Margin::same(14))
                .show(ui, |ui| {
                    ui.set_width(390.0);
                    ui.label(
                        RichText::new("ONBOARD NEW PERSISTENT WORKER")
                            .font(FontId::monospace(13.0))
                            .strong()
                            .color(COL_PHOSPHOR),
                    );
                    ui.separator();

                    ui.label(
                        RichText::new("TARGET MACHINE / HOST:")
                            .font(FontId::monospace(10.5))
                            .color(TEXT_MUTED),
                    );
                    ui.add_space(2.0);
                    if physical_hosts.is_empty() {
                        ui.label(
                            RichText::new("LOCAL HOST (DEFAULT)")
                                .font(FontId::monospace(11.0))
                                .color(COL_IDLE),
                        );
                    } else {
                        ui.horizontal_wrapped(|ui| {
                            for host in &physical_hosts {
                                let is_sel = *state.spawn_host == host.name;
                                let tag = if !host.connected {
                                    "OFFLINE"
                                } else if host.is_local {
                                    "LOCAL"
                                } else {
                                    "REMOTE"
                                };
                                let label = format!("{} [{}]", host.name, tag);
                                let accent = if !host.connected {
                                    COL_BLOCKED
                                } else if host.is_local {
                                    COL_IDLE
                                } else {
                                    state
                                        .layout
                                        .pod_for_host(&host.name)
                                        .map(|p| accent_to_color32(p.accent_color))
                                        .unwrap_or(COL_PHOSPHOR)
                                };
                                let btn = egui::Button::new(
                                    RichText::new(label)
                                        .font(FontId::monospace(10.5))
                                        .strong()
                                        .color(if !host.connected {
                                            TEXT_MUTED
                                        } else if is_sel {
                                            accent
                                        } else {
                                            TEXT_PRIMARY
                                        }),
                                )
                                .fill(if is_sel {
                                    Color32::from_rgb(24, 42, 46)
                                } else {
                                    Color32::from_rgb(16, 23, 28)
                                })
                                .stroke(Stroke::new(
                                    if is_sel { 1.6 } else { 1.0 },
                                    if is_sel { accent } else { BORDER_SLATE },
                                ));
                                if ui.add_enabled(host.connected, btn).clicked() {
                                    *state.spawn_host = host.name.clone();
                                }
                            }
                        });
                    }

                    ui.add_space(6.0);
                    ui.label(RichText::new("AGENT CODENAME:").font(FontId::monospace(10.5)));
                    let name_edit = ui.add(
                        egui::TextEdit::singleline(state.spawn_name)
                            .desired_width(360.0)
                            .font(FontId::monospace(12.0))
                            .hint_text("e.g. agent-01 (blank for auto)"),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("COMMAND (herdr-core terminal.run; blank = default shell):")
                            .font(FontId::monospace(10.5)),
                    );
                    let cmd_edit = ui.add(
                        egui::TextEdit::singleline(state.spawn_cmd)
                            .desired_width(360.0)
                            .font(FontId::monospace(12.0))
                            .hint_text("sh"),
                    );
                    let enter_submit = selected_host_online
                        && (name_edit.lost_focus() || cmd_edit.lost_focus())
                        && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        let assign_label = if state.spawn_host.trim().is_empty() {
                            "ASSIGN DESK".to_string()
                        } else {
                            format!("ASSIGN DESK ON {}", state.spawn_host.to_ascii_uppercase())
                        };
                        let assign_btn = egui::Button::new(
                            RichText::new(assign_label)
                                .font(FontId::monospace(11.5))
                                .strong()
                                .color(if selected_host_online {
                                    COL_IDLE
                                } else {
                                    TEXT_MUTED
                                }),
                        );
                        if ui.add_enabled(selected_host_online, assign_btn).clicked()
                            || enter_submit
                        {
                            let host = (!state.spawn_host.trim().is_empty())
                                .then(|| state.spawn_host.trim().to_string());
                            actions.push(HudAction::SpawnNewAgent {
                                name: state.spawn_name.trim().to_string(),
                                command: state.spawn_cmd.trim().to_string(),
                                host,
                            });
                            *state.spawn_open = false;
                        }
                        if ui
                            .button(RichText::new("CANCEL").font(FontId::monospace(11.5)))
                            .clicked()
                        {
                            *state.spawn_open = false;
                        }
                    });
                });
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn world_label_and_bubble_placement_avoids_hud_and_peer_overlap() {
        let hud = build_hud_exclusion_rects(1440.0, 810.0, true, false);
        let mut labels = Vec::new();
        // Simulate 4 workers clustered in the break room right underneath the top-left HUD header.
        let anchors = [
            Pos2::new(360.0, 230.0),
            Pos2::new(385.0, 245.0),
            Pos2::new(340.0, 265.0),
            Pos2::new(410.0, 255.0),
        ];
        for a in anchors {
            let (_, rect) = place_world_rect(
                a,
                Vec2::new(178.0, 44.0),
                1440.0,
                810.0,
                &hud,
                &labels,
                &[],
                &LABEL_CANDIDATE_OFFSETS,
            );
            for &h in &hud {
                assert_eq!(
                    rect_overlap_area(rect, h),
                    0.0,
                    "label rect {rect:?} overlapped HUD exclusion {h:?}"
                );
            }
            for &prev in &labels {
                assert_eq!(
                    rect_overlap_area(rect, prev),
                    0.0,
                    "label rect {rect:?} overlapped earlier label {prev:?}"
                );
            }
            labels.push(rect);
        }

        // Now place 2 simultaneous break-room speech bubbles — must avoid HUD, labels, and each other.
        let mut bubbles = Vec::new();
        for lr in &labels[..2] {
            let (_, brect) = place_world_rect(
                Pos2::new(lr.center().x, lr.top() - 6.0),
                Vec2::new(244.0, 63.0),
                1440.0,
                810.0,
                &hud,
                &bubbles,
                &labels,
                &BUBBLE_CANDIDATE_OFFSETS,
            );
            for &h in &hud {
                assert_eq!(
                    rect_overlap_area(brect, h),
                    0.0,
                    "bubble rect {brect:?} overlapped HUD exclusion {h:?}"
                );
            }
            for &prev in &bubbles {
                assert_eq!(
                    rect_overlap_area(brect, prev),
                    0.0,
                    "bubble rect {brect:?} overlapped earlier bubble {prev:?}"
                );
            }
            bubbles.push(brect);
        }
    }

    #[test]
    fn bottom_right_controls_stack_vertically_above_minimap_and_match_exclusions() {
        let viewport_w = 1440.0;
        let viewport_h = 810.0;
        let ctx = egui::Context::default();
        configure_retro_style(&ctx);

        let adapter_status = AdapterStatus::MockMode {
            reason: "test".to_string(),
        };
        let layout = OfficeLayout::default();
        let worker_sim = WorkerBreakSim::default();
        let player = PlayerState::new(layout.spawn_pos);
        let camera = OfficeCamera::default();
        let mut cfo_ui = CfoUiState::default();
        let mut kanban_ui = KanbanUiState::default();
        let mut term_ui = FullscreenTerminalUiState::default();
        let mut spawn_open = false;
        let mut spawn_name = String::new();
        let mut spawn_cmd = String::new();
        let mut spawn_host = String::new();
        let waveform_bars = [0.0_f32; 32];
        let speech_bubbles = HashMap::new();
        let kanban_snapshots = HashMap::new();

        let mut last_output = None;
        for _ in 0..2 {
            let raw_input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    Pos2::ZERO,
                    Vec2::new(viewport_w, viewport_h),
                )),
                ..Default::default()
            };
            let mut actions = Vec::new();
            let mut output = ctx.run_ui(raw_input, |ui| {
                let mut state = HudState {
                    viewport_w,
                    viewport_h,
                    adapter_status: &adapter_status,
                    hosts: &[],
                    sessions: &[],
                    worker_sim: &worker_sim,
                    layout: &layout,
                    player: &player,
                    camera: &camera,
                    selected_agent_id: None,
                    selected_host: None,
                    selected_cubicle_slot: None,
                    selected_kanban_host: None,
                    selected_cfo_office: false,
                    inspect_open: false,
                    kanban_open: false,
                    cfo_open: false,
                    cfo_report: None,
                    cfo_ui: &mut cfo_ui,
                    kanban_snapshots: &kanban_snapshots,
                    kanban_snapshot: None,
                    kanban_selected_events: &[],
                    kanban_review_preview: None,
                    kanban_review_loading: false,
                    kanban_verify_running: false,
                    kanban_ui: &mut kanban_ui,
                    terminal_snapshot: None,
                    terminal_focused: false,
                    term_ui: &mut term_ui,
                    spawn_open: &mut spawn_open,
                    spawn_name: &mut spawn_name,
                    spawn_cmd: &mut spawn_cmd,
                    spawn_host: &mut spawn_host,
                    voice_state: VoiceState::Ready,
                    waveform_bars: &waveform_bars,
                    stt_backend: "mock",
                    tts_backend: "mock",
                    hum_enabled: false,
                    tts_enabled: true,
                    swarm_enabled: true,
                    memo_toast: None,
                    speech_bubbles: &speech_bubbles,
                    time_secs: 0.0,
                };
                draw_bottom_right_minimap(ui.ctx(), &mut state, &mut actions);
            });
            output.textures_delta.clear();
            last_output = Some(output);
        }

        let controls_rect = ctx
            .memory(|m| m.area_rect(egui::Id::unique("bottom_right_controls")))
            .expect("bottom_right_controls area rect should exist");
        let minimap_rect = ctx
            .memory(|m| m.area_rect(egui::Id::unique("bottom_right_minimap")))
            .expect("bottom_right_minimap area rect should exist");

        // Controls panel must be vertical (taller than wide), right above the minimap, and flush right.
        assert!(
            controls_rect.height() > controls_rect.width(),
            "expected vertical controls stack, got {controls_rect:?}"
        );
        assert!(
            controls_rect.bottom() < minimap_rect.top(),
            "controls {controls_rect:?} should sit above minimap {minimap_rect:?}"
        );
        assert!(
            (controls_rect.right() - minimap_rect.right()).abs() <= 1.0,
            "controls {controls_rect:?} should align flush right with minimap {minimap_rect:?}"
        );

        // Verify all 7 button text shapes are stacked strictly top-to-bottom in a single column.
        let expected_labels = [
            "[C] ISO",
            "[U] HUM",
            "[X] TTS",
            "[G] SWARM",
            "[B] BOARD",
            "[O] CFO",
            "[N] +AGENT",
        ];
        let mut label_positions: Vec<(&str, Pos2)> = Vec::new();
        fn collect_texts<'a>(
            shape: &egui::epaint::Shape,
            expected: &[&'a str],
            out: &mut Vec<(&'a str, Pos2)>,
        ) {
            match shape {
                egui::epaint::Shape::Text(ts) => {
                    let txt = ts.galley.text();
                    if let Some(&m) = expected.iter().find(|&&e| e == txt) {
                        out.push((m, ts.pos));
                    }
                }
                egui::epaint::Shape::Vec(shapes) => {
                    for s in shapes {
                        collect_texts(s, expected, out);
                    }
                }
                _ => {}
            }
        }
        for clipped in &last_output.expect("output").shapes {
            collect_texts(&clipped.shape, &expected_labels, &mut label_positions);
        }
        assert_eq!(
            label_positions.len(),
            expected_labels.len(),
            "expected all 7 control button labels, got {label_positions:?}"
        );
        let first_x = label_positions[0].1.x;
        for (idx, (lbl, pos)) in label_positions.iter().enumerate() {
            assert_eq!(*lbl, expected_labels[idx]);
            assert!(
                (pos.x - first_x).abs() <= 1.0,
                "button {lbl} x={} misaligned with column x={first_x}",
                pos.x
            );
            if idx > 0 {
                let prev_y = label_positions[idx - 1].1.y;
                assert!(
                    pos.y > prev_y + 10.0,
                    "button {lbl} y={} should be stacked strictly below previous y={prev_y}",
                    pos.y
                );
            }
        }

        // Verify HUD exclusion rects fully cover both the vertical stack and the minimap
        // without blocking the vacated horizontal strip to the left of the minimap.
        let hud = build_hud_exclusion_rects(viewport_w, viewport_h, false, false);
        assert!(
            hud.iter().any(|r| r.contains_rect(controls_rect)),
            "HUD exclusions {hud:?} must fully contain controls_rect {controls_rect:?}"
        );
        assert!(
            hud.iter().any(|r| r.contains_rect(minimap_rect)),
            "HUD exclusions {hud:?} must fully contain minimap_rect {minimap_rect:?}"
        );
        let old_horizontal_spot = Pos2::new(viewport_w - 400.0, viewport_h - 190.0);
        assert!(
            hud.iter().all(|r| !r.contains(old_horizontal_spot)),
            "vacated horizontal bar space {old_horizontal_spot:?} should no longer be excluded"
        );
    }

    #[test]
    fn tts_mute_buttons_render_inside_exclusions_and_emit_toggle_action() {
        let viewport_w = 1440.0;
        let viewport_h = 810.0;
        let ctx = egui::Context::default();
        configure_retro_style(&ctx);

        let adapter_status = AdapterStatus::MockMode {
            reason: "test".to_string(),
        };
        let layout = OfficeLayout::default();
        let worker_sim = WorkerBreakSim::default();
        let player = PlayerState::new(layout.spawn_pos);
        let camera = OfficeCamera::default();
        let mut cfo_ui = CfoUiState::default();
        let mut kanban_ui = KanbanUiState::default();
        let mut term_ui = FullscreenTerminalUiState::default();
        let mut spawn_open = false;
        let mut spawn_name = String::new();
        let mut spawn_cmd = String::new();
        let mut spawn_host = String::new();
        let waveform_bars = [0.25_f32; 32];
        let speech_bubbles = HashMap::new();
        let kanban_snapshots = HashMap::new();

        fn find_label_center(shapes: &[egui::epaint::ClippedShape], target: &str) -> Option<Pos2> {
            fn walk(shape: &egui::epaint::Shape, target: &str) -> Option<Pos2> {
                match shape {
                    egui::epaint::Shape::Text(ts) => {
                        if ts.galley.text() == target {
                            let size = ts.galley.size();
                            return Some(Pos2::new(
                                ts.pos.x + size.x * 0.5,
                                ts.pos.y + size.y * 0.5,
                            ));
                        }
                        None
                    }
                    egui::epaint::Shape::Vec(v) => v.iter().find_map(|s| walk(s, target)),
                    _ => None,
                }
            }
            shapes.iter().find_map(|c| walk(&c.shape, target))
        }

        // First render both panels with TTS enabled and verify exclusion coverage + button labels.
        let mut last_shapes = Vec::new();
        for _ in 0..2 {
            let raw_input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    Pos2::ZERO,
                    Vec2::new(viewport_w, viewport_h),
                )),
                ..Default::default()
            };
            let mut actions = Vec::new();
            let mut output = ctx.run_ui(raw_input, |ui| {
                let mut state = HudState {
                    viewport_w,
                    viewport_h,
                    adapter_status: &adapter_status,
                    hosts: &[],
                    sessions: &[],
                    worker_sim: &worker_sim,
                    layout: &layout,
                    player: &player,
                    camera: &camera,
                    selected_agent_id: None,
                    selected_host: None,
                    selected_cubicle_slot: None,
                    selected_kanban_host: None,
                    selected_cfo_office: false,
                    inspect_open: false,
                    kanban_open: false,
                    cfo_open: false,
                    cfo_report: None,
                    cfo_ui: &mut cfo_ui,
                    kanban_snapshots: &kanban_snapshots,
                    kanban_snapshot: None,
                    kanban_selected_events: &[],
                    kanban_review_preview: None,
                    kanban_review_loading: false,
                    kanban_verify_running: false,
                    kanban_ui: &mut kanban_ui,
                    terminal_snapshot: None,
                    terminal_focused: false,
                    term_ui: &mut term_ui,
                    spawn_open: &mut spawn_open,
                    spawn_name: &mut spawn_name,
                    spawn_cmd: &mut spawn_cmd,
                    spawn_host: &mut spawn_host,
                    voice_state: VoiceState::Ready,
                    waveform_bars: &waveform_bars,
                    stt_backend: "mock",
                    tts_backend: "kittentts (local)",
                    hum_enabled: false,
                    tts_enabled: true,
                    swarm_enabled: true,
                    memo_toast: None,
                    speech_bubbles: &speech_bubbles,
                    time_secs: 0.0,
                };
                draw_bottom_left_voice_bar(ui.ctx(), &state, &mut actions);
                draw_bottom_right_minimap(ui.ctx(), &mut state, &mut actions);
            });
            output.textures_delta.clear();
            last_shapes = output.shapes;
        }

        let voice_rect = ctx
            .memory(|m| m.area_rect(egui::Id::unique("bottom_left_voice")))
            .expect("bottom_left_voice area rect should exist");
        let hud = build_hud_exclusion_rects(viewport_w, viewport_h, false, false);
        assert!(
            hud.iter().any(|r| r.contains_rect(voice_rect)),
            "HUD exclusions {hud:?} must fully contain bottom_left_voice rect {voice_rect:?}"
        );

        let voice_btn_pos = find_label_center(&last_shapes, "TTS: ON [X]")
            .expect("bottom-left voice bar should display TTS: ON [X] button");
        let stack_btn_pos = find_label_center(&last_shapes, "[X] TTS")
            .expect("bottom-right controls should display [X] TTS button");

        // Click the bottom-left voice bar mute button and verify HudAction::ToggleTts fires.
        for click_pos in [voice_btn_pos, stack_btn_pos] {
            let mut emitted = Vec::new();
            for pressed in [true, false] {
                let raw_input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        Pos2::ZERO,
                        Vec2::new(viewport_w, viewport_h),
                    )),
                    events: vec![
                        egui::Event::PointerMoved(click_pos),
                        egui::Event::PointerButton {
                            pos: click_pos,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                    ..Default::default()
                };
                let mut output = ctx.run_ui(raw_input, |ui| {
                    let mut state = HudState {
                        viewport_w,
                        viewport_h,
                        adapter_status: &adapter_status,
                        hosts: &[],
                        sessions: &[],
                        worker_sim: &worker_sim,
                        layout: &layout,
                        player: &player,
                        camera: &camera,
                        selected_agent_id: None,
                        selected_host: None,
                        selected_cubicle_slot: None,
                        selected_kanban_host: None,
                        selected_cfo_office: false,
                        inspect_open: false,
                        kanban_open: false,
                        cfo_open: false,
                        cfo_report: None,
                        cfo_ui: &mut cfo_ui,
                        kanban_snapshots: &kanban_snapshots,
                        kanban_snapshot: None,
                        kanban_selected_events: &[],
                        kanban_review_preview: None,
                        kanban_review_loading: false,
                        kanban_verify_running: false,
                        kanban_ui: &mut kanban_ui,
                        terminal_snapshot: None,
                        terminal_focused: false,
                        term_ui: &mut term_ui,
                        spawn_open: &mut spawn_open,
                        spawn_name: &mut spawn_name,
                        spawn_cmd: &mut spawn_cmd,
                        spawn_host: &mut spawn_host,
                        voice_state: VoiceState::Ready,
                        waveform_bars: &waveform_bars,
                        stt_backend: "mock",
                        tts_backend: "kittentts (local)",
                        hum_enabled: false,
                        tts_enabled: true,
                        swarm_enabled: true,
                        memo_toast: None,
                        speech_bubbles: &speech_bubbles,
                        time_secs: 0.0,
                    };
                    draw_bottom_left_voice_bar(ui.ctx(), &state, &mut emitted);
                    draw_bottom_right_minimap(ui.ctx(), &mut state, &mut emitted);
                });
                output.textures_delta.clear();
            }
            assert!(
                emitted.iter().any(|a| matches!(a, HudAction::ToggleTts)),
                "clicking mute button at {click_pos:?} should emit HudAction::ToggleTts, got {emitted:?}"
            );
        }

        // Render muted state and verify both buttons clearly reflect muted status.
        let raw_input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                Pos2::ZERO,
                Vec2::new(viewport_w, viewport_h),
            )),
            ..Default::default()
        };
        let mut actions = Vec::new();
        let mut output = ctx.run_ui(raw_input, |ui| {
            let mut state = HudState {
                viewport_w,
                viewport_h,
                adapter_status: &adapter_status,
                hosts: &[],
                sessions: &[],
                worker_sim: &worker_sim,
                layout: &layout,
                player: &player,
                camera: &camera,
                selected_agent_id: None,
                selected_host: None,
                selected_cubicle_slot: None,
                selected_kanban_host: None,
                selected_cfo_office: false,
                inspect_open: false,
                kanban_open: false,
                cfo_open: false,
                cfo_report: None,
                cfo_ui: &mut cfo_ui,
                kanban_snapshots: &kanban_snapshots,
                kanban_snapshot: None,
                kanban_selected_events: &[],
                kanban_review_preview: None,
                kanban_review_loading: false,
                kanban_verify_running: false,
                kanban_ui: &mut kanban_ui,
                terminal_snapshot: None,
                terminal_focused: false,
                term_ui: &mut term_ui,
                spawn_open: &mut spawn_open,
                spawn_name: &mut spawn_name,
                spawn_cmd: &mut spawn_cmd,
                spawn_host: &mut spawn_host,
                voice_state: VoiceState::Ready,
                waveform_bars: &waveform_bars,
                stt_backend: "mock",
                tts_backend: "kittentts (local)",
                hum_enabled: false,
                tts_enabled: false,
                swarm_enabled: true,
                memo_toast: None,
                speech_bubbles: &speech_bubbles,
                time_secs: 0.0,
            };
            draw_bottom_left_voice_bar(ui.ctx(), &state, &mut actions);
            draw_bottom_right_minimap(ui.ctx(), &mut state, &mut actions);
        });
        output.textures_delta.clear();
        assert!(
            find_label_center(&output.shapes, "TTS MUTE [X]").is_some(),
            "muted voice bar should show TTS MUTE [X]"
        );
        assert!(
            find_label_center(&output.shapes, "[X] TTS MUTE").is_some(),
            "muted controls stack should show [X] TTS MUTE"
        );
    }

    #[test]
    fn memo_toast_scales_with_viewport_and_expands_after_short_messages() {
        let ctx = egui::Context::default();
        configure_retro_style(&ctx);

        // Verify responsive max width across common viewport sizes.
        assert!(
            memo_toast_max_width(1920.0) > 850.0 && memo_toast_max_width(1920.0) <= 920.0,
            "1080p max width should be ~46% of screen (~883px), got {}",
            memo_toast_max_width(1920.0)
        );
        assert!(
            memo_toast_max_width(1920.0) > memo_toast_max_width(1440.0),
            "1080p toast max width should be wider than 1440px"
        );
        assert!(
            memo_toast_max_width(1440.0) > memo_toast_max_width(1280.0),
            "1440px toast max width should be wider than 1280px"
        );
        assert_eq!(memo_toast_max_width(2560.0), 960.0);
        assert!(memo_toast_max_width(300.0) <= 268.0);

        fn find_toast_frame_rect(shapes: &[egui::epaint::ClippedShape]) -> Option<egui::Rect> {
            fn walk(shape: &egui::epaint::Shape) -> Option<egui::Rect> {
                match shape {
                    egui::epaint::Shape::Rect(rs)
                        if rs.fill == BG_PANEL_DEEP && rs.stroke.color == COL_WORKING =>
                    {
                        Some(rs.rect)
                    }
                    egui::epaint::Shape::Vec(v) => v.iter().find_map(walk),
                    _ => None,
                }
            }
            shapes.iter().find_map(|c| walk(&c.shape))
        }

        fn render_toast_frames(
            ctx: &egui::Context,
            viewport_w: f32,
            viewport_h: f32,
            memo: &str,
            frames: usize,
        ) -> egui::Rect {
            let mut rect = None;
            for _ in 0..frames {
                let raw_input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        Pos2::ZERO,
                        Vec2::new(viewport_w, viewport_h),
                    )),
                    ..Default::default()
                };
                let mut output = ctx.run_ui(raw_input, |ui| {
                    draw_memo_toast(ui.ctx(), viewport_w, memo);
                });
                output.textures_delta.clear();
                rect = find_toast_frame_rect(&output.shapes);
            }
            rect.expect("memo toast frame rect should be painted")
        }

        // 1. Render a very short toast first (previously this permanently shrunk egui's Area).
        //    First two frames warm up egui's initial Area sizing pass.
        let short_rect = render_toast_frames(&ctx, 1920.0, 1080.0, "CAMERA MODE: ISO", 2);
        assert!(
            short_rect.width() < 220.0,
            "short toast should stay snugly fitted, got {short_rect:?}"
        );
        assert!(
            (short_rect.center().x - 960.0).abs() <= 1.5,
            "short toast should be horizontally centered at 960px, got {short_rect:?}"
        );

        // 2. Render every ambient memo on a single frame right after the short toast at both
        //    1440x810 and 1920x1080 — each must expand immediately and fit on a single line.
        for &(vw, vh) in &[(1440.0, 810.0), (1920.0, 1080.0)] {
            for seed in 0..6 {
                let ambient = mid_core::dialogue::pick_ambient_memo(seed);
                let rect = render_toast_frames(&ctx, vw, vh, ambient, 1);
                assert!(
                    rect.height() < 42.0,
                    "ambient memo {seed} ({ambient:?}) should fit on one line at {vw}x{vh}, got {rect:?}"
                );
                assert!(
                    (rect.center().x - vw * 0.5).abs() <= 1.5,
                    "ambient memo {seed} should stay centered at {vw}x{vh}, got {rect:?}"
                );
            }
        }

        // 3. Render a ~108-char toast at 1280x720 (wraps), then immediately maximize to 1920x1080
        //    on the next single frame — must expand to a single line clear of side HUD panels.
        let long_1080p = "MEMO: Quarterly synergy audit confirmed all 1080p executive banners now enjoy generous horizontal clearance.";
        let wrapped_720p = render_toast_frames(&ctx, 1280.0, 720.0, long_1080p, 1);
        assert!(
            wrapped_720p.width() <= memo_toast_max_width(1280.0) + 2.0,
            "720p toast should respect 1280px max width, got {wrapped_720p:?}"
        );
        assert!(
            wrapped_720p.height() > 42.0,
            "108-char toast should wrap cleanly at 1280px, got {wrapped_720p:?}"
        );

        let long_rect = render_toast_frames(&ctx, 1920.0, 1080.0, long_1080p, 1);
        assert!(
            long_rect.width() > 740.0 && long_rect.width() <= memo_toast_max_width(1920.0) + 2.0,
            "long toast should use wider 1080p budget cleanly, got {long_rect:?}"
        );
        assert!(
            long_rect.height() < 42.0,
            "~108-char toast should fit on one line on a maximized 1080p monitor, got {long_rect:?}"
        );
        assert!(
            (long_rect.center().x - 960.0).abs() <= 1.5,
            "1080p toast should stay horizontally centered on resize frame, got {long_rect:?}"
        );
        assert!(
            long_rect.left() > 476.0 && long_rect.right() < 1920.0 - 296.0,
            "1080p toast {long_rect:?} must stay clear of top-left and top-right HUD panels"
        );

        // 4. Verify an extra-long toast wraps cleanly inside the max width instead of overflowing.
        let huge = "FACILITIES NOTICE: ".to_string() + &"Please remain compliant and productive. ".repeat(5);
        let huge_rect = render_toast_frames(&ctx, 1920.0, 1080.0, &huge, 1);
        assert!(
            huge_rect.width() <= memo_toast_max_width(1920.0) + 2.0,
            "extra-long toast should cap at memo_toast_max_width, got {huge_rect:?}"
        );
        assert!(
            huge_rect.height() > 42.0,
            "extra-long toast should wrap cleanly onto multiple lines, got {huge_rect:?}"
        );
        assert!(
            (huge_rect.center().x - 960.0).abs() <= 1.5,
            "wrapped toast should remain horizontally centered, got {huge_rect:?}"
        );

        // 5. Verify HUD exclusion rect covers the single-line toast at 1080p.
        let hud_1080p = build_hud_exclusion_rects(1920.0, 1080.0, true, true);
        assert!(
            hud_1080p.iter().any(|r| r.contains_rect(long_rect)),
            "HUD exclusions {hud_1080p:?} must contain 1080p toast rect {long_rect:?}"
        );
    }
}
