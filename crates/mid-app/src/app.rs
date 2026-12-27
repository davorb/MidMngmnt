use crate::camera::{CameraMode, OfficeCamera};
use crate::hud::{
    HudAction, HudState, SpeechBubble, TerminalRenderSnapshot, configure_retro_style, draw_hud,
};
use crate::renderer::{OfficeRenderer, RenderParams, create_headless_device};
use anyhow::{Context, Result};
use egui::{Event, Key, Modifiers, PointerButton, Pos2, RawInput, Rect, Vec2 as EguiVec2};
use glam::Vec2;
use mid_core::dialogue;
use mid_core::{
    AgentSession, AgentState, CompositeAdapter, HerdrAdapter, HostInfo, LiveHerdrAdapter,
    LiveHerdrConfig, MockHerdrAdapter, OfficeLayout, PlayerState,
};
use mid_term::{HerdrAttachClient, HerdrAttachConfig, Palette, TerminalEmulator};
use mid_voice::{ChimeKind, VoiceEngine, VoiceEvent};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tracing::{info, warn};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::{Window, WindowAttributes, WindowId};

const TERM_DEFAULT_COLS: usize = 90;
const TERM_DEFAULT_ROWS: usize = 24;

#[derive(Debug, Clone)]
pub struct AppConfig {
    pub force_mock: bool,
    pub herdr_bin: Option<PathBuf>,
    pub herdr_session: Option<String>,
    pub initial_camera: CameraMode,
    pub ps1_mode: bool,
    pub enable_audio: bool,
    pub start_inspect: bool,
    pub enable_swarm: bool,
    pub select_swarm: bool,
    pub width: u32,
    pub height: u32,
}

/// Active VT500/Ghostty-compatible terminal session for the currently inspected agent.
/// Drops its `HerdrAttachClient` automatically when closed or switched, killing only
/// the local `herdr-core connect` pipe and never touching the `herdr-core` server.
pub struct ActiveTerminalView {
    pub agent_id: String,
    pub attach_client: Option<HerdrAttachClient>,
    pub fallback_emulator: TerminalEmulator,
    pub last_snapshot_raw: String,
    pub is_live_stream: bool,
    pub is_swarm_feed: bool,
    pub scroll_offset: usize,
    pub terminal_focused: bool,
    pub last_summary_revision: u64,
}

impl ActiveTerminalView {
    fn new_snapshot(agent_id: impl Into<String>) -> Self {
        Self {
            agent_id: agent_id.into(),
            attach_client: None,
            fallback_emulator: TerminalEmulator::with_options(
                TERM_DEFAULT_COLS,
                TERM_DEFAULT_ROWS,
                1000,
                Palette::ghostty_retro(),
            ),
            last_snapshot_raw: String::new(),
            is_live_stream: false,
            is_swarm_feed: false,
            scroll_offset: 0,
            terminal_focused: false,
            last_summary_revision: 0,
        }
    }

    fn new_swarm_feed(agent_id: impl Into<String>) -> Self {
        Self {
            agent_id: agent_id.into(),
            attach_client: None,
            fallback_emulator: TerminalEmulator::with_options(
                TERM_DEFAULT_COLS,
                TERM_DEFAULT_ROWS,
                1000,
                Palette::ghostty_retro(),
            ),
            last_snapshot_raw: String::new(),
            is_live_stream: false,
            is_swarm_feed: true,
            scroll_offset: 0,
            terminal_focused: false,
            last_summary_revision: 0,
        }
    }

    fn new_live(agent_id: impl Into<String>, client: HerdrAttachClient) -> Self {
        Self {
            agent_id: agent_id.into(),
            attach_client: Some(client),
            fallback_emulator: TerminalEmulator::with_options(
                TERM_DEFAULT_COLS,
                TERM_DEFAULT_ROWS,
                1000,
                Palette::ghostty_retro(),
            ),
            last_snapshot_raw: String::new(),
            is_live_stream: true,
            is_swarm_feed: false,
            scroll_offset: 0,
            terminal_focused: false,
            last_summary_revision: 0,
        }
    }

    fn plain_text(&self) -> String {
        if self.is_live_stream
            && let Some(client) = &self.attach_client
        {
            return client.with_emulator(|emu| emu.plain_text());
        }
        self.fallback_emulator.plain_text()
    }

    fn revision(&self) -> u64 {
        if self.is_live_stream
            && let Some(client) = &self.attach_client
        {
            return client.with_emulator(|emu| emu.revision());
        }
        self.fallback_emulator.revision()
    }

    fn render_snapshot(&mut self) -> TerminalRenderSnapshot {
        if self.is_live_stream
            && let Some(client) = &self.attach_client
        {
            return client.with_emulator(|emu| {
                let max_scroll = emu.scrollback().len();
                let scroll = self.scroll_offset.min(max_scroll);
                self.scroll_offset = scroll;
                let lines = emu
                    .viewport_rows(scroll)
                    .into_iter()
                    .map(|r| r.to_vec())
                    .collect();
                TerminalRenderSnapshot {
                    cols: emu.cols(),
                    rows: emu.rows(),
                    lines,
                    cursor: emu.cursor(),
                    default_bg: emu.palette().default_bg,
                    scroll_offset: scroll,
                    max_scroll_offset: max_scroll,
                    is_live_stream: true,
                    is_swarm_feed: false,
                    is_alt_screen: emu.is_alt_screen(),
                    title: emu.title().to_string(),
                }
            });
        }

        let emu = &self.fallback_emulator;
        let max_scroll = emu.scrollback().len();
        let scroll = self.scroll_offset.min(max_scroll);
        self.scroll_offset = scroll;
        let lines = emu
            .viewport_rows(scroll)
            .into_iter()
            .map(|r| r.to_vec())
            .collect();
        TerminalRenderSnapshot {
            cols: emu.cols(),
            rows: emu.rows(),
            lines,
            cursor: emu.cursor(),
            default_bg: emu.palette().default_bg,
            scroll_offset: scroll,
            max_scroll_offset: max_scroll,
            is_live_stream: false,
            is_swarm_feed: self.is_swarm_feed,
            is_alt_screen: emu.is_alt_screen(),
            title: emu.title().to_string(),
        }
    }
}

/// Core interactive state shared between windowed mode and headless `--screenshot` verification.
pub struct MidMngmntCore {
    pub cfg: AppConfig,
    pub layout: OfficeLayout,
    pub layout_signature: u64,
    pub hosts: Vec<HostInfo>,
    pub player: PlayerState,
    pub camera: OfficeCamera,
    pub adapter: Box<dyn HerdrAdapter>,
    pub voice: VoiceEngine,
    pub sessions: Vec<AgentSession>,
    pub selected_agent_id: Option<String>,
    pub selected_host: Option<String>,
    pub selected_cubicle_slot: Option<usize>,
    pub inspect_open: bool,
    pub terminal_view: Option<ActiveTerminalView>,
    pub executive_summary: String,
    pub task_input: String,
    pub spawn_open: bool,
    pub spawn_name: String,
    pub spawn_cmd: String,
    pub spawn_host: String,
    pub ps1_mode: bool,
    pub time_secs: f32,
    pub memo_toast: Option<(String, f32)>,
    pub speech_bubbles: HashMap<String, SpeechBubble>,
    pub pressed_keys: HashSet<KeyCode>,
    pub nudge_counter: usize,
    pub ambient_memo_timer: f32,
    pub terminal_refresh_timer: f32,
    pub last_cursor_pos: Pos2,
    pub egui_ctx: egui::Context,
    pub pending_egui_events: Vec<Event>,
    pub modifiers: Modifiers,
}

impl MidMngmntCore {
    pub fn new(cfg: AppConfig) -> Self {
        let adapter: Box<dyn HerdrAdapter> = create_adapter(&cfg);
        let hosts = adapter.hosts();
        let layout = OfficeLayout::build_for_host_infos(&hosts);
        let layout_signature = layout.layout_signature();

        let player = PlayerState::new(layout.spawn_pos);
        let mut camera = OfficeCamera::default();
        camera.mode = cfg.initial_camera;

        let mut sessions = adapter.poll_sessions();
        layout.assign_cubicle_slots(&mut sessions);
        let selected_agent_id = if cfg.select_swarm {
            sessions
                .iter()
                .find(|s| s.is_swarm())
                .or_else(|| sessions.first())
                .map(|s| s.id.clone())
        } else {
            sessions.first().map(|s| s.id.clone())
        };

        let default_spawn_name = Self::next_available_agent_name(&sessions);
        let default_spawn_host = Self::default_spawn_host(&hosts);
        let voice = VoiceEngine::start(cfg.enable_audio);
        let egui_ctx = egui::Context::default();
        configure_retro_style(&egui_ctx);

        let mut core = Self {
            ps1_mode: cfg.ps1_mode,
            cfg,
            layout,
            layout_signature,
            hosts,
            player,
            camera,
            adapter,
            voice,
            sessions,
            selected_agent_id,
            selected_host: None,
            selected_cubicle_slot: None,
            inspect_open: false,
            terminal_view: None,
            executive_summary: "Select an agent and press [E] to review personnel terminal output."
                .to_string(),
            task_input: String::new(),
            spawn_open: false,
            spawn_name: default_spawn_name,
            spawn_cmd: "sh".to_string(),
            spawn_host: default_spawn_host,
            time_secs: 0.0,
            memo_toast: Some((
                "WELCOME TO MIDMNGMNT // THE WORK IS IMPORTANT.".to_string(),
                6.0,
            )),
            speech_bubbles: HashMap::new(),
            pressed_keys: HashSet::new(),
            nudge_counter: 0,
            ambient_memo_timer: 18.0,
            terminal_refresh_timer: 0.0,
            last_cursor_pos: Pos2::ZERO,
            egui_ctx,
            pending_egui_events: Vec::new(),
            modifiers: Modifiers::NONE,
        };

        if core.cfg.start_inspect
            && let Some(id) = core.selected_agent_id.clone()
        {
            core.open_inspect(&id);
        }
        core
    }

