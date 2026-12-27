use crate::camera::{CameraMode, OfficeCamera};
use egui::{
    Align2, Color32, Context, CornerRadius, FontId, Frame, Margin, Pos2, Rect, RichText, Stroke,
    StrokeKind, Vec2,
};
use glam::Vec3;
use mid_core::{
    AdapterStatus, AgentCounts, AgentSession, AgentState, HostInfo, OfficeLayout, PlayerState,
};
use mid_term::{Cell, Rgb};
use mid_voice::VoiceState;
use std::collections::HashMap;

/// Snapshot of the active VT500/Ghostty-compatible terminal viewport for lock-free egui rendering.
#[derive(Debug, Clone)]
pub struct TerminalRenderSnapshot {
    pub cols: usize,
    pub rows: usize,
    pub lines: Vec<Vec<Cell>>,
    pub cursor: (usize, usize, bool),
    pub default_bg: Rgb,
    pub scroll_offset: usize,
    pub max_scroll_offset: usize,
    pub is_live_stream: bool,
    pub is_swarm_feed: bool,
    pub is_alt_screen: bool,
    pub title: String,
}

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
    ForceSend { agent_id: String, text: String },
    AssignTask { agent_id: String, text: String },
    SendTerminalKeys { agent_id: String, keys: Vec<String> },
    SetTerminalFocus(bool),
    ScrollTerminal(i32),
    InterruptAgent(String),
    RefreshTerminal(String),
    ToggleVoicePtt,
    ToggleCamera,
    TogglePs1Mode,
    ToggleHum,
    ToggleSwarm,
    ToggleAdapterMode,
    OpenSpawnModal { host: Option<String> },
    SpawnNewAgent {
        name: String,
        command: String,
        host: Option<String>,
    },
    SpeakSummary(String),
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
    pub layout: &'a OfficeLayout,
    pub player: &'a PlayerState,
    pub camera: &'a OfficeCamera,
    pub selected_agent_id: Option<&'a str>,
    pub selected_host: Option<&'a str>,
    pub selected_cubicle_slot: Option<usize>,
    pub inspect_open: bool,
    pub terminal_snapshot: Option<&'a TerminalRenderSnapshot>,
    pub terminal_focused: bool,
    pub executive_summary: &'a str,
    pub task_input: &'a mut String,
    pub spawn_open: &'a mut bool,
    pub spawn_name: &'a mut String,
    pub spawn_cmd: &'a mut String,
    pub spawn_host: &'a mut String,
    pub voice_state: VoiceState,
    pub waveform_bars: &'a [f32; 32],
    pub stt_backend: &'a str,
    pub tts_backend: &'a str,
    pub helper_backend: &'a str,
    pub ps1_mode: bool,
    pub hum_enabled: bool,
    pub swarm_enabled: bool,
    pub memo_toast: Option<&'a str>,
    pub speech_bubbles: &'a HashMap<String, SpeechBubble>,
    pub time_secs: f32,
}

// Retro corporate-terminal HUD color palette (Severance / 90s CRT-slate).
const BG_PANEL: Color32 = from_rgba_unmultiplied_const(15, 22, 28, 238);
const BG_PANEL_DEEP: Color32 = from_rgba_unmultiplied_const(11, 17, 22, 246);
const BG_PANEL_OPAQUE: Color32 = Color32::from_rgb(11, 17, 22);
const CRT_BEZEL_BG: Color32 = Color32::from_rgb(11, 17, 22);
const BORDER_SLATE: Color32 = Color32::from_rgb(92, 118, 128);
const TEXT_PRIMARY: Color32 = Color32::from_rgb(232, 240, 236);
const TEXT_MUTED: Color32 = Color32::from_rgb(156, 176, 178);
const COL_WORKING: Color32 = Color32::from_rgb(242, 194, 78);
const COL_BLOCKED: Color32 = Color32::from_rgb(238, 86, 76);
const COL_IDLE: Color32 = Color32::from_rgb(82, 224, 134);
const COL_PHOSPHOR: Color32 = Color32::from_rgb(126, 246, 168);
const COL_SWARM: Color32 = Color32::from_rgb(176, 132, 248);
const COL_SWARM_SOFT: Color32 = Color32::from_rgb(206, 178, 255);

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