    pub fn set_toast(&mut self, msg: impl Into<String>, secs: f32) {
        self.memo_toast = Some((msg.into(), secs));
    }

    pub fn is_terminal_focused(&self) -> bool {
        self.inspect_open
            && self
                .terminal_view
                .as_ref()
                .is_some_and(|tv| tv.terminal_focused && !tv.is_swarm_feed)
    }

    fn is_swarm_id(&self, id: &str) -> bool {
        mid_core::is_swarm_agent_id(id)
            || self.sessions.iter().any(|s| s.id == id && s.is_swarm())
    }

    /// Generate a clean, unused default agent name (`agent-01`, `agent-02`, ...) that does not
    /// collide with any active session codename or terminal id.
    pub fn next_available_agent_name(sessions: &[AgentSession]) -> String {
        let normalize = |s: &str| s.trim().to_ascii_lowercase().replace('_', "-");
        let existing: HashSet<String> = sessions
            .iter()
            .flat_map(|s| {
                let tail = s.id.rsplit('/').next().unwrap_or(&s.id);
                [normalize(&s.codename), normalize(&s.id), normalize(tail)]
            })
            .collect();

        for n in 1..1000 {
            let cand = format!("agent-{n:02}");
            if !existing.contains(&cand) {
                return cand;
            }
        }
        "agent-new".to_string()
    }

    fn default_spawn_host(hosts: &[HostInfo]) -> String {
        hosts
            .iter()
            .find(|h| !mid_core::is_swarm_host_name(&h.name) && h.is_local && h.connected)
            .or_else(|| {
                hosts
                    .iter()
                    .find(|h| !mid_core::is_swarm_host_name(&h.name) && h.connected)
            })
            .or_else(|| {
                hosts
                    .iter()
                    .find(|h| !mid_core::is_swarm_host_name(&h.name))
            })
            .map(|h| h.name.clone())
            .unwrap_or_default()
    }

    fn is_spawnable_host(&self, host_name: &str) -> bool {
        !mid_core::is_swarm_host_name(host_name)
            && self
                .hosts
                .iter()
                .any(|h| h.name == host_name && h.connected)
    }

    /// Clear all agent and host/cubicle selections and close any open inspect overlay.
    pub fn clear_selection(&mut self) {
        self.selected_agent_id = None;
        self.selected_host = None;
        self.selected_cubicle_slot = None;
        if self.inspect_open {
            self.close_inspect();
        }
    }

    /// Select a host pod (and optional specific vacant cubicle slot) and walk the manager there.
    pub fn select_host_and_walk(&mut self, host_name: &str, cubicle_slot: Option<usize>) {
        self.selected_agent_id = None;
        if self.inspect_open {
            self.close_inspect();
        }

        let target_slot = cubicle_slot
            .filter(|&idx| {
                self.layout
                    .cubicles
                    .get(idx)
                    .and_then(|s| self.layout.host_pods.get(s.pod_index))
                    .is_some_and(|p| p.host_name == host_name)
            })
            .or_else(|| {
                self.layout
                    .first_free_cubicle_for_host(host_name, &self.sessions)
                    .map(|s| s.slot_index)
            })
            .or_else(|| {
                self.layout
                    .pod_for_host(host_name)
                    .and_then(|p| p.cubicle_indices.first().copied())
            });

        self.selected_host = Some(host_name.to_string());
        self.selected_cubicle_slot = target_slot;
        self.voice.play_chime(ChimeKind::Select);

        if let Some(slot_idx) = target_slot {
            let slot = self.layout.cubicle_for_slot(slot_idx);
            self.player.set_walk_destination(
                Vec2::new(slot.inspect_stand_pos.x, slot.inspect_stand_pos.z),
                &self.layout,
            );
        }
    }

    /// Open the spawn agent modal pre-targeted to an explicit host, selected host, selected agent's
    /// host, or the local host.
    pub fn open_spawn_modal(&mut self, explicit_host: Option<&str>) {
        let preferred = explicit_host
            .filter(|h| self.is_spawnable_host(h))
            .map(str::to_string)
            .or_else(|| {
                self.selected_host
                    .as_deref()
                    .filter(|h| self.is_spawnable_host(h))
                    .map(str::to_string)
            })
            .or_else(|| {
                self.selected_agent_id
                    .as_deref()
                    .and_then(|id| self.sessions.iter().find(|s| s.id == id))
                    .map(|s| s.host.as_str())
                    .filter(|h| self.is_spawnable_host(h))
                    .map(str::to_string)
            })
            .unwrap_or_else(|| Self::default_spawn_host(&self.hosts));

        self.spawn_host = preferred;
        self.spawn_name = Self::next_available_agent_name(&self.sessions);
        self.spawn_open = true;
    }

    /// Synchronize host list, rebuild dynamic `OfficeLayout` if host pods changed,
    /// and map every active agent into its own host's cubicle pod.
    fn sync_hosts_and_sessions(&mut self) {
        let hosts = self.adapter.hosts();
        let sig = OfficeLayout::signature_for_host_infos(&hosts);
        if sig != self.layout_signature {
            self.layout = OfficeLayout::build_for_host_infos(&hosts);
            self.layout_signature = self.layout.layout_signature();
            let clamped = self.layout.clamp_and_collide(
                Vec2::new(self.player.pos.x, self.player.pos.z),
                self.player.radius,
            );
            self.player.pos.x = clamped.x;
            self.player.pos.z = clamped.y;
            self.player.walk_path.clear();
            self.player.walk_target = None;
        }
        self.hosts = hosts;

        let mut sessions = self.adapter.poll_sessions();
        self.layout.assign_cubicle_slots(&mut sessions);
        self.sessions = sessions;

        // Keep agent selection valid without forcing re-selection when unselected.
        if let Some(sel) = &self.selected_agent_id
            && !self.sessions.iter().any(|s| &s.id == sel)
        {
            self.selected_agent_id = None;
            if self.inspect_open {
                self.close_inspect();
            }
        }

        // Keep host/cubicle selection valid without overriding an unselected state.
        if let Some(host) = self.selected_host.clone() {
            if !self.hosts.iter().any(|h| h.name == host) {
                self.selected_host = None;
                self.selected_cubicle_slot = None;
            } else if let Some(slot_idx) = self.selected_cubicle_slot {
                let slot_belongs = self
                    .layout
                    .cubicles
                    .get(slot_idx)
                    .and_then(|s| self.layout.host_pods.get(s.pod_index))
                    .is_some_and(|p| p.host_name == host);
                if !slot_belongs {
                    self.selected_cubicle_slot = self
                        .layout
                        .first_free_cubicle_for_host(&host, &self.sessions)
                        .map(|s| s.slot_index)
                        .or_else(|| {
                            self.layout
                                .pod_for_host(&host)
                                .and_then(|p| p.cubicle_indices.first().copied())
                        });
                }
            }
        }

        if self.spawn_host.is_empty()
            || !self
                .hosts
                .iter()
                .any(|h| !mid_core::is_swarm_host_name(&h.name) && h.name == self.spawn_host)
        {
            self.spawn_host = Self::default_spawn_host(&self.hosts);
        }
    }

    pub fn update(&mut self, dt: f32) {
        let dt = dt.clamp(0.0, 0.1);
        self.time_secs += dt;

        // Tick mock simulation & poll latest live/mock `herdr-core` hosts + sessions.
        self.adapter.tick(dt);
        self.sync_hosts_and_sessions();

        // Player WASD movement (disabled while typing into egui text fields or focused terminal).
        let kb_captured =
            self.egui_ctx.egui_wants_keyboard_input() || self.is_terminal_focused();
        let move_dir = if kb_captured {
            Vec2::ZERO
        } else {
            let (right, fwd) = self.camera.movement_basis_xz();
            let mut dir = Vec2::ZERO;
            if self.pressed_keys.contains(&KeyCode::KeyW)
                || self.pressed_keys.contains(&KeyCode::ArrowUp)
            {
                dir += fwd;
            }
            if self.pressed_keys.contains(&KeyCode::KeyS)
                || self.pressed_keys.contains(&KeyCode::ArrowDown)
            {
                dir -= fwd;
            }
            if self.pressed_keys.contains(&KeyCode::KeyD)
                || self.pressed_keys.contains(&KeyCode::ArrowRight)
            {
                dir += right;
            }
            if self.pressed_keys.contains(&KeyCode::KeyA)
                || self.pressed_keys.contains(&KeyCode::ArrowLeft)
            {
                dir -= right;
            }
            dir
        };

        self.player.update(dt, move_dir, &self.layout);
        self.camera
            .update_with_layout(dt, self.player.pos, self.player.yaw, &self.layout);

        // Poll async local voice & local text helper events.
        for ev in self.voice.poll_events() {
            match ev {
                VoiceEvent::Transcribed {
                    target_agent_id,
                    text,
                } => {
                    let target = target_agent_id.or_else(|| self.selected_agent_id.clone());
                    if let Some(tid) = target {
                        if self.inspect_open {
                            self.task_input = text.clone();
                        }
                        if self.is_swarm_id(&tid) {
                            self.set_toast(
                                format!("VOICE TRANSCRIBED: \"{text}\" (SWARM IS READ-ONLY)"),
                                5.5,
                            );
                        } else {
                            let accepted = self.send_task(&tid, &text, false);
                            if accepted {
                                let codename = self
                                    .sessions
                                    .iter()
                                    .find(|s| s.id == tid)
                                    .map(|s| s.codename.clone())
                                    .unwrap_or_else(|| tid.clone());
                                self.set_toast(
                                    format!("VOICE -> {codename}: \"{text}\""),
                                    5.5,
                                );
                            }
                        }
                    } else {
                        self.set_toast(format!("VOICE CAPTURED: \"{text}\""), 4.0);
                    }
                }
                VoiceEvent::SummaryReady { agent_id, summary } => {
                    if self.selected_agent_id.as_deref() == Some(agent_id.as_str()) {
                        self.executive_summary = summary;
                    }
                }
                VoiceEvent::SpeechFinished => {}
                VoiceEvent::Error(e) => {
                    self.set_toast(e, 4.5);
                }
            }
        }

        // Maintain open inspect VT terminal stream or refresh snapshot fallback.
        if self.inspect_open {
            self.terminal_refresh_timer += dt;
            let live_dropped = self.terminal_view.as_ref().is_some_and(|tv| {
                tv.is_live_stream
                    && tv
                        .attach_client
                        .as_ref()
                        .is_none_or(|c| !c.is_connected())
            });
            if live_dropped {
                if let Some(tv) = self.terminal_view.as_mut() {
                    tv.is_live_stream = false;
                    tv.attach_client = None;
                }
                if let Some(id) = self.selected_agent_id.clone() {
                    self.refresh_terminal_snapshot(&id, false);
                }
            }

            let is_live_stream = self
                .terminal_view
                .as_ref()
                .is_some_and(|tv| tv.is_live_stream);

            if is_live_stream {
                if self.terminal_refresh_timer >= 2.0 {
                    self.terminal_refresh_timer = 0.0;
                    if let Some(tv) = self.terminal_view.as_mut() {
                        let rev = tv.revision();
                        if rev != tv.last_summary_revision {
                            tv.last_summary_revision = rev;
                            let plain = tv.plain_text();
                            let id = tv.agent_id.clone();
                            if !plain.trim().is_empty() {
                                let codename = self
                                    .sessions
                                    .iter()
                                    .find(|s| s.id == id)
                                    .map(|s| s.codename.clone())
                                    .unwrap_or_else(|| id.clone());
                                self.voice.summarize_logs(&id, codename, plain);
                            }
                        }
                    }
                }
            } else if self.terminal_refresh_timer >= 1.2 {
                self.terminal_refresh_timer = 0.0;
                if let Some(id) = self.selected_agent_id.clone() {
                    self.refresh_terminal_snapshot(&id, false);
                }
            }
        }

        // Decay toast & speech bubbles.
        if let Some((_, ttl)) = &mut self.memo_toast {
            *ttl -= dt;
            if *ttl <= 0.0 {
                self.memo_toast = None;
            }
        }
        self.speech_bubbles.retain(|_, b| {
            b.ttl -= dt;
            b.ttl > 0.0
        });

        // Periodic deadpan ambient corporate memo when idle.
        self.ambient_memo_timer -= dt;
        if self.ambient_memo_timer <= 0.0 {
            self.ambient_memo_timer = 28.0;
            if self.memo_toast.is_none() {
                self.nudge_counter += 1;
                self.set_toast(dialogue::pick_ambient_memo(self.nudge_counter), 5.0);
            }
        }
    }

    pub fn handle_hud_actions(&mut self, actions: Vec<HudAction>) {
        for act in actions {
            match act {
                HudAction::SelectAgent(id) => {
                    self.select_agent_and_walk(&id);
                }
                HudAction::SelectHost {
                    host_name,
                    cubicle_slot,
                } => {
                    self.select_host_and_walk(&host_name, cubicle_slot);
                }
                HudAction::ClearSelection => {
                    self.clear_selection();
                }
                HudAction::InspectAgent(id) => {
                    self.open_inspect(&id);
                }
                HudAction::CloseInspect => {
                    self.close_inspect();
                }
                HudAction::HurryUp(id) => {
                    self.hurry_up(&id);
                }
                HudAction::ForceSend { agent_id, text } => {
                    self.send_task(&agent_id, &text, true);
                }
                HudAction::AssignTask { agent_id, text } => {
                    self.send_task(&agent_id, &text, false);
                }
                HudAction::SendTerminalKeys { agent_id, keys } => {
                    let refs: Vec<&str> = keys.iter().map(String::as_str).collect();
                    self.send_terminal_keys(&agent_id, &refs);
                }
                HudAction::SetTerminalFocus(focused) => {
                    if let Some(tv) = self.terminal_view.as_mut() {
                        tv.terminal_focused = focused && !tv.is_swarm_feed;
                    }
                }
                HudAction::ScrollTerminal(delta) => {
                    if let Some(tv) = self.terminal_view.as_mut() {
                        if delta > 0 {
                            tv.scroll_offset = tv.scroll_offset.saturating_add(delta as usize);
                        } else {
                            tv.scroll_offset = tv.scroll_offset.saturating_sub((-delta) as usize);
                        }
                    }
                }
                HudAction::InterruptAgent(id) => match self.adapter.interrupt(&id) {
                    Ok(msg) => {
                        self.voice.play_chime(ChimeKind::Alert);
                        self.set_toast(msg, 4.0);
                        self.refresh_terminal_snapshot(&id, true);
                    }
                    Err(e) => self.set_toast(format!("Interrupt failed: {e}"), 4.0),
                },
                HudAction::RefreshTerminal(id) => {
                    if let Some(tv) = self.terminal_view.as_mut() {
                        tv.scroll_offset = 0;
                    }
                    if !self.is_swarm_id(&id)
                        && self.adapter.mode_name() == "live"
                        && self.terminal_view.as_ref().is_none_or(|tv| !tv.is_live_stream)
                    {
                        self.open_inspect(&id);
                    } else {
                        self.refresh_terminal_snapshot(&id, true);
                    }
                }
                HudAction::ToggleVoicePtt => {
                    self.toggle_voice_ptt();
                }
                HudAction::ToggleCamera => {
                    self.camera.mode = self.camera.mode.toggle();
                    self.set_toast(
                        format!("CAMERA MODE: {}", self.camera.mode.label()),
                        3.0,
                    );
                }
                HudAction::TogglePs1Mode => {
                    self.ps1_mode = !self.ps1_mode;
                    self.set_toast(
                        if self.ps1_mode {
                            "RETRO PS1 QUANTIZATION: ENABLED"
                        } else {
                            "RETRO PS1 QUANTIZATION: SMOOTH PS2 MODE"
                        },
                        3.0,
                    );
                }
                HudAction::ToggleHum => {
                    let next = !self.voice.hum_enabled();
                    self.voice.set_hum_enabled(next);
                    self.set_toast(
                        if next {
                            "FLUORESCENT BALLAST HUM: ACTIVE"
                        } else {
                            "FLUORESCENT BALLAST HUM: MUTED"
                        },
                        3.0,
                    );
                }
                HudAction::ToggleSwarm => {
                    self.toggle_swarm_visibility();
                }
                HudAction::ToggleAdapterMode => {
                    self.toggle_adapter_mode();
                }
                HudAction::OpenSpawnModal { host } => {
                    self.open_spawn_modal(host.as_deref());
                }
                HudAction::SpawnNewAgent {
                    name,
                    command,
                    host,
                } => {
                    match self
                        .adapter
                        .spawn_terminal_on(&name, &command, None, host.as_deref())
                    {
                        Ok(sess) => {
                            self.sync_hosts_and_sessions();
                            let spawned_id = sess.id.clone();
                            let spawned_host = self
                                .sessions
                                .iter()
                                .find(|s| s.id == spawned_id)
                                .map(|s| s.host.clone())
                                .unwrap_or_else(|| sess.host.clone());
                            let slot_num = self
                                .sessions
                                .iter()
                                .find(|s| s.id == spawned_id)
                                .map(|s| s.cubicle_slot + 1)
                                .unwrap_or(sess.cubicle_slot + 1);
                            self.selected_host = None;
                            self.selected_cubicle_slot = None;
                            self.select_agent_and_walk(&spawned_id);
                            self.set_toast(
                                format!(
                                    "ONBOARDED {} ON {} (DESK #{})",
                                    sess.display_name,
                                    spawned_host.to_ascii_uppercase(),
                                    slot_num
                                ),
                                5.0,
                            );
                        }
                        Err(e) => self.set_toast(format!("Failed spawning terminal: {e}"), 5.0),
                    }
                }
                HudAction::SpeakSummary(summary) => {
                    self.voice.speak(summary);
                }
            }
        }
    }

    pub fn select_agent_and_walk(&mut self, id: &str) {
        self.selected_host = None;
        self.selected_cubicle_slot = None;
        self.selected_agent_id = Some(id.to_string());
        self.voice.play_chime(ChimeKind::Select);
        if let Some(agent) = self.sessions.iter().find(|s| s.id == id) {
            let slot = self.layout.cubicle_for_slot(agent.cubicle_slot);
            self.player.set_walk_destination(
                Vec2::new(slot.inspect_stand_pos.x, slot.inspect_stand_pos.z),
                &self.layout,
            );
            if self.inspect_open {
                self.open_inspect(id);
            }
        }
    }

    pub fn close_inspect(&mut self) {
        self.inspect_open = false;
        // Dropping `terminal_view` cleanly closes any active `HerdrAttachClient` connect pipe.
        self.terminal_view = None;
    }

    pub fn open_inspect(&mut self, id: &str) {
        // Drop any previous attach pipe cleanly before switching agents.
        self.terminal_view = None;
        self.selected_host = None;
        self.selected_cubicle_slot = None;
        self.selected_agent_id = Some(id.to_string());
        self.inspect_open = true;
        self.terminal_refresh_timer = 0.0;
        self.voice.play_chime(ChimeKind::Select);

        // Antigravity swarm workers are observed via rich 24-bit ANSI board/transcript feeds,
        // never via `herdr-core connect` PTY pipes.
        if self.is_swarm_id(id) {
            self.terminal_view = Some(ActiveTerminalView::new_swarm_feed(id));
            self.refresh_terminal_snapshot(id, true);
            return;
        }

        if self.adapter.mode_name() == "live" {
            let attach_cfg = HerdrAttachConfig {
                binary_path: self.cfg.herdr_bin.clone(),
                session: self.cfg.herdr_session.clone(),
                cols: TERM_DEFAULT_COLS as u16,
                rows: TERM_DEFAULT_ROWS as u16,
                observe: true,
                history: 200,
                palette: Palette::ghostty_retro(),
                ..Default::default()
            };
            match HerdrAttachClient::attach(id, attach_cfg) {
                Ok(client) => {
                    info!(terminal = id, "Attached live VT500 stream via herdr-core connect");
                    let view = ActiveTerminalView::new_live(id, client);
                    self.terminal_view = Some(view);
                    // Request an initial summary via `terminal.read` fallback (or live text once ready).
                    self.request_initial_summary_for_live(id);
                    return;
                }
                Err(e) => {
                    warn!(
                        terminal = id,
                        error = %e,
                        "Live herdr-core attach failed; falling back to snapshot VT view"
                    );
                }
            }
        }

        self.terminal_view = Some(ActiveTerminalView::new_snapshot(id));
        self.refresh_terminal_snapshot(id, true);
    }