fn rgb_to_color32(rgb: Rgb) -> Color32 {
    Color32::from_rgb(rgb.r, rgb.g, rgb.b)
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
    let counts = AgentCounts::from_sessions(state.sessions);

    // 1. Floating World-Space Host Pod Banners (clickable to select a host/machine).
    draw_host_pod_banners(ctx, state, &mut actions);

    // 2. Diegetic World-Space Cubicle Agent Labels + Speech Bubbles.
    draw_world_labels(ctx, state, &mut actions);

    // 3. Top-Left Main Status Header (`MidMngmnt v1.0.0`, `herdr-core // ...`, hosts, live counts).
    draw_top_left_header(ctx, state, counts, &mut actions);

    // 4. Top-Right Manager Context Action Menu (when inspect panel is closed and an agent or host is selected).
    if !state.inspect_open {
        draw_top_right_action_menu(ctx, state, &mut actions);
    }

    // 4. Top-Center Deadpan Memo Toast.
    if let Some(memo) = state.memo_toast {
        egui::Area::new(egui::Id::unique("memo_toast"))
            .fade_in(false)
            .anchor(Align2::CENTER_TOP, Vec2::new(0.0, 14.0))
            .show(ctx, |ui| {
                Frame::new()
                    .fill(BG_PANEL_DEEP)
                    .stroke(Stroke::new(1.2, COL_WORKING))
                    .corner_radius(CornerRadius::same(2))
                    .inner_margin(Margin::symmetric(14, 7))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(memo)
                                .font(FontId::monospace(12.5))
                                .color(Color32::from_rgb(240, 224, 174)),
                        );
                    });
            });
    }

    // 5. Bottom-Left Local Voice Interaction Indicator + Live Waveform.
    draw_bottom_left_voice_bar(ctx, state, &mut actions);

    // 6. Bottom-Right Dynamic Auto-Scaling Isometric Minimap + Quick Toggles.
    draw_bottom_right_minimap(ctx, state, &mut actions);

    // 7. `[E] INSPECT` Deadpan Personnel File & Real VT500/Ghostty CRT Terminal Overlay.
    if state.inspect_open {
        draw_inspect_panel(ctx, state, &mut actions);
    }

    // 8. Optional New Terminal Spawn Modal.
    if *state.spawn_open {
        draw_spawn_modal(ctx, state, &mut actions);
    }

    actions
}

fn draw_host_pod_banners(ctx: &Context, state: &HudState<'_>, actions: &mut Vec<HudAction>) {
    // Collect projected agent nameplate positions so pod banners never collide with them.
    let agent_anchors: Vec<Pos2> = state
        .sessions
        .iter()
        .filter_map(|a| {
            let slot = state.layout.cubicle_for_slot(a.cubicle_slot);
            state
                .camera
                .world_to_screen(slot.label_anchor, state.viewport_w, state.viewport_h)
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
        // Anchor the host pod banner along the pod's open front aisle edge (`+Z`) so it sits
        // cleanly on the open corridor facing the isometric camera without obscuring nameplates.
        let world_anchor = Vec3::new(
            pod.sign_pos.x,
            0.06,
            pod.bounds.max_z + 0.34,
        );
        let Some(screen_pos) =
            state
                .camera
                .world_to_screen(world_anchor, state.viewport_w, state.viewport_h)
        else {
            continue;
        };

        if screen_pos.x < 60.0
            || screen_pos.x > state.viewport_w - 60.0
            || screen_pos.y < 18.0
            || screen_pos.y > state.viewport_h - 60.0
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

        // Nudge slightly down if close to any projected agent nameplate.
        let mut y = screen_pos.y - 10.0;
        for ap in &agent_anchors {
            if (ap.x - screen_pos.x).abs() < 110.0 && (ap.y - y).abs() < 34.0 {
                y = ap.y + 34.0;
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
                    });
                });
        });
}

fn draw_world_labels(ctx: &Context, state: &HudState<'_>, actions: &mut Vec<HudAction>) {
    let inspect_left = if state.inspect_open {
        let pw = (state.viewport_w - 40.0).clamp(480.0, 620.0);
        state.viewport_w - pw - 42.0
    } else {
        state.viewport_w + 100.0
    };

    for agent in state.sessions {
        let slot = state.layout.cubicle_for_slot(agent.cubicle_slot);
        let Some(screen_pos) =
            state
                .camera
                .world_to_screen(slot.label_anchor, state.viewport_w, state.viewport_h)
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

        let is_selected = state.selected_agent_id == Some(agent.id.as_str());
        let (border_col, badge_col) = match agent.state {
            AgentState::Working => (COL_WORKING, COL_WORKING),
            AgentState::Blocked => (COL_BLOCKED, COL_BLOCKED),
            AgentState::Idle => (COL_IDLE, COL_IDLE),
        };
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
            .fixed_pos(Pos2::new(screen_pos.x - 76.0, screen_pos.y - 46.0))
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
                                    RichText::new(agent.state.badge_text())
                                        .font(FontId::monospace(10.5))
                                        .strong()
                                        .color(badge_col),
                                );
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

        // Deadpan speech bubble above the label when an agent replies!
        if let Some(bubble) = state.speech_bubbles.get(&agent.id) {
            egui::Area::new(egui::Id::unique(("speech_bubble", &agent.id)))
                .fade_in(false)
                .fixed_pos(Pos2::new(
                    (screen_pos.x - 115.0).clamp(16.0, state.viewport_w - 250.0),
                    (screen_pos.y - 88.0).max(88.0),
                ))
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
}

/// Top-Right Manager Context Action Menu anchored cleanly in the non-overlapping top-right corner
/// (the same corner expanded by `inspect_overlay` when `[E] INSPECT` is opened).
fn draw_top_right_action_menu(
    ctx: &Context,
    state: &HudState<'_>,
    actions: &mut Vec<HudAction>,
) {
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
                        } else if !connected {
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

                    // Crisp 32-bar animated audio waveform.
                    let (rect, _) =
                        ui.allocate_exact_size(Vec2::new(280.0, 26.0), egui::Sense::hover());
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
                        } else {
                            Color32::from_rgb(154, 186, 182)
                        };
                        painter.line_segment(
                            [Pos2::new(x, mid_y - half_h), Pos2::new(x, mid_y + half_h)],
                            Stroke::new(2.2, col),
                        );
                    }

                    ui.add_space(2.0);
                    ui.label(
                        RichText::new(format!(
                            "STT: {} | TTS: {}",
                            state.stt_backend, state.tts_backend
                        ))
                        .font(FontId::monospace(9.5))
                        .color(TEXT_MUTED),
                    );
                });
        });
}