    fn request_initial_summary_for_live(&mut self, id: &str) {
        let codename = self
            .sessions
            .iter()
            .find(|s| s.id == id)
            .map(|s| s.codename.clone())
            .unwrap_or_else(|| id.to_string());
        if let Some(tv) = &self.terminal_view {
            let plain = tv.plain_text();
            if !plain.trim().is_empty() {
                self.voice.summarize_logs(id, codename, plain);
                return;
            }
        }
        if let Ok(snap) = self.adapter.read_terminal(id, 60) {
            self.voice.summarize_logs(id, codename, snap.text);
        }
    }

    pub fn refresh_terminal_snapshot(&mut self, id: &str, request_summary: bool) {
        // If live stream is actively attached, summarize directly from the live emulator!
        if let Some(tv) = self.terminal_view.as_mut()
            && tv.agent_id == id
            && tv.is_live_stream
            && tv.attach_client.as_ref().is_some_and(|c| c.is_connected())
        {
            if request_summary {
                let plain = tv.plain_text();
                tv.last_summary_revision = tv.revision();
                let codename = self
                    .sessions
                    .iter()
                    .find(|s| s.id == id)
                    .map(|s| s.codename.clone())
                    .unwrap_or_else(|| id.to_string());
                if !plain.trim().is_empty() {
                    self.voice.summarize_logs(id, codename, plain);
                }
            }
            return;
        }

        let agent_meta = self.sessions.iter().find(|s| s.id == id).cloned();
        let is_swarm = self.is_swarm_id(id);
        let is_mock = self.adapter.mode_name() == "mock";

        match self.adapter.read_terminal(id, 80) {
            Ok(snap) => {
                let tv = self.terminal_view.get_or_insert_with(|| {
                    if is_swarm {
                        ActiveTerminalView::new_swarm_feed(id)
                    } else {
                        ActiveTerminalView::new_snapshot(id)
                    }
                });
                if tv.agent_id != id || tv.is_swarm_feed != is_swarm {
                    *tv = if is_swarm {
                        ActiveTerminalView::new_swarm_feed(id)
                    } else {
                        ActiveTerminalView::new_snapshot(id)
                    };
                }

                let changed = tv.last_snapshot_raw != snap.text;
                if changed {
                    tv.last_snapshot_raw = snap.text.clone();
                    tv.fallback_emulator.reset();
                    if is_swarm {
                        let crlf = snap.text.replace("\r\n", "\n").replace('\n', "\r\n");
                        tv.fallback_emulator.feed_bytes(crlf.as_bytes());
                    } else if is_mock {
                        let ansi_stream = format_rich_ansi_mock_terminal(agent_meta.as_ref(), &snap.text);
                        tv.fallback_emulator.feed_bytes(ansi_stream.as_bytes());
                    } else {
                        let crlf = snap.text.replace('\n', "\r\n");
                        tv.fallback_emulator.feed_bytes(crlf.as_bytes());
                    }
                }

                if request_summary || (is_swarm && changed) {
                    let codename = agent_meta
                        .as_ref()
                        .map(|s| s.codename.clone())
                        .unwrap_or_else(|| id.to_string());
                    let summary_src = if is_swarm {
                        let plain = tv.fallback_emulator.plain_text();
                        if plain.trim().is_empty() {
                            snap.text
                        } else {
                            plain
                        }
                    } else if is_mock {
                        snap.text
                    } else {
                        let plain = tv.fallback_emulator.plain_text();
                        if plain.trim().is_empty() {
                            snap.text
                        } else {
                            plain
                        }
                    };
                    self.voice.summarize_logs(id, codename, summary_src);
                }
            }
            Err(e) => {
                let tv = self.terminal_view.get_or_insert_with(|| {
                    if is_swarm {
                        ActiveTerminalView::new_swarm_feed(id)
                    } else {
                        ActiveTerminalView::new_snapshot(id)
                    }
                });
                tv.fallback_emulator.reset();
                let msg = format!("\x1b[1;31m(failed reading terminal {id}: {e})\x1b[0m\r\n");
                tv.fallback_emulator.feed_bytes(msg.as_bytes());
            }
        }
    }

    pub fn send_terminal_keys(&mut self, id: &str, keys: &[&str]) {
        if keys.is_empty() {
            return;
        }
        if let Some(tv) = &self.terminal_view
            && tv.agent_id == id
            && let Some(client) = &tv.attach_client
            && client.is_connected()
        {
            match client.send_keys(keys) {
                Ok(()) => {
                    self.voice.play_chime(ChimeKind::Select);
                    self.set_toast(format!("SENT KEYS [{}] -> {id}", keys.join(" ")), 2.5);
                }
                Err(e) => {
                    self.voice.play_chime(ChimeKind::Alert);
                    self.set_toast(format!("Key send failed: {e}"), 4.0);
                }
            }
            return;
        }

        // Mock / snapshot fallback mapping for quick terminal special keys.
        match keys[0] {
            "ctrl+c" | "esc" => match self.adapter.interrupt(id) {
                Ok(msg) => {
                    self.voice.play_chime(ChimeKind::Alert);
                    self.set_toast(msg, 3.5);
                    self.refresh_terminal_snapshot(id, true);
                }
                Err(e) => self.set_toast(format!("Interrupt failed: {e}"), 4.0),
            },
            "y" => {
                self.send_task(id, "y", true);
            }
            "n" => {
                self.send_task(id, "n", true);
            }
            "enter" => {
                self.send_task(id, "", false);
            }
            other => {
                self.set_toast(format!("KEY [{other}] queued ({id})"), 2.5);
            }
        }
    }

    pub fn send_terminal_input_bytes(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let Some(id) = self
            .terminal_view
            .as_ref()
            .map(|tv| tv.agent_id.clone())
        else {
            return;
        };
        if let Some(tv) = &self.terminal_view
            && let Some(client) = &tv.attach_client
            && client.is_connected()
        {
            if let Err(e) = client.send_input(bytes) {
                self.set_toast(format!("Terminal input failed: {e}"), 3.5);
            }
            return;
        }

        // In mock mode, echo typed characters into the fallback VT emulator for instant feedback!
        if let Some(tv) = self.terminal_view.as_mut() {
            tv.fallback_emulator.feed_bytes(bytes);
        }
        if let Ok(s) = std::str::from_utf8(bytes)
            && s.contains('\r')
        {
            self.refresh_terminal_snapshot(&id, false);
        }
    }

    pub fn hurry_up(&mut self, id: &str) {
        self.nudge_counter += 1;
        let prompt = dialogue::pick_hurry_up_prompt(self.nudge_counter);
        let agent_state = self
            .sessions
            .iter()
            .find(|s| s.id == id)
            .map(|s| (s.state, s.codename.clone()));

        match self.adapter.send_text(id, prompt, false) {
            Ok(outcome) => {
                if outcome.accepted {
                    self.voice.play_chime(ChimeKind::HurryUp);
                    let reply = agent_state
                        .as_ref()
                        .map(|(st, _)| dialogue::pick_agent_reply(*st, self.nudge_counter))
                        .unwrap_or("Acknowledged.");
                    self.speech_bubbles.insert(
                        id.to_string(),
                        SpeechBubble {
                            text: reply.to_string(),
                            ttl: 5.5,
                        },
                    );
                    self.voice.speak(reply);
                    let name = agent_state
                        .map(|(_, c)| c)
                        .unwrap_or_else(|| id.to_string());
                    self.set_toast(format!("HURRY UP DELIVERED -> {name}"), 4.5);
                    if self.inspect_open {
                        self.refresh_terminal_snapshot(id, true);
                    }
                } else {
                    self.voice.play_chime(ChimeKind::Alert);
                    self.set_toast(outcome.message.clone(), 5.5);
                    let bubble_text = if self.is_swarm_id(id) {
                        "Observe-only swarm worker. Steer via coordinator chat."
                    } else {
                        "Escalation active. Please authorize in [E] INSPECT."
                    };
                    self.speech_bubbles.insert(
                        id.to_string(),
                        SpeechBubble {
                            text: bubble_text.to_string(),
                            ttl: 5.0,
                        },
                    );
                }
            }
            Err(e) => {
                self.voice.play_chime(ChimeKind::Alert);
                self.set_toast(format!("Nudge failed: {e}"), 4.5);
            }
        }
    }

    pub fn send_task(&mut self, id: &str, text: &str, force: bool) -> bool {
        let codename = self
            .sessions
            .iter()
            .find(|s| s.id == id)
            .map(|s| s.codename.clone())
            .unwrap_or_else(|| id.to_string());
        match self.adapter.send_text(id, text, force) {
            Ok(outcome) => {
                if outcome.accepted {
                    self.voice.play_chime(ChimeKind::HurryUp);
                    let ack = dialogue::format_task_ack(&codename, text);
                    self.speech_bubbles.insert(
                        id.to_string(),
                        SpeechBubble {
                            text: ack.clone(),
                            ttl: 5.5,
                        },
                    );
                    self.voice.speak(ack);
                    self.set_toast(format!("DIRECTIVE SENT -> {codename}"), 4.5);
                    if self.inspect_open {
                        self.refresh_terminal_snapshot(id, true);
                    }
                    true
                } else {
                    self.voice.play_chime(ChimeKind::Alert);
                    self.set_toast(outcome.message, 5.5);
                    false
                }
            }
            Err(e) => {
                self.voice.play_chime(ChimeKind::Alert);
                self.set_toast(format!("Failed sending task: {e}"), 4.5);
                false
            }
        }
    }

    pub fn toggle_voice_ptt(&mut self) {
        if self.voice.is_listening() {
            self.voice
                .stop_listening_and_transcribe(self.selected_agent_id.clone());
            self.set_toast(
                format!("LOCAL STT ({}): TRANSCRIBING...", self.voice.stt_backend()),
                4.0,
            );
        } else {
            match self.voice.start_listening() {
                Ok(()) => {
                    self.set_toast("LOCAL MICROPHONE LIVE — PRESS [V] AGAIN TO SEND", 6.0);
                }
                Err(e) => {
                    self.voice.play_chime(ChimeKind::Alert);
                    self.set_toast(format!("MICROPHONE UNAVAILABLE: {e}"), 6.0);
                }
            }
        }
    }

    pub fn toggle_swarm_visibility(&mut self) {
        let next = !self.adapter.swarm_enabled();
        self.adapter.set_swarm_enabled(next);
        self.sync_hosts_and_sessions();
        self.voice.play_chime(ChimeKind::Select);
        let swarm_count = self.sessions.iter().filter(|s| s.is_swarm()).count();
        if next {
            if swarm_count > 0 {
                self.set_toast(
                    format!(
                        "ANTIGRAVITY SWARM PODS: ENABLED ({swarm_count} WORKER{})",
                        if swarm_count == 1 { "" } else { "S" }
                    ),
                    4.0,
                );
            } else {
                self.set_toast("ANTIGRAVITY SWARM PODS: ENABLED (0 ACTIVE)", 4.0);
            }
        } else {
            self.set_toast("ANTIGRAVITY SWARM PODS: HIDDEN", 4.0);
        }
    }

    pub fn toggle_adapter_mode(&mut self) {
        self.close_inspect();
        let swarm_enabled = self.adapter.swarm_enabled();
        if self.adapter.mode_name() == "live" {
            let primary: Box<dyn HerdrAdapter> =
                Box::new(MockHerdrAdapter::new("switched by user [M]"));
            self.adapter = wrap_with_swarm(primary, swarm_enabled, true);
            self.set_toast("SWITCHED TO SIMULATED WORKFORCE [MOCK MODE]", 4.0);
        } else {
            let live_cfg = LiveHerdrConfig {
                binary_path: self.cfg.herdr_bin.clone(),
                session: self.cfg.herdr_session.clone(),
                env_overrides: Vec::new(),
            };
            match LiveHerdrAdapter::connect(live_cfg) {
                Ok(live) => {
                    self.adapter = wrap_with_swarm(Box::new(live), swarm_enabled, false);
                    self.set_toast("CONNECTED TO LIVE HERDR-CORE DAEMON", 4.5);
                }
                Err(e) => {
                    self.set_toast(
                        format!("Live herdr-core unavailable ({e}); staying in mock mode"),
                        5.0,
                    );
                }
            }
        }
        self.sync_hosts_and_sessions();
        self.selected_host = None;
        self.selected_cubicle_slot = None;
        self.selected_agent_id = self.sessions.first().map(|s| s.id.clone());
    }

    pub fn cycle_selected_agent(&mut self) {
        if self.sessions.is_empty() {
            return;
        }
        let next_idx = match &self.selected_agent_id {
            Some(cur) => self
                .sessions
                .iter()
                .position(|s| &s.id == cur)
                .map(|i| (i + 1) % self.sessions.len())
                .unwrap_or(0),
            None => 0,
        };
        let next_id = self.sessions[next_idx].id.clone();
        self.select_agent_and_walk(&next_id);
    }

    pub fn handle_world_click(&mut self, sx: f32, sy: f32, w: f32, h: f32) {
        let Some(floor_xz) = self.camera.screen_to_floor(sx, sy, w, h) else {
            return;
        };

        // 1. Check if user clicked on an occupied agent's cubicle first.
        for agent in &self.sessions {
            let slot = self.layout.cubicle_for_slot(agent.cubicle_slot);
            let d = Vec2::new(slot.center.x, slot.center.z).distance(floor_xz);
            if d < 1.35 {
                let id = agent.id.clone();
                self.select_agent_and_walk(&id);
                return;
            }
        }

        // 2. Next check if user clicked on an unoccupied cubicle desk (select its host + slot).
        for slot in &self.layout.cubicles {
            if self.layout.is_cubicle_occupied(slot.slot_index, &self.sessions) {
                continue;
            }
            let d = Vec2::new(slot.center.x, slot.center.z).distance(floor_xz);
            if d < 1.35
                && let Some(pod) = self.layout.host_pods.get(slot.pod_index)
            {
                let host_name = pod.host_name.clone();
                let slot_idx = slot.slot_index;
                self.select_host_and_walk(&host_name, Some(slot_idx));
                return;
            }
        }

        // 3. Empty floor outside cubicles: clear all selection AND A* walk to clicked floor point!
        self.clear_selection();
        self.player.set_walk_destination(floor_xz, &self.layout);
    }

    pub fn run_egui_frame(
        &mut self,
        width_px: u32,
        height_px: u32,
        pixels_per_point: f32,
    ) -> (egui::TexturesDelta, Vec<egui::ClippedPrimitive>) {
        let logical_w = width_px as f32 / pixels_per_point;
        let logical_h = height_px as f32 / pixels_per_point;

        let raw_input = RawInput {
            screen_rect: Some(Rect::from_min_size(
                Pos2::ZERO,
                EguiVec2::new(logical_w, logical_h),
            )),
            time: Some(self.time_secs as f64),
            events: std::mem::take(&mut self.pending_egui_events),
            ..Default::default()
        };

        let adapter_status = self.adapter.status();
        let voice_state = self.voice.state();
        let waveform = self.voice.waveform_bars(self.time_secs);
        let stt_backend = self.voice.stt_backend().to_string();
        let tts_backend = self.voice.tts_backend().to_string();
        let helper_backend = self.voice.helper_backend().to_string();
        let hum_enabled = self.voice.hum_enabled();
        let swarm_enabled = self.adapter.swarm_enabled();
        let memo_text = self.memo_toast.as_ref().map(|(s, _)| s.clone());

        let terminal_snapshot = self
            .terminal_view
            .as_mut()
            .map(ActiveTerminalView::render_snapshot);
        let terminal_focused = self.is_terminal_focused();

        let mut actions = Vec::new();
        let full_output = self.egui_ctx.run_ui(raw_input, |ui| {
            let mut hud_state = HudState {
                viewport_w: logical_w,
                viewport_h: logical_h,
                adapter_status: &adapter_status,
                hosts: &self.hosts,
                sessions: &self.sessions,
                layout: &self.layout,
                player: &self.player,
                camera: &self.camera,
                selected_agent_id: self.selected_agent_id.as_deref(),
                selected_host: self.selected_host.as_deref(),
                selected_cubicle_slot: self.selected_cubicle_slot,
                inspect_open: self.inspect_open,
                terminal_snapshot: terminal_snapshot.as_ref(),
                terminal_focused,
                executive_summary: &self.executive_summary,
                task_input: &mut self.task_input,
                spawn_open: &mut self.spawn_open,
                spawn_name: &mut self.spawn_name,
                spawn_cmd: &mut self.spawn_cmd,
                spawn_host: &mut self.spawn_host,
                voice_state,
                waveform_bars: &waveform,
                stt_backend: &stt_backend,
                tts_backend: &tts_backend,
                helper_backend: &helper_backend,
                ps1_mode: self.ps1_mode,
                hum_enabled,
                swarm_enabled,
                memo_toast: memo_text.as_deref(),
                speech_bubbles: &self.speech_bubbles,
                time_secs: self.time_secs,
            };
            actions = draw_hud(ui.ctx(), &mut hud_state);
        });

        self.handle_hud_actions(actions);
        let primitives = self
            .egui_ctx
            .tessellate(full_output.shapes, pixels_per_point);
        (full_output.textures_delta, primitives)
    }

    pub fn handle_shortcut_key(&mut self, code: KeyCode) {
        if self.is_terminal_focused() {
            if code == KeyCode::Escape {
                if let Some(tv) = self.terminal_view.as_mut() {
                    tv.terminal_focused = false;
                }
                self.set_toast("TERMINAL KEYBOARD FOCUS RELEASED", 2.0);
            }
            return;
        }
        if self.egui_ctx.egui_wants_keyboard_input() {
            if code == KeyCode::Escape {
                if self.spawn_open {
                    self.spawn_open = false;
                } else if self.inspect_open {
                    self.close_inspect();
                } else {
                    self.clear_selection();
                }
            }
            return;
        }
        match code {
            KeyCode::KeyE => {
                if self.inspect_open {
                    self.close_inspect();
                } else if let Some(id) = self.selected_agent_id.clone() {
                    self.open_inspect(&id);
                }
            }
            KeyCode::KeyT => {
                if let Some(id) = self.selected_agent_id.clone() {
                    self.open_inspect(&id);
                }
            }
            KeyCode::KeyH => {
                if let Some(id) = self.selected_agent_id.clone() {
                    self.hurry_up(&id);
                }
            }
            KeyCode::KeyF => {
                if let Some(id) = self.selected_agent_id.clone() {
                    self.send_task(&id, "y", true);
                }
            }
            KeyCode::KeyK => {
                if let Some(id) = self.selected_agent_id.clone()
                    && let Ok(msg) = self.adapter.interrupt(&id)
                {
                    self.set_toast(msg, 4.0);
                }
            }
            KeyCode::KeyV => {
                self.toggle_voice_ptt();
            }
            KeyCode::KeyC => {
                self.camera.mode = self.camera.mode.toggle();
                self.set_toast(format!("CAMERA MODE: {}", self.camera.mode.label()), 3.0);
            }
            KeyCode::KeyP => {
                self.ps1_mode = !self.ps1_mode;
                self.set_toast(
                    if self.ps1_mode {
                        "PS1 VERTEX & COLOR QUANTIZATION: ON"
                    } else {
                        "PS1 VERTEX & COLOR QUANTIZATION: OFF"
                    },
                    3.0,
                );
            }
            KeyCode::KeyU => {
                let next = !self.voice.hum_enabled();
                self.voice.set_hum_enabled(next);
                self.set_toast(
                    if next {
                        "FLUORESCENT HUM: ON"
                    } else {
                        "FLUORESCENT HUM: MUTED"
                    },
                    3.0,
                );
            }
            KeyCode::KeyG => {
                self.toggle_swarm_visibility();
            }
            KeyCode::KeyR => {
                if self.inspect_open
                    && let Some(id) = self.selected_agent_id.clone()
                {
                    self.refresh_terminal_snapshot(&id, true);
                    self.set_toast("TERMINAL FEED REFRESHED", 2.0);
                }
            }
            KeyCode::KeyM => {
                self.toggle_adapter_mode();
            }
            KeyCode::KeyN => {
                if self.spawn_open {
                    self.spawn_open = false;
                } else {
                    self.open_spawn_modal(None);
                }
            }
            KeyCode::Tab => {
                self.cycle_selected_agent();
            }
            KeyCode::Escape => {
                if self.spawn_open {
                    self.spawn_open = false;
                } else if self.inspect_open {
                    self.close_inspect();
                } else if self.selected_agent_id.is_some() || self.selected_host.is_some() {
                    self.clear_selection();
                }
            }
            _ => {}
        }
    }