fn draw_bottom_right_minimap(
    ctx: &Context,
    state: &mut HudState<'_>,
    actions: &mut Vec<HudAction>,
) {
    // Compact control toggles bar right above the minimap (left-to-right, flush right).
    egui::Area::new(egui::Id::unique("bottom_right_controls"))
        .fade_in(false)
        .anchor(Align2::RIGHT_BOTTOM, Vec2::new(-16.0, -168.0))
        .show(ctx, |ui| {
            Frame::new()
                .fill(BG_PANEL)
                .stroke(Stroke::new(1.1, BORDER_SLATE))
                .corner_radius(CornerRadius::same(2))
                .inner_margin(Margin::symmetric(8, 4))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        if small_btn(
                            ui,
                            &format!("[C] {}", state.camera.mode.label()),
                            state.camera.mode == CameraMode::ChaseThirdPerson,
                        ) {
                            actions.push(HudAction::ToggleCamera);
                        }
                        if small_btn(ui, "[P] PS1", state.ps1_mode) {
                            actions.push(HudAction::TogglePs1Mode);
                        }
                        if small_btn(ui, "[U] HUM", state.hum_enabled) {
                            actions.push(HudAction::ToggleHum);
                        }
                        if small_btn_accent(ui, "[G] SWARM", state.swarm_enabled, COL_SWARM) {
                            actions.push(HudAction::ToggleSwarm);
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

                        // Auto-scale diamond isometric projection dynamically to `layout.min_x..max_x`
                        // and `layout.min_z..max_z` so expanded multi-host offices always fit neatly!
                        let raw_corners = [
                            (state.layout.min_x, state.layout.min_z),
                            (state.layout.max_x, state.layout.min_z),
                            (state.layout.max_x, state.layout.max_z),
                            (state.layout.min_x, state.layout.max_z),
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

                        // Office floor diamond polygon
                        let corners = [
                            project_iso(state.layout.min_x, state.layout.min_z),
                            project_iso(state.layout.max_x, state.layout.min_z),
                            project_iso(state.layout.max_x, state.layout.max_z),
                            project_iso(state.layout.min_x, state.layout.max_z),
                        ];
                        painter.add(egui::Shape::convex_polygon(
                            corners.to_vec(),
                            Color32::from_rgb(46, 58, 56),
                            Stroke::new(1.2, Color32::from_rgb(120, 138, 134)),
                        ));

                        // Break room floor diamond
                        let br = state.layout.break_room_bounds;
                        let br_pts = [
                            project_iso(br.min_x, br.min_z),
                            project_iso(br.max_x, br.min_z),
                            project_iso(br.max_x, br.max_z),
                            project_iso(br.min_x, br.max_z),
                        ];
                        painter.add(egui::Shape::convex_polygon(
                            br_pts.to_vec(),
                            Color32::from_rgb(84, 82, 74),
                            Stroke::new(0.8, Color32::from_rgb(138, 138, 128)),
                        ));

                        // Host Pod outlines tinted with each pod's accent color (violet for Antigravity swarms)!
                        for pod in &state.layout.host_pods {
                            let b = pod.bounds;
                            let pod_pts = [
                                project_iso(b.min_x, b.min_z),
                                project_iso(b.max_x, b.min_z),
                                project_iso(b.max_x, b.max_z),
                                project_iso(b.min_x, b.max_z),
                            ];
                            let is_swarm_pod = mid_core::is_swarm_host_name(&pod.host_name);
                            let is_selected_pod =
                                state.selected_host == Some(pod.host_name.as_str());
                            let accent = if is_swarm_pod {
                                COL_SWARM
                            } else {
                                accent_to_color32(pod.accent_color)
                            };
                            let fill = Color32::from_rgba_unmultiplied(
                                accent.r(),
                                accent.g(),
                                accent.b(),
                                if is_selected_pod {
                                    78
                                } else if is_swarm_pod {
                                    44
                                } else {
                                    28
                                },
                            );
                            painter.add(egui::Shape::convex_polygon(
                                pod_pts.to_vec(),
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
                            ));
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

                        // Agent status dots
                        for agent in state.sessions {
                            let slot = state.layout.cubicle_for_slot(agent.cubicle_slot);
                            let p = project_iso(slot.center.x, slot.center.z);
                            let col = match agent.state {
                                AgentState::Working => COL_WORKING,
                                AgentState::Blocked => COL_BLOCKED,
                                AgentState::Idle => COL_IDLE,
                            };
                            let is_sel = state.selected_agent_id == Some(agent.id.as_str());
                            if is_sel {
                                let r = 5.8 + (state.time_secs * 5.0).sin() * 1.0;
                                painter.circle_stroke(p, r, Stroke::new(1.4, col));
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
                                "FLOOR 04 // {} POD{}",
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

                        // Clicking near an agent dot selects them; otherwise clicking inside a HostPod selects that host!
                        if resp.clicked()
                            && let Some(pos) = resp.interact_pointer_pos()
                        {
                            let mut best: Option<(&str, f32)> = None;
                            for agent in state.sessions {
                                let slot = state.layout.cubicle_for_slot(agent.cubicle_slot);
                                let ap = project_iso(slot.center.x, slot.center.z);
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
                                if let Some(pod) = state.layout.host_pods.iter().find(|p| {
                                    wx >= p.bounds.min_x
                                        && wx <= p.bounds.max_x
                                        && wz >= p.bounds.min_z
                                        && wz <= p.bounds.max_z
                                }) {
                                    actions.push(HudAction::SelectHost {
                                        host_name: pod.host_name.clone(),
                                        cubicle_slot: None,
                                    });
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

fn draw_inspect_panel(ctx: &Context, state: &mut HudState<'_>, actions: &mut Vec<HudAction>) {
    let Some(sel_id) = state.selected_agent_id else {
        return;
    };
    let Some(agent) = state.sessions.iter().find(|a| a.id == sel_id).cloned() else {
        return;
    };

    let is_swarm = agent.is_swarm();
    let state_col = match agent.state {
        AgentState::Working => COL_WORKING,
        AgentState::Blocked => COL_BLOCKED,
        AgentState::Idle => COL_IDLE,
    };
    let host_col = if is_swarm {
        COL_SWARM
    } else {
        state
            .layout
            .pod_for_host(&agent.host)
            .map(|p| accent_to_color32(p.accent_color))
            .unwrap_or(COL_PHOSPHOR)
    };
    let panel_width = (state.viewport_w - 40.0).clamp(480.0, 620.0);

    egui::Area::new(egui::Id::unique("inspect_overlay"))
        .fade_in(false)
        .anchor(Align2::RIGHT_TOP, Vec2::new(-16.0, 14.0))
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            Frame::new()
                .fill(BG_PANEL_OPAQUE)
                .stroke(Stroke::new(1.8, if is_swarm { COL_SWARM } else { state_col }))
                .corner_radius(CornerRadius::same(3))
                .inner_margin(Margin::same(10))
                .show(ui, |ui| {
                    ui.set_width(panel_width);

                    // Header bar
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!("PERSONNEL FILE // {}", agent.display_name))
                                .font(FontId::monospace(13.5))
                                .strong()
                                .color(TEXT_PRIMARY),
                        );
                        if is_swarm {
                            ui.label(
                                RichText::new("[AG-SWARM]")
                                    .font(FontId::monospace(10.5))
                                    .strong()
                                    .color(COL_SWARM),
                            );
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .button(RichText::new("[ESC] CLOSE").font(FontId::monospace(11.0)))
                                .clicked()
                            {
                                actions.push(HudAction::CloseInspect);
                            }
                            ui.label(
                                RichText::new(agent.state.badge_text())
                                    .font(FontId::monospace(11.5))
                                    .strong()
                                    .color(state_col),
                            );
                        });
                    });

                    ui.separator();

                    // Metadata strip (Swarm metadata vs physical herdr-core host metadata)
                    if let Some((swarm_title, conv_id, model)) = agent.swarm_info() {
                        let short_conv: String = if conv_id.is_empty() {
                            "-".to_string()
                        } else {
                            conv_id.chars().take(8).collect()
                        };
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                RichText::new(format!("SWARM: {swarm_title}"))
                                    .font(FontId::monospace(11.0))
                                    .strong()
                                    .color(COL_SWARM),
                            );
                            ui.label(
                                RichText::new(format!(" | MODEL: {model} | CONV: {short_conv}"))
                                    .font(FontId::monospace(10.5))
                                    .color(COL_SWARM_SOFT),
                            );
                        });
                        ui.label(
                            RichText::new(format!(
                                "POD: {} | ADDR: {} | SEQ/TURN: #{}",
                                agent.host, agent.id, agent.turn
                            ))
                            .font(FontId::monospace(10.0))
                            .color(TEXT_MUTED),
                        );
                    } else {
                        ui.horizontal_wrapped(|ui| {
                            let host_kind = if agent.is_local_host { "LOCAL" } else { "REMOTE" };
                            ui.label(
                                RichText::new(format!("HOST: {} [{}]", agent.host, host_kind))
                                    .font(FontId::monospace(11.0))
                                    .strong()
                                    .color(host_col),
                            );
                            ui.label(
                                RichText::new(format!(
                                    " | ADDR: {} | PROC: {} | TURN: {}",
                                    agent.id, agent.foreground_app, agent.turn
                                ))
                                .font(FontId::monospace(10.5))
                                .color(TEXT_MUTED),
                            );
                        });
                        ui.label(
                            RichText::new(format!("CWD: {}", agent.cwd))
                                .font(FontId::monospace(10.5))
                                .color(TEXT_MUTED),
                        );
                    }

                    ui.add_space(5.0);

                    // Local Text Helper Corporate-Speak Executive Brief
                    Frame::new()
                        .fill(Color32::from_rgb(18, 28, 30))
                        .stroke(Stroke::new(1.0, Color32::from_rgb(76, 114, 102)))
                        .corner_radius(CornerRadius::same(2))
                        .inner_margin(Margin::same(7))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!(
                                        "LOCAL SUMMARY ({})",
                                        state.helper_backend
                                    ))
                                    .font(FontId::monospace(9.5))
                                    .color(COL_PHOSPHOR),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui
                                            .button(
                                                RichText::new("READ ALOUD")
                                                    .font(FontId::monospace(9.5)),
                                            )
                                            .clicked()
                                        {
                                            actions.push(HudAction::SpeakSummary(
                                                state.executive_summary.to_string(),
                                            ));
                                        }
                                    },
                                );
                            });
                            ui.label(
                                RichText::new(state.executive_summary)
                                    .font(FontId::monospace(11.0))
                                    .color(Color32::from_rgb(214, 232, 222)),
                            );
                        });

                    ui.add_space(6.0);

                    // VT500 / Ghostty-Compatible CRT Terminal Header Bar
                    let (badge_txt, badge_col, dims_txt, scroll_txt, title_txt) =
                        if let Some(snap) = state.terminal_snapshot {
                            let (bt, bc) = if is_swarm || snap.is_swarm_feed {
                                ("VT500 // SWARM FEED", COL_SWARM)
                            } else if snap.is_live_stream {
                                ("VT500 // LIVE STREAM", COL_IDLE)
                            } else {
                                ("VT500 // SNAPSHOT", COL_WORKING)
                            };
                            let alt_tag = if snap.is_alt_screen { " ALT" } else { "" };
                            let dims = format!("{}x{}{}", snap.cols, snap.rows, alt_tag);
                            let sc = if snap.scroll_offset > 0 {
                                format!("SCROLL -{}", snap.scroll_offset)
                            } else if snap.max_scroll_offset > 0 {
                                format!("HISTORY {}", snap.max_scroll_offset)
                            } else {
                                String::new()
                            };
                            (bt, bc, dims, sc, snap.title.as_str())
                        } else if is_swarm {
                            (
                                "VT500 // SWARM FEED",
                                COL_SWARM,
                                "90x24".to_string(),
                                String::new(),
                                "",
                            )
                        } else {
                            (
                                "VT500 // STANDBY",
                                TEXT_MUTED,
                                "90x24".to_string(),
                                String::new(),
                                "",
                            )
                        };

                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(badge_txt)
                                .font(FontId::monospace(10.0))
                                .strong()
                                .color(badge_col),
                        );
                        ui.label(
                            RichText::new(format!(" {dims_txt}"))
                                .font(FontId::monospace(9.5))
                                .color(TEXT_MUTED),
                        );
                        if !title_txt.is_empty() {
                            let short: String = title_txt.chars().take(24).collect();
                            ui.label(
                                RichText::new(format!(" | {short}"))
                                    .font(FontId::monospace(9.5))
                                    .color(TEXT_MUTED),
                            );
                        }
                        if !scroll_txt.is_empty() {
                            ui.label(
                                RichText::new(format!(" | {scroll_txt}"))
                                    .font(FontId::monospace(9.5))
                                    .color(COL_PHOSPHOR),
                            );
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if is_swarm {
                                ui.label(
                                    RichText::new("OBSERVE-ONLY")
                                        .font(FontId::monospace(9.5))
                                        .strong()
                                        .color(COL_SWARM_SOFT),
                                );
                            } else if small_btn(
                                ui,
                                if state.terminal_focused {
                                    "KB: LIVE [ESC REL]"
                                } else {
                                    "KB: CLICK TO TYPE"
                                },
                                state.terminal_focused,
                            ) {
                                actions.push(HudAction::SetTerminalFocus(!state.terminal_focused));
                            }
                        });
                    });

                    ui.add_space(2.0);

                    // Real Cell-Grid Retro CRT Terminal Painter (#0b1116 bezel)
                    draw_crt_cell_grid(
                        ui,
                        state.terminal_snapshot,
                        state.terminal_focused && !is_swarm,
                        is_swarm,
                        state.time_secs,
                        panel_width - 4.0,
                        actions,
                    );

                    ui.add_space(5.0);

                    if is_swarm {
                        // Clean deadpan read-only bar for observed Antigravity swarm workers.
                        Frame::new()
                            .fill(Color32::from_rgb(22, 18, 34))
                            .stroke(Stroke::new(1.1, COL_SWARM))
                            .corner_radius(CornerRadius::same(2))
                            .inner_margin(Margin::symmetric(8, 6))
                            .show(ui, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new("[R] REFRESH")
                                                    .font(FontId::monospace(10.5))
                                                    .strong()
                                                    .color(COL_SWARM_SOFT),
                                            )
                                            .fill(Color32::from_rgb(34, 26, 54))
                                            .stroke(Stroke::new(1.0, COL_SWARM)),
                                        )
                                        .clicked()
                                    {
                                        actions.push(HudAction::RefreshTerminal(agent.id.clone()));
                                    }
                                    ui.label(
                                        RichText::new(
                                            "OBSERVED ANTIGRAVITY SWARM WORKER (READ-ONLY) // Steer via coordinator chat",
                                        )
                                        .font(FontId::monospace(10.0))
                                        .color(COL_SWARM_SOFT),
                                    );
                                });
                            });
                    } else {
                        // Quick Special-Key Buttons (via `send_keys`)
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                RichText::new("KEYS:")
                                    .font(FontId::monospace(10.0))
                                    .color(TEXT_MUTED),
                            );
                            for &(lbl, key_name) in &[
                                ("ESC", "esc"),
                                ("CTRL+C", "ctrl+c"),
                                ("ENTER", "enter"),
                                ("Y", "y"),
                                ("N", "n"),
                                ("UP", "up"),
                                ("DOWN", "down"),
                            ] {
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new(lbl)
                                                .font(FontId::monospace(10.0))
                                                .color(TEXT_PRIMARY),
                                        )
                                        .fill(Color32::from_rgb(20, 30, 36))
                                        .stroke(Stroke::new(0.9, BORDER_SLATE)),
                                    )
                                    .clicked()
                                {
                                    actions.push(HudAction::SendTerminalKeys {
                                        agent_id: agent.id.clone(),
                                        keys: vec![key_name.to_string()],
                                    });
                                }
                            }
                        });

                        ui.add_space(5.0);

                        // Action Buttons Row
                        ui.horizontal(|ui| {
                            if ui
                                .button(
                                    RichText::new("[H] HURRY UP")
                                        .font(FontId::monospace(11.0))
                                        .color(COL_WORKING),
                                )
                                .clicked()
                            {
                                actions.push(HudAction::HurryUp(agent.id.clone()));
                            }

                            if agent.state == AgentState::Blocked
                                && ui
                                    .button(
                                        RichText::new("[F] FORCE APPROVE (Y)")
                                            .font(FontId::monospace(11.0))
                                            .color(COL_BLOCKED),
                                    )
                                    .clicked()
                            {
                                actions.push(HudAction::ForceSend {
                                    agent_id: agent.id.clone(),
                                    text: "y".to_string(),
                                });
                            }

                            if ui
                                .button(
                                    RichText::new("[K] INTERRUPT")
                                        .font(FontId::monospace(11.0))
                                        .color(TEXT_MUTED),
                                )
                                .clicked()
                            {
                                actions.push(HudAction::InterruptAgent(agent.id.clone()));
                            }

                            if ui
                                .button(RichText::new("[R] REFRESH").font(FontId::monospace(11.0)))
                                .clicked()
                            {
                                actions.push(HudAction::RefreshTerminal(agent.id.clone()));
                            }
                        });

                        ui.add_space(6.0);
                        ui.label(
                            RichText::new("ASSIGN DIRECTIVE -> TERMINAL STDIN:")
                                .font(FontId::monospace(10.0))
                                .color(TEXT_MUTED),
                        );
                        ui.horizontal(|ui| {
                            let input_w = (panel_width - 122.0).max(240.0);
                            let edit = ui.add(
                                egui::TextEdit::singleline(state.task_input)
                                    .desired_width(input_w)
                                    .font(FontId::monospace(11.5))
                                    .hint_text("Type a task or press [V] to dictate..."),
                            );
                            if edit.gained_focus() && state.terminal_focused {
                                actions.push(HudAction::SetTerminalFocus(false));
                            }
                            let enter_pressed =
                                edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                            let send_clicked = ui
                                .button(
                                    RichText::new("SEND")
                                        .font(FontId::monospace(11.5))
                                        .strong()
                                        .color(COL_IDLE),
                                )
                                .clicked();
                            if ui
                                .button(
                                    RichText::new("[V]")
                                        .font(FontId::monospace(11.5))
                                        .color(COL_PHOSPHOR),
                                )
                                .clicked()
                            {
                                actions.push(HudAction::ToggleVoicePtt);
                            }
                            if (enter_pressed || send_clicked) && !state.task_input.trim().is_empty()
                            {
                                let text = state.task_input.trim().to_string();
                                state.task_input.clear();
                                actions.push(HudAction::AssignTask {
                                    agent_id: agent.id.clone(),
                                    text,
                                });
                            }
                        });
                    }
                });
        });
}