    /// Forward a winit keyboard event directly into the live attached VT terminal when focused.
    pub fn forward_focused_terminal_key(&mut self, code: KeyCode, text: Option<&str>) {
        if !self.is_terminal_focused() {
            return;
        }
        let Some(agent_id) = self.terminal_view.as_ref().map(|tv| tv.agent_id.clone()) else {
            return;
        };

        if self.modifiers.ctrl {
            let ctrl_key = match code {
                KeyCode::KeyC => Some("ctrl+c"),
                KeyCode::KeyD => Some("ctrl+d"),
                KeyCode::KeyZ => Some("ctrl+z"),
                KeyCode::KeyL => Some("ctrl+l"),
                _ => None,
            };
            if let Some(k) = ctrl_key {
                self.send_terminal_keys(&agent_id, &[k]);
                return;
            }
        }

        let special = match code {
            KeyCode::Enter => Some("enter"),
            KeyCode::Backspace => Some("backspace"),
            KeyCode::Tab => Some("tab"),
            KeyCode::ArrowUp => Some("up"),
            KeyCode::ArrowDown => Some("down"),
            KeyCode::ArrowLeft => Some("left"),
            KeyCode::ArrowRight => Some("right"),
            KeyCode::Home => Some("home"),
            KeyCode::End => Some("end"),
            KeyCode::Delete => Some("delete"),
            _ => None,
        };
        if let Some(k) = special {
            self.send_terminal_keys(&agent_id, &[k]);
            return;
        }

        if let Some(txt) = text {
            let clean: String = txt.chars().filter(|c| !c.is_control()).collect();
            if !clean.is_empty() {
                self.send_terminal_input_bytes(clean.as_bytes());
            }
        }
    }
}

/// Synthesize rich ANSI 24-bit truecolor + box-drawing terminal output for mock agents
/// so mock mode showcases the full Ghostty-compatible VT500 cell-grid CRT renderer!
fn format_rich_ansi_mock_terminal(agent: Option<&AgentSession>, raw_text: &str) -> String {
    let mut out = String::with_capacity(raw_text.len() * 2 + 512);
    let (host, codename, cwd, state) = if let Some(a) = agent {
        (a.host.as_str(), a.codename.as_str(), a.cwd.as_str(), a.state)
    } else {
        ("local", "WORKER", "/workspace", AgentState::Idle)
    };
    let (state_fg, state_lbl) = match state {
        AgentState::Working => ("\x1b[1;38;2;242;194;78m", "WORKING"),
        AgentState::Blocked => ("\x1b[1;38;2;242;92;84m", "BLOCKED"),
        AgentState::Idle => ("\x1b[1;38;2;82;224;134m", "IDLE"),
    };

    // Box-drawing CRT session banner (80 cols wide = `┌` + 78 inner cols + `┐`)
    const INNER_W: usize = 78;
    let prefix_plain = format!(" {codename} @ {host}  ");
    let suffix_plain = format!("  [{state_lbl}] ");
    let avail_cwd = INNER_W.saturating_sub(prefix_plain.chars().count() + suffix_plain.chars().count());
    let cwd_display: String = if cwd.chars().count() > avail_cwd {
        if avail_cwd > 3 {
            let tail: String = cwd
                .chars()
                .rev()
                .take(avail_cwd - 3)
                .collect::<String>()
                .chars()
                .rev()
                .collect();
            format!("...{tail}")
        } else {
            cwd.chars().take(avail_cwd).collect()
        }
    } else {
        cwd.to_string()
    };
    let used_cols =
        prefix_plain.chars().count() + cwd_display.chars().count() + suffix_plain.chars().count();
    let pad = " ".repeat(INNER_W.saturating_sub(used_cols));

    out.push_str("\x1b[38;2;78;112;118m┌──────────────────────────────────────────────────────────────────────────────┐\x1b[0m\r\n");
    out.push_str(&format!(
        "\x1b[38;2;78;112;118m│\x1b[0m \x1b[1;38;2;126;246;168m{codename}\x1b[0m \x1b[2m@\x1b[0m \x1b[1;38;2;110;205;235m{host}\x1b[0m  \x1b[2m{cwd_display}\x1b[0m{pad}  [{state_fg}{state_lbl}\x1b[0m] \x1b[38;2;78;112;118m│\x1b[0m\r\n"
    ));
    out.push_str("\x1b[38;2;78;112;118m└──────────────────────────────────────────────────────────────────────────────┘\x1b[0m\r\n");

    for (idx, line) in raw_text.lines().enumerate() {
        let trimmed = line.trim_start();
        let ts = format!("\x1b[2;38;2;110;132;134m{:02}:{:02}:{:02}\x1b[0m ", 9, 14 + (idx / 6), (idx * 9) % 60);
        if let Some(cmd) = trimmed.strip_prefix('$') {
            out.push_str(&ts);
            out.push_str("\x1b[1;38;2;82;224;134m$\x1b[0m");
            out.push_str("\x1b[1;38;2;236;244;240m");
            out.push_str(cmd);
            out.push_str("\x1b[0m\r\n");
        } else if trimmed.contains("[!]")
            || trimmed.contains("PERMISSION REQUIRED")
            || trimmed.contains("BLOCKED")
            || trimmed.contains("dead-lock")
            || trimmed.contains("ERROR")
        {
            out.push_str(&ts);
            out.push_str("\x1b[1;38;2;242;92;84m");
            out.push_str(line);
            out.push_str("\x1b[0m\r\n");
        } else if trimmed.contains("... ok")
            || trimmed.contains("PASS")
            || trimmed.contains("0 errors")
            || trimmed.contains("All checks green")
            || trimmed.contains("... OK")
            || trimmed.contains("All 128 checks passed")
        {
            out.push_str(&ts);
            out.push_str("\x1b[1;38;2;82;224;134m");
            out.push_str(line);
            out.push_str("\x1b[0m\r\n");
        } else if trimmed.contains("running")
            || trimmed.contains("Compiling")
            || trimmed.contains("Epoch")
            || trimmed.starts_with("●")
            || trimmed.contains("[Y]")
        {
            out.push_str(&ts);
            out.push_str("\x1b[38;2;242;194;78m");
            out.push_str(line);
            out.push_str("\x1b[0m\r\n");
        } else if trimmed.starts_with('[')
            && let Some(close) = trimmed.find(']')
        {
            out.push_str(&ts);
            out.push_str("\x1b[38;2;110;205;235m");
            out.push_str(&trimmed[..=close]);
            out.push_str("\x1b[0m");
            out.push_str(&trimmed[close + 1..]);
            out.push_str("\r\n");
        } else {
            out.push_str(&ts);
            out.push_str(line);
            out.push_str("\r\n");
        }
    }

    // Active prompt line leaving cursor positioned visibly at the bottom!
    out.push_str(&format!(
        "\r\n\x1b[1;38;2;126;246;168m{codename}@{host}\x1b[0m:\x1b[38;2;110;205;235m~\x1b[0m$ "
    ));
    out
}

fn wrap_with_swarm(
    primary: Box<dyn HerdrAdapter>,
    swarm_enabled: bool,
    mock_swarm_fallback: bool,
) -> Box<dyn HerdrAdapter> {
    let composite =
        CompositeAdapter::with_default_swarm(primary).with_mock_swarm_fallback(mock_swarm_fallback);
    composite.set_swarm_enabled(swarm_enabled);
    Box::new(composite)
}

fn create_adapter(cfg: &AppConfig) -> Box<dyn HerdrAdapter> {
    let primary: Box<dyn HerdrAdapter> = if cfg.force_mock {
        info!("Starting in mock workforce mode (--mock)");
        Box::new(MockHerdrAdapter::new("cli --mock"))
    } else {
        let live_cfg = LiveHerdrConfig {
            binary_path: cfg.herdr_bin.clone(),
            session: cfg.herdr_session.clone(),
            env_overrides: Vec::new(),
        };

        match LiveHerdrAdapter::connect(live_cfg) {
            Ok(live) => {
                let live_sessions = live.poll_sessions();
                if live_sessions.is_empty() {
                    info!(
                        "Connected to live herdr-core (0 active terminals; use [N] to launch or [M] for mock demo)"
                    );
                }
                Box::new(live)
            }
            Err(e) => {
                warn!(
                    "herdr-core not attached ({e}); falling back seamlessly to mock workforce mode"
                );
                Box::new(MockHerdrAdapter::new("herdr-core unavailable"))
            }
        }
    };

    wrap_with_swarm(primary, cfg.enable_swarm, cfg.force_mock)
}

/// Render a full 3D + HUD screenshot offscreen using the real GPU (no display window needed!).
pub fn run_headless_screenshot(cfg: AppConfig, output_path: PathBuf) -> Result<()> {
    let width = cfg.width;
    let height = cfg.height;
    let (device, queue) = create_headless_device()?;
    let mut core = MidMngmntCore::new(cfg);

    // Advance a few frames so animations, camera damping, and deterministic summaries settle.
    for _ in 0..8 {
        core.update(0.05);
    }
    // Give background local summary helper (or live attach first-paint) a moment to complete.
    if core.inspect_open {
        std::thread::sleep(Duration::from_millis(120));
        core.update(0.05);
    }

    let mut renderer = OfficeRenderer::new(
        device,
        queue,
        wgpu::TextureFormat::Rgba8UnormSrgb,
        width,
        height,
        &core.layout,
    );

    let (mut delta1, _) = core.run_egui_frame(width, height, 1.0);
    let (delta2, prims_final) = core.run_egui_frame(width, height, 1.0);
    delta1.append(delta2);
    let mut delta_final = delta1;

    let params = RenderParams {
        time_secs: core.time_secs,
        ps1_mode: core.ps1_mode,
        crt_flicker: 1.0,
    };

    renderer.render_offscreen_png(
        &output_path,
        &core.layout,
        &core.sessions,
        &core.player,
        core.selected_agent_id.as_deref(),
        core.selected_host.as_deref(),
        core.selected_cubicle_slot,
        &core.camera,
        &params,
        1.0,
        &mut delta_final,
        &prims_final,
    )?;

    info!(path = %output_path.display(), "Saved MidMngmnt GPU screenshot");
    Ok(())
}

/// Interactive windowed `winit 0.30` + `wgpu 30` application runner.
pub fn run_windowed(cfg: AppConfig) -> Result<()> {
    let event_loop = EventLoop::new().context("Failed creating winit event loop")?;
    event_loop.set_control_flow(ControlFlow::Poll);
    let mut runner = WindowedApp::new(cfg);
    event_loop
        .run_app(&mut runner)
        .context("winit event loop exited with error")?;
    Ok(())
}

struct GpuWindowState {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    surface_config: wgpu::SurfaceConfiguration,
    renderer: OfficeRenderer,
}

struct WindowedApp {
    core: MidMngmntCore,
    gpu: Option<GpuWindowState>,
    last_frame: Instant,
}

impl WindowedApp {
    fn new(cfg: AppConfig) -> Self {
        Self {
            core: MidMngmntCore::new(cfg),
            gpu: None,
            last_frame: Instant::now(),
        }
    }
}