/// Crisp cell-grid retro CRT terminal painter rendering exact per-cell RGB `fg` & `bg`,
/// bold/dim/underline attributes, scrollback, and a blinking block/outline cursor.
fn draw_crt_cell_grid(
    ui: &mut egui::Ui,
    snapshot: Option<&TerminalRenderSnapshot>,
    terminal_focused: bool,
    read_only: bool,
    time_secs: f32,
    avail_width: f32,
    actions: &mut Vec<HudAction>,
) {
    let bezel_stroke = if read_only {
        Stroke::new(1.4, Color32::from_rgb(112, 82, 168))
    } else if terminal_focused {
        Stroke::new(1.8, COL_PHOSPHOR)
    } else {
        Stroke::new(1.3, Color32::from_rgb(56, 92, 74))
    };

    Frame::new()
        .fill(CRT_BEZEL_BG)
        .stroke(bezel_stroke)
        .corner_radius(CornerRadius::same(3))
        .inner_margin(Margin::same(6))
        .show(ui, |ui| {
            let Some(snap) = snapshot else {
                let (rect, _) = ui.allocate_exact_size(
                    Vec2::new((avail_width - 14.0).max(320.0), 220.0),
                    egui::Sense::hover(),
                );
                ui.painter().text(
                    rect.center(),
                    Align2::CENTER_CENTER,
                    if read_only {
                        "(loading Antigravity swarm feed...)"
                    } else {
                        "(attaching to terminal stream...)"
                    },
                    FontId::monospace(11.0),
                    TEXT_MUTED,
                );
                return;
            };

            let cols = snap.cols.max(1);
            let rows = snap.rows.max(1);
            let inner_w = (avail_width - 14.0).max(320.0);

            // Pick a monospace font size that fits all `cols` neatly inside the CRT bezel.
            let mut font_size = 10.5f32;
            let mut font_id = FontId::monospace(font_size);
            let probe = ui.painter().layout_no_wrap("M".to_string(), font_id.clone(), Color32::WHITE);
            let base_char_w = probe.size().x.max(5.0);
            if base_char_w * cols as f32 > inner_w {
                font_size = (font_size * (inner_w / (base_char_w * cols as f32))).clamp(7.5, 10.5);
                font_id = FontId::monospace(font_size);
            }
            let metrics = ui.painter().layout_no_wrap("M".to_string(), font_id.clone(), Color32::WHITE);
            let cell_w = metrics.size().x.max(4.4);
            let cell_h = (metrics.size().y * 1.08).max(10.0);

            // Fit rows cleanly within a crisp CRT height (extra vertical room for read-only swarm feeds).
            let visible_rows = if read_only { rows.min(24) } else { rows.min(20) };
            let total_h = if read_only {
                (visible_rows as f32 * cell_h).clamp(210.0, 310.0)
            } else {
                (visible_rows as f32 * cell_h).clamp(180.0, 248.0)
            };
            let (rect, resp) =
                ui.allocate_exact_size(Vec2::new(inner_w, total_h), egui::Sense::click());

            if !read_only {
                if resp.clicked() {
                    actions.push(HudAction::SetTerminalFocus(true));
                } else if resp.clicked_elsewhere() && terminal_focused {
                    actions.push(HudAction::SetTerminalFocus(false));
                }
            }

            if resp.hovered() {
                let scroll_y = ui.input(|i| i.smooth_scroll_delta.y);
                if scroll_y.abs() > 0.5 {
                    let lines_delta = if scroll_y > 0.0 { 3 } else { -3 };
                    actions.push(HudAction::ScrollTerminal(lines_delta));
                }
            }

            let painter = ui.painter_at(rect);
            let default_bg_c = rgb_to_color32(snap.default_bg);
            painter.rect_filled(rect, CornerRadius::ZERO, default_bg_c);

            // Keep top lines visible when terminal isn't full yet; follow active content/cursor
            // downward when a remote PTY has more rows than the CRT display window.
            let last_content_row = snap
                .lines
                .iter()
                .rposition(|row| row.iter().any(|c| c.ch != ' '))
                .unwrap_or(0)
                .max(snap.cursor.1);
            let row_start = if snap.lines.len() > visible_rows && last_content_row >= visible_rows {
                (last_content_row + 1)
                    .saturating_sub(visible_rows)
                    .min(snap.lines.len() - visible_rows)
            } else {
                0
            };

            let (cur_col, cur_row, cur_vis) = snap.cursor;
            let cursor_blink_on = (time_secs * 2.4).sin() >= -0.25;

            for (draw_r, row) in snap.lines.iter().skip(row_start).take(visible_rows).enumerate() {
                let abs_r = row_start + draw_r;
                let y = rect.top() + draw_r as f32 * cell_h;

                // Pass 1: Non-default cell background rectangles (merged into horizontal spans).
                let mut c = 0usize;
                while c < row.len().min(cols) {
                    let (_, bg) = row[c].effective_colors();
                    if bg == snap.default_bg {
                        c += 1;
                        continue;
                    }
                    let start_c = c;
                    while c < row.len().min(cols) && row[c].effective_colors().1 == bg {
                        c += 1;
                    }
                    let bg_rect = Rect::from_min_size(
                        Pos2::new(rect.left() + start_c as f32 * cell_w, y),
                        Vec2::new((c - start_c) as f32 * cell_w + 0.5, cell_h + 0.3),
                    );
                    painter.rect_filled(bg_rect, CornerRadius::ZERO, rgb_to_color32(bg));
                }

                // Pass 2: Contiguous foreground text runs + underline strokes.
                let mut run_start = 0usize;
                let mut run_text = String::new();
                let mut run_fg = Color32::TRANSPARENT;
                let mut run_bold = false;
                let mut run_underline = false;

                let flush_run = |painter: &egui::Painter,
                                 start_col: usize,
                                 text: &mut String,
                                 fg: Color32,
                                 bold: bool,
                                 underline: bool| {
                    if text.is_empty() {
                        return;
                    }
                    let x = rect.left() + start_col as f32 * cell_w;
                    let draw_col = if bold { brighten_color(fg) } else { fg };
                    painter.text(Pos2::new(x, y), Align2::LEFT_TOP, text.as_str(), font_id.clone(), draw_col);
                    if bold {
                        // Subtle 0.45px horizontal weight boost for crisp monospace bold.
                        painter.text(
                            Pos2::new(x + 0.45, y),
                            Align2::LEFT_TOP,
                            text.as_str(),
                            font_id.clone(),
                            draw_col,
                        );
                    }
                    if underline {
                        let uy = y + cell_h - 1.5;
                        let run_w = text.chars().count() as f32 * cell_w;
                        painter.line_segment(
                            [Pos2::new(x, uy), Pos2::new(x + run_w, uy)],
                            Stroke::new(1.0, draw_col),
                        );
                    }
                    text.clear();
                };

                for (col_idx, cell) in row.iter().take(cols).enumerate() {
                    if cell.wide_continuation {
                        flush_run(&painter, run_start, &mut run_text, run_fg, run_bold, run_underline);
                        continue;
                    }
                    let (fg_rgb, _) = cell.effective_colors();
                    let fg_c = rgb_to_color32(fg_rgb);
                    let is_space = cell.ch == ' ' && !cell.underline;

                    if is_space {
                        flush_run(&painter, run_start, &mut run_text, run_fg, run_bold, run_underline);
                        continue;
                    }

                    if run_text.is_empty() {
                        run_start = col_idx;
                        run_fg = fg_c;
                        run_bold = cell.bold;
                        run_underline = cell.underline;
                        run_text.push(cell.ch);
                    } else if fg_c == run_fg
                        && cell.bold == run_bold
                        && cell.underline == run_underline
                    {
                        run_text.push(cell.ch);
                    } else {
                        flush_run(&painter, run_start, &mut run_text, run_fg, run_bold, run_underline);
                        run_start = col_idx;
                        run_fg = fg_c;
                        run_bold = cell.bold;
                        run_underline = cell.underline;
                        run_text.push(cell.ch);
                    }
                }
                flush_run(&painter, run_start, &mut run_text, run_fg, run_bold, run_underline);

                // Pass 3: Blinking block/outline cursor on the active live row (suppressed for read-only swarm feeds).
                if !read_only && snap.scroll_offset == 0 && cur_vis && abs_r == cur_row && cur_col < cols {
                    let cx = rect.left() + cur_col as f32 * cell_w;
                    let cur_rect = Rect::from_min_size(Pos2::new(cx, y), Vec2::new(cell_w, cell_h));
                    if cursor_blink_on {
                        if terminal_focused {
                            painter.rect_filled(cur_rect, CornerRadius::ZERO, COL_PHOSPHOR);
                            if let Some(cell) = row.get(cur_col)
                                && cell.ch != ' '
                                && !cell.wide_continuation
                            {
                                painter.text(
                                    Pos2::new(cx, y),
                                    Align2::LEFT_TOP,
                                    cell.ch.to_string(),
                                    font_id.clone(),
                                    CRT_BEZEL_BG,
                                );
                            }
                        } else {
                            // Subtle phosphor underline + hollow block when unfocused.
                            painter.rect_stroke(
                                cur_rect,
                                CornerRadius::ZERO,
                                Stroke::new(1.0, Color32::from_rgba_unmultiplied(126, 246, 168, 170)),
                                StrokeKind::Inside,
                            );
                            painter.line_segment(
                                [
                                    Pos2::new(cx, y + cell_h - 1.5),
                                    Pos2::new(cx + cell_w, y + cell_h - 1.5),
                                ],
                                Stroke::new(2.0, COL_PHOSPHOR),
                            );
                        }
                    }
                }
            }

            // Subtle scrollback indicator bar on the right edge if history exists.
            if snap.max_scroll_offset > 0 {
                let frac = 1.0 - (snap.scroll_offset as f32 / snap.max_scroll_offset as f32);
                let thumb_h = (rect.height() * 0.18).max(16.0);
                let thumb_y = rect.top() + frac * (rect.height() - thumb_h);
                let bar = Rect::from_min_size(
                    Pos2::new(rect.right() - 3.5, thumb_y),
                    Vec2::new(2.5, thumb_h),
                );
                painter.rect_filled(
                    bar,
                    CornerRadius::same(1),
                    Color32::from_rgba_unmultiplied(126, 246, 168, 130),
                );
            }
        });
}

fn brighten_color(c: Color32) -> Color32 {
    Color32::from_rgb(
        c.r().saturating_add(24),
        c.g().saturating_add(24),
        c.b().saturating_add(24),
    )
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
        .order(egui::Order::Foreground)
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
                    ui.add(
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
                    ui.add(
                        egui::TextEdit::singleline(state.spawn_cmd)
                            .desired_width(360.0)
                            .font(FontId::monospace(12.0))
                            .hint_text("sh"),
                    );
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
                        if ui.add_enabled(selected_host_online, assign_btn).clicked() {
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