impl ApplicationHandler for WindowedApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.gpu.is_some() {
            return;
        }
        let attrs = WindowAttributes::default()
            .with_title("MidMngmnt v1.0.0 — THE WORK IS IMPORTANT")
            .with_inner_size(LogicalSize::new(self.core.cfg.width, self.core.cfg.height));

        let window = Arc::new(
            event_loop
                .create_window(attrs)
                .expect("Failed creating MidMngmnt window"),
        );

        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let surface = instance
            .create_surface(Arc::clone(&window))
            .expect("Failed creating wgpu surface");

        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
            ..Default::default()
        }))
        .expect("Failed finding compatible GPU adapter");

        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("midmngmnt_device"),
            ..Default::default()
        }))
        .expect("Failed opening GPU device");

        let size = window.inner_size();
        let caps = surface.get_capabilities(&adapter);
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| f.is_srgb())
            .unwrap_or(caps.formats[0]);

        let surface_config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            color_space: wgpu::SurfaceColorSpace::Auto,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: wgpu::PresentMode::Fifo,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
        };
        surface.configure(&device, &surface_config);

        let renderer = OfficeRenderer::new(
            device,
            queue,
            format,
            surface_config.width,
            surface_config.height,
            &self.core.layout,
        );

        self.gpu = Some(GpuWindowState {
            window,
            surface,
            surface_config,
            renderer,
        });
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        let scale = self
            .gpu
            .as_ref()
            .map(|g| g.window.scale_factor() as f32)
            .unwrap_or(1.0);

        match event {
            WindowEvent::CloseRequested => {
                self.core.close_inspect();
                event_loop.exit();
            }
            WindowEvent::Resized(new_size) => {
                if let Some(gpu) = &mut self.gpu
                    && new_size.width > 0
                    && new_size.height > 0
                {
                    gpu.surface_config.width = new_size.width;
                    gpu.surface_config.height = new_size.height;
                    gpu.surface
                        .configure(gpu.renderer.device(), &gpu.surface_config);
                    gpu.renderer.resize(new_size.width, new_size.height);
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                let pos = Pos2::new(position.x as f32 / scale, position.y as f32 / scale);
                self.core.last_cursor_pos = pos;
                self.core.pending_egui_events.push(Event::PointerMoved(pos));
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let pressed = state == ElementState::Pressed;
                let egui_btn = match button {
                    MouseButton::Left => Some(PointerButton::Primary),
                    MouseButton::Right => Some(PointerButton::Secondary),
                    MouseButton::Middle => Some(PointerButton::Middle),
                    _ => None,
                };
                if let Some(btn) = egui_btn {
                    self.core.pending_egui_events.push(Event::PointerButton {
                        pos: self.core.last_cursor_pos,
                        button: btn,
                        pressed,
                        modifiers: self.core.modifiers,
                    });
                }
                if pressed
                    && button == MouseButton::Left
                    && !self.core.egui_ctx.egui_wants_pointer_input()
                    && let Some(gpu) = &self.gpu
                {
                    let w = gpu.surface_config.width as f32 / scale;
                    let h = gpu.surface_config.height as f32 / scale;
                    self.core.handle_world_click(
                        self.core.last_cursor_pos.x,
                        self.core.last_cursor_pos.y,
                        w,
                        h,
                    );
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let dy = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y,
                    MouseScrollDelta::PixelDelta(p) => (p.y as f32) / 40.0,
                };
                if self.core.egui_ctx.egui_wants_pointer_input() {
                    self.core.pending_egui_events.push(Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Line,
                        delta: EguiVec2::new(0.0, dy),
                        modifiers: self.core.modifiers,
                        phase: egui::TouchPhase::Move,
                        source: egui::MouseWheelSource::Unknown,
                    });
                } else {
                    self.core.camera.zoom_by(dy);
                }
            }
            WindowEvent::ModifiersChanged(mods) => {
                let st = mods.state();
                self.core.modifiers = Modifiers {
                    alt: st.alt_key(),
                    ctrl: st.control_key(),
                    shift: st.shift_key(),
                    mac_cmd: false,
                    command: st.control_key(),
                };
            }
            WindowEvent::KeyboardInput { event, .. } => {
                let pressed = event.state == ElementState::Pressed;
                if let PhysicalKey::Code(code) = event.physical_key {
                    if pressed {
                        self.core.pressed_keys.insert(code);
                        if self.core.is_terminal_focused()
                            && !self.core.egui_ctx.egui_wants_keyboard_input()
                        {
                            if code == KeyCode::Escape {
                                self.core.handle_shortcut_key(code);
                            } else {
                                self.core
                                    .forward_focused_terminal_key(code, event.text.as_deref());
                            }
                            return;
                        }
                        if !event.repeat {
                            self.core.handle_shortcut_key(code);
                        }
                    } else {
                        self.core.pressed_keys.remove(&code);
                    }
                    if let Some(ek) = map_winit_key(code) {
                        self.core.pending_egui_events.push(Event::Key {
                            key: ek,
                            physical_key: Some(ek),
                            pressed,
                            repeat: event.repeat,
                            modifiers: self.core.modifiers,
                        });
                    }
                }
                if pressed
                    && let Some(txt) = &event.text
                {
                    let clean: String = txt.chars().filter(|c| !c.is_control()).collect();
                    if !clean.is_empty() {
                        self.core.pending_egui_events.push(Event::Text(clean));
                    }
                }
            }
            WindowEvent::RedrawRequested => {
                let now = Instant::now();
                let dt = now.duration_since(self.last_frame).as_secs_f32();
                self.last_frame = now;

                self.core.update(dt);

                if let Some(gpu) = &mut self.gpu {
                    if gpu.renderer.layout_signature() != self.core.layout_signature {
                        gpu.renderer.rebuild_static_mesh(&self.core.layout);
                    }
                    let w = gpu.surface_config.width;
                    let h = gpu.surface_config.height;
                    let (mut delta, prims) = self.core.run_egui_frame(w, h, scale);

                    match gpu.surface.get_current_texture() {
                        wgpu::CurrentSurfaceTexture::Success(frame)
                        | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => {
                            let view = frame
                                .texture
                                .create_view(&wgpu::TextureViewDescriptor::default());
                            let params = RenderParams {
                                time_secs: self.core.time_secs,
                                ps1_mode: self.core.ps1_mode,
                                crt_flicker: 1.0,
                            };
                            gpu.renderer.render_to_view(
                                &view,
                                &self.core.layout,
                                &self.core.sessions,
                                &self.core.player,
                                self.core.selected_agent_id.as_deref(),
                                self.core.selected_host.as_deref(),
                                self.core.selected_cubicle_slot,
                                &self.core.camera,
                                &params,
                                scale,
                                &mut delta,
                                &prims,
                            );
                            gpu.renderer.queue().present(frame);
                        }
                        wgpu::CurrentSurfaceTexture::Lost
                        | wgpu::CurrentSurfaceTexture::Outdated => {
                            gpu.surface
                                .configure(gpu.renderer.device(), &gpu.surface_config);
                        }
                        wgpu::CurrentSurfaceTexture::Timeout
                        | wgpu::CurrentSurfaceTexture::Occluded => {}
                        other => {
                            warn!("Surface frame error: {other:?}");
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, _event_loop: &ActiveEventLoop) {
        if let Some(gpu) = &self.gpu {
            gpu.window.request_redraw();
        }
    }
}

fn map_winit_key(code: KeyCode) -> Option<Key> {
    Some(match code {
        KeyCode::Backspace => Key::Backspace,
        KeyCode::Tab => Key::Tab,
        KeyCode::Enter => Key::Enter,
        KeyCode::Escape => Key::Escape,
        KeyCode::Space => Key::Space,
        KeyCode::Delete => Key::Delete,
        KeyCode::ArrowLeft => Key::ArrowLeft,
        KeyCode::ArrowRight => Key::ArrowRight,
        KeyCode::ArrowUp => Key::ArrowUp,
        KeyCode::ArrowDown => Key::ArrowDown,
        KeyCode::Home => Key::Home,
        KeyCode::End => Key::End,
        KeyCode::KeyA => Key::A,
        KeyCode::KeyC => Key::C,
        KeyCode::KeyV => Key::V,
        KeyCode::KeyX => Key::X,
        KeyCode::KeyZ => Key::Z,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_mock_cfg(enable_swarm: bool, select_swarm: bool, start_inspect: bool) -> AppConfig {
        AppConfig {
            force_mock: true,
            herdr_bin: None,
            herdr_session: None,
            initial_camera: CameraMode::Isometric,
            ps1_mode: false,
            enable_audio: false,
            start_inspect,
            enable_swarm,
            select_swarm,
            width: 1280,
            height: 720,
        }
    }

    #[test]
    fn select_swarm_inspect_uses_read_only_swarm_feed_and_toggle_g_hides_pods() {
        let mut core = MidMngmntCore::new(test_mock_cfg(true, true, true));

        assert!(core.adapter.swarm_enabled());
        assert!(
            core.sessions.iter().any(|s| s.is_swarm()),
            "mock mode with swarm enabled should include active or fallback swarm workers"
        );
        let sel = core
            .selected_agent_id
            .as_deref()
            .expect("selected agent id");
        assert!(
            mid_core::is_swarm_agent_id(sel),
            "select_swarm should focus a swarm worker on launch, got {sel}"
        );
        assert!(core.inspect_open);

        let tv = core
            .terminal_view
            .as_ref()
            .expect("terminal view open for swarm worker");
        assert!(tv.is_swarm_feed);
        assert!(!tv.is_live_stream);
        assert!(tv.attach_client.is_none());
        let plain = tv.plain_text();
        assert!(
            plain.contains("ANTIGRAVITY SWARM"),
            "swarm VT500 feed should render rich ANSI swarm header; got:\n{plain}"
        );

        // Read-only swarm feed must refuse interactive keyboard focus.
        core.handle_hud_actions(vec![HudAction::SetTerminalFocus(true)]);
        assert!(!core.is_terminal_focused());

        // `[G]` toggles Antigravity swarm pods off and updates layout & sessions cleanly.
        let sig_with_swarm = core.layout_signature;
        core.handle_shortcut_key(KeyCode::KeyG);
        assert!(!core.adapter.swarm_enabled());
        assert!(core.sessions.iter().all(|s| !s.is_swarm()));
        assert_ne!(core.layout_signature, sig_with_swarm);

        // Toggling `[G]` back on restores the swarm pod and layout signature.
        core.handle_shortcut_key(KeyCode::KeyG);
        assert!(core.adapter.swarm_enabled());
        assert!(core.sessions.iter().any(|s| s.is_swarm()));
        assert_eq!(core.layout_signature, sig_with_swarm);
    }

    #[test]
    fn no_swarm_flag_starts_with_swarm_pods_hidden() {
        let core = MidMngmntCore::new(test_mock_cfg(false, false, false));
        assert!(!core.adapter.swarm_enabled());
        assert!(core.sessions.iter().all(|s| !s.is_swarm()));
        assert!(
            core.hosts
                .iter()
                .all(|h| !mid_core::is_swarm_host_name(&h.name))
        );
    }

    #[test]
    fn layered_escape_and_empty_floor_click_unselect_without_reselecting_on_update() {
        let mut core = MidMngmntCore::new(test_mock_cfg(false, false, true));
        assert!(core.selected_agent_id.is_some());
        assert!(core.inspect_open);

        // Open spawn modal on top of inspect.
        core.open_spawn_modal(None);
        assert!(core.spawn_open);

        // Esc 1: closes spawn modal, keeps inspect & agent selected.
        core.handle_shortcut_key(KeyCode::Escape);
        assert!(!core.spawn_open);
        assert!(core.inspect_open);
        assert!(core.selected_agent_id.is_some());

        // Esc 2: closes inspect, keeps agent selected.
        core.handle_shortcut_key(KeyCode::Escape);
        assert!(!core.inspect_open);
        assert!(core.selected_agent_id.is_some());

        // Esc 3: clears selection completely.
        core.handle_shortcut_key(KeyCode::Escape);
        assert!(core.selected_agent_id.is_none());
        assert!(core.selected_host.is_none());
        assert!(core.selected_cubicle_slot.is_none());

        // Running update/sync (even while walking near a cubicle) must NOT force re-selection.
        if let Some(first) = core.sessions.first() {
            let slot = core.layout.cubicle_for_slot(first.cubicle_slot);
            core.player.pos = slot.inspect_stand_pos;
            core.player.is_moving = true;
        }
        for _ in 0..5 {
            core.update(0.05);
        }
        assert!(
            core.selected_agent_id.is_none(),
            "update/sync must not override an unselected state"
        );

        // Shortcuts with nothing selected must remain safe no-ops.
        for key in [
            KeyCode::KeyE,
            KeyCode::KeyT,
            KeyCode::KeyH,
            KeyCode::KeyF,
            KeyCode::KeyK,
        ] {
            core.handle_shortcut_key(key);
        }
        assert!(!core.inspect_open);
        assert!(core.selected_agent_id.is_none());

        // Select an agent, then click empty open floor -> unselects AND walks.
        let first_id = core.sessions[0].id.clone();
        core.select_agent_and_walk(&first_id);
        assert_eq!(core.selected_agent_id.as_deref(), Some(first_id.as_str()));

        let open_floor = core.layout.spawn_pos;
        let sp = core
            .camera
            .world_to_screen(open_floor, 1280.0, 720.0)
            .expect("spawn_pos visible on screen");
        core.handle_world_click(sp.x, sp.y, 1280.0, 720.0);
        assert!(core.selected_agent_id.is_none());
        assert!(core.selected_host.is_none());
        assert!(core.player.walk_target.is_some());
    }

    #[test]
    fn host_and_vacant_cubicle_selection_and_targeted_spawn_work() {
        let mut core = MidMngmntCore::new(test_mock_cfg(false, false, false));

        // Default spawn name must never be the confusing hardcoded "helper-02".
        assert_ne!(core.spawn_name, "helper-02");
        assert!(core.spawn_name.starts_with("agent-"));

        // Find a remote host (e.g. macbookpro) and verify selecting an unoccupied cubicle selects that host.
        let remote_host = core
            .hosts
            .iter()
            .find(|h| !h.is_local && h.connected && !mid_core::is_swarm_host_name(&h.name))
            .expect("mock mode includes a connected remote host")
            .name
            .clone();

        // Click via HudAction::SelectHost -> mutually exclusive with agent selection.
        core.handle_hud_actions(vec![HudAction::SelectHost {
            host_name: remote_host.clone(),
            cubicle_slot: None,
        }]);
        assert!(core.selected_agent_id.is_none());
        assert_eq!(core.selected_host.as_deref(), Some(remote_host.as_str()));
        assert!(core.selected_cubicle_slot.is_some());

        // Pressing [N] with a host selected pre-fills spawn_host to that host.
        core.handle_shortcut_key(KeyCode::KeyN);
        assert!(core.spawn_open);
        assert_eq!(core.spawn_host, remote_host);

        // Spawn a new agent onto that remote host.
        let before_count = core
            .sessions
            .iter()
            .filter(|s| s.host == remote_host)
            .count();
        core.handle_hud_actions(vec![HudAction::SpawnNewAgent {
            name: "agent-01".to_string(),
            command: "sh".to_string(),
            host: Some(remote_host.clone()),
        }]);

        let after_count = core
            .sessions
            .iter()
            .filter(|s| s.host == remote_host)
            .count();
        assert_eq!(after_count, before_count + 1);
        assert!(core.selected_host.is_none());
        assert!(core.selected_cubicle_slot.is_none());
        let sel_id = core
            .selected_agent_id
            .as_deref()
            .expect("newly spawned agent should be selected");
        let spawned = core
            .sessions
            .iter()
            .find(|s| s.id == sel_id)
            .expect("spawned session present");
        assert_eq!(spawned.host, remote_host);

        // Next generated default name must skip "agent-01" and return "agent-02".
        assert_eq!(
            MidMngmntCore::next_available_agent_name(&core.sessions),
            "agent-02"
        );

        // Clicking an unoccupied cubicle directly in the 3D world selects its host + cubicle slot.
        if let Some(vacant) = core
            .layout
            .cubicles
            .iter()
            .find(|slot| !core.layout.is_cubicle_occupied(slot.slot_index, &core.sessions))
            .copied()
        {
            let expected_host = core.layout.host_pods[vacant.pod_index].host_name.clone();
            if let Some(sp) = core
                .camera
                .world_to_screen(vacant.center, 1280.0, 720.0)
            {
                core.handle_world_click(sp.x, sp.y, 1280.0, 720.0);
                assert!(core.selected_agent_id.is_none());
                assert_eq!(core.selected_host.as_deref(), Some(expected_host.as_str()));
                assert_eq!(core.selected_cubicle_slot, Some(vacant.slot_index));
            }
        }

        // Exercise HUD frame rendering across all selection/menu states without panicking.
        let (mut d1, _) = core.run_egui_frame(1280, 720, 1.0); // host selected
        d1.clear();
        core.handle_hud_actions(vec![HudAction::ClearSelection]);
        assert!(core.selected_agent_id.is_none());
        assert!(core.selected_host.is_none());
        let (mut d2, _) = core.run_egui_frame(1280, 720, 1.0); // nothing selected
        d2.clear();
        core.open_spawn_modal(Some(&remote_host));
        let (mut d3, _) = core.run_egui_frame(1280, 720, 1.0); // spawn modal open
        d3.clear();
    }
}
