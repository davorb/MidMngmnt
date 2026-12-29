use crate::camera::{CameraMode, OfficeCamera};
use crate::cfo_metrics::{CfoReport, collect_cfo_report};
use crate::cfo_view::{CfoTab, CfoUiState};
use crate::hud::{HudAction, HudState, SpeechBubble, configure_retro_style, draw_hud};
use crate::kanban_view::{KanbanUiState, find_live_terminal_session};
use crate::renderer::{
    CfoOfficeVisual, KanbanBoardVisual, OfficeRenderer, RenderParams, create_headless_device,
};
use crate::terminal_view::{
    FullscreenTerminalUiState, TERM_FONT_SIZE_DEFAULT, TERM_FONT_SIZE_MAX, TERM_FONT_SIZE_MIN,
    TerminalRenderSnapshot, copy_to_clipboard, encode_terminal_key, estimate_fullscreen_grid,
    extract_selected_text, format_paste_payload, install_terminal_fonts, paste_from_clipboard,
};
use anyhow::{Context, Result};
use egui::{
    Event, Key, Modifiers, OutputCommand, PointerButton, Pos2, RawInput, Rect, Vec2 as EguiVec2,
};
use glam::Vec2;
use mid_core::dialogue;
use mid_core::{
    AgentSession, AgentState, CompositeAdapter, HerdrAdapter, HostInfo, LiveHerdrAdapter,
    LiveHerdrConfig, MockHerdrAdapter, OfficeLayout, PlayerState, WorkerBreakSim,
    WorkerSimEventKind,
};
use mid_kanban::{
    ActorKind, AutoSessionLauncher, BoardService, BoardSnapshot, CardEvent, CardPlanPatch,
    CardStatus, DEFAULT_IDLE_BLOCK_GRACE, DispatchOutcome, FactoryConfig, FactoryDispatcher,
    HerdrLauncherConfig, KanbanError, NewCardRequest, PlannerConfig, PlannerDispatchOutcome,
    ReviewPreview, SessionLauncher, VerificationConfig, VerificationReport, format_blocked_reason,
    has_unplanned_todo_cards, now_epoch_secs,
};
use mid_term::{HerdrAttachClient, HerdrAttachConfig, Palette, TerminalEmulator};
use mid_voice::{ChimeKind, VoiceEngine, VoiceEvent};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tracing::{info, warn};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key as WinitKey, KeyCode, NamedKey, PhysicalKey};
use winit::window::{Window, WindowAttributes, WindowId};

/// Abstraction over the window manager clipboard (CLIPBOARD + Linux PRIMARY selection) so
/// both live window events and headless unit tests exercise identical copy/cut/paste paths.
pub trait ClipboardBackend: Send + Sync {
    fn read_text(&self, primary: bool) -> Option<String>;
    fn write_text(&self, text: &str, primary: bool) -> bool;
}

struct SystemClipboard;

impl ClipboardBackend for SystemClipboard {
    fn read_text(&self, primary: bool) -> Option<String> {
        paste_from_clipboard(primary)
    }

    fn write_text(&self, text: &str, primary: bool) -> bool {
        copy_to_clipboard(text, primary)
    }
}

/// Abstraction over the native OS directory chooser so live sessions open the platform's
/// native folder selector (`rfd`) while headless unit tests inject deterministic responses.
pub trait FolderPickerBackend: Send + Sync {
    fn pick_folder(&self, starting_dir: Option<&Path>) -> Option<PathBuf>;
}

struct SystemFolderPicker;

impl FolderPickerBackend for SystemFolderPicker {
    fn pick_folder(&self, starting_dir: Option<&Path>) -> Option<PathBuf> {
        let mut dialog = rfd::FileDialog::new().set_title("Select Repository Folder");
        if let Some(dir) = starting_dir.filter(|p| p.is_dir()) {
            dialog = dialog.set_directory(dir);
        }
        dialog.pick_folder()
    }
}

/// Resolve the best existing starting directory for the native folder selector from the
/// user's current repository path input (falling back to nearest existing ancestor or CWD).
fn resolve_folder_picker_start_dir(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if !trimmed.is_empty() {
        let candidate = PathBuf::from(trimmed);
        if candidate.is_dir() {
            return Some(std::fs::canonicalize(&candidate).unwrap_or(candidate));
        }
        for ancestor in candidate.ancestors().skip(1) {
            if ancestor.is_dir() {
                return Some(std::fs::canonicalize(ancestor).unwrap_or_else(|_| ancestor.to_path_buf()));
            }
        }
    }
    std::env::current_dir().ok().filter(|p| p.is_dir())
}

/// Normalize clipboard line endings (`\r\n` and `\r` -> `\n`) before injecting into egui `TextEdit`.
fn normalize_paste_text(raw: &str) -> String {
    raw.replace("\r\n", "\n").replace('\r', "\n")
}

/// Filter out Unicode Private Use Area characters emitted by some platforms (e.g. macOS fn keys).
fn is_private_use_char(c: char) -> bool {
    ('\u{E000}'..='\u{F8FF}').contains(&c)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EguiClipboardCommand {
    Copy,
    Cut,
    Paste,
}

#[derive(Debug, Clone)]
pub struct AppConfig {
    pub force_mock: bool,
    pub herdr_bin: Option<PathBuf>,
    pub herdr_session: Option<String>,
    pub initial_camera: CameraMode,
    pub enable_audio: bool,
    pub start_inspect: bool,
    pub start_kanban: bool,
    pub select_kanban: bool,
    pub start_cfo: bool,
    pub select_cfo: bool,
    pub initial_cfo_tab: CfoTab,
    pub kanban_state_dir: Option<PathBuf>,
    pub enable_swarm: bool,
    pub select_swarm: bool,
    pub width: u32,
    pub height: u32,
    pub max_fps: u32,
    pub sim_secs: Option<f32>,
}

impl AppConfig {
    pub fn screenshot_or_sync_preview(&self) -> bool {
        self.sim_secs.is_some() || !self.enable_audio
    }
}

/// Active VT500/Ghostty-compatible terminal session for the currently inspected agent.
/// Drops its `HerdrAttachClient` automatically when closed or switched, killing only
/// the local `herdr-core connect` pipe and never touching the `herdr-core` server.
pub struct ActiveTerminalView {
    pub agent_id: String,
    pub attach_client: Option<HerdrAttachClient>,
    pub fallback_emulator: TerminalEmulator,
    pub last_snapshot_raw: String,
    pub mock_input_line: String,
    pub last_pty_size: (usize, usize),
    pub is_live_stream: bool,
    pub is_swarm_feed: bool,
    pub scroll_offset: usize,
    pub terminal_focused: bool,
}

impl ActiveTerminalView {
    fn new_snapshot(agent_id: impl Into<String>, cols: usize, rows: usize) -> Self {
        Self {
            agent_id: agent_id.into(),
            attach_client: None,
            fallback_emulator: TerminalEmulator::with_options(
                cols.max(40),
                rows.max(12),
                4000,
                Palette::herdr_dark(),
            ),
            last_snapshot_raw: String::new(),
            mock_input_line: String::new(),
            last_pty_size: (cols, rows),
            is_live_stream: false,
            is_swarm_feed: false,
            scroll_offset: 0,
            terminal_focused: true,
        }
    }

    fn new_swarm_feed(agent_id: impl Into<String>, cols: usize, rows: usize) -> Self {
        Self {
            agent_id: agent_id.into(),
            attach_client: None,
            fallback_emulator: TerminalEmulator::with_options(
                cols.max(40),
                rows.max(12),
                4000,
                Palette::herdr_dark(),
            ),
            last_snapshot_raw: String::new(),
            mock_input_line: String::new(),
            last_pty_size: (cols, rows),
            is_live_stream: false,
            is_swarm_feed: true,
            scroll_offset: 0,
            terminal_focused: false,
        }
    }

    fn new_live(
        agent_id: impl Into<String>,
        client: HerdrAttachClient,
        cols: usize,
        rows: usize,
    ) -> Self {
        Self {
            agent_id: agent_id.into(),
            attach_client: Some(client),
            fallback_emulator: TerminalEmulator::with_options(
                cols.max(40),
                rows.max(12),
                4000,
                Palette::herdr_dark(),
            ),
            last_snapshot_raw: String::new(),
            mock_input_line: String::new(),
            last_pty_size: (cols, rows),
            is_live_stream: true,
            is_swarm_feed: false,
            scroll_offset: 0,
            terminal_focused: true,
        }
    }

    #[cfg(test)]
    pub fn plain_text(&self) -> String {
        if self.is_live_stream
            && let Some(client) = &self.attach_client
        {
            return client.with_emulator(|emu| emu.plain_text());
        }
        self.fallback_emulator.plain_text()
    }

    fn terminal_modes(&self) -> (bool, bool, bool, usize) {
        if self.is_live_stream
            && let Some(client) = &self.attach_client
        {
            return client.with_emulator(|emu| {
                (
                    emu.application_cursor_keys(),
                    emu.bracketed_paste(),
                    emu.kitty_keyboard_enabled(),
                    emu.rows(),
                )
            });
        }
        (
            self.fallback_emulator.application_cursor_keys(),
            self.fallback_emulator.bracketed_paste(),
            self.fallback_emulator.kitty_keyboard_enabled(),
            self.fallback_emulator.rows(),
        )
    }

    fn resize(&mut self, cols: usize, rows: usize) {
        let cols = cols.clamp(32, 320);
        let rows = rows.clamp(10, 140);
        if self.last_pty_size == (cols, rows) {
            return;
        }
        self.last_pty_size = (cols, rows);
        if self.is_live_stream
            && let Some(client) = &self.attach_client
            && client.is_connected()
        {
            let _ = client.send_resize(cols as u16, rows as u16);
        }
        self.fallback_emulator.resize(cols, rows);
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
                    is_alt_screen: emu.is_alt_screen(),
                    application_cursor_keys: emu.application_cursor_keys(),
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
            is_alt_screen: emu.is_alt_screen(),
            application_cursor_keys: emu.application_cursor_keys(),
            title: emu.title().to_string(),
        }
    }
}

/// Exclusive per-machine Kanban Software Factory runtime state.
pub struct HostKanbanBoard {
    pub host_name: String,
    pub is_local: bool,
    pub service: Arc<BoardService>,
    pub dispatcher: Arc<FactoryDispatcher>,
    pub snapshot_epoch: u64,
    pub auto_dispatch_cooldown: f32,
    pub last_auto_defer_reason: Option<String>,
    pub bg_in_flight: Arc<AtomicBool>,
    pub idle_timers: HashMap<String, f32>,
    pub auto_blocked_cards: HashSet<String>,
}

struct KanbanBgMessage {
    host_name: String,
    epoch: u64,
    snapshot: Option<BoardSnapshot>,
    selected_card_id: Option<String>,
    selected_events: Vec<CardEvent>,
    swept_count: usize,
    attention_flagged: usize,
    recovered_leases: usize,
    failed_sessions: usize,
    guardrail_tripped: usize,
    auto_dispatched: Option<DispatchOutcome>,
    auto_dispatch_deferred: Option<String>,
    auto_dispatch_error: Option<String>,
    auto_planned: Option<PlannerDispatchOutcome>,
    auto_plan_error: Option<String>,
    auto_approved: Vec<String>,
    auto_approve_conflicts: Vec<String>,
    auto_approve_failed: Vec<String>,
}

struct ReviewBgMessage {
    host_name: String,
    preview: ReviewPreview,
}

struct VerifyBgMessage {
    host_name: String,
    card_id: String,
    result: Result<VerificationReport, String>,
}

struct FolderPickerBgMessage {
    host_name: String,
    picked: Option<PathBuf>,
}

/// Core interactive state shared between windowed mode and headless `--screenshot` verification.
pub struct MidMngmntCore {
    pub cfg: AppConfig,
    pub layout: OfficeLayout,
    pub layout_signature: u64,
    pub hosts: Vec<HostInfo>,
    pub player: PlayerState,
    pub worker_sim: WorkerBreakSim,
    pub camera: OfficeCamera,
    pub adapter: Box<dyn HerdrAdapter>,
    pub voice: VoiceEngine,
    pub sessions: Vec<AgentSession>,
    pub selected_agent_id: Option<String>,
    pub selected_host: Option<String>,
    pub selected_cubicle_slot: Option<usize>,
    pub selected_kanban_host: Option<String>,
    pub selected_cfo_office: bool,
    pub inspect_open: bool,
    pub kanban_open: bool,
    pub cfo_open: bool,
    pub cfo_report: Option<CfoReport>,
    pub cfo_ui: CfoUiState,
    cfo_refresh_timer: f32,
    cfo_bg_tx: Sender<CfoReport>,
    cfo_bg_rx: Receiver<CfoReport>,
    cfo_bg_in_flight: Arc<AtomicBool>,
    /// Exclusive Kanban board runtime (DB + dispatcher + timers) per machine/host.
    pub kanban_boards: HashMap<String, HostKanbanBoard>,
    /// Latest per-machine Kanban board snapshots (borrowed zero-copy by HUD & renderer).
    pub kanban_snapshots: HashMap<String, BoardSnapshot>,
    kanban_resource_probe: Arc<dyn mid_kanban::ResourceProbe>,
    pub kanban_selected_events: Vec<CardEvent>,
    pub kanban_review_preview: Option<ReviewPreview>,
    pub kanban_ui: KanbanUiState,
    kanban_refresh_timer: f32,
    kanban_sweep_timer: f32,
    pub allow_kanban_auto_dispatch: bool,
    kanban_bg_tx: Sender<KanbanBgMessage>,
    kanban_bg_rx: Receiver<KanbanBgMessage>,
    review_bg_tx: Sender<ReviewBgMessage>,
    review_bg_rx: Receiver<ReviewBgMessage>,
    review_bg_in_flight: Arc<AtomicBool>,
    verify_bg_tx: Sender<VerifyBgMessage>,
    verify_bg_rx: Receiver<VerifyBgMessage>,
    verify_bg_in_flight: Arc<AtomicBool>,
    folder_picker_tx: Sender<FolderPickerBgMessage>,
    folder_picker_rx: Receiver<FolderPickerBgMessage>,
    folder_picker_in_flight: Arc<AtomicBool>,
    pub terminal_view: Option<ActiveTerminalView>,
    pub term_ui: FullscreenTerminalUiState,
    pub last_viewport_logical: (f32, f32),
    pub spawn_open: bool,
    pub spawn_name: String,
    pub spawn_cmd: String,
    pub spawn_host: String,
    pub time_secs: f32,
    pub memo_toast: Option<(String, f32)>,
    pub speech_bubbles: HashMap<String, SpeechBubble>,
    pub office_chatter: dialogue::OfficeChatterDeck,
    pub ambient_chatter_timer: f32,
    pub last_chatter_speaker_id: Option<String>,
    pub pressed_keys: HashSet<KeyCode>,
    pub nudge_counter: usize,
    pub ambient_memo_timer: f32,
    pub terminal_refresh_timer: f32,
    pub last_cursor_pos: Pos2,
    pub egui_ctx: egui::Context,
    pub pending_egui_events: Vec<Event>,
    pub modifiers: Modifiers,
    pub super_key: bool,
    pub window_focused: bool,
    clipboard: Arc<dyn ClipboardBackend>,
    folder_picker: Arc<dyn FolderPickerBackend>,
    pub pending_pty_resize: Option<((usize, usize), f32)>,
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
        let mut worker_sim = WorkerBreakSim::new();
        let _ = worker_sim.update(0.0, &layout, &sessions);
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
        install_terminal_fonts(&egui_ctx);
        configure_retro_style(&egui_ctx);
        let init_viewport = (cfg.width as f32, cfg.height as f32);

        let (kanban_bg_tx, kanban_bg_rx) = mpsc::channel();
        let (review_bg_tx, review_bg_rx) = mpsc::channel();
        let (verify_bg_tx, verify_bg_rx) = mpsc::channel();
        let (folder_picker_tx, folder_picker_rx) = mpsc::channel();
        let (cfo_bg_tx, cfo_bg_rx) = mpsc::channel();
        let initial_cfo_tab = cfg.initial_cfo_tab;

        #[cfg(test)]
        let kanban_resource_probe: Arc<dyn mid_kanban::ResourceProbe> = if cfg.force_mock {
            Arc::new(mid_kanban::StaticResourceProbe::healthy())
        } else {
            Arc::new(mid_kanban::SystemResourceProbe::new())
        };
        #[cfg(not(test))]
        let kanban_resource_probe: Arc<dyn mid_kanban::ResourceProbe> =
            Arc::new(mid_kanban::SystemResourceProbe::new());

        let mut office_chatter = dialogue::OfficeChatterDeck::new();
        let initial_chatter_delay = office_chatter.next_interval_secs(4.5, 7.5);
        let mut core = Self {
            cfg,
            layout,
            layout_signature,
            hosts,
            player,
            worker_sim,
            camera,
            adapter,
            voice,
            sessions,
            selected_agent_id,
            selected_host: None,
            selected_cubicle_slot: None,
            selected_kanban_host: None,
            selected_cfo_office: false,
            inspect_open: false,
            kanban_open: false,
            cfo_open: false,
            cfo_report: None,
            cfo_ui: CfoUiState {
                active_tab: initial_cfo_tab,
                ..CfoUiState::default()
            },
            cfo_refresh_timer: 0.0,
            cfo_bg_tx,
            cfo_bg_rx,
            cfo_bg_in_flight: Arc::new(AtomicBool::new(false)),
            kanban_boards: HashMap::new(),
            kanban_snapshots: HashMap::new(),
            kanban_resource_probe,
            kanban_selected_events: Vec::new(),
            kanban_review_preview: None,
            kanban_ui: KanbanUiState::default(),
            kanban_refresh_timer: 0.0,
            kanban_sweep_timer: 0.0,
            allow_kanban_auto_dispatch: true,
            kanban_bg_tx,
            kanban_bg_rx,
            review_bg_tx,
            review_bg_rx,
            review_bg_in_flight: Arc::new(AtomicBool::new(false)),
            verify_bg_tx,
            verify_bg_rx,
            verify_bg_in_flight: Arc::new(AtomicBool::new(false)),
            folder_picker_tx,
            folder_picker_rx,
            folder_picker_in_flight: Arc::new(AtomicBool::new(false)),
            terminal_view: None,
            term_ui: FullscreenTerminalUiState::default(),
            last_viewport_logical: init_viewport,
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
            office_chatter,
            ambient_chatter_timer: initial_chatter_delay,
            last_chatter_speaker_id: None,
            pressed_keys: HashSet::new(),
            nudge_counter: 0,
            ambient_memo_timer: 18.0,
            terminal_refresh_timer: 0.0,
            last_cursor_pos: Pos2::ZERO,
            egui_ctx,
            pending_egui_events: Vec::new(),
            modifiers: Modifiers::NONE,
            super_key: false,
            window_focused: true,
            clipboard: Arc::new(SystemClipboard),
            folder_picker: Arc::new(SystemFolderPicker),
            pending_pty_resize: None,
        };

        core.sync_kanban_boards_for_hosts();
        core.refresh_all_kanban_now();
        if core.cfg.start_cfo || core.cfg.select_cfo {
            core.refresh_cfo_now();
        } else {
            core.spawn_cfo_bg_refresh();
        }
        if core.adapter.status().is_live() {
            core.spawn_all_kanban_bg_refresh(true, false);
        }

        if core.cfg.start_cfo {
            core.open_cfo_office();
        } else if core.cfg.select_cfo {
            core.select_cfo_office_and_walk();
        } else if core.cfg.start_kanban {
            core.open_kanban_board(false);
        } else if core.cfg.select_kanban {
            core.select_kanban_board_and_walk();
        } else if core.cfg.start_inspect
            && let Some(id) = core.selected_agent_id.clone()
        {
            core.open_inspect(&id);
        }
        core
    }

    /// Ensure every real machine/host in `self.hosts` has its own exclusive SQLite Kanban board
    /// (`<state_dir>/kanban-<host_id>.db`) and machine-targeted dispatcher.
    pub fn sync_kanban_boards_for_hosts(&mut self) {
        let state_dir = self
            .cfg
            .kanban_state_dir
            .clone()
            .unwrap_or_else(FactoryConfig::resolve_state_dir);

        let mut desired: Vec<(String, bool)> = self
            .hosts
            .iter()
            .filter(|h| !mid_core::is_swarm_host_name(&h.name))
            .map(|h| (h.name.clone(), h.is_local))
            .collect();
        if desired.is_empty() {
            desired.push((FactoryConfig::resolve_host_id(), true));
        }

        for (host_name, is_local) in &desired {
            if let Some(existing) = self.kanban_boards.get_mut(host_name) {
                existing.is_local = *is_local;
                continue;
            }
            let factory_cfg = FactoryConfig::for_dir(state_dir.clone(), host_name.clone());
            match BoardService::with_probe(factory_cfg, Arc::clone(&self.kanban_resource_probe)) {
                Ok(svc) => {
                    let svc = Arc::new(svc);
                    let target_machine = (!*is_local).then(|| host_name.clone());
                    let launcher: Arc<dyn SessionLauncher> = Arc::new(AutoSessionLauncher::new(
                        HerdrLauncherConfig {
                            binary_path: self.cfg.herdr_bin.clone(),
                            session: self.cfg.herdr_session.clone(),
                            env_overrides: Vec::new(),
                            target_machine,
                        },
                    ));
                    let dispatcher = Arc::new(FactoryDispatcher::new(Arc::clone(&svc), launcher));
                    let snapshot = svc.snapshot(30).ok();
                    self.kanban_boards.insert(
                        host_name.clone(),
                        HostKanbanBoard {
                            host_name: host_name.clone(),
                            is_local: *is_local,
                            service: svc,
                            dispatcher,
                            snapshot_epoch: 0,
                            auto_dispatch_cooldown: 0.0,
                            last_auto_defer_reason: None,
                            bg_in_flight: Arc::new(AtomicBool::new(false)),
                            idle_timers: HashMap::new(),
                            auto_blocked_cards: HashSet::new(),
                        },
                    );
                    if let Some(snap) = snapshot {
                        self.kanban_snapshots.insert(host_name.clone(), snap);
                    }
                }
                Err(e) => {
                    warn!("Failed opening per-machine Kanban SQLite DB for '{host_name}': {e}");
                }
            }
        }

        // If the currently selected Kanban host vanished from the layout, clear selection cleanly.
        if let Some(sel) = self.selected_kanban_host.clone()
            && !self.kanban_boards.contains_key(&sel)
        {
            self.selected_kanban_host = None;
            if self.kanban_open {
                self.close_kanban_board();
            }
        }
    }

    /// Resolve which machine's exclusive Kanban board should be targeted when no explicit host is named.
    pub fn resolve_default_kanban_host(&self) -> Option<String> {
        if let Some(h) = self
            .selected_kanban_host
            .as_deref()
            .filter(|h| self.kanban_boards.contains_key(*h))
        {
            return Some(h.to_string());
        }
        if let Some(h) = self
            .selected_host
            .as_deref()
            .filter(|h| self.kanban_boards.contains_key(*h))
        {
            return Some(h.to_string());
        }
        if let Some(sel_id) = self.selected_agent_id.as_deref()
            && let Some(sess) = self.sessions.iter().find(|s| s.id == sel_id)
            && self.kanban_boards.contains_key(&sess.host)
        {
            return Some(sess.host.clone());
        }
        if let Some(h) = self
            .layout
            .machine_host_at_point(Vec2::new(self.player.pos.x, self.player.pos.z))
            .filter(|h| self.kanban_boards.contains_key(*h))
        {
            return Some(h.to_string());
        }
        if let Some((pod, _)) = self.layout.primary_kanban_board()
            && self.kanban_boards.contains_key(&pod.host_name)
        {
            return Some(pod.host_name.clone());
        }
        self.kanban_boards
            .values()
            .find(|b| b.is_local)
            .or_else(|| self.kanban_boards.values().next())
            .map(|b| b.host_name.clone())
    }

    /// Return the currently active machine's Kanban board host name.
    pub fn active_kanban_host(&self) -> Option<String> {
        self.resolve_default_kanban_host()
    }

    pub fn kanban_service_for_host(&self, host_name: &str) -> Option<Arc<BoardService>> {
        self.kanban_boards
            .get(host_name)
            .map(|b| Arc::clone(&b.service))
    }

    pub fn kanban_dispatcher_for_host(&self, host_name: &str) -> Option<Arc<FactoryDispatcher>> {
        self.kanban_boards
            .get(host_name)
            .map(|b| Arc::clone(&b.dispatcher))
    }

    pub fn active_kanban_service(&self) -> Option<Arc<BoardService>> {
        let host = self.active_kanban_host()?;
        self.kanban_service_for_host(&host)
    }

    pub fn active_kanban_dispatcher(&self) -> Option<Arc<FactoryDispatcher>> {
        let host = self.active_kanban_host()?;
        self.kanban_dispatcher_for_host(&host)
    }

    pub fn active_kanban_snapshot(&self) -> Option<&BoardSnapshot> {
        let host = self.active_kanban_host()?;
        self.kanban_snapshots.get(&host)
    }

    /// Replace the `BoardService` & `FactoryDispatcher` for a specific machine's exclusive board.
    #[cfg(test)]
    pub fn set_kanban_board_for_host(
        &mut self,
        host_name: &str,
        service: Arc<BoardService>,
        dispatcher: Arc<FactoryDispatcher>,
    ) {
        let is_local = self
            .hosts
            .iter()
            .find(|h| h.name == host_name)
            .map(|h| h.is_local)
            .unwrap_or(true);
        self.kanban_boards.insert(
            host_name.to_string(),
            HostKanbanBoard {
                host_name: host_name.to_string(),
                is_local,
                service,
                dispatcher,
                snapshot_epoch: 0,
                auto_dispatch_cooldown: 0.0,
                last_auto_defer_reason: None,
                bg_in_flight: Arc::new(AtomicBool::new(false)),
                idle_timers: HashMap::new(),
                auto_blocked_cards: HashSet::new(),
            },
        );
        self.refresh_kanban_for_host_now(host_name);
    }

    pub fn cfo_office_visual(&self) -> CfoOfficeVisual {
        let has_alerts = self
            .kanban_snapshots
            .values()
            .any(|s| s.summary.blocked > 0 || s.summary.needs_attention > 0);
        CfoOfficeVisual {
            selected: self.selected_cfo_office,
            has_alerts,
        }
    }

    /// Collect cards & lifecycle events across all per-machine Kanban boards for CFO analytics.
    fn collect_all_kanban_for_cfo(
        services: &[(String, Arc<BoardService>)],
    ) -> (String, Vec<mid_kanban::Card>, Vec<CardEvent>) {
        if services.is_empty() {
            return ("local".to_string(), Vec::new(), Vec::new());
        }
        let mut cards = Vec::new();
        let mut events = Vec::new();
        for (_, svc) in services {
            cards.extend(svc.list_cards(None).unwrap_or_default());
            events.extend(svc.list_lifecycle_events().unwrap_or_default());
        }
        let label = if services.len() == 1 {
            services[0].0.clone()
        } else {
            format!("{} MACHINES", services.len())
        };
        (label, cards, events)
    }

    /// Synchronously compute the CFO analytics report (used on `--cfo` launch & headless screenshots).
    pub fn refresh_cfo_now(&mut self) {
        let now_epoch = now_epoch_secs();
        let fallback = std::env::current_dir().ok();
        let services: Vec<(String, Arc<BoardService>)> = self
            .kanban_boards
            .iter()
            .map(|(h, b)| (h.clone(), Arc::clone(&b.service)))
            .collect();
        let (host_id, cards, events) = Self::collect_all_kanban_for_cfo(&services);
        self.cfo_report = Some(collect_cfo_report(
            &host_id,
            &cards,
            &events,
            fallback.as_deref(),
            now_epoch,
        ));
        self.cfo_ui.refreshing = false;
        self.cfo_refresh_timer = 0.0;
    }

    /// Spawn a non-blocking background computation of CFO ticket & git analytics.
    pub fn spawn_cfo_bg_refresh(&mut self) -> bool {
        if self.cfo_bg_in_flight.swap(true, Ordering::AcqRel) {
            return false;
        }
        self.cfo_ui.refreshing = true;
        let services: Vec<(String, Arc<BoardService>)> = self
            .kanban_boards
            .iter()
            .map(|(h, b)| (h.clone(), Arc::clone(&b.service)))
            .collect();
        let tx = self.cfo_bg_tx.clone();
        let flag = Arc::clone(&self.cfo_bg_in_flight);
        let fallback = std::env::current_dir().ok();
        std::thread::spawn(move || {
            let now_epoch = now_epoch_secs();
            let (host_id, cards, events) = Self::collect_all_kanban_for_cfo(&services);
            let report = collect_cfo_report(
                &host_id,
                &cards,
                &events,
                fallback.as_deref(),
                now_epoch,
            );
            let _ = tx.send(report);
            flag.store(false, Ordering::Release);
        });
        true
    }

    /// Walk the manager into the CFO Executive Office and select the CFO NPC.
    pub fn select_cfo_office_and_walk(&mut self) {
        self.selected_agent_id = None;
        self.selected_host = None;
        self.selected_cubicle_slot = None;
        self.selected_kanban_host = None;
        if self.inspect_open {
            self.close_inspect();
        }
        if self.kanban_open {
            self.close_kanban_board();
        }
        self.cfo_open = false;
        self.selected_cfo_office = true;
        self.voice.play_chime(ChimeKind::Select);
        let stand = self.layout.cfo_office.stand_pos;
        self.player
            .set_walk_destination(Vec2::new(stand.x, stand.z), &self.layout);
        self.nudge_counter += 1;
        let line = dialogue::pick_cfo_greeting(self.nudge_counter);
        self.show_speech_bubble("cfo", line, 6.0, true, true);
        let stale = self.cfo_report.as_ref().is_none_or(|r| {
            now_epoch_secs().saturating_sub(r.computed_at_epoch) >= 5
        });
        if stale {
            self.spawn_cfo_bg_refresh();
        }
    }

    /// Open the full-screen CFO Executive Analytics Briefing overlay.
    pub fn open_cfo_office(&mut self) {
        if self.inspect_open {
            self.close_inspect();
        }
        if self.kanban_open {
            self.close_kanban_board();
        }
        self.selected_agent_id = None;
        self.selected_host = None;
        self.selected_cubicle_slot = None;
        self.selected_kanban_host = None;
        self.selected_cfo_office = true;
        self.cfo_open = true;
        self.voice.play_chime(ChimeKind::Select);
        if self.cfo_report.is_none() {
            self.refresh_cfo_now();
        } else {
            let stale = self.cfo_report.as_ref().is_none_or(|r| {
                now_epoch_secs().saturating_sub(r.computed_at_epoch) >= 5
            });
            if stale {
                self.spawn_cfo_bg_refresh();
            }
        }
    }

    /// Close the full-screen CFO Analytics Briefing back to the 3D floor.
    pub fn close_cfo_office(&mut self) {
        self.cfo_open = false;
    }

    /// Build the live 3D visual summary for a single machine's exclusive Wall Kanban Board.
    pub fn kanban_board_visual_for_host(&self, host_name: &str) -> KanbanBoardVisual {
        let selected = self.selected_kanban_host.as_deref() == Some(host_name);
        if let Some(snap) = self.kanban_snapshots.get(host_name) {
            KanbanBoardVisual {
                todo: snap.summary.todo,
                in_progress: snap.summary.in_progress,
                in_review: snap.summary.in_review,
                done: snap.summary.done,
                blocked: snap.summary.blocked,
                attention: snap.summary.needs_attention,
                selected,
            }
        } else {
            KanbanBoardVisual {
                selected,
                ..Default::default()
            }
        }
    }

    /// Build live 3D visual summaries for EVERY machine's exclusive Wall Kanban Board.
    pub fn kanban_board_visuals(&self) -> HashMap<String, KanbanBoardVisual> {
        let mut out = HashMap::with_capacity(self.layout.host_pods.len());
        for (pod, _) in self.layout.kanban_boards() {
            out.insert(
                pod.host_name.clone(),
                self.kanban_board_visual_for_host(&pod.host_name),
            );
        }
        out
    }

    /// Convenience accessor returning the active machine's 3D Wall Kanban Board visual summary.
    #[cfg(test)]
    pub fn kanban_board_visual(&self) -> KanbanBoardVisual {
        let Some(host) = self.active_kanban_host() else {
            return KanbanBoardVisual::default();
        };
        self.kanban_board_visual_for_host(&host)
    }

    fn default_human_actor() -> ActorKind {
        let user = std::env::var("USER")
            .or_else(|_| std::env::var("USERNAME"))
            .unwrap_or_else(|_| "operator".to_string());
        ActorKind::human(user)
    }

    /// Synchronously refresh a single machine's Kanban board snapshot (and selected card's audit
    /// trail when that machine is the active board).
    pub fn refresh_kanban_for_host_now(&mut self, host_name: &str) {
        let svc = match self.kanban_boards.get_mut(host_name) {
            Some(board) => {
                board.snapshot_epoch = board.snapshot_epoch.wrapping_add(1);
                Arc::clone(&board.service)
            }
            None => return,
        };
        let is_active = self.active_kanban_host().as_deref() == Some(host_name);
        if let Ok(snap) = svc.snapshot(30) {
            if is_active {
                if self
                    .kanban_ui
                    .selected_card_id
                    .as_deref()
                    .is_none_or(|id| !snap.cards.iter().any(|c| c.id == id))
                {
                    self.kanban_ui.selected_card_id = snap
                        .cards
                        .iter()
                        .find(|c| c.is_blocked)
                        .or_else(|| {
                            snap.cards
                                .iter()
                                .find(|c| c.status == mid_kanban::CardStatus::InReview)
                        })
                        .or_else(|| snap.cards.iter().find(|c| c.needs_human_attention))
                        .or_else(|| {
                            snap.cards
                                .iter()
                                .find(|c| c.status == mid_kanban::CardStatus::InProgress)
                        })
                        .or_else(|| snap.cards.first())
                        .map(|c| c.id.clone());
                }
                self.kanban_selected_events = self
                    .kanban_ui
                    .selected_card_id
                    .as_deref()
                    .and_then(|cid| svc.list_card_events(cid).ok())
                    .unwrap_or_default();
            }
            self.kanban_snapshots.insert(host_name.to_string(), snap);
        }
    }

    /// Synchronously refresh the active machine's Kanban board snapshot.
    pub fn refresh_kanban_now(&mut self) {
        if let Some(host) = self.active_kanban_host() {
            self.refresh_kanban_for_host_now(&host);
        }
    }

    /// Synchronously refresh every machine's Kanban board snapshot.
    pub fn refresh_all_kanban_now(&mut self) {
        let hosts: Vec<String> = self.kanban_boards.keys().cloned().collect();
        for host in hosts {
            self.refresh_kanban_for_host_now(&host);
        }
    }

    fn refresh_selected_kanban_events(&mut self) {
        let Some(svc) = self.active_kanban_service() else {
            self.kanban_selected_events.clear();
            return;
        };
        self.kanban_selected_events = self
            .kanban_ui
            .selected_card_id
            .as_deref()
            .and_then(|cid| svc.list_card_events(cid).ok())
            .unwrap_or_default();
    }

    /// Synchronously compute the git diff/commit/merge-readiness preview for `card_id`.
    pub fn refresh_review_preview_now(&mut self, card_id: &str, commit: Option<&str>) {
        let Some(svc) = self.active_kanban_service() else {
            self.kanban_review_preview = None;
            return;
        };
        self.kanban_review_preview = svc.review_preview(card_id, commit).ok();
    }

    /// Spawn a non-blocking background computation of the git diff/commit/merge preview.
    pub fn spawn_review_preview_bg(&self, card_id: String, commit: Option<String>) -> bool {
        let Some(host_name) = self.active_kanban_host() else {
            return false;
        };
        let Some(svc) = self.kanban_service_for_host(&host_name) else {
            return false;
        };
        if self.review_bg_in_flight.swap(true, Ordering::AcqRel) {
            return false;
        }
        let tx = self.review_bg_tx.clone();
        let flag = Arc::clone(&self.review_bg_in_flight);
        std::thread::spawn(move || {
            if let Ok(preview) = svc.review_preview(&card_id, commit.as_deref()) {
                let _ = tx.send(ReviewBgMessage { host_name, preview });
            }
            flag.store(false, Ordering::Release);
        });
        true
    }

    /// Open the full-width Code Review Surface for `card_id` inside the active Kanban overlay.
    pub fn open_kanban_review_surface(&mut self, card_id: &str) {
        if !self.kanban_open {
            self.open_kanban_board(false);
        }
        self.kanban_ui.selected_card_id = Some(card_id.to_string());
        self.kanban_ui.review_surface_open = true;
        self.kanban_ui.review_selected_commit = None;
        self.kanban_ui.review_selected_file = None;
        self.kanban_ui.review_expanded_verify_step = None;
        self.kanban_ui.reject_validation_error = None;
        self.refresh_selected_kanban_events();
        self.refresh_review_preview_now(card_id, None);
    }

    fn spawn_kanban_bg_refresh_for_host(
        &self,
        host_name: &str,
        run_sweep: bool,
        try_auto_dispatch: bool,
    ) -> bool {
        let Some(board) = self.kanban_boards.get(host_name) else {
            return false;
        };
        if board.bg_in_flight.swap(true, Ordering::AcqRel) {
            return false;
        }
        let host_connected = board.is_local
            || self
                .hosts
                .iter()
                .any(|h| h.name == host_name && h.connected);
        let svc = Arc::clone(&board.service);
        let disp = Arc::clone(&board.dispatcher);
        let tx = self.kanban_bg_tx.clone();
        let flag = Arc::clone(&board.bg_in_flight);
        let is_active = self.active_kanban_host().as_deref() == Some(host_name);
        let sel_id = is_active
            .then(|| self.kanban_ui.selected_card_id.clone())
            .flatten();
        let epoch = board.snapshot_epoch;
        let host_owned = host_name.to_string();

        std::thread::spawn(move || {
            let mut swept_count = 0usize;
            let mut attention_flagged = 0usize;
            let mut recovered_leases = 0usize;
            let mut failed_sessions = 0usize;
            let mut guardrail_tripped = 0usize;
            let mut auto_approved = Vec::new();
            let mut auto_approve_conflicts = Vec::new();
            let mut auto_approve_failed = Vec::new();
            if run_sweep {
                if let Ok((rec, outcomes)) = disp.sweep_and_reconcile_detailed() {
                    recovered_leases = rec.leases_recovered.len();
                    failed_sessions = rec.failed.len();
                    guardrail_tripped = rec.guardrail_tripped.len();
                    auto_approved = rec.auto_approved;
                    auto_approve_conflicts = rec.auto_approve_conflicts;
                    auto_approve_failed = rec.auto_approve_failed;
                    swept_count = outcomes.len();
                    attention_flagged = outcomes.iter().filter(|o| o.needs_human_attention).count();
                }
            } else if let Ok(rec) = disp.reconcile_active_sessions() {
                recovered_leases = rec.leases_recovered.len();
                failed_sessions = rec.failed.len();
                guardrail_tripped = rec.guardrail_tripped.len();
                auto_approved = rec.auto_approved;
                auto_approve_conflicts = rec.auto_approve_conflicts;
                auto_approve_failed = rec.auto_approve_failed;
            }

            let mut auto_dispatched = None;
            let mut auto_dispatch_deferred = None;
            let mut auto_dispatch_error = None;
            let mut auto_planned = None;
            let mut auto_plan_error = None;

            // Optional Auto-Plan gate: when enabled, automatically triage unplanned TODO cards
            // before worker auto-dispatch claims them.
            if try_auto_dispatch
                && host_connected
                && svc.planner_config().is_ok_and(|p| p.auto_plan)
            {
                let run_active = svc.planner_run_state().is_ok_and(|st| st.active);
                let has_unplanned = svc
                    .list_cards(None)
                    .ok()
                    .is_some_and(|cards| has_unplanned_todo_cards(&cards));
                if !run_active && has_unplanned {
                    match disp.dispatch_planner(&[], None) {
                        Ok(outcome) => {
                            auto_planned = Some(outcome);
                        }
                        Err(e) => {
                            auto_plan_error = Some(e.to_string());
                        }
                    }
                }
            }

            if try_auto_dispatch
                && host_connected
                && auto_planned.is_none()
                && svc.auto_dispatch().unwrap_or(false)
            {
                let max_wip = svc.max_wip().unwrap_or(svc.config().max_wip);
                let should_attempt = svc.list_cards(None).ok().is_some_and(|cards| {
                    let active_wip = cards
                        .iter()
                        .filter(|c| c.status == CardStatus::InProgress)
                        .count();
                    let has_eligible_todo = cards.iter().any(|c| {
                        c.status == CardStatus::Todo && !c.needs_human_attention && !c.is_epic
                    });
                    active_wip < max_wip && has_eligible_todo
                });
                if should_attempt {
                    const OWNER: &str = "midmngmnt-ui";
                    match disp.dispatch_next(OWNER) {
                        Ok(outcome) => {
                            auto_dispatched = Some(outcome);
                        }
                        Err(KanbanError::NothingToClaim | KanbanError::WipLimitReached { .. }) => {}
                        Err(KanbanError::ResourceGateDenied(reason))
                        | Err(KanbanError::SchedulingBlocked { reason, .. }) => {
                            auto_dispatch_deferred = Some(reason);
                        }
                        Err(e) => {
                            auto_dispatch_error = Some(e.to_string());
                        }
                    }
                }
            }

            let snapshot = svc.snapshot(30).ok();
            let selected_events = sel_id
                .as_deref()
                .and_then(|cid| svc.list_card_events(cid).ok())
                .unwrap_or_default();
            let _ = tx.send(KanbanBgMessage {
                host_name: host_owned,
                epoch,
                snapshot,
                selected_card_id: sel_id,
                selected_events,
                swept_count,
                attention_flagged,
                recovered_leases,
                failed_sessions,
                guardrail_tripped,
                auto_dispatched,
                auto_dispatch_deferred,
                auto_dispatch_error,
                auto_planned,
                auto_plan_error,
                auto_approved,
                auto_approve_conflicts,
                auto_approve_failed,
            });
            flag.store(false, Ordering::Release);
        });
        true
    }

    fn spawn_all_kanban_bg_refresh(&self, run_sweep: bool, allow_auto_dispatch: bool) -> bool {
        let mut any_started = false;
        for (host_name, board) in &self.kanban_boards {
            let try_auto = allow_auto_dispatch && board.auto_dispatch_cooldown <= 0.0;
            if self.spawn_kanban_bg_refresh_for_host(host_name, run_sweep, try_auto) {
                any_started = true;
            }
        }
        any_started
    }

    /// Walk the manager to a specific machine's exclusive Wall Kanban Board and select it in 3D.
    pub fn select_kanban_board_for_host_and_walk(&mut self, host_name: &str) {
        self.selected_agent_id = None;
        self.selected_host = None;
        self.selected_cubicle_slot = None;
        self.selected_cfo_office = false;
        if self.inspect_open {
            self.close_inspect();
        }
        if self.kanban_open {
            self.close_kanban_board();
        }
        if self.cfo_open {
            self.close_cfo_office();
        }
        self.kanban_open = false;
        self.selected_kanban_host = Some(host_name.to_string());
        self.voice.play_chime(ChimeKind::Select);
        if let Some(board) = self.layout.kanban_board_for_host(host_name) {
            let stand = board.stand_pos;
            self.player
                .set_walk_destination(Vec2::new(stand.x, stand.z), &self.layout);
        }
    }

    /// Walk the manager to the contextual/primary machine's Wall Kanban Board and select it in 3D.
    pub fn select_kanban_board_and_walk(&mut self) {
        if let Some(host) = self.resolve_default_kanban_host() {
            self.select_kanban_board_for_host_and_walk(&host);
        }
    }

    /// Open a specific machine's exclusive full-screen Kanban board overlay.
    pub fn open_kanban_board_for_host(&mut self, host_name: &str, open_create_modal: bool) {
        if self.inspect_open {
            self.close_inspect();
        }
        if self.cfo_open {
            self.close_cfo_office();
        }
        let switched_host = self.selected_kanban_host.as_deref() != Some(host_name);
        if switched_host {
            self.kanban_ui.selected_card_id = None;
            self.kanban_ui.review_surface_open = false;
            self.kanban_ui.review_selected_commit = None;
            self.kanban_ui.review_selected_file = None;
            self.kanban_ui.review_expanded_verify_step = None;
            self.kanban_ui.confirm_delete_card_id = None;
            self.kanban_ui.guardrails_modal_open = false;
            self.kanban_ui.gate_config_modal_open = false;
            self.kanban_ui.planner_modal_open = false;
            self.kanban_ui.plan_edit_card_id = None;
            self.kanban_ui.wip_edit_active = false;
            self.kanban_ui.wip_edit_just_opened = false;
            self.kanban_ui.active_drag = None;
            self.kanban_ui.repo_dropdown_open = false;
            self.kanban_ui.recent_repo_paths.clear();
            self.kanban_ui.repo_path_manually_set = false;
            self.kanban_ui.approve_note.clear();
            self.kanban_ui.reject_note.clear();
            self.kanban_ui.reject_validation_error = None;
            self.kanban_ui.last_status_banner = None;
            self.kanban_selected_events.clear();
            self.kanban_review_preview = None;
        }
        self.selected_agent_id = None;
        self.selected_host = None;
        self.selected_cubicle_slot = None;
        self.selected_cfo_office = false;
        self.selected_kanban_host = Some(host_name.to_string());
        self.kanban_open = true;
        self.refresh_kanban_for_host_now(host_name);
        if open_create_modal {
            let snap = self.kanban_snapshots.get(host_name);
            self.kanban_ui.open_create_modal(snap);
        } else {
            self.kanban_ui.close_create_modal();
        }
        if let Some(cid) = self.kanban_ui.selected_card_id.clone() {
            let commit = self.kanban_ui.review_selected_commit.clone();
            if self.cfg.screenshot_or_sync_preview() {
                self.refresh_review_preview_now(&cid, commit.as_deref());
            } else {
                self.spawn_review_preview_bg(cid, commit);
            }
        }
        self.voice.play_chime(ChimeKind::Select);
    }

    /// Open the contextual/primary machine's full-screen Kanban board overlay.
    pub fn open_kanban_board(&mut self, open_create_modal: bool) {
        if let Some(host) = self.resolve_default_kanban_host() {
            self.open_kanban_board_for_host(&host, open_create_modal);
        }
    }

    /// Close the full-screen Kanban overlay cleanly back to the 3D office.
    pub fn close_kanban_board(&mut self) {
        self.kanban_open = false;
        self.kanban_ui.close_create_modal();
        self.kanban_ui.guardrails_modal_open = false;
        self.kanban_ui.gate_config_modal_open = false;
        self.kanban_ui.planner_modal_open = false;
        self.kanban_ui.confirm_delete_card_id = None;
        self.kanban_ui.review_surface_open = false;
        self.kanban_ui.wip_edit_active = false;
        self.kanban_ui.wip_edit_just_opened = false;
        self.kanban_ui.active_drag = None;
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

    /// Clear all agent, host/cubicle, CFO office, and wall-board selections and close any open overlay.
    pub fn clear_selection(&mut self) {
        self.selected_agent_id = None;
        self.selected_host = None;
        self.selected_cubicle_slot = None;
        self.selected_kanban_host = None;
        self.selected_cfo_office = false;
        if self.inspect_open {
            self.close_inspect();
        }
        if self.kanban_open {
            self.close_kanban_board();
        }
        if self.cfo_open {
            self.close_cfo_office();
        }
    }

    /// Select a host pod (and optional specific vacant cubicle slot) and walk the manager there.
    pub fn select_host_and_walk(&mut self, host_name: &str, cubicle_slot: Option<usize>) {
        self.selected_agent_id = None;
        self.selected_kanban_host = None;
        self.selected_cfo_office = false;
        if self.inspect_open {
            self.close_inspect();
        }
        if self.kanban_open {
            self.close_kanban_board();
        }
        if self.cfo_open {
            self.close_cfo_office();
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
        self.sync_kanban_boards_for_hosts();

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

        // Apply any completed background Kanban snapshot/sweep/auto-dispatch update without hitching the render loop.
        while let Ok(msg) = self.kanban_bg_rx.try_recv() {
            let host_tag = msg.host_name.to_ascii_uppercase();
            let is_active = self.active_kanban_host().as_deref() == Some(msg.host_name.as_str());
            if let Some(outcome) = msg.auto_planned {
                if let Some(board) = self.kanban_boards.get_mut(&msg.host_name) {
                    board.auto_dispatch_cooldown = 4.0;
                }
                self.kanban_status_feedback(
                    format!(
                        "[{host_tag}] AUTO-PLANNER DISPATCHED ({}) -> {:?}",
                        outcome.harness, outcome.session.herdr_session_id
                    ),
                    false,
                );
            }
            if let Some(err) = msg.auto_plan_error {
                if let Some(board) = self.kanban_boards.get_mut(&msg.host_name) {
                    board.auto_dispatch_cooldown = 10.0;
                }
                self.kanban_status_feedback(
                    format!("[{host_tag}] Auto-planner failed: {err}"),
                    true,
                );
            }
            if let Some(outcome) = msg.auto_dispatched {
                if let Some(board) = self.kanban_boards.get_mut(&msg.host_name) {
                    board.auto_dispatch_cooldown = 0.0;
                    board.last_auto_defer_reason = None;
                }
                self.kanban_status_feedback(
                    format!(
                        "[{host_tag}] AUTO-DISPATCHED {} ({}) -> {:?}",
                        outcome.card.id, outcome.card.harness, outcome.session.herdr_session_id
                    ),
                    false,
                );
            }
            if let Some(reason) = msg.auto_dispatch_deferred
                && let Some(board) = self.kanban_boards.get_mut(&msg.host_name)
            {
                board.auto_dispatch_cooldown = 8.0;
                if board.last_auto_defer_reason.as_deref() != Some(reason.as_str()) {
                    board.last_auto_defer_reason = Some(reason.clone());
                    if is_active {
                        self.kanban_ui.last_status_banner =
                            Some(format!("AUTO-DISPATCH PAUSED ({host_tag}): {reason}"));
                    }
                }
            }
            if let Some(err) = msg.auto_dispatch_error {
                if let Some(board) = self.kanban_boards.get_mut(&msg.host_name) {
                    board.auto_dispatch_cooldown = 8.0;
                    board.last_auto_defer_reason = None;
                }
                self.kanban_status_feedback(
                    format!("[{host_tag}] Auto-dispatch failed: {err}"),
                    true,
                );
            }
            if let Some(board) = self.kanban_boards.get(&msg.host_name)
                && msg.epoch == board.snapshot_epoch
            {
                if let Some(snap) = msg.snapshot {
                    self.kanban_snapshots.insert(msg.host_name.clone(), snap);
                }
                if is_active && msg.selected_card_id == self.kanban_ui.selected_card_id {
                    self.kanban_selected_events = msg.selected_events;
                }
            }
            if !msg.auto_approved.is_empty() {
                if is_active
                    && self.kanban_ui.review_surface_open
                    && self
                        .kanban_ui
                        .selected_card_id
                        .as_deref()
                        .is_some_and(|cid| msg.auto_approved.iter().any(|id| id == cid))
                {
                    self.kanban_ui.review_surface_open = false;
                    self.kanban_review_preview = None;
                }
                self.kanban_status_feedback(
                    format!(
                        "[{host_tag}] AUTO-APPROVED & MERGED -> DONE: {}",
                        msg.auto_approved.join(", ")
                    ),
                    false,
                );
            }
            if !msg.auto_approve_conflicts.is_empty() {
                self.kanban_status_feedback(
                    format!(
                        "[{host_tag}] AUTO-APPROVE CONFLICT ON {} — AGENT DISPATCHED TO RESOLVE",
                        msg.auto_approve_conflicts.join(", ")
                    ),
                    false,
                );
            }
            if !msg.auto_approve_failed.is_empty() {
                self.kanban_status_feedback(
                    format!(
                        "[{host_tag}] AUTO-APPROVE FAILED FOR {} — FLAGGED FOR HUMAN ATTENTION",
                        msg.auto_approve_failed.join(", ")
                    ),
                    true,
                );
            }
            if msg.guardrail_tripped > 0 {
                let text = format!(
                    "[{host_tag}] GUARDRAIL TRIPPED: {} CARD(S) PAUSED FOR HUMAN ATTENTION (NO AUTO-RETRY)",
                    msg.guardrail_tripped
                );
                self.kanban_status_feedback(text, true);
            } else if msg.swept_count > 0 {
                let text = if msg.attention_flagged > 0 {
                    format!(
                        "[{host_tag}] KANBAN SWEEP: {} EXPIRED ({} NEED HUMAN ATTENTION)",
                        msg.swept_count, msg.attention_flagged
                    )
                } else {
                    format!(
                        "[{host_tag}] KANBAN SWEEP: {} EXPIRED LEASE(S) REQUEUED",
                        msg.swept_count
                    )
                };
                if is_active {
                    self.kanban_ui.last_status_banner = Some(text.clone());
                }
                self.set_toast(text, 5.0);
            } else if msg.failed_sessions > 0 {
                let text = format!(
                    "[{host_tag}] KANBAN MONITOR: {} SESSION(S) EXITED -> REQUEUED",
                    msg.failed_sessions
                );
                if is_active {
                    self.kanban_ui.last_status_banner = Some(text.clone());
                }
                self.set_toast(text, 5.0);
            } else if msg.recovered_leases > 0 {
                let text = format!(
                    "[{host_tag}] KANBAN MONITOR: RECOVERED {} LIVE SESSION LEASE(S)",
                    msg.recovered_leases
                );
                if is_active {
                    self.kanban_ui.last_status_banner = Some(text.clone());
                }
                self.set_toast(text, 5.0);
            }
        }

        // Apply any completed native repository folder picker selection.
        while let Ok(msg) = self.folder_picker_rx.try_recv() {
            self.kanban_ui.repo_picker_in_flight = false;
            if let Some(picked_path) = msg.picked {
                let raw = picked_path.to_string_lossy().to_string();
                let normalized =
                    mid_kanban::normalize_recent_repo_path(&raw).unwrap_or(raw);
                if let Some(svc) = self.kanban_service_for_host(&msg.host_name)
                    && let Ok(updated) = svc.record_recent_repo_path(&normalized)
                    && let Some(snap) = self.kanban_snapshots.get_mut(&msg.host_name)
                {
                    snap.recent_repo_paths = updated;
                }
                if self.active_kanban_host().as_deref() == Some(msg.host_name.as_str()) {
                    self.kanban_ui.create_form.repo_path = normalized.clone();
                    self.kanban_ui.create_form.validation_error = None;
                    self.kanban_ui.repo_path_manually_set = true;
                    self.kanban_ui.record_recent_repo_path(&normalized);
                }
            }
        }

        // Apply any completed background git review preview without blocking frames.
        while let Ok(msg) = self.review_bg_rx.try_recv() {
            if self.active_kanban_host().as_deref() == Some(msg.host_name.as_str())
                && self.kanban_ui.selected_card_id.as_deref() == Some(msg.preview.card_id.as_str())
            {
                self.kanban_review_preview = Some(msg.preview);
            }
        }

        // Apply any completed background verification gate run.
        while let Ok(msg) = self.verify_bg_rx.try_recv() {
            self.refresh_kanban_for_host_now(&msg.host_name);
            if self.active_kanban_host().as_deref() == Some(msg.host_name.as_str())
                && self.kanban_ui.selected_card_id.as_deref() == Some(msg.card_id.as_str())
            {
                let commit = self.kanban_ui.review_selected_commit.clone();
                self.spawn_review_preview_bg(msg.card_id.clone(), commit);
            }
            match msg.result {
                Ok(report) if report.passed => {
                    self.kanban_status_feedback(
                        format!(
                            "VERIFICATION PASSED for {} ({}/{} steps)",
                            msg.card_id,
                            report.passed_count(),
                            report.steps.len()
                        ),
                        false,
                    );
                }
                Ok(report) => {
                    let failed_name = report
                        .failed_step()
                        .map(|s| s.name.as_str())
                        .unwrap_or("check");
                    self.kanban_status_feedback(
                        format!(
                            "VERIFICATION FAILED for {} on `{failed_name}` ({}/{} passed)",
                            msg.card_id,
                            report.passed_count(),
                            report.steps.len()
                        ),
                        true,
                    );
                }
                Err(e) => {
                    self.kanban_status_feedback(
                        format!("Verification error for {}: {e}", msg.card_id),
                        true,
                    );
                }
            }
        }

        // Apply any completed background CFO analytics computation without blocking frames.
        while let Ok(report) = self.cfo_bg_rx.try_recv() {
            self.cfo_report = Some(report);
            self.cfo_ui.refreshing = false;
        }
        self.cfo_refresh_timer += dt;
        let cfo_interval = if self.cfo_open { 10.0 } else { 30.0 };
        if self.cfo_refresh_timer >= cfo_interval && self.spawn_cfo_bg_refresh() {
            self.cfo_refresh_timer = 0.0;
        }

        // Automatically sync blocked status on IN_PROGRESS cards from live agent sessions across all machines.
        self.sync_kanban_blocked_states(dt);

        // Periodic background Kanban refresh & auto-dispatch (every 2.5s) + lease sweep (every 10s).
        if !self.kanban_boards.is_empty() {
            self.kanban_refresh_timer += dt;
            self.kanban_sweep_timer += dt;
            for board in self.kanban_boards.values_mut() {
                if board.auto_dispatch_cooldown > 0.0 {
                    board.auto_dispatch_cooldown = (board.auto_dispatch_cooldown - dt).max(0.0);
                }
            }
            let due_sweep = self.kanban_sweep_timer >= 10.0;
            if (due_sweep || self.kanban_refresh_timer >= 2.5)
                && self.kanban_ui.active_drag.is_none()
            {
                if self.spawn_all_kanban_bg_refresh(due_sweep, self.allow_kanban_auto_dispatch) {
                    self.kanban_refresh_timer = 0.0;
                    if due_sweep {
                        self.kanban_sweep_timer = 0.0;
                    }
                }
            }
        }

        // Advance idle-worker break-room simulation; drop at most one deadpan break-room chatter
        // remark when a worker pauses at the coffee station (instead of narrating every coffee step).
        let worker_events = self.worker_sim.update(dt, &self.layout, &self.sessions);
        let overlays_closed = !self.inspect_open && !self.kanban_open && !self.cfo_open;
        if !self.inspect_open {
            for ev in worker_events {
                if ev.kind == WorkerSimEventKind::StartedBrewing
                    && !self.speech_bubbles.contains_key(&ev.agent_id)
                {
                    self.emit_ambient_chatter_for(&ev.agent_id, overlays_closed);
                }
            }
        }

        // Player WASD movement (disabled while typing into egui text fields or when inspecting).
        let kb_captured = self.inspect_open
            || self.kanban_open
            || self.cfo_open
            || self.egui_ctx.egui_wants_keyboard_input()
            || self.is_terminal_focused();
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
        // Once the manager arrives at the CFO briefing spot, smoothly turn to face the CFO
        // across the mahogany desk so Chase Camera frames the CFO & Q4 chart straight ahead!
        if self.selected_cfo_office
            && !self.player.is_moving
            && self.player.walk_path.is_empty()
            && self.player.walk_target.is_none()
        {
            let p_xz = Vec2::new(self.player.pos.x, self.player.pos.z);
            let stand_xz = Vec2::new(
                self.layout.cfo_office.stand_pos.x,
                self.layout.cfo_office.stand_pos.z,
            );
            if p_xz.distance(stand_xz) < 0.45 {
                let to_desk = Vec2::new(
                    self.layout.cfo_office.desk_pos.x - self.player.pos.x,
                    self.layout.cfo_office.desk_pos.z - self.player.pos.z,
                );
                if to_desk.length_squared() > 1e-4 {
                    let desired_yaw = to_desk.x.atan2(to_desk.y);
                    let mut diff = desired_yaw - self.player.yaw;
                    while diff > std::f32::consts::PI {
                        diff -= std::f32::consts::TAU;
                    }
                    while diff < -std::f32::consts::PI {
                        diff += std::f32::consts::TAU;
                    }
                    self.player.yaw += diff * (dt * 10.0).min(1.0);
                }
            }
        }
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
                VoiceEvent::SummaryReady { .. } => {}
                VoiceEvent::SpeechFinished => {}
                VoiceEvent::Error(e) => {
                    self.set_toast(e, 4.5);
                }
            }
        }

        // Maintain open inspect VT terminal stream, flush debounced PTY resize, and keep focus consistent.
        if self.inspect_open {
            // Eliminate focus black-hole: when inspect is open and neither the spawn modal nor
            // an egui text widget (like sidebar Search) owns keyboard focus, keep the terminal focused!
            if !self.spawn_open
                && !self.term_ui.focus_search_requested
                && !self.egui_ctx.egui_wants_keyboard_input()
                && let Some(tv) = self.terminal_view.as_mut()
                && !tv.is_swarm_feed
            {
                tv.terminal_focused = true;
            }

            // Flush debounced PTY resize (~60ms) during continuous window drag.
            if let Some(((cols, rows), due_at)) = self.pending_pty_resize
                && self.time_secs >= due_at
            {
                self.pending_pty_resize = None;
                if let Some(tv) = self.terminal_view.as_mut() {
                    tv.resize(cols, rows);
                }
            }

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

            if !is_live_stream && self.terminal_refresh_timer >= 1.2 {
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

        // Periodic deadpan ambient corporate memo & random 1990s office chatter across the floor
        // (suppressed while inspecting terminal, Kanban, or CFO).
        if overlays_closed {
            self.ambient_memo_timer -= dt;
            if self.ambient_memo_timer <= 0.0 {
                self.ambient_memo_timer = 28.0;
                if self.memo_toast.is_none() {
                    self.nudge_counter += 1;
                    self.set_toast(dialogue::pick_ambient_memo(self.nudge_counter), 5.0);
                }
            }

            if !self.sessions.is_empty() {
                self.ambient_chatter_timer -= dt;
                if self.ambient_chatter_timer <= 0.0 {
                    if let Some(speaker_id) = self.pick_random_chatter_speaker() {
                        self.emit_ambient_chatter_for(&speaker_id, true);
                    } else {
                        self.ambient_chatter_timer =
                            self.office_chatter.next_interval_secs(4.0, 7.0);
                    }
                }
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
                HudAction::SendRawTerminalBytes(bytes) => {
                    self.send_terminal_input_bytes(&bytes);
                }
                HudAction::ResizeTerminal { cols, rows } => {
                    if let Some(tv) = self.terminal_view.as_mut() {
                        if tv.is_live_stream {
                            // Debounce live PTY resize by 60ms so dragging the window border doesn't
                            // flood the remote TUI with 60 SIGWINCHs per second.
                            self.pending_pty_resize = Some(((cols, rows), self.time_secs + 0.06));
                        } else {
                            tv.resize(cols, rows);
                        }
                    }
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
                HudAction::ScrollTerminalToBottom => {
                    if let Some(tv) = self.terminal_view.as_mut() {
                        tv.scroll_offset = 0;
                    }
                }
                HudAction::CopySelection => {
                    self.copy_terminal_selection();
                }
                HudAction::PasteClipboard { primary } => {
                    self.paste_into_terminal(primary);
                }
                HudAction::CopyTerminalId(id) => {
                    if self.clipboard_write(&id, false) {
                        self.term_ui.copied_id_until = self.time_secs + 1.6;
                    }
                }
                HudAction::ToggleSidebar => {
                    self.term_ui.sidebar_open = !self.term_ui.sidebar_open;
                    self.term_ui.last_reported_grid = (0, 0);
                }
                HudAction::SetFontSize(size) => {
                    self.term_ui.font_size = size.clamp(TERM_FONT_SIZE_MIN, TERM_FONT_SIZE_MAX);
                    self.term_ui.last_reported_grid = (0, 0);
                }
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
                HudAction::ToggleTts => {
                    self.toggle_tts_mute();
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
                            if self.inspect_open {
                                self.open_inspect(&spawned_id);
                            } else {
                                self.select_agent_and_walk(&spawned_id);
                            }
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
                HudAction::SelectKanbanBoard(host_opt) => {
                    if let Some(host) = host_opt {
                        self.select_kanban_board_for_host_and_walk(&host);
                    } else {
                        self.select_kanban_board_and_walk();
                    }
                }
                HudAction::OpenKanbanBoard {
                    host_name,
                    open_create_modal,
                } => {
                    if let Some(host) = host_name {
                        self.open_kanban_board_for_host(&host, open_create_modal);
                    } else {
                        self.open_kanban_board(open_create_modal);
                    }
                }
                HudAction::CloseKanbanBoard => {
                    self.close_kanban_board();
                }
                HudAction::KanbanSelectCard(card_id) => {
                    self.kanban_ui.selected_card_id = Some(card_id.clone());
                    self.kanban_ui.review_selected_commit = None;
                    self.kanban_ui.review_selected_file = None;
                    self.kanban_ui.review_expanded_verify_step = None;
                    self.refresh_selected_kanban_events();
                    self.spawn_review_preview_bg(card_id, None);
                }
                HudAction::KanbanOpenReviewSurface(card_id) => {
                    self.open_kanban_review_surface(&card_id);
                }
                HudAction::KanbanCloseReviewSurface => {
                    self.kanban_ui.review_surface_open = false;
                }
                HudAction::KanbanSelectReviewCommit { card_id, commit } => {
                    self.kanban_ui.review_selected_commit = commit.clone();
                    self.kanban_ui.review_selected_file = None;
                    self.spawn_review_preview_bg(card_id, commit);
                }
                HudAction::KanbanRefreshReviewPreview(card_id) => {
                    let commit = self.kanban_ui.review_selected_commit.clone();
                    if !self.spawn_review_preview_bg(card_id.clone(), commit.clone()) {
                        self.refresh_review_preview_now(&card_id, commit.as_deref());
                    }
                }
                HudAction::KanbanRunVerification(card_id) => {
                    self.kanban_run_verification_bg(&card_id);
                }
                HudAction::KanbanSaveVerificationConfig(cfg) => {
                    self.kanban_save_verification_config(cfg);
                }
                HudAction::KanbanDispatchPreReview(card_id) => {
                    self.kanban_dispatch_pre_review(&card_id);
                }
                HudAction::KanbanEscalatePreReview(card_id) => {
                    self.kanban_escalate_pre_review(&card_id);
                }
                HudAction::KanbanPlanBoard => {
                    self.kanban_plan_board();
                }
                HudAction::KanbanDecomposeEpic(card_id) => {
                    self.kanban_decompose_epic(&card_id);
                }
                HudAction::KanbanSetAutoPlan(enabled) => {
                    self.kanban_set_auto_plan(enabled);
                }
                HudAction::KanbanSavePlannerConfig(cfg) => {
                    self.kanban_save_planner_config(cfg);
                }
                HudAction::KanbanCancelPlanner => {
                    self.kanban_cancel_planner();
                }
                HudAction::KanbanPatchCardPlan { card_id, patch } => {
                    self.kanban_patch_card_plan(&card_id, patch);
                }
                HudAction::KanbanCompleteEpic(card_id) => {
                    self.kanban_complete_epic(&card_id);
                }
                HudAction::KanbanCreateCard(req) => {
                    self.kanban_create_card(req);
                }
                HudAction::KanbanPickRepoFolder { starting_dir } => {
                    self.spawn_kanban_repo_folder_picker(&starting_dir);
                }
                HudAction::KanbanDispatchNext => {
                    self.kanban_dispatch_next();
                }
                HudAction::KanbanDispatchCard(card_id) => {
                    self.kanban_dispatch_card(&card_id);
                }
                HudAction::KanbanSetAutoDispatch(enabled) => {
                    self.kanban_set_auto_dispatch(enabled);
                }
                HudAction::KanbanSetAutoApprove(enabled) => {
                    self.kanban_set_auto_approve(enabled);
                }
                HudAction::KanbanSetMaxWip(limit) => {
                    self.kanban_set_max_wip(limit);
                }
                HudAction::KanbanSetGuardrails(policy) => {
                    self.kanban_set_guardrails(policy);
                }
                HudAction::KanbanReorderCard {
                    card_id,
                    target_index,
                } => {
                    self.kanban_reorder_card(&card_id, target_index);
                }
                HudAction::KanbanDeleteCard(card_id) => {
                    self.kanban_delete_card(&card_id);
                }
                HudAction::KanbanClaimCard(card_id) => {
                    self.kanban_claim_card(&card_id);
                }
                HudAction::KanbanApproveCard { card_id, note } => {
                    self.kanban_approve_card(&card_id, note.as_deref());
                }
                HudAction::KanbanResolveConflicts(card_id) => {
                    self.kanban_resolve_conflicts(&card_id);
                }
                HudAction::KanbanCancelAutoMerge(card_id) => {
                    self.kanban_cancel_auto_merge(&card_id);
                }
                HudAction::KanbanRejectAndResume { card_id, note } => {
                    self.kanban_reject_and_resume(&card_id, &note);
                }
                HudAction::KanbanClearAttention(card_id) => {
                    self.kanban_clear_attention(&card_id);
                }
                HudAction::KanbanBlockCard { card_id, reason } => {
                    self.kanban_block_card(&card_id, &reason);
                }
                HudAction::KanbanUnblockCard(card_id) => {
                    self.kanban_unblock_card(&card_id);
                }
                HudAction::KanbanAskStatus(card_id) => {
                    self.kanban_ask_status(&card_id);
                }
                HudAction::KanbanCleanupWorktree(card_id) => {
                    self.kanban_cleanup_worktree(&card_id);
                }
                HudAction::KanbanSweep => {
                    self.kanban_sweep_now();
                }
                HudAction::KanbanAttachTerminal(session_id) => {
                    self.close_kanban_board();
                    self.open_inspect(&session_id);
                }
                HudAction::SelectCfoOffice => {
                    self.select_cfo_office_and_walk();
                }
                HudAction::OpenCfoOffice => {
                    self.open_cfo_office();
                }
                HudAction::CloseCfoOffice => {
                    self.close_cfo_office();
                }
                HudAction::CfoRefreshMetrics => {
                    if self.spawn_cfo_bg_refresh() {
                        self.cfo_refresh_timer = 0.0;
                        self.set_toast("CFO LEDGER REFRESHING...", 2.5);
                    }
                }
            }
        }
    }

    fn kanban_status_feedback(&mut self, msg: impl Into<String>, alert: bool) {
        let s = msg.into();
        self.kanban_ui.last_status_banner = Some(s.clone());
        self.set_toast(s, 5.0);
        self.voice.play_chime(if alert {
            ChimeKind::Alert
        } else {
            ChimeKind::Select
        });
    }

    fn spawn_kanban_repo_folder_picker(&mut self, starting_dir: &str) {
        let Some(host) = self.active_kanban_host() else {
            self.kanban_status_feedback("No active Kanban board for folder picker", true);
            return;
        };
        if self.folder_picker_in_flight.swap(true, Ordering::AcqRel) {
            return;
        }
        self.kanban_ui.repo_picker_in_flight = true;
        let picker = Arc::clone(&self.folder_picker);
        let tx = self.folder_picker_tx.clone();
        let flag = Arc::clone(&self.folder_picker_in_flight);
        let start = resolve_folder_picker_start_dir(starting_dir);
        std::thread::spawn(move || {
            let picked = picker.pick_folder(start.as_deref());
            let _ = tx.send(FolderPickerBgMessage {
                host_name: host,
                picked,
            });
            flag.store(false, Ordering::Release);
        });
    }

    fn kanban_create_card(&mut self, req: NewCardRequest) {
        let Some(host) = self.active_kanban_host() else {
            self.kanban_status_feedback("Kanban DB unavailable", true);
            return;
        };
        let Some(svc) = self.kanban_service_for_host(&host) else {
            self.kanban_status_feedback("Kanban DB unavailable", true);
            return;
        };
        let actor = Self::default_human_actor();
        match svc.create_card(req, &actor) {
            Ok(card) => {
                self.kanban_ui.selected_card_id = Some(card.id.clone());
                self.kanban_ui.record_recent_repo_path(&card.repo_path);
                self.kanban_ui.repo_path_manually_set = true;
                self.refresh_kanban_for_host_now(&host);
                self.kanban_status_feedback(
                    format!("CREATED CARD {} \"{}\"", card.id, card.title),
                    false,
                );
            }
            Err(e) => self.kanban_status_feedback(format!("Create failed: {e}"), true),
        }
    }

    fn kanban_set_auto_dispatch(&mut self, enabled: bool) {
        let Some(host) = self.active_kanban_host() else {
            self.kanban_status_feedback("Kanban DB unavailable", true);
            return;
        };
        let Some(svc) = self.kanban_service_for_host(&host) else {
            self.kanban_status_feedback("Kanban DB unavailable", true);
            return;
        };
        match svc.set_auto_dispatch(enabled) {
            Ok(val) => {
                if let Some(board) = self.kanban_boards.get_mut(&host) {
                    board.auto_dispatch_cooldown = 0.0;
                    board.last_auto_defer_reason = None;
                }
                self.refresh_kanban_for_host_now(&host);
                self.kanban_status_feedback(
                    if val {
                        "AUTO-DISPATCH: ENABLED"
                    } else {
                        "AUTO-DISPATCH: DISABLED"
                    },
                    false,
                );
                if val && self.allow_kanban_auto_dispatch {
                    if self.spawn_kanban_bg_refresh_for_host(&host, false, true) {
                        self.kanban_refresh_timer = 0.0;
                    } else {
                        self.kanban_refresh_timer = 2.5;
                    }
                }
            }
            Err(e) => {
                self.kanban_status_feedback(format!("Auto-dispatch toggle failed: {e}"), true);
            }
        }
    }

    fn kanban_set_auto_approve(&mut self, enabled: bool) {
        let Some(host) = self.active_kanban_host() else {
            self.kanban_status_feedback("Kanban DB unavailable", true);
            return;
        };
        let Some(svc) = self.kanban_service_for_host(&host) else {
            self.kanban_status_feedback("Kanban DB unavailable", true);
            return;
        };
        let actor = Self::default_human_actor();
        match svc.set_auto_approve(enabled, &actor) {
            Ok(val) => {
                self.refresh_kanban_for_host_now(&host);
                self.kanban_status_feedback(
                    if val {
                        "AUTO-APPROVE: ENABLED (AUTO-MERGE VERIFIED CARDS -> DONE)"
                    } else {
                        "AUTO-APPROVE: DISABLED"
                    },
                    false,
                );
                if val {
                    if self.spawn_kanban_bg_refresh_for_host(
                        &host,
                        false,
                        self.allow_kanban_auto_dispatch,
                    ) {
                        self.kanban_refresh_timer = 0.0;
                    } else {
                        self.kanban_refresh_timer = 2.5;
                    }
                }
            }
            Err(e) => {
                self.kanban_status_feedback(format!("Auto-approve toggle failed: {e}"), true);
            }
        }
    }

    fn kanban_set_max_wip(&mut self, limit: usize) {
        let Some(host) = self.active_kanban_host() else {
            self.kanban_status_feedback("Kanban DB unavailable", true);
            return;
        };
        let Some(svc) = self.kanban_service_for_host(&host) else {
            self.kanban_status_feedback("Kanban DB unavailable", true);
            return;
        };
        match svc.set_max_wip(limit) {
            Ok(val) => {
                if let Some(board) = self.kanban_boards.get_mut(&host) {
                    board.auto_dispatch_cooldown = 0.0;
                    board.last_auto_defer_reason = None;
                }
                self.refresh_kanban_for_host_now(&host);
                let res_note = self
                    .kanban_snapshots
                    .get(&host)
                    .and_then(|s| s.resource_gate_denial())
                    .map(|r| format!(" (RES CAP ACTIVE: {r})"))
                    .unwrap_or_else(|| " (CPU/RAM/VRAM GATES ACTIVE)".to_string());
                self.kanban_status_feedback(format!("WIP LIMIT: {val}{res_note}"), false);
                if svc.auto_dispatch().unwrap_or(false) && self.allow_kanban_auto_dispatch {
                    if self.spawn_kanban_bg_refresh_for_host(&host, false, true) {
                        self.kanban_refresh_timer = 0.0;
                    } else {
                        self.kanban_refresh_timer = 2.5;
                    }
                }
            }
            Err(e) => {
                self.kanban_status_feedback(format!("WIP limit update failed: {e}"), true);
            }
        }
    }

    fn kanban_set_guardrails(&mut self, policy: mid_kanban::GuardrailPolicy) {
        let Some(svc) = self.active_kanban_service() else {
            self.kanban_status_feedback("Kanban DB unavailable", true);
            return;
        };
        match svc.set_guardrails(&policy) {
            Ok(saved) => {
                self.refresh_kanban_now();
                let rt = saved
                    .max_runtime_secs
                    .map(mid_kanban::format_guardrail_duration)
                    .unwrap_or_else(|| "OFF".to_string());
                let idl = saved
                    .max_idle_secs
                    .map(mid_kanban::format_guardrail_duration)
                    .unwrap_or_else(|| "OFF".to_string());
                self.kanban_status_feedback(
                    format!("GUARDRAILS SAVED: RUN CAP={rt} | IDLE CAP={idl}"),
                    false,
                );
            }
            Err(e) => {
                self.kanban_status_feedback(format!("Guardrail update failed: {e}"), true);
            }
        }
    }

    fn kanban_reorder_card(&mut self, card_id: &str, target_index: usize) {
        let Some(svc) = self.active_kanban_service() else {
            self.kanban_status_feedback("Kanban DB unavailable", true);
            return;
        };
        let actor = Self::default_human_actor();
        match svc.reorder_card(card_id, target_index, &actor) {
            Ok(card) => {
                self.kanban_ui.selected_card_id = Some(card.id.clone());
                self.refresh_kanban_now();
                self.kanban_status_feedback(
                    format!(
                        "PRIORITY #{}: \"{}\" IN {}",
                        card.sort_order + 1,
                        card.title,
                        card.status.display_label()
                    ),
                    false,
                );
            }
            Err(e) => {
                self.kanban_status_feedback(format!("Reorder failed: {e}"), true);
            }
        }
    }

    fn kanban_delete_card(&mut self, card_id: &str) {
        let Some(disp) = self.active_kanban_dispatcher() else {
            self.kanban_status_feedback("Kanban dispatcher unavailable", true);
            return;
        };
        let actor = Self::default_human_actor();
        self.kanban_ui.confirm_delete_card_id = None;
        match disp.delete_card(card_id, &actor) {
            Ok(outcome) => {
                for sid in &outcome.closed_session_ids {
                    self.clear_closed_session_selection(sid);
                }
                if let Some(sid) = outcome.card.herdr_session_id.as_deref() {
                    self.clear_closed_session_selection(sid);
                }
                if let Some(rsid) = outcome.card.reviewer_session_id.as_deref() {
                    self.clear_closed_session_selection(rsid);
                }
                if self.kanban_ui.selected_card_id.as_deref() == Some(card_id) {
                    self.kanban_ui.selected_card_id = None;
                    self.kanban_selected_events.clear();
                    self.kanban_review_preview = None;
                    self.kanban_ui.review_surface_open = false;
                    self.kanban_ui.review_selected_commit = None;
                    self.kanban_ui.review_selected_file = None;
                    self.kanban_ui.review_expanded_verify_step = None;
                }
                self.refresh_kanban_now();
                let mut details = Vec::new();
                if !outcome.closed_session_ids.is_empty() {
                    details.push(format!(
                        "stopped session {}",
                        outcome.closed_session_ids.join(", ")
                    ));
                }
                if outcome.worktree_removed {
                    details.push("removed worktree".to_string());
                }
                if outcome.branch_deleted {
                    details.push("deleted branch".to_string());
                }
                if !outcome.session_close_errors.is_empty() {
                    details.push(format!(
                        "session stop warning: {}",
                        outcome.session_close_errors.join("; ")
                    ));
                }
                if let Some(err) = &outcome.worktree_cleanup_error {
                    details.push(format!("worktree cleanup warning: {err}"));
                }
                if let Some(err) = &outcome.branch_delete_error {
                    details.push(format!("branch delete warning: {err}"));
                }
                let banner = if details.is_empty() {
                    format!("DELETED CARD {} \"{}\"", outcome.card.id, outcome.card.title)
                } else {
                    format!(
                        "DELETED CARD {} \"{}\" — {}",
                        outcome.card.id,
                        outcome.card.title,
                        details.join(", ")
                    )
                };
                self.kanban_status_feedback(banner, outcome.has_warnings());
            }
            Err(e) => {
                self.refresh_kanban_now();
                self.kanban_status_feedback(format!("Delete failed: {e}"), true);
            }
        }
    }

    fn kanban_dispatch_next(&mut self) {
        let Some(disp) = self.active_kanban_dispatcher() else {
            self.kanban_status_feedback("Kanban dispatcher unavailable", true);
            return;
        };
        const OWNER: &str = "midmngmnt-ui";
        match disp.dispatch_next(OWNER) {
            Ok(outcome) => {
                self.kanban_ui.selected_card_id = Some(outcome.card.id.clone());
                self.refresh_kanban_now();
                self.kanban_status_feedback(
                    format!(
                        "DISPATCHED {} ({}) -> {:?}",
                        outcome.card.id, outcome.card.harness, outcome.session.herdr_session_id
                    ),
                    false,
                );
            }
            Err(e) => self.kanban_status_feedback(format!("Dispatch refused: {e}"), true),
        }
    }

    fn kanban_dispatch_card(&mut self, card_id: &str) {
        let Some(disp) = self.active_kanban_dispatcher() else {
            self.kanban_status_feedback("Kanban dispatcher unavailable", true);
            return;
        };
        const OWNER: &str = "midmngmnt-ui";
        match disp.dispatch_card(card_id, OWNER) {
            Ok(outcome) => {
                self.kanban_ui.selected_card_id = Some(outcome.card.id.clone());
                self.refresh_kanban_now();
                self.kanban_status_feedback(
                    format!(
                        "DISPATCHED {} -> {:?}",
                        outcome.card.id, outcome.session.herdr_session_id
                    ),
                    false,
                );
            }
            Err(e) => self.kanban_status_feedback(format!("Dispatch refused: {e}"), true),
        }
    }

    fn kanban_claim_card(&mut self, card_id: &str) {
        let Some(svc) = self.active_kanban_service() else {
            self.kanban_status_feedback("Kanban DB unavailable", true);
            return;
        };
        let actor = Self::default_human_actor();
        match svc.claim_card(card_id, actor.name(), &actor) {
            Ok(card) => {
                self.kanban_ui.selected_card_id = Some(card.id.clone());
                self.refresh_kanban_now();
                self.kanban_status_feedback(format!("CLAIMED {} -> IN_PROGRESS", card.id), false);
            }
            Err(e) => self.kanban_status_feedback(format!("Claim refused: {e}"), true),
        }
    }

    fn kanban_plan_board(&mut self) {
        let Some(disp) = self.active_kanban_dispatcher() else {
            self.kanban_status_feedback("Kanban dispatcher unavailable", true);
            return;
        };
        match disp.dispatch_planner(&[], None) {
            Ok(outcome) => {
                self.refresh_kanban_now();
                self.kanban_status_feedback(
                    format!(
                        "DISPATCHED PLANNER ({}) -> {:?}",
                        outcome.harness, outcome.session.herdr_session_id
                    ),
                    false,
                );
            }
            Err(e) => self.kanban_status_feedback(format!("Plan board failed: {e}"), true),
        }
    }

    fn kanban_decompose_epic(&mut self, card_id: &str) {
        let Some(disp) = self.active_kanban_dispatcher() else {
            self.kanban_status_feedback("Kanban dispatcher unavailable", true);
            return;
        };
        match disp.dispatch_decompose_epic(card_id, None) {
            Ok(outcome) => {
                self.kanban_ui.plan_edit_card_id = None;
                self.refresh_kanban_now();
                self.kanban_status_feedback(
                    format!(
                        "DECOMPOSING EPIC {} ({}) -> {:?}",
                        card_id, outcome.harness, outcome.session.herdr_session_id
                    ),
                    false,
                );
            }
            Err(e) => self.kanban_status_feedback(format!("Decompose epic failed: {e}"), true),
        }
    }

    fn kanban_set_auto_plan(&mut self, enabled: bool) {
        let Some(svc) = self.active_kanban_service() else {
            self.kanban_status_feedback("Kanban DB unavailable", true);
            return;
        };
        match svc.set_auto_plan(enabled) {
            Ok(cfg) => {
                self.refresh_kanban_now();
                self.kanban_status_feedback(
                    format!(
                        "AUTO-PLAN {}",
                        if cfg.auto_plan { "ENABLED" } else { "DISABLED" }
                    ),
                    false,
                );
            }
            Err(e) => self.kanban_status_feedback(format!("Auto-plan update failed: {e}"), true),
        }
    }

    fn kanban_save_planner_config(&mut self, cfg: PlannerConfig) {
        let Some(svc) = self.active_kanban_service() else {
            self.kanban_status_feedback("Kanban DB unavailable", true);
            return;
        };
        match svc.set_planner_config(&cfg) {
            Ok(saved) => {
                self.refresh_kanban_now();
                self.kanban_status_feedback(
                    format!(
                        "SAVED PLANNER CONFIG (auto_plan={}, harness={})",
                        if saved.auto_plan { "ON" } else { "OFF" },
                        saved.harness.as_deref().unwrap_or("inherit")
                    ),
                    false,
                );
            }
            Err(e) => {
                self.kanban_status_feedback(format!("Save planner config failed: {e}"), true);
            }
        }
    }

    fn kanban_cancel_planner(&mut self) {
        let Some(disp) = self.active_kanban_dispatcher() else {
            self.kanban_status_feedback("Kanban dispatcher unavailable", true);
            return;
        };
        let actor = Self::default_human_actor();
        match disp.cancel_planner_run(&actor, "Cancelled in Kanban UI") {
            Ok(_) => {
                self.refresh_kanban_now();
                self.kanban_status_feedback("CANCELLED ACTIVE PLANNER RUN", false);
            }
            Err(e) => self.kanban_status_feedback(format!("Cancel planner failed: {e}"), true),
        }
    }

    fn kanban_patch_card_plan(&mut self, card_id: &str, patch: CardPlanPatch) {
        let Some(svc) = self.active_kanban_service() else {
            self.kanban_status_feedback("Kanban DB unavailable", true);
            return;
        };
        let actor = Self::default_human_actor();
        match svc.patch_card_plan(card_id, patch, &actor) {
            Ok(card) => {
                self.kanban_ui.plan_edit_card_id = None;
                self.refresh_kanban_now();
                self.kanban_status_feedback(
                    format!(
                        "UPDATED DAG/SCOPES FOR {} (deps={}, scopes={})",
                        card.id,
                        card.depends_on.len(),
                        card.scope_hints.len()
                    ),
                    false,
                );
            }
            Err(e) => self.kanban_status_feedback(format!("Update DAG/scopes failed: {e}"), true),
        }
    }

    fn kanban_complete_epic(&mut self, card_id: &str) {
        let Some(svc) = self.active_kanban_service() else {
            self.kanban_status_feedback("Kanban DB unavailable", true);
            return;
        };
        let actor = Self::default_human_actor();
        match svc.complete_epic(card_id, &actor, None) {
            Ok(card) => {
                self.kanban_ui.plan_edit_card_id = None;
                self.refresh_kanban_now();
                self.kanban_status_feedback(
                    format!("COMPLETED EPIC {} -> DONE (by {})", card.id, actor),
                    false,
                );
            }
            Err(e) => self.kanban_status_feedback(format!("Complete epic failed: {e}"), true),
        }
    }

    fn clear_closed_session_selection(&mut self, closed_sid: &str) {
        let suffix = format!("/{closed_sid}");
        let matches_selected = self
            .selected_agent_id
            .as_deref()
            .is_some_and(|id| id == closed_sid || id.ends_with(&suffix));
        if matches_selected {
            self.selected_agent_id = None;
            if self.inspect_open {
                self.close_inspect();
            }
        }
    }

    fn kanban_approve_card(&mut self, card_id: &str, note: Option<&str>) {
        let Some(disp) = self.active_kanban_dispatcher() else {
            self.kanban_status_feedback("Kanban dispatcher unavailable", true);
            return;
        };
        let actor = Self::default_human_actor();
        const OWNER: &str = "midmngmnt-ui";
        match disp.approve_with_owner(card_id, &actor, note, OWNER) {
            Ok(outcome) => {
                if let Some(disp_out) = &outcome.conflict_resolution {
                    self.kanban_ui.review_surface_open = false;
                    self.kanban_review_preview = None;
                    self.refresh_kanban_now();
                    let strat = disp_out.resume_strategy.as_deref().unwrap_or(
                        if disp_out.resumed {
                            "resumed"
                        } else {
                            "fresh_with_history"
                        },
                    );
                    let files_note = if outcome.conflict_files.is_empty() {
                        String::new()
                    } else {
                        format!(" ({})", outcome.conflict_files.join(", "))
                    };
                    self.kanban_status_feedback(
                        format!(
                            "CONFLICT ON {}{files_note} — SENT TO AGENT ({strat}), AUTO-MERGE QUEUED -> {}",
                            outcome.card.id, outcome.card.base_branch
                        ),
                        false,
                    );
                    return;
                }

                if let Some(closed_sid) = outcome.closed_session_id.as_deref() {
                    self.clear_closed_session_selection(closed_sid);
                }
                self.kanban_ui.review_surface_open = false;
                self.kanban_review_preview = None;
                self.refresh_kanban_now();
                let mut details = Vec::new();
                if let Some(m) = &outcome.merge
                    && !m.already_merged
                {
                    details.push(format!("merged -> {}", m.base_branch));
                }
                if let Some(err) = &outcome.session_close_error {
                    details.push(format!("session close warning: {err}"));
                } else if let Some(sid) = &outcome.closed_session_id {
                    details.push(format!("closed session {sid}"));
                }
                let banner = if details.is_empty() {
                    format!("APPROVED {} -> DONE (by {})", outcome.card.id, actor)
                } else {
                    format!(
                        "APPROVED {} -> DONE (by {}) — {}",
                        outcome.card.id,
                        actor,
                        details.join(", ")
                    )
                };
                self.kanban_status_feedback(banner, outcome.session_close_error.is_some());
            }
            Err(e) => {
                self.refresh_kanban_now();
                self.kanban_status_feedback(format!("Approve failed: {e}"), true);
            }
        }
    }

    fn kanban_resolve_conflicts(&mut self, card_id: &str) {
        let Some(disp) = self.active_kanban_dispatcher() else {
            self.kanban_status_feedback("Kanban dispatcher unavailable", true);
            return;
        };
        let actor = Self::default_human_actor();
        const OWNER: &str = "midmngmnt-ui";
        match disp.resolve_conflicts(card_id, &actor, OWNER) {
            Ok(outcome) => {
                self.kanban_ui.review_surface_open = false;
                self.kanban_review_preview = None;
                self.refresh_kanban_now();
                let strat = outcome.resume_strategy.as_deref().unwrap_or(
                    if outcome.resumed {
                        "resumed"
                    } else {
                        "fresh_with_history"
                    },
                );
                self.kanban_status_feedback(
                    format!(
                        "SENT {} TO AGENT TO MERGE '{}' & RESOLVE CONFLICTS ({strat})",
                        outcome.card.id, outcome.card.base_branch
                    ),
                    false,
                );
            }
            Err(e) => {
                self.refresh_kanban_now();
                self.kanban_status_feedback(format!("Resolve conflicts failed: {e}"), true);
            }
        }
    }

    fn kanban_cancel_auto_merge(&mut self, card_id: &str) {
        let Some(svc) = self.active_kanban_service() else {
            self.kanban_status_feedback("Kanban DB unavailable", true);
            return;
        };
        let actor = Self::default_human_actor();
        match svc.cancel_pending_approval(card_id, &actor, None) {
            Ok(card) => {
                self.refresh_kanban_now();
                self.kanban_status_feedback(
                    format!(
                        "CANCELLED AUTO-MERGE ON {} — WILL RETURN TO IN_REVIEW",
                        card.id
                    ),
                    false,
                );
            }
            Err(e) => {
                self.refresh_kanban_now();
                self.kanban_status_feedback(format!("Cancel auto-merge failed: {e}"), true);
            }
        }
    }

    fn kanban_reject_and_resume(&mut self, card_id: &str, note: &str) {
        let Some(disp) = self.active_kanban_dispatcher() else {
            self.kanban_status_feedback("Kanban dispatcher unavailable", true);
            return;
        };
        let actor = Self::default_human_actor();
        const OWNER: &str = "midmngmnt-ui";
        match disp.reject_and_resume(card_id, &actor, note, OWNER) {
            Ok(outcome) => {
                self.refresh_kanban_now();
                let strat = outcome
                    .resume_strategy
                    .as_deref()
                    .unwrap_or(if outcome.resumed { "resumed" } else { "fresh_with_history" });
                self.kanban_status_feedback(
                    format!("REJECTED {} -> IN_PROGRESS ({strat})", outcome.card.id),
                    false,
                );
            }
            Err(e) => {
                // Ensure the board still reflects any persisted transition if resume itself failed.
                self.refresh_kanban_now();
                self.kanban_status_feedback(format!("Reject/resume issue: {e}"), true);
            }
        }
    }

    fn kanban_run_verification_bg(&mut self, card_id: &str) {
        let Some(host_name) = self.active_kanban_host() else {
            self.kanban_status_feedback("Kanban DB unavailable", true);
            return;
        };
        let Some(svc) = self.kanban_service_for_host(&host_name) else {
            self.kanban_status_feedback("Kanban DB unavailable", true);
            return;
        };
        if self.verify_bg_in_flight.swap(true, Ordering::AcqRel) {
            self.kanban_status_feedback("Verification already running...", false);
            return;
        }
        let cid = card_id.to_string();
        let actor = Self::default_human_actor();
        let tx = self.verify_bg_tx.clone();
        let flag = Arc::clone(&self.verify_bg_in_flight);
        self.kanban_ui.last_status_banner = Some(format!("RUNNING VERIFICATION GATE ON {cid}..."));
        std::thread::spawn(move || {
            let result = svc.verify_card(&cid, &actor).map_err(|e| e.to_string());
            let _ = tx.send(VerifyBgMessage {
                host_name,
                card_id: cid,
                result,
            });
            flag.store(false, Ordering::Release);
        });
    }

    fn kanban_save_verification_config(&mut self, cfg: VerificationConfig) {
        let Some(svc) = self.active_kanban_service() else {
            self.kanban_status_feedback("Kanban DB unavailable", true);
            return;
        };
        match svc.set_verification_config(&cfg) {
            Ok(saved) => {
                self.refresh_kanban_now();
                self.kanban_status_feedback(
                    format!(
                        "SAVED GATE CONFIG: clean={} | {} cmd(s) | QA={}",
                        if saved.require_clean_worktree { "ON" } else { "OFF" },
                        saved.commands.len(),
                        if saved.pre_review.enabled {
                            format!("ON ({})", saved.pre_review.role)
                        } else {
                            "OFF".to_string()
                        }
                    ),
                    false,
                );
            }
            Err(e) => self.kanban_status_feedback(format!("Gate config save failed: {e}"), true),
        }
    }

    fn kanban_dispatch_pre_review(&mut self, card_id: &str) {
        let Some(disp) = self.active_kanban_dispatcher() else {
            self.kanban_status_feedback("Kanban dispatcher unavailable", true);
            return;
        };
        match disp.dispatch_pre_review(card_id) {
            Ok(out) => {
                self.refresh_kanban_now();
                let commit = self.kanban_ui.review_selected_commit.clone();
                self.spawn_review_preview_bg(card_id.to_string(), commit);
                self.kanban_status_feedback(
                    format!(
                        "DISPATCHED QA REVIEWER ({}) FOR {} ({}) -> {:?}",
                        out.role, out.card.id, out.harness, out.session.herdr_session_id
                    ),
                    false,
                );
            }
            Err(e) => self.kanban_status_feedback(format!("QA dispatch failed: {e}"), true),
        }
    }

    fn kanban_escalate_pre_review(&mut self, card_id: &str) {
        let Some(disp) = self.active_kanban_dispatcher() else {
            self.kanban_status_feedback("Kanban dispatcher unavailable", true);
            return;
        };
        let actor = Self::default_human_actor();
        match disp.escalate_pre_review_to_human(
            card_id,
            &actor,
            "Escalated directly to human review via Kanban UI",
            false,
        ) {
            Ok(card) => {
                self.refresh_kanban_now();
                let commit = self.kanban_ui.review_selected_commit.clone();
                self.spawn_review_preview_bg(card_id.to_string(), commit);
                self.kanban_status_feedback(
                    format!("ESCALATED {} -> IN_REVIEW FOR HUMAN REVIEW", card.id),
                    false,
                );
            }
            Err(e) => self.kanban_status_feedback(format!("Escalation failed: {e}"), true),
        }
    }

    fn kanban_clear_attention(&mut self, card_id: &str) {
        let Some(svc) = self.active_kanban_service() else {
            self.kanban_status_feedback("Kanban DB unavailable", true);
            return;
        };
        let actor = Self::default_human_actor();
        match svc.clear_attention_and_requeue(card_id, &actor, Some("Cleared via Wall Kanban UI")) {
            Ok(card) => {
                self.refresh_kanban_now();
                self.kanban_status_feedback(
                    format!("CLEARED ATTENTION & REQUEUED {} -> TODO", card.id),
                    false,
                );
            }
            Err(e) => self.kanban_status_feedback(format!("Requeue failed: {e}"), true),
        }
    }

    fn kanban_block_card(&mut self, card_id: &str, reason: &str) {
        let Some(host) = self.active_kanban_host() else {
            self.kanban_status_feedback("Kanban DB unavailable", true);
            return;
        };
        let Some(svc) = self.kanban_service_for_host(&host) else {
            self.kanban_status_feedback("Kanban DB unavailable", true);
            return;
        };
        let actor = Self::default_human_actor();
        match svc.block_card(card_id, &actor, reason, Some("manual")) {
            Ok(card) => {
                if let Some(board) = self.kanban_boards.get_mut(&host) {
                    board.auto_blocked_cards.remove(card_id);
                }
                self.refresh_kanban_for_host_now(&host);
                self.kanban_status_feedback(format!("MARKED {} [BLOCKED]", card.id), true);
            }
            Err(e) => self.kanban_status_feedback(format!("Block failed: {e}"), true),
        }
    }

    fn kanban_unblock_card(&mut self, card_id: &str) {
        let Some(host) = self.active_kanban_host() else {
            self.kanban_status_feedback("Kanban DB unavailable", true);
            return;
        };
        let Some(svc) = self.kanban_service_for_host(&host) else {
            self.kanban_status_feedback("Kanban DB unavailable", true);
            return;
        };
        let actor = Self::default_human_actor();
        match svc.unblock_card(card_id, &actor, Some("Cleared via Wall Kanban UI")) {
            Ok(card) => {
                if let Some(board) = self.kanban_boards.get_mut(&host) {
                    board.auto_blocked_cards.remove(card_id);
                    board.idle_timers.remove(card_id);
                    board.dispatcher.reset_status_check(card_id);
                }
                self.refresh_kanban_for_host_now(&host);
                self.kanban_status_feedback(format!("UNBLOCKED {}", card.id), false);
            }
            Err(e) => self.kanban_status_feedback(format!("Unblock failed: {e}"), true),
        }
    }

    fn kanban_ask_status(&mut self, card_id: &str) {
        let Some(disp) = self.active_kanban_dispatcher() else {
            self.kanban_status_feedback("Kanban dispatcher unavailable", true);
            return;
        };
        let actor = Self::default_human_actor();
        match disp.ask_status(card_id, &actor) {
            Ok(true) => {
                self.refresh_kanban_now();
                self.kanban_status_feedback(format!("SENT STATUS CHECK -> {card_id}"), false);
            }
            Ok(false) => {
                self.kanban_status_feedback(
                    format!("No live interactive session for {card_id}"),
                    true,
                );
            }
            Err(e) => self.kanban_status_feedback(format!("Ask status failed: {e}"), true),
        }
    }

    /// Automatically reflect live agent blocked / waiting-for-input states on linked `IN_PROGRESS`
    /// Kanban cards across EVERY machine's exclusive board (and auto-clear once the agent resumes).
    pub fn sync_kanban_blocked_states(&mut self, dt: f32) {
        let host_names: Vec<String> = self.kanban_boards.keys().cloned().collect();
        let idle_grace_secs = DEFAULT_IDLE_BLOCK_GRACE.as_secs_f32();
        let now_epoch = now_epoch_secs();
        let sys = ActorKind::system("midmngmnt-ui");
        let mut any_newly_blocked = false;
        let mut changed_hosts = Vec::new();

        for host_name in host_names {
            let Some(snap) = self.kanban_snapshots.get(&host_name) else {
                continue;
            };
            let Some(board) = self.kanban_boards.get_mut(&host_name) else {
                continue;
            };

            let mut active_in_progress_ids: HashSet<String> = HashSet::new();
            let mut to_block: Vec<(String, String, Option<String>)> = Vec::new();
            let mut to_unblock: Vec<String> = Vec::new();

            for card in &snap.cards {
                if card.status != mid_kanban::CardStatus::InProgress {
                    continue;
                }
                if card.review_stage.is_auto_review_active() {
                    board.idle_timers.remove(&card.id);
                    continue;
                }
                active_in_progress_ids.insert(card.id.clone());

                let Some(sess) = find_live_terminal_session(card, &self.sessions) else {
                    board.idle_timers.remove(&card.id);
                    continue;
                };

                match sess.state {
                    AgentState::Blocked => {
                        board.idle_timers.remove(&card.id);
                        let kind = sess
                            .blocked_kind
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .or_else(|| {
                                sess.raw_status
                                    .as_deref()
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                            })
                            .unwrap_or("blocked")
                            .to_ascii_lowercase();
                        let fallback_msg = format!("{} in {}", sess.foreground_app, sess.cwd);
                        let raw_msg = sess.status_msg.trim();
                        let detail =
                            (!raw_msg.is_empty() && raw_msg != fallback_msg).then_some(raw_msg);
                        let reason = format_blocked_reason(Some(&kind), detail);
                        if !card.is_blocked
                            || card.blocked_reason.as_deref() != Some(reason.as_str())
                            || card.blocked_kind.as_deref() != Some(kind.as_str())
                        {
                            to_block.push((card.id.clone(), reason, Some(kind)));
                        }
                    }
                    AgentState::Idle => {
                        // Let `reconcile_active_sessions` own post-turn Idle handling so it can
                        // perform the one-shot "ask status" check before marking the card blocked.
                        let _ = (dt, idle_grace_secs);
                        board.idle_timers.remove(&card.id);
                    }
                    AgentState::Working => {
                        board.idle_timers.remove(&card.id);
                        let stale_auto_block = card.is_blocked
                            && card.blocked_kind.as_deref() != Some("manual")
                            && card
                                .blocked_at
                                .is_some_and(|ts| now_epoch.saturating_sub(ts) >= 5);
                        if card.is_blocked
                            && (board.auto_blocked_cards.contains(&card.id) || stale_auto_block)
                        {
                            to_unblock.push(card.id.clone());
                        }
                    }
                }
            }

            board
                .idle_timers
                .retain(|id, _| active_in_progress_ids.contains(id));
            board
                .auto_blocked_cards
                .retain(|id| active_in_progress_ids.contains(id));

            if to_block.is_empty() && to_unblock.is_empty() {
                continue;
            }

            let svc = Arc::clone(&board.service);
            let mut changed = false;
            for (cid, reason, kind) in to_block {
                if svc
                    .block_card(&cid, &sys, &reason, kind.as_deref())
                    .is_ok()
                {
                    if board.auto_blocked_cards.insert(cid) {
                        any_newly_blocked = true;
                    }
                    changed = true;
                }
            }
            for cid in to_unblock {
                if svc
                    .unblock_card(&cid, &sys, Some("Agent resumed working"))
                    .is_ok()
                {
                    board.auto_blocked_cards.remove(&cid);
                    changed = true;
                }
            }
            if changed {
                changed_hosts.push(host_name);
            }
        }

        for host_name in changed_hosts {
            self.refresh_kanban_for_host_now(&host_name);
        }
        if any_newly_blocked {
            self.voice.play_chime(ChimeKind::Alert);
        }
    }

    fn kanban_cleanup_worktree(&mut self, card_id: &str) {
        let Some(svc) = self.active_kanban_service() else {
            self.kanban_status_feedback("Kanban DB unavailable", true);
            return;
        };
        let actor = Self::default_human_actor();
        match svc.cleanup_worktree(card_id, &actor) {
            Ok(true) => {
                self.refresh_kanban_now();
                self.kanban_status_feedback(format!("CLEANED UP WORKTREE FOR {card_id}"), false);
            }
            Ok(false) => {
                self.refresh_kanban_now();
                self.kanban_status_feedback(format!("No active worktree for {card_id}"), false);
            }
            Err(e) => self.kanban_status_feedback(format!("Worktree cleanup failed: {e}"), true),
        }
    }

    fn kanban_sweep_now(&mut self) {
        let Some(disp) = self.active_kanban_dispatcher() else {
            self.kanban_status_feedback("Kanban dispatcher unavailable", true);
            return;
        };
        match disp.sweep_and_reconcile_detailed() {
            Ok((reconciled, outcomes)) => {
                self.refresh_kanban_now();
                let mut parts = Vec::new();
                if !reconciled.leases_recovered.is_empty() {
                    parts.push(format!(
                        "{} LEASE(S) RECOVERED",
                        reconciled.leases_recovered.len()
                    ));
                }
                if !reconciled.failed.is_empty() {
                    parts.push(format!("{} EXITED -> REQUEUED", reconciled.failed.len()));
                }
                if outcomes.is_empty() {
                    if parts.is_empty() {
                        self.kanban_status_feedback("SWEEP COMPLETE: 0 EXPIRED LEASES", false);
                    } else {
                        self.kanban_status_feedback(
                            format!("RECONCILE COMPLETE: {}", parts.join(", ")),
                            !reconciled.failed.is_empty(),
                        );
                    }
                } else {
                    let attn = outcomes.iter().filter(|o| o.needs_human_attention).count();
                    parts.push(format!(
                        "{} EXPIRED ({} FLAGGED ATTENTION)",
                        outcomes.len(),
                        attn
                    ));
                    self.kanban_status_feedback(
                        format!("SWEEP: {}", parts.join(" | ")),
                        attn > 0,
                    );
                }
            }
            Err(e) => self.kanban_status_feedback(format!("Sweep failed: {e}"), true),
        }
    }

    pub fn select_agent_and_walk(&mut self, id: &str) {
        self.selected_host = None;
        self.selected_cubicle_slot = None;
        self.selected_kanban_host = None;
        self.selected_cfo_office = false;
        if self.kanban_open {
            self.close_kanban_board();
        }
        if self.cfo_open {
            self.close_cfo_office();
        }
        self.selected_agent_id = Some(id.to_string());
        self.voice.play_chime(ChimeKind::Select);
        if let Some(agent) = self.sessions.iter().find(|s| s.id == id) {
            let stand_pos = self.worker_sim.worker_inspect_stand_pos(agent, &self.layout);
            self.player.set_walk_destination(
                Vec2::new(stand_pos.x, stand_pos.z),
                &self.layout,
            );
            if self.inspect_open {
                self.open_inspect(id);
            }
        }
    }

    pub fn close_inspect(&mut self) {
        self.inspect_open = false;
        self.pending_pty_resize = None;
        self.term_ui.selection = None;
        self.term_ui.last_reported_grid = (0, 0);
        // Dropping `terminal_view` cleanly closes any active `HerdrAttachClient` connect pipe.
        self.terminal_view = None;
    }

    pub fn open_inspect(&mut self, id: &str) {
        // Mutually exclusive with full-screen Wall Kanban Board & CFO overlays.
        if self.kanban_open {
            self.close_kanban_board();
        }
        if self.cfo_open {
            self.close_cfo_office();
        }
        self.selected_kanban_host = None;
        self.selected_cfo_office = false;
        // Drop any previous attach pipe cleanly before switching agents.
        self.terminal_view = None;
        self.pending_pty_resize = None;
        self.term_ui.selection = None;
        self.term_ui.last_reported_grid = (0, 0);
        self.term_ui.last_scrolled_agent_id = None;
        self.selected_host = None;
        self.selected_cubicle_slot = None;
        self.selected_agent_id = Some(id.to_string());
        self.inspect_open = true;
        self.terminal_refresh_timer = 0.0;
        self.voice.play_chime(ChimeKind::Select);

        let (init_cols, init_rows) = estimate_fullscreen_grid(
            self.last_viewport_logical.0,
            self.last_viewport_logical.1,
            self.term_ui.sidebar_open,
            self.term_ui.font_size,
        );

        // Antigravity swarm workers are observed via rich 24-bit ANSI board/transcript feeds,
        // never via `herdr-core connect` PTY pipes.
        if self.is_swarm_id(id) {
            self.terminal_view = Some(ActiveTerminalView::new_swarm_feed(id, init_cols, init_rows));
            self.refresh_terminal_snapshot(id, false);
            return;
        }

        if self.adapter.mode_name() == "live" {
            let attach_cfg = HerdrAttachConfig {
                binary_path: self.cfg.herdr_bin.clone(),
                session: self.cfg.herdr_session.clone(),
                cols: init_cols as u16,
                rows: init_rows as u16,
                observe: false,
                history: 1000,
                max_scrollback: 4000,
                palette: Palette::herdr_dark(),
                ..Default::default()
            };
            match HerdrAttachClient::attach(id, attach_cfg) {
                Ok(client) => {
                    info!(
                        terminal = id,
                        cols = init_cols,
                        rows = init_rows,
                        "Attached interactive full-screen VT500 stream via herdr-core connect"
                    );
                    let view = ActiveTerminalView::new_live(id, client, init_cols, init_rows);
                    self.terminal_view = Some(view);
                    return;
                }
                Err(e) => {
                    warn!(
                        terminal = id,
                        error = %e,
                        "Live herdr-core interactive attach failed; falling back to snapshot VT view"
                    );
                }
            }
        }

        self.terminal_view = Some(ActiveTerminalView::new_snapshot(id, init_cols, init_rows));
        self.refresh_terminal_snapshot(id, false);
    }

    pub fn refresh_terminal_snapshot(&mut self, id: &str, _request_summary: bool) {
        // Live stream updates continuously on its background reader thread.
        if let Some(tv) = self.terminal_view.as_mut()
            && tv.agent_id == id
            && tv.is_live_stream
            && tv.attach_client.as_ref().is_some_and(|c| c.is_connected())
        {
            return;
        }

        let agent_meta = self.sessions.iter().find(|s| s.id == id).cloned();
        let is_swarm = self.is_swarm_id(id);
        let is_mock = self.adapter.mode_name() == "mock";
        let (est_cols, est_rows) = estimate_fullscreen_grid(
            self.last_viewport_logical.0,
            self.last_viewport_logical.1,
            self.term_ui.sidebar_open,
            self.term_ui.font_size,
        );

        match self.adapter.read_terminal(id, 120) {
            Ok(snap) => {
                let tv = self.terminal_view.get_or_insert_with(|| {
                    if is_swarm {
                        ActiveTerminalView::new_swarm_feed(id, est_cols, est_rows)
                    } else {
                        ActiveTerminalView::new_snapshot(id, est_cols, est_rows)
                    }
                });
                if tv.agent_id != id || tv.is_swarm_feed != is_swarm {
                    *tv = if is_swarm {
                        ActiveTerminalView::new_swarm_feed(id, est_cols, est_rows)
                    } else {
                        ActiveTerminalView::new_snapshot(id, est_cols, est_rows)
                    };
                }

                let changed = tv.last_snapshot_raw != snap.text;
                if changed {
                    tv.last_snapshot_raw = snap.text.clone();
                    let in_progress = tv.mock_input_line.clone();
                    tv.fallback_emulator.reset();
                    if is_swarm {
                        let crlf = snap.text.replace("\r\n", "\n").replace('\n', "\r\n");
                        tv.fallback_emulator.feed_bytes(crlf.as_bytes());
                    } else if is_mock {
                        let ansi_stream = format_rich_ansi_mock_terminal(
                            agent_meta.as_ref(),
                            &snap.text,
                        );
                        tv.fallback_emulator.feed_bytes(ansi_stream.as_bytes());
                        if !in_progress.is_empty() {
                            tv.fallback_emulator.feed_bytes(in_progress.as_bytes());
                        }
                    } else {
                        let crlf = snap.text.replace('\n', "\r\n");
                        tv.fallback_emulator.feed_bytes(crlf.as_bytes());
                    }
                }
            }
            Err(e) => {
                let tv = self.terminal_view.get_or_insert_with(|| {
                    if is_swarm {
                        ActiveTerminalView::new_swarm_feed(id, est_cols, est_rows)
                    } else {
                        ActiveTerminalView::new_snapshot(id, est_cols, est_rows)
                    }
                });
                tv.fallback_emulator.reset();
                let msg = format!("\x1b[1;31m(failed reading terminal {id}: {e})\x1b[0m\r\n");
                tv.fallback_emulator.feed_bytes(msg.as_bytes());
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

        self.term_ui.last_input_time = self.time_secs;
        self.term_ui.selection = None;

        if let Some(tv) = self.terminal_view.as_mut() {
            tv.scroll_offset = 0;
        }

        if let Some(tv) = &self.terminal_view
            && let Some(client) = &tv.attach_client
            && client.is_connected()
        {
            if let Err(e) = client.send_input(bytes) {
                self.set_toast(format!("Terminal input failed: {e}"), 3.5);
            }
            return;
        }

        // In mock / snapshot fallback mode, emulate clean interactive line editing & submission!
        let mut submit_line: Option<String> = None;
        let mut trigger_interrupt = false;
        if let Some(tv) = self.terminal_view.as_mut() {
            let s = String::from_utf8_lossy(bytes);
            for ch in s.chars() {
                match ch {
                    '\x03' => {
                        tv.mock_input_line.clear();
                        tv.fallback_emulator.feed_bytes(b"^C\r\n");
                        trigger_interrupt = true;
                    }
                    '\x7f' | '\x08' => {
                        if tv.mock_input_line.pop().is_some() {
                            tv.fallback_emulator.feed_bytes(b"\x08 \x08");
                        }
                    }
                    '\r' | '\n' => {
                        tv.fallback_emulator.feed_bytes(b"\r\n");
                        submit_line = Some(std::mem::take(&mut tv.mock_input_line));
                    }
                    c if !c.is_control() => {
                        tv.mock_input_line.push(c);
                        let mut buf = [0u8; 4];
                        let encoded = c.encode_utf8(&mut buf);
                        tv.fallback_emulator.feed_bytes(encoded.as_bytes());
                    }
                    _ => {}
                }
            }
        }
        if trigger_interrupt {
            let _ = self.adapter.interrupt(&id);
            self.refresh_terminal_snapshot(&id, false);
        } else if let Some(line) = submit_line {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                let _ = self.adapter.send_text(&id, trimmed, true);
                self.refresh_terminal_snapshot(&id, false);
            } else if let Some(tv) = self.terminal_view.as_mut() {
                let (codename, host) = self
                    .sessions
                    .iter()
                    .find(|s| s.id == id)
                    .map(|s| (s.codename.as_str(), s.host.as_str()))
                    .unwrap_or(("worker", "local"));
                let prompt = format!(
                    "\x1b[1;38;2;74;222;128m{codename}@{host}\x1b[0m:\x1b[38;2;96;165;250m~\x1b[0m$ "
                );
                tv.fallback_emulator.feed_bytes(prompt.as_bytes());
            }
        }
    }

    #[cfg(test)]
    pub fn set_clipboard_backend(&mut self, backend: Arc<dyn ClipboardBackend>) {
        self.clipboard = backend;
    }

    #[cfg(test)]
    pub fn set_folder_picker_backend(&mut self, backend: Arc<dyn FolderPickerBackend>) {
        self.folder_picker = backend;
    }

    fn clipboard_read(&self, primary: bool) -> Option<String> {
        self.clipboard.read_text(primary)
    }

    fn clipboard_write(&self, text: &str, primary: bool) -> bool {
        self.clipboard.write_text(text, primary)
    }

    pub fn set_modifiers(&mut self, alt: bool, ctrl: bool, shift: bool, super_key: bool) {
        self.super_key = super_key;
        let mac_cmd = cfg!(target_os = "macos") && super_key;
        self.modifiers = Modifiers {
            alt,
            ctrl,
            shift,
            mac_cmd,
            command: if cfg!(target_os = "macos") {
                mac_cmd
            } else {
                ctrl
            },
        };
        self.pending_egui_events
            .push(Event::ModifiersChanged(self.modifiers));
    }

    pub fn set_window_focused(&mut self, focused: bool) {
        self.window_focused = focused;
        if !focused {
            self.pressed_keys.clear();
            self.set_modifiers(false, false, false, false);
        }
        self.pending_egui_events
            .push(Event::WindowFocused(focused));
    }

    pub fn handle_middle_click_paste(&mut self) {
        if !self.inspect_open
            && !self.kanban_open
            && !self.cfo_open
            && !self.egui_ctx.egui_wants_pointer_input()
        {
            return;
        }
        if let Some(text) = self.clipboard_read(true) {
            let normalized = normalize_paste_text(&text);
            if !normalized.is_empty() {
                self.pending_egui_events.push(Event::MiddleClickPaste {
                    pos: self.last_cursor_pos,
                    text: normalized,
                });
            }
        }
    }

    fn detect_egui_clipboard_command(&self, key: Option<Key>) -> Option<EguiClipboardCommand> {
        let key = key?;
        let cmd = self.modifiers.command;
        let ctrl = self.modifiers.ctrl;
        let shift = self.modifiers.shift;
        let alt = self.modifiers.alt;

        match key {
            Key::Copy => Some(EguiClipboardCommand::Copy),
            Key::Cut => Some(EguiClipboardCommand::Cut),
            Key::Paste => Some(EguiClipboardCommand::Paste),
            Key::C if cmd && !alt => Some(EguiClipboardCommand::Copy),
            Key::X if cmd && !alt => Some(EguiClipboardCommand::Cut),
            Key::V if cmd && !alt => Some(EguiClipboardCommand::Paste),
            Key::Insert if ctrl && !shift && !alt => Some(EguiClipboardCommand::Copy),
            Key::Insert if shift && !ctrl && !alt => Some(EguiClipboardCommand::Paste),
            Key::Delete if shift && !ctrl && !alt => Some(EguiClipboardCommand::Cut),
            _ => None,
        }
    }

    /// Process a winit keyboard event across full-screen terminal PTY mode and all egui views/modals,
    /// translating standard Copy/Cut/Paste shortcuts into `egui::Event::{Copy, Cut, Paste}` cleanly.
    pub fn handle_keyboard_input(
        &mut self,
        physical_key: PhysicalKey,
        logical_key: &WinitKey,
        pressed: bool,
        repeat: bool,
        text: Option<&str>,
    ) {
        let phys_code = match physical_key {
            PhysicalKey::Code(code) => Some(code),
            PhysicalKey::Unidentified(_) => None,
        };
        let egui_phys = phys_code.and_then(map_winit_key);
        let egui_key = map_winit_logical_key(logical_key).or(egui_phys);

        if let Some(code) = phys_code {
            if pressed {
                self.pressed_keys.insert(code);
                // In full-screen terminal inspect mode (unless typing in search/spawn modal):
                // 1) Ignore WM Super+<key> combinations so they never leak stray letters into the PTY.
                // 2) Check non-conflicting workspace shortcuts ALWAYS (even on key repeat!) so
                //    holding Shift+PageUp / Ctrl+- never leaks escape garbage into the PTY.
                // 3) Forward ALL remaining keys (Escape, Tab, Shift+Tab, Ctrl+A..Z, Alt/AltGr, Arrows, F1-F12) directly to the PTY!
                if self.inspect_open
                    && !self.spawn_open
                    && !self.egui_ctx.egui_wants_keyboard_input()
                {
                    if self.super_key {
                        return;
                    }
                    if self.handle_fullscreen_terminal_shortcut(code, repeat) {
                        return;
                    }
                    if self.is_terminal_focused() {
                        self.forward_focused_terminal_key(code, text);
                        return;
                    }
                }
            } else {
                self.pressed_keys.remove(&code);
            }
        }

        // Standard window-manager Copy/Cut/Paste shortcuts for all egui TextEdits & selectable labels
        // (Create New Factory Card modal, Kanban review notes, WIP editor, Spawn modal, Search box, etc.).
        if pressed && let Some(clip_cmd) = self.detect_egui_clipboard_command(egui_key) {
            if !repeat {
                match clip_cmd {
                    EguiClipboardCommand::Copy => {
                        self.pending_egui_events.push(Event::Copy);
                    }
                    EguiClipboardCommand::Cut => {
                        self.pending_egui_events.push(Event::Cut);
                    }
                    EguiClipboardCommand::Paste => {
                        if let Some(raw) = self.clipboard_read(false) {
                            let normalized = normalize_paste_text(&raw);
                            if !normalized.is_empty() {
                                self.pending_egui_events.push(Event::Paste(normalized));
                            }
                        }
                    }
                }
            }
            return;
        }

        if pressed && !repeat && let Some(code) = phys_code {
            self.handle_shortcut_key(code);
        }

        if let Some(ek) = egui_key {
            self.pending_egui_events.push(Event::Key {
                key: ek,
                physical_key: egui_phys.or(Some(ek)),
                pressed,
                repeat,
                modifiers: self.modifiers,
            });
        }

        if pressed
            && !self.modifiers.ctrl
            && !self.modifiers.command
            && !self.super_key
            && let Some(txt) = text
        {
            let clean: String = txt
                .chars()
                .filter(|c| !c.is_control() && !is_private_use_char(*c))
                .collect();
            if !clean.is_empty() {
                self.pending_egui_events.push(Event::Text(clean));
            }
        }
    }

    pub fn copy_terminal_selection(&mut self) -> bool {
        let Some(sel) = self.term_ui.selection else {
            return false;
        };
        if sel.is_empty() {
            return false;
        }
        let Some(tv) = self.terminal_view.as_mut() else {
            return false;
        };
        let snap = tv.render_snapshot();
        if let Some(text) = extract_selected_text(&snap, sel) {
            if self.clipboard_write(&text, false) {
                self.term_ui.copied_text_until = self.time_secs + 1.5;
                return true;
            }
        }
        false
    }

    pub fn paste_into_terminal(&mut self, primary: bool) {
        if !self.is_terminal_focused() {
            return;
        }
        let Some(text) = self.clipboard_read(primary) else {
            return;
        };
        let bracketed = self
            .terminal_view
            .as_ref()
            .is_some_and(|tv| tv.terminal_modes().1);
        let payload = format_paste_payload(&text, bracketed);
        self.send_terminal_input_bytes(&payload);
    }

    fn switch_inspect_session_by(&mut self, delta: isize) {
        if self.sessions.is_empty() {
            return;
        }
        let len = self.sessions.len() as isize;
        let cur = self
            .selected_agent_id
            .as_deref()
            .and_then(|id| self.sessions.iter().position(|s| s.id == id))
            .unwrap_or(0) as isize;
        let next = (cur + delta).rem_euclid(len) as usize;
        let next_id = self.sessions[next].id.clone();
        self.open_inspect(&next_id);
    }

    /// Display a floating chat bubble above an agent or NPC and optionally read it aloud via TTS.
    pub fn show_speech_bubble(
        &mut self,
        speaker_id: impl Into<String>,
        text: impl Into<String>,
        ttl: f32,
        speak_aloud: bool,
        interrupt: bool,
    ) {
        let text = text.into();
        self.speech_bubbles.insert(
            speaker_id.into(),
            SpeechBubble {
                text: text.clone(),
                ttl,
            },
        );
        if speak_aloud {
            if interrupt {
                self.voice.speak(text);
            } else {
                self.voice.speak_bubble(text);
            }
        }
    }

    fn emit_ambient_chatter_for(&mut self, agent_id: &str, speak_aloud: bool) {
        let line = self.office_chatter.next_line();
        let ttl = dialogue::chatter_bubble_ttl(line);
        self.show_speech_bubble(agent_id, line, ttl, speak_aloud, false);
        self.last_chatter_speaker_id = Some(agent_id.to_string());
        self.ambient_chatter_timer = self.office_chatter.next_interval_secs(9.0, 16.0);
    }

    fn pick_random_chatter_speaker(&mut self) -> Option<String> {
        if self.sessions.is_empty() {
            return None;
        }
        let (vw, vh) = self.last_viewport_logical;
        let is_on_screen = |agent: &AgentSession| -> bool {
            let anchor = self.worker_sim.worker_label_anchor(agent, &self.layout);
            self.camera.world_to_screen(anchor, vw, vh).is_some_and(|p| {
                p.x >= 40.0 && p.x <= vw - 40.0 && p.y >= 30.0 && p.y <= vh - 60.0
            })
        };

        // Prefer on-screen agents without an active bubble; fall back to any agent without a bubble.
        let mut candidates: Vec<&str> = self
            .sessions
            .iter()
            .filter(|s| !self.speech_bubbles.contains_key(&s.id) && is_on_screen(s))
            .map(|s| s.id.as_str())
            .collect();

        if candidates.is_empty() {
            candidates = self
                .sessions
                .iter()
                .filter(|s| !self.speech_bubbles.contains_key(&s.id))
                .map(|s| s.id.as_str())
                .collect();
        }

        if candidates.is_empty() {
            return None;
        }

        // Avoid the same agent talking twice in a row when other eligible agents exist.
        if candidates.len() > 1
            && let Some(last) = self.last_chatter_speaker_id.as_deref()
        {
            candidates.retain(|&id| id != last);
        }

        let idx = self.office_chatter.pick_index(candidates.len())?;
        Some(candidates[idx].to_string())
    }

    pub fn toggle_tts_mute(&mut self) {
        let next = !self.voice.tts_enabled();
        self.voice.set_tts_enabled(next);
        self.set_toast(
            if next {
                "CHAT BUBBLE TTS: ACTIVE"
            } else {
                "CHAT BUBBLE TTS: MUTED"
            },
            3.0,
        );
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
                    self.show_speech_bubble(id, reply, 5.5, true, true);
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
                    self.show_speech_bubble(id, bubble_text, 5.0, true, true);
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
                    self.show_speech_bubble(id, ack, 5.5, true, true);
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
        // 0. Check 3D raycast against every machine's exclusive Wall Kanban Board first.
        let hit_kanban_host = self
            .layout
            .kanban_boards()
            .filter_map(|(pod, board)| {
                self.camera
                    .ray_hit_kanban_board_dist(sx, sy, w, h, board)
                    .map(|t| (pod.host_name.clone(), t))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(host, _)| host);
        if let Some(host_name) = hit_kanban_host {
            self.select_kanban_board_for_host_and_walk(&host_name);
            return;
        }

        // 0b. Check 3D raycast against the CFO NPC & executive mahogany desk.
        if self
            .camera
            .ray_hits_cfo_office(sx, sy, w, h, &self.layout.cfo_office)
        {
            self.select_cfo_office_and_walk();
            return;
        }

        let Some(floor_xz) = self.camera.screen_to_floor(sx, sy, w, h) else {
            return;
        };

        // Clicking inside the CFO desk/chair footprint selects the CFO office cleanly.
        let cfo_desk_xz = Vec2::new(
            self.layout.cfo_office.desk_pos.x,
            self.layout.cfo_office.desk_pos.z,
        );
        if floor_xz.distance(cfo_desk_xz) < 1.35 {
            self.select_cfo_office_and_walk();
            return;
        }

        // 1a. Check if user clicked directly on a walking / break-room worker first!
        let mut best_walker: Option<(String, f32)> = None;
        for agent in &self.sessions {
            if self
                .worker_sim
                .get(&agent.id)
                .is_some_and(|m| m.phase.is_away_from_desk())
            {
                let pos = self.worker_sim.worker_world_pos(agent, &self.layout);
                let d = Vec2::new(pos.x, pos.z).distance(floor_xz);
                if d < 0.85 && best_walker.as_ref().is_none_or(|(_, bd)| d < *bd) {
                    best_walker = Some((agent.id.clone(), d));
                }
            }
        }
        if let Some((id, _)) = best_walker {
            self.select_agent_and_walk(&id);
            return;
        }

        // 1b. Next check if user clicked on an occupied agent's cubicle.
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

    /// Route winit mouse wheel / trackpad scroll events to egui when an overlay or widget owns
    /// pointer input, and zoom the 3D office camera otherwise.
    pub fn handle_mouse_wheel(&mut self, delta: MouseScrollDelta, scale: f32) {
        let scale = scale.max(0.01);
        if self.inspect_open {
            // Terminal view reads exact line-step deltas from `Event::MouseWheel`.
            let (dx, dy) = match delta {
                MouseScrollDelta::LineDelta(x, y) => (x, y),
                MouseScrollDelta::PixelDelta(p) => (
                    (p.x as f32) / (40.0 * scale),
                    (p.y as f32) / (40.0 * scale),
                ),
            };
            self.pending_egui_events.push(Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: EguiVec2::new(dx, dy),
                modifiers: self.modifiers,
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Unknown,
            });
        } else if self.kanban_open
            || self.cfo_open
            || self.egui_ctx.egui_wants_pointer_input()
        {
            let (unit, egui_delta) = match delta {
                MouseScrollDelta::LineDelta(x, y) => {
                    (egui::MouseWheelUnit::Line, EguiVec2::new(x, y))
                }
                MouseScrollDelta::PixelDelta(p) => (
                    egui::MouseWheelUnit::Point,
                    EguiVec2::new((p.x as f32) / scale, (p.y as f32) / scale),
                ),
            };
            self.pending_egui_events.push(Event::MouseWheel {
                unit,
                delta: egui_delta,
                modifiers: self.modifiers,
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Unknown,
            });
        } else {
            let dy = match delta {
                MouseScrollDelta::LineDelta(_, y) => y,
                MouseScrollDelta::PixelDelta(p) => (p.y as f32) / (40.0 * scale),
            };
            self.camera.zoom_by(dy);
        }
    }

    pub fn run_egui_frame(
        &mut self,
        width_px: u32,
        height_px: u32,
        pixels_per_point: f32,
    ) -> (egui::TexturesDelta, Vec<egui::ClippedPrimitive>) {
        let logical_w = width_px as f32 / pixels_per_point;
        let logical_h = height_px as f32 / pixels_per_point;
        self.last_viewport_logical = (logical_w, logical_h);

        let raw_input = RawInput {
            screen_rect: Some(Rect::from_min_size(
                Pos2::ZERO,
                EguiVec2::new(logical_w, logical_h),
            )),
            time: Some(self.time_secs as f64),
            events: std::mem::take(&mut self.pending_egui_events),
            focused: self.window_focused,
            ..Default::default()
        };

        let adapter_status = self.adapter.status();
        let voice_state = self.voice.state();
        let waveform = self.voice.waveform_bars(self.time_secs);
        let stt_backend = self.voice.stt_backend().to_string();
        let tts_backend = self.voice.tts_backend().to_string();
        let hum_enabled = self.voice.hum_enabled();
        let tts_enabled = self.voice.tts_enabled();
        let swarm_enabled = self.adapter.swarm_enabled();
        let memo_text = self.memo_toast.as_ref().map(|(s, _)| s.clone());

        let terminal_snapshot = self
            .terminal_view
            .as_mut()
            .map(ActiveTerminalView::render_snapshot);
        let terminal_focused = self.is_terminal_focused();

        let active_kanban_host = self.active_kanban_host();
        let active_kanban_snap = active_kanban_host
            .as_deref()
            .and_then(|h| self.kanban_snapshots.get(h));

        let mut actions = Vec::new();
        let full_output = self.egui_ctx.run_ui(raw_input, |ui| {
            let mut hud_state = HudState {
                viewport_w: logical_w,
                viewport_h: logical_h,
                adapter_status: &adapter_status,
                hosts: &self.hosts,
                sessions: &self.sessions,
                worker_sim: &self.worker_sim,
                layout: &self.layout,
                player: &self.player,
                camera: &self.camera,
                selected_agent_id: self.selected_agent_id.as_deref(),
                selected_host: self.selected_host.as_deref(),
                selected_cubicle_slot: self.selected_cubicle_slot,
                selected_kanban_host: self.selected_kanban_host.as_deref(),
                selected_cfo_office: self.selected_cfo_office,
                inspect_open: self.inspect_open,
                kanban_open: self.kanban_open,
                cfo_open: self.cfo_open,
                cfo_report: self.cfo_report.as_ref(),
                cfo_ui: &mut self.cfo_ui,
                kanban_snapshots: &self.kanban_snapshots,
                kanban_snapshot: active_kanban_snap,
                kanban_selected_events: &self.kanban_selected_events,
                kanban_review_preview: self.kanban_review_preview.as_ref(),
                kanban_review_loading: self.review_bg_in_flight.load(Ordering::Acquire),
                kanban_verify_running: self.verify_bg_in_flight.load(Ordering::Acquire),
                kanban_ui: &mut self.kanban_ui,
                terminal_snapshot: terminal_snapshot.as_ref(),
                terminal_focused,
                term_ui: &mut self.term_ui,
                spawn_open: &mut self.spawn_open,
                spawn_name: &mut self.spawn_name,
                spawn_cmd: &mut self.spawn_cmd,
                spawn_host: &mut self.spawn_host,
                voice_state,
                waveform_bars: &waveform,
                stt_backend: &stt_backend,
                tts_backend: &tts_backend,
                hum_enabled,
                tts_enabled,
                swarm_enabled,
                memo_toast: memo_text.as_deref(),
                speech_bubbles: &self.speech_bubbles,
                time_secs: self.time_secs,
            };
            actions = draw_hud(ui.ctx(), &mut hud_state);
        });

        for cmd in full_output.platform_output.commands {
            match cmd {
                OutputCommand::CopyText(text) => {
                    if !text.is_empty() {
                        self.clipboard_write(&text, false);
                    }
                }
                OutputCommand::TextSelectionSettled(text) => {
                    if !text.is_empty() {
                        self.clipboard_write(&text, true);
                    }
                }
                _ => {}
            }
        }

        self.handle_hud_actions(actions);
        let primitives = self
            .egui_ctx
            .tessellate(full_output.shapes, pixels_per_point);
        (full_output.textures_delta, primitives)
    }

    /// Handle workspace-level terminal shortcuts that work seamlessly alongside a real PTY
    /// (`Ctrl+Shift+O`/`Ctrl+Shift+Esc` Office, `Ctrl+Shift+B` Sidebar, `Ctrl+Shift+P` Search,
    /// `Ctrl+Shift+C`/`V` and `Ctrl+Insert`/`Shift+Insert` Copy/Paste, `Ctrl+Shift+N` New terminal,
    /// `Ctrl+=/−/0` Zoom, `Shift+PageUp/PageDown/Home/End` Scrollback, `Ctrl+Shift+[/]` Switch).
    ///
    /// Always runs BEFORE PTY forwarding (even on `is_repeat == true`) so holding a shortcut key
    /// never leaks escape garbage into the PTY or snaps scrollback to the bottom!
    /// Returns `true` if the key event was consumed.
    pub fn handle_fullscreen_terminal_shortcut(&mut self, code: KeyCode, is_repeat: bool) -> bool {
        if !self.inspect_open || self.spawn_open {
            return false;
        }
        let ctrl = self.modifiers.ctrl;
        let shift = self.modifiers.shift;
        let alt = self.modifiers.alt;

        // Ctrl+Shift shortcuts (non-repeatable; consumed on repeat so they never leak to PTY!)
        if ctrl && shift && !alt {
            match code {
                KeyCode::KeyO | KeyCode::Escape => {
                    if !is_repeat {
                        self.close_inspect();
                    }
                    return true;
                }
                KeyCode::KeyB => {
                    if !is_repeat {
                        self.term_ui.sidebar_open = !self.term_ui.sidebar_open;
                        self.term_ui.last_reported_grid = (0, 0);
                    }
                    return true;
                }
                KeyCode::KeyP => {
                    if !is_repeat {
                        self.term_ui.sidebar_open = true;
                        self.term_ui.focus_search_requested = true;
                        if let Some(tv) = self.terminal_view.as_mut() {
                            tv.terminal_focused = false;
                        }
                    }
                    return true;
                }
                KeyCode::KeyN => {
                    if !is_repeat {
                        self.open_spawn_modal(None);
                    }
                    return true;
                }
                KeyCode::KeyC => {
                    if !is_repeat {
                        self.copy_terminal_selection();
                    }
                    return true;
                }
                KeyCode::KeyV => {
                    if !is_repeat {
                        self.paste_into_terminal(false);
                    }
                    return true;
                }
                KeyCode::BracketLeft => {
                    if !is_repeat {
                        self.switch_inspect_session_by(-1);
                    }
                    return true;
                }
                KeyCode::BracketRight => {
                    if !is_repeat {
                        self.switch_inspect_session_by(1);
                    }
                    return true;
                }
                _ => {}
            }
        }

        // Standard Linux terminal Insert copy/paste (`Ctrl+Insert` copy, `Shift+Insert` paste)
        if ctrl && !shift && !alt && code == KeyCode::Insert {
            if !is_repeat {
                self.copy_terminal_selection();
            }
            return true;
        }
        if shift && !ctrl && !alt && code == KeyCode::Insert {
            if !is_repeat {
                self.paste_into_terminal(false);
            }
            return true;
        }

        // Standard terminal font zoom (`Ctrl+=` / `Ctrl+-` repeatable; `Ctrl+0` non-repeatable)
        if ctrl && !alt {
            match code {
                KeyCode::Equal | KeyCode::NumpadAdd => {
                    self.term_ui.font_size =
                        (self.term_ui.font_size + 1.0).clamp(TERM_FONT_SIZE_MIN, TERM_FONT_SIZE_MAX);
                    self.term_ui.last_reported_grid = (0, 0);
                    return true;
                }
                KeyCode::Minus | KeyCode::NumpadSubtract if !shift => {
                    self.term_ui.font_size =
                        (self.term_ui.font_size - 1.0).clamp(TERM_FONT_SIZE_MIN, TERM_FONT_SIZE_MAX);
                    self.term_ui.last_reported_grid = (0, 0);
                    return true;
                }
                KeyCode::Digit0 | KeyCode::Numpad0 if !shift => {
                    if !is_repeat {
                        self.term_ui.font_size = TERM_FONT_SIZE_DEFAULT;
                        self.term_ui.last_reported_grid = (0, 0);
                    }
                    return true;
                }
                _ => {}
            }
        }

        // Standard terminal scrollback navigation (`Shift+PageUp/PageDown` repeatable; `Home/End` non-repeatable)
        if shift && !ctrl && !alt {
            let page_step = self
                .terminal_view
                .as_ref()
                .map(|tv| (tv.terminal_modes().3 / 2).max(6))
                .unwrap_or(12);
            match code {
                KeyCode::PageUp => {
                    if let Some(tv) = self.terminal_view.as_mut() {
                        tv.scroll_offset = tv.scroll_offset.saturating_add(page_step);
                    }
                    return true;
                }
                KeyCode::PageDown => {
                    if let Some(tv) = self.terminal_view.as_mut() {
                        tv.scroll_offset = tv.scroll_offset.saturating_sub(page_step);
                    }
                    return true;
                }
                KeyCode::Home => {
                    if !is_repeat
                        && let Some(tv) = self.terminal_view.as_mut()
                    {
                        tv.scroll_offset = usize::MAX / 2;
                    }
                    return true;
                }
                KeyCode::End => {
                    if !is_repeat
                        && let Some(tv) = self.terminal_view.as_mut()
                    {
                        tv.scroll_offset = 0;
                    }
                    return true;
                }
                _ => {}
            }
        }

        false
    }

    pub fn handle_shortcut_key(&mut self, code: KeyCode) {
        let has_shortcut_mod = self.modifiers.ctrl
            || self.modifiers.alt
            || self.modifiers.command
            || self.super_key;
        if self.cfo_open {
            if has_shortcut_mod {
                return;
            }
            match code {
                KeyCode::Escape | KeyCode::KeyO => self.close_cfo_office(),
                KeyCode::Digit1 => self.cfo_ui.active_tab = CfoTab::Overview,
                KeyCode::Digit2 => self.cfo_ui.active_tab = CfoTab::DeliveryQuality,
                KeyCode::Digit3 => self.cfo_ui.active_tab = CfoTab::FleetCapacity,
                KeyCode::Tab => {
                    self.cfo_ui.active_tab = if self.modifiers.shift {
                        self.cfo_ui.active_tab.prev()
                    } else {
                        self.cfo_ui.active_tab.next()
                    };
                }
                KeyCode::KeyR => {
                    if self.spawn_cfo_bg_refresh() {
                        self.cfo_refresh_timer = 0.0;
                    }
                }
                KeyCode::KeyB => self.open_kanban_board(false),
                _ => {}
            }
            return;
        }
        if self.kanban_open {
            if has_shortcut_mod {
                return;
            }
            if code == KeyCode::Escape {
                if self.kanban_ui.active_drag.is_some() {
                    self.kanban_ui.active_drag = None;
                } else if self.kanban_ui.confirm_delete_card_id.is_some() {
                    self.kanban_ui.confirm_delete_card_id = None;
                } else if self.kanban_ui.create_modal_open {
                    if self.kanban_ui.repo_dropdown_open {
                        self.kanban_ui.repo_dropdown_open = false;
                    } else {
                        self.kanban_ui.close_create_modal();
                    }
                } else if self.kanban_ui.guardrails_modal_open {
                    self.kanban_ui.guardrails_modal_open = false;
                } else if self.kanban_ui.gate_config_modal_open {
                    self.kanban_ui.gate_config_modal_open = false;
                } else if self.kanban_ui.wip_edit_active {
                    self.kanban_ui.wip_edit_active = false;
                } else if self.kanban_ui.review_surface_open {
                    self.kanban_ui.review_surface_open = false;
                } else {
                    self.close_kanban_board();
                }
            } else if !self.egui_ctx.egui_wants_keyboard_input()
                && !self.kanban_ui.create_modal_open
                && !self.kanban_ui.guardrails_modal_open
                && !self.kanban_ui.gate_config_modal_open
                && self.kanban_ui.confirm_delete_card_id.is_none()
                && !self.kanban_ui.review_surface_open
                && !self.kanban_ui.wip_edit_active
                && self.kanban_ui.active_drag.is_none()
                && code == KeyCode::Delete
            {
                if let Some(sel_id) = self.kanban_ui.selected_card_id.as_deref()
                    && let Some(snap) = self.active_kanban_snapshot()
                    && snap.cards.iter().any(|c| {
                        c.id == sel_id
                            && matches!(
                                c.status,
                                mid_kanban::CardStatus::Todo | mid_kanban::CardStatus::InProgress
                            )
                    })
                {
                    self.kanban_ui.confirm_delete_card_id = Some(sel_id.to_string());
                }
            } else if !self.egui_ctx.egui_wants_keyboard_input()
                && !self.kanban_ui.review_surface_open
                && code == KeyCode::KeyB
            {
                self.close_kanban_board();
            } else if !self.egui_ctx.egui_wants_keyboard_input() && code == KeyCode::KeyO {
                self.open_cfo_office();
            }
            return;
        }
        if self.inspect_open {
            if self.spawn_open {
                if !has_shortcut_mod && code == KeyCode::Escape {
                    self.spawn_open = false;
                }
                return;
            }
            if self.egui_ctx.egui_wants_keyboard_input() {
                return;
            }
            if self.handle_fullscreen_terminal_shortcut(code, false) {
                return;
            }
            // For read-only swarm feeds, Escape exits inspect cleanly.
            if !has_shortcut_mod
                && self
                    .terminal_view
                    .as_ref()
                    .is_some_and(|tv| tv.is_swarm_feed)
                && code == KeyCode::Escape
            {
                self.close_inspect();
            }
            return;
        }
        if has_shortcut_mod {
            return;
        }
        if self.egui_ctx.egui_wants_keyboard_input() {
            if code == KeyCode::Escape {
                if self.spawn_open {
                    self.spawn_open = false;
                } else {
                    self.clear_selection();
                }
            }
            return;
        }
        match code {
            KeyCode::KeyB => {
                if let Some(host) = self.selected_kanban_host.clone() {
                    self.open_kanban_board_for_host(&host, false);
                } else {
                    self.select_kanban_board_and_walk();
                }
            }
            KeyCode::KeyO => {
                if self.selected_cfo_office {
                    self.open_cfo_office();
                } else {
                    self.select_cfo_office_and_walk();
                }
            }
            KeyCode::KeyE => {
                if self.selected_cfo_office {
                    self.open_cfo_office();
                } else if let Some(host) = self.selected_kanban_host.clone() {
                    self.open_kanban_board_for_host(&host, false);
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
            KeyCode::KeyX => {
                self.toggle_tts_mute();
            }
            KeyCode::KeyG => {
                self.toggle_swarm_visibility();
            }
            KeyCode::KeyR => {
                if self.selected_cfo_office {
                    if self.spawn_cfo_bg_refresh() {
                        self.cfo_refresh_timer = 0.0;
                        self.set_toast("CFO LEDGER REFRESHING...", 2.5);
                    }
                } else if self.inspect_open
                    && let Some(id) = self.selected_agent_id.clone()
                {
                    self.refresh_terminal_snapshot(&id, false);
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
                } else if self.selected_agent_id.is_some()
                    || self.selected_host.is_some()
                    || self.selected_kanban_host.is_some()
                    || self.selected_cfo_office
                {
                    self.clear_selection();
                }
            }
            _ => {}
        }
    }

    /// Forward a winit keyboard event directly into the live attached VT terminal when focused
    /// using full VT/xterm key encoding (Escape, Ctrl+A..Z, Alt combos, Shift+Tab, Shift+Enter,
    /// arrows with DECCKM & modifiers, Home/End/PgUp/PgDn/Ins/Del, F1-F12, and UTF-8 text).
    pub fn forward_focused_terminal_key(&mut self, code: KeyCode, text: Option<&str>) {
        if !self.is_terminal_focused() || self.super_key {
            return;
        }
        let Some((app_cursor, _bracketed, kitty_kb, _rows)) = self
            .terminal_view
            .as_ref()
            .map(ActiveTerminalView::terminal_modes)
        else {
            return;
        };

        if let Some(bytes) = encode_terminal_key(
            code,
            text,
            self.modifiers.ctrl,
            self.modifiers.alt,
            self.modifiers.shift,
            app_cursor,
            kitty_kb,
        ) {
            self.send_terminal_input_bytes(&bytes);
        }
    }
}

/// Synthesize clean, realistic ANSI 24-bit truecolor terminal output for mock agents
/// (no redundant boxed header duplicating the terminal pane's top bar).
fn format_rich_ansi_mock_terminal(agent: Option<&AgentSession>, raw_text: &str) -> String {
    let mut out = String::with_capacity(raw_text.len() * 2 + 256);
    let (host, codename) = if let Some(a) = agent {
        (a.host.as_str(), a.codename.as_str())
    } else {
        ("local", "worker")
    };

    for (idx, line) in raw_text.lines().enumerate() {
        let trimmed = line.trim_start();
        let ts = format!(
            "\x1b[38;2;78;90;108m{:02}:{:02}:{:02}\x1b[0m  ",
            9,
            14 + (idx / 6),
            (idx * 9) % 60
        );
        if let Some(cmd) = trimmed.strip_prefix('$') {
            out.push_str(&ts);
            out.push_str("\x1b[1;38;2;74;222;128m$\x1b[0m");
            out.push_str("\x1b[1;38;2;240;246;252m");
            out.push_str(cmd);
            out.push_str("\x1b[0m\r\n");
        } else if trimmed.contains("[!]")
            || trimmed.contains("PERMISSION REQUIRED")
            || trimmed.contains("BLOCKED")
            || trimmed.contains("dead-lock")
            || trimmed.contains("ERROR")
        {
            out.push_str(&ts);
            out.push_str("\x1b[1;38;2;248;113;113m");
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
            out.push_str("\x1b[1;38;2;74;222;128m");
            out.push_str(line);
            out.push_str("\x1b[0m\r\n");
        } else if trimmed.contains("running")
            || trimmed.contains("Compiling")
            || trimmed.contains("Epoch")
            || trimmed.starts_with("●")
            || trimmed.contains("[Y]")
        {
            out.push_str(&ts);
            out.push_str("\x1b[38;2;250;204;21m");
            out.push_str(line);
            out.push_str("\x1b[0m\r\n");
        } else if trimmed.starts_with('[')
            && let Some(close) = trimmed.find(']')
        {
            out.push_str(&ts);
            out.push_str("\x1b[38;2;96;165;250m");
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

    // Active prompt line leaving cursor positioned visibly ready to type!
    out.push_str(&format!(
        "\r\n\x1b[1;38;2;74;222;128m{codename}@{host}\x1b[0m:\x1b[38;2;96;165;250m~\x1b[0m$ "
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
    let sim_secs = cfg.sim_secs.unwrap_or(0.4).clamp(0.05, 600.0);
    let (device, queue) = create_headless_device()?;
    let mut core = MidMngmntCore::new(cfg);
    core.allow_kanban_auto_dispatch = false;

    // Advance simulation frames (default 0.4s, or `--sim-secs <SECS>`) so animations,
    // camera damping, and worker break-room routines settle deterministically.
    let step_dt = 0.05f32;
    let steps = (sim_secs / step_dt).round().max(1.0) as usize;
    for _ in 0..steps {
        core.update(step_dt);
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
    let (delta2, _) = core.run_egui_frame(width, height, 1.0);
    let (delta3, prims_final) = core.run_egui_frame(width, height, 1.0);
    delta1.append(delta2);
    delta1.append(delta3);
    let mut delta_final = delta1;

    let params = RenderParams {
        time_secs: core.time_secs,
        crt_flicker: 1.0,
        skip_3d_scene: core.inspect_open || core.kanban_open || core.cfo_open,
    };

    renderer.set_kanban_visuals(core.kanban_board_visuals());
    renderer.set_cfo_visual(core.cfo_office_visual());
    renderer.render_offscreen_png(
        &output_path,
        &core.layout,
        &core.sessions,
        &core.worker_sim,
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

/// Background unfocused frame rate cap (30 FPS = ~33.3ms) so tabbed-out/tiled windows stay smooth.
const BACKGROUND_UNFOCUSED_FPS: u32 = 30;
/// Occluded / minimized non-GPU state poll interval (2 Hz = 500ms, 0 FPS GPU).
const OCCLUDED_TICK_INTERVAL: Duration = Duration::from_millis(500);
/// Interactive foreground input burst cap (60 FPS = 16.6ms) for instant typing/scrolling response.
const INPUT_BURST_FPS: u32 = 60;
/// Duration after keyboard/mouse interaction during which foreground input bursts up to 60 FPS.
const INPUT_BURST_WINDOW: Duration = Duration::from_millis(350);

/// Compute the target sleep interval between frames based on window visibility, focus, and recent input.
fn compute_target_frame_interval(
    focused: bool,
    occluded: bool,
    active_input_burst: bool,
    max_fps: u32,
) -> Duration {
    if occluded {
        return OCCLUDED_TICK_INTERVAL;
    }
    let steady_fps = max_fps.clamp(10, 120);
    let target_fps = if !focused {
        BACKGROUND_UNFOCUSED_FPS.min(steady_fps)
    } else if active_input_burst {
        INPUT_BURST_FPS.max(steady_fps)
    } else {
        steady_fps
    };
    Duration::from_secs_f64(1.0 / (target_fps as f64))
}

/// Interactive windowed `winit 0.30` + `wgpu 30` application runner.
pub fn run_windowed(cfg: AppConfig) -> Result<()> {
    let event_loop = EventLoop::new().context("Failed creating winit event loop")?;
    event_loop.set_control_flow(ControlFlow::WaitUntil(
        Instant::now() + Duration::from_millis(33),
    ));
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
    last_input_at: Instant,
    window_focused: bool,
    window_occluded: bool,
    needs_immediate_redraw: bool,
}

impl WindowedApp {
    fn new(cfg: AppConfig) -> Self {
        let now = Instant::now();
        Self {
            core: MidMngmntCore::new(cfg),
            gpu: None,
            last_frame: now,
            last_input_at: now - Duration::from_secs(10),
            window_focused: true,
            window_occluded: false,
            needs_immediate_redraw: true,
        }
    }

    fn note_user_input(&mut self) {
        self.last_input_at = Instant::now();
        self.needs_immediate_redraw = true;
    }

    fn target_frame_interval(&self) -> Duration {
        let burst = self.window_focused && self.last_input_at.elapsed() < INPUT_BURST_WINDOW;
        compute_target_frame_interval(
            self.window_focused,
            self.window_occluded,
            burst,
            self.core.cfg.max_fps,
        )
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
            WindowEvent::Focused(focused) => {
                self.window_focused = focused;
                self.core.set_window_focused(focused);
                self.needs_immediate_redraw = true;
            }
            WindowEvent::Occluded(occluded) => {
                self.window_occluded = occluded;
                if !occluded {
                    self.needs_immediate_redraw = true;
                }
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
                    self.note_user_input();
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                let pos = Pos2::new(position.x as f32 / scale, position.y as f32 / scale);
                self.core.last_cursor_pos = pos;
                self.core.pending_egui_events.push(Event::PointerMoved(pos));
                if self.window_focused {
                    self.note_user_input();
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                self.note_user_input();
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
                if pressed && button == MouseButton::Middle {
                    self.core.handle_middle_click_paste();
                }
                if pressed
                    && button == MouseButton::Left
                    && !self.core.inspect_open
                    && !self.core.kanban_open
                    && !self.core.cfo_open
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
                self.note_user_input();
                self.core.handle_mouse_wheel(delta, scale);
            }
            WindowEvent::ModifiersChanged(mods) => {
                let st = mods.state();
                self.core.set_modifiers(
                    st.alt_key(),
                    st.control_key(),
                    st.shift_key(),
                    st.super_key(),
                );
            }
            WindowEvent::KeyboardInput { event, .. } => {
                self.note_user_input();
                let pressed = event.state == ElementState::Pressed;
                self.core.handle_keyboard_input(
                    event.physical_key,
                    &event.logical_key,
                    pressed,
                    event.repeat,
                    event.text.as_deref(),
                );
            }
            WindowEvent::RedrawRequested => {
                let now = Instant::now();
                let dt = now.duration_since(self.last_frame).as_secs_f32();
                self.last_frame = now;
                self.needs_immediate_redraw = false;

                self.core.update(dt);

                // Skip GPU rendering completely when window is minimized/occluded on another workspace.
                if self.window_occluded {
                    return;
                }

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
                                crt_flicker: 1.0,
                                skip_3d_scene: self.core.inspect_open
                                    || self.core.kanban_open
                                    || self.core.cfo_open,
                            };
                            gpu.renderer.set_kanban_visuals(self.core.kanban_board_visuals());
                            gpu.renderer.set_cfo_visual(self.core.cfo_office_visual());
                            gpu.renderer.render_to_view(
                                &view,
                                &self.core.layout,
                                &self.core.sessions,
                                &self.core.worker_sim,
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

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let now = Instant::now();
        let interval = self.target_frame_interval();
        let min_burst_gap = Duration::from_secs_f64(1.0 / (INPUT_BURST_FPS as f64));
        let due_at = if self.needs_immediate_redraw && !self.window_occluded {
            self.last_frame + min_burst_gap
        } else {
            self.last_frame + interval
        };

        if now >= due_at {
            if self.window_occluded {
                // Keep lightweight state updated at 2 Hz with zero GPU work when hidden/occluded.
                let dt = now.duration_since(self.last_frame).as_secs_f32();
                self.last_frame = now;
                self.core.update(dt);
                event_loop.set_control_flow(ControlFlow::WaitUntil(now + OCCLUDED_TICK_INTERVAL));
            } else {
                if let Some(gpu) = &self.gpu {
                    gpu.window.request_redraw();
                }
                event_loop.set_control_flow(ControlFlow::WaitUntil(now + interval));
            }
        } else {
            event_loop.set_control_flow(ControlFlow::WaitUntil(due_at));
        }
    }
}

fn map_winit_logical_key(key: &WinitKey) -> Option<Key> {
    match key {
        WinitKey::Named(named) => Some(match named {
            NamedKey::ArrowDown => Key::ArrowDown,
            NamedKey::ArrowLeft => Key::ArrowLeft,
            NamedKey::ArrowRight => Key::ArrowRight,
            NamedKey::ArrowUp => Key::ArrowUp,
            NamedKey::Escape => Key::Escape,
            NamedKey::Tab => Key::Tab,
            NamedKey::Backspace => Key::Backspace,
            NamedKey::Enter => Key::Enter,
            NamedKey::Space => Key::Space,
            NamedKey::Insert => Key::Insert,
            NamedKey::Delete => Key::Delete,
            NamedKey::Home => Key::Home,
            NamedKey::End => Key::End,
            NamedKey::PageUp => Key::PageUp,
            NamedKey::PageDown => Key::PageDown,
            NamedKey::Copy => Key::Copy,
            NamedKey::Cut => Key::Cut,
            NamedKey::Paste => Key::Paste,
            _ => return None,
        }),
        WinitKey::Character(s) => {
            let mut chars = s.chars();
            let ch = chars.next()?;
            if chars.next().is_some() {
                return None;
            }
            Some(match ch.to_ascii_lowercase() {
                'a' => Key::A,
                'b' => Key::B,
                'c' => Key::C,
                'd' => Key::D,
                'e' => Key::E,
                'f' => Key::F,
                'g' => Key::G,
                'h' => Key::H,
                'i' => Key::I,
                'j' => Key::J,
                'k' => Key::K,
                'l' => Key::L,
                'm' => Key::M,
                'n' => Key::N,
                'o' => Key::O,
                'p' => Key::P,
                'q' => Key::Q,
                'r' => Key::R,
                's' => Key::S,
                't' => Key::T,
                'u' => Key::U,
                'v' => Key::V,
                'w' => Key::W,
                'x' => Key::X,
                'y' => Key::Y,
                'z' => Key::Z,
                '0' => Key::Num0,
                '1' => Key::Num1,
                '2' => Key::Num2,
                '3' => Key::Num3,
                '4' => Key::Num4,
                '5' => Key::Num5,
                '6' => Key::Num6,
                '7' => Key::Num7,
                '8' => Key::Num8,
                '9' => Key::Num9,
                ':' => Key::Colon,
                ',' => Key::Comma,
                '\\' => Key::Backslash,
                '/' => Key::Slash,
                '|' => Key::Pipe,
                '?' => Key::Questionmark,
                '!' => Key::Exclamationmark,
                '[' => Key::OpenBracket,
                ']' => Key::CloseBracket,
                '{' => Key::OpenCurlyBracket,
                '}' => Key::CloseCurlyBracket,
                '`' => Key::Backtick,
                '-' => Key::Minus,
                '.' => Key::Period,
                '+' => Key::Plus,
                '=' => Key::Equals,
                ';' => Key::Semicolon,
                '\'' => Key::Quote,
                _ => return None,
            })
        }
        _ => None,
    }
}

fn map_winit_key(code: KeyCode) -> Option<Key> {
    Some(match code {
        KeyCode::Backspace => Key::Backspace,
        KeyCode::Tab => Key::Tab,
        KeyCode::Enter | KeyCode::NumpadEnter => Key::Enter,
        KeyCode::Escape => Key::Escape,
        KeyCode::Space => Key::Space,
        KeyCode::Insert => Key::Insert,
        KeyCode::Delete => Key::Delete,
        KeyCode::ArrowLeft => Key::ArrowLeft,
        KeyCode::ArrowRight => Key::ArrowRight,
        KeyCode::ArrowUp => Key::ArrowUp,
        KeyCode::ArrowDown => Key::ArrowDown,
        KeyCode::Home => Key::Home,
        KeyCode::End => Key::End,
        KeyCode::PageUp => Key::PageUp,
        KeyCode::PageDown => Key::PageDown,
        KeyCode::Copy => Key::Copy,
        KeyCode::Cut => Key::Cut,
        KeyCode::Paste => Key::Paste,
        KeyCode::KeyA => Key::A,
        KeyCode::KeyB => Key::B,
        KeyCode::KeyC => Key::C,
        KeyCode::KeyD => Key::D,
        KeyCode::KeyE => Key::E,
        KeyCode::KeyF => Key::F,
        KeyCode::KeyG => Key::G,
        KeyCode::KeyH => Key::H,
        KeyCode::KeyI => Key::I,
        KeyCode::KeyJ => Key::J,
        KeyCode::KeyK => Key::K,
        KeyCode::KeyL => Key::L,
        KeyCode::KeyM => Key::M,
        KeyCode::KeyN => Key::N,
        KeyCode::KeyO => Key::O,
        KeyCode::KeyP => Key::P,
        KeyCode::KeyQ => Key::Q,
        KeyCode::KeyR => Key::R,
        KeyCode::KeyS => Key::S,
        KeyCode::KeyT => Key::T,
        KeyCode::KeyU => Key::U,
        KeyCode::KeyV => Key::V,
        KeyCode::KeyW => Key::W,
        KeyCode::KeyX => Key::X,
        KeyCode::KeyY => Key::Y,
        KeyCode::KeyZ => Key::Z,
        KeyCode::Digit0 | KeyCode::Numpad0 => Key::Num0,
        KeyCode::Digit1 | KeyCode::Numpad1 => Key::Num1,
        KeyCode::Digit2 | KeyCode::Numpad2 => Key::Num2,
        KeyCode::Digit3 | KeyCode::Numpad3 => Key::Num3,
        KeyCode::Digit4 | KeyCode::Numpad4 => Key::Num4,
        KeyCode::Digit5 | KeyCode::Numpad5 => Key::Num5,
        KeyCode::Digit6 | KeyCode::Numpad6 => Key::Num6,
        KeyCode::Digit7 | KeyCode::Numpad7 => Key::Num7,
        KeyCode::Digit8 | KeyCode::Numpad8 => Key::Num8,
        KeyCode::Digit9 | KeyCode::Numpad9 => Key::Num9,
        KeyCode::Minus | KeyCode::NumpadSubtract => Key::Minus,
        KeyCode::Equal => Key::Equals,
        KeyCode::NumpadAdd => Key::Plus,
        KeyCode::BracketLeft => Key::OpenBracket,
        KeyCode::BracketRight => Key::CloseBracket,
        KeyCode::Backslash => Key::Backslash,
        KeyCode::Semicolon => Key::Semicolon,
        KeyCode::Quote => Key::Quote,
        KeyCode::Backquote => Key::Backtick,
        KeyCode::Comma => Key::Comma,
        KeyCode::Period | KeyCode::NumpadDecimal => Key::Period,
        KeyCode::Slash | KeyCode::NumpadDivide => Key::Slash,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_mock_cfg(enable_swarm: bool, select_swarm: bool, start_inspect: bool) -> AppConfig {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT_DIR_ID: AtomicU64 = AtomicU64::new(1);
        let dir_id = NEXT_DIR_ID.fetch_add(1, Ordering::Relaxed);
        let kanban_dir = std::env::temp_dir().join(format!(
            "midmngmnt_app_test_{}_{}",
            std::process::id(),
            dir_id
        ));
        let _ = std::fs::remove_dir_all(&kanban_dir);

        AppConfig {
            force_mock: true,
            herdr_bin: None,
            herdr_session: None,
            initial_camera: CameraMode::Isometric,
            enable_audio: false,
            start_inspect,
            start_kanban: false,
            select_kanban: false,
            start_cfo: false,
            select_cfo: false,
            initial_cfo_tab: CfoTab::Overview,
            kanban_state_dir: Some(kanban_dir),
            enable_swarm,
            select_swarm,
            width: 1280,
            height: 720,
            max_fps: 30,
            sim_secs: None,
        }
    }

    #[test]
    fn frame_rate_cap_keeps_unfocused_at_30fps_and_throttles_occluded_windows() {
        // Focused steady defaults to 30 FPS (~33.3ms)
        let steady = compute_target_frame_interval(true, false, false, 30);
        assert!((steady.as_secs_f64() - (1.0 / 30.0)).abs() < 0.001);

        // Focused steady respects higher configured foreground cap (e.g. 60 FPS)
        let steady_60 = compute_target_frame_interval(true, false, false, 60);
        assert!((steady_60.as_secs_f64() - (1.0 / 60.0)).abs() < 0.001);

        // Focused active input burst caps at 60 FPS (~16.6ms)
        let burst = compute_target_frame_interval(true, false, true, 30);
        assert!((burst.as_secs_f64() - (1.0 / 60.0)).abs() < 0.001);

        // Unfocused (tabbed out) stays smooth at 30 FPS (~33.3ms) for default 30 FPS cap
        let bg = compute_target_frame_interval(false, false, false, 30);
        assert!((bg.as_secs_f64() - (1.0 / 30.0)).abs() < 0.001);

        // Unfocused caps at 30 FPS even when foreground cap is higher (e.g. 60 or 120 FPS)
        let bg_high_cap = compute_target_frame_interval(false, false, false, 60);
        assert!((bg_high_cap.as_secs_f64() - (1.0 / 30.0)).abs() < 0.001);
        let bg_120_cap = compute_target_frame_interval(false, false, true, 120);
        assert!((bg_120_cap.as_secs_f64() - (1.0 / 30.0)).abs() < 0.001);

        // Unfocused respects an explicit lower foreground cap (e.g. --fps 20)
        let bg_low_cap = compute_target_frame_interval(false, false, false, 20);
        assert!((bg_low_cap.as_secs_f64() - (1.0 / 20.0)).abs() < 0.001);

        // Occluded / hidden on another workspace sleeps 500ms (0 FPS GPU)
        let occ = compute_target_frame_interval(false, true, false, 30);
        assert_eq!(occ, OCCLUDED_TICK_INTERVAL);

        // WindowedApp stays at 30 FPS when unfocused even if recent input occurred
        let mut cfg = test_mock_cfg(false, false, false);
        cfg.max_fps = 60;
        let mut app = WindowedApp::new(cfg);
        app.note_user_input();
        assert!((app.target_frame_interval().as_secs_f64() - (1.0 / 60.0)).abs() < 0.001);
        app.window_focused = false;
        assert!((app.target_frame_interval().as_secs_f64() - (1.0 / 30.0)).abs() < 0.001);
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

        // Plain Esc closes read-only swarm inspect cleanly back to the 3D office.
        core.handle_shortcut_key(KeyCode::Escape);
        assert!(!core.inspect_open);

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
    fn fullscreen_terminal_auto_focuses_forwards_escape_and_exits_with_ctrl_shift_o() {
        let mut core = MidMngmntCore::new(test_mock_cfg(false, false, true));
        assert!(core.selected_agent_id.is_some());
        assert!(core.inspect_open);
        assert!(
            core.is_terminal_focused(),
            "inspecting a normal terminal must focus keyboard input immediately"
        );

        // Open spawn modal on top of inspect.
        core.open_spawn_modal(None);
        assert!(core.spawn_open);

        // Esc 1: closes spawn modal, keeps full-screen terminal open & focused.
        core.handle_shortcut_key(KeyCode::Escape);
        assert!(!core.spawn_open);
        assert!(core.inspect_open);
        assert!(core.is_terminal_focused());

        // Plain Esc while terminal is focused must NOT close inspect (passes ESC to PTY/vim/TUI).
        core.handle_shortcut_key(KeyCode::Escape);
        assert!(core.inspect_open);

        // Ctrl+Shift+B toggles sidebar; repeat must be consumed without re-toggling!
        assert!(core.term_ui.sidebar_open);
        core.modifiers = Modifiers {
            ctrl: true,
            shift: true,
            ..Default::default()
        };
        assert!(core.handle_fullscreen_terminal_shortcut(KeyCode::KeyB, false));
        assert!(!core.term_ui.sidebar_open);
        assert!(core.handle_fullscreen_terminal_shortcut(KeyCode::KeyB, true));
        assert!(!core.term_ui.sidebar_open);

        // Ctrl+= zooms font (including on key repeat); Shift+PageUp scrolls smoothly on key repeat!
        core.modifiers = Modifiers {
            ctrl: true,
            ..Default::default()
        };
        let prev_font = core.term_ui.font_size;
        assert!(core.handle_fullscreen_terminal_shortcut(KeyCode::Equal, false));
        assert!(core.term_ui.font_size > prev_font);

        core.modifiers = Modifiers {
            shift: true,
            ..Default::default()
        };
        assert!(core.handle_fullscreen_terminal_shortcut(KeyCode::PageUp, false));
        let scroll_after_1 = core.terminal_view.as_ref().unwrap().scroll_offset;
        assert!(scroll_after_1 > 0);
        assert!(core.handle_fullscreen_terminal_shortcut(KeyCode::PageUp, true));
        assert!(core.terminal_view.as_ref().unwrap().scroll_offset > scroll_after_1);

        core.handle_hud_actions(vec![HudAction::ResizeTerminal { cols: 140, rows: 42 }]);
        assert_eq!(
            core.terminal_view.as_ref().unwrap().fallback_emulator.cols(),
            140
        );
        assert_eq!(
            core.terminal_view.as_ref().unwrap().fallback_emulator.rows(),
            42
        );

        // Typing echoes immediately into the terminal and Backspace erases cleanly;
        // Super+<key> must be ignored so WM shortcuts never leak into the PTY.
        core.modifiers = Modifiers::NONE;
        core.super_key = true;
        core.forward_focused_terminal_key(KeyCode::KeyZ, Some("z"));
        assert!(core.terminal_view.as_ref().unwrap().mock_input_line.is_empty());
        core.super_key = false;

        core.forward_focused_terminal_key(KeyCode::KeyH, Some("h"));
        core.forward_focused_terminal_key(KeyCode::KeyI, Some("i"));
        core.forward_focused_terminal_key(KeyCode::KeyX, Some("x"));
        core.forward_focused_terminal_key(KeyCode::Backspace, None);
        assert_eq!(core.terminal_view.as_ref().unwrap().mock_input_line, "hi");

        // Focus black-hole guard: if terminal_focused becomes false while inspect is open and no
        // egui text widget owns keyboard focus, update() automatically restores terminal focus.
        core.terminal_view.as_mut().unwrap().terminal_focused = false;
        core.update(0.016);
        assert!(core.is_terminal_focused());

        // Ctrl+Shift+O exits full-screen terminal cleanly back to the 3D office.
        core.modifiers = Modifiers {
            ctrl: true,
            shift: true,
            ..Default::default()
        };
        assert!(core.handle_fullscreen_terminal_shortcut(KeyCode::KeyO, false));
        assert!(!core.inspect_open);
        assert!(core.selected_agent_id.is_some());

        // Plain Esc in 3D office clears selection completely.
        core.modifiers = Modifiers::NONE;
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

    #[test]
    fn break_room_coffee_visuals_selection_and_mesh_pipeline() {
        use crate::renderer::mesh::{MeshBuilder, build_decal_mesh, build_dynamic_mesh};
        use mid_core::{AgentState, WorkerBreakPhase};

        let mut core = MidMngmntCore::new(test_mock_cfg(false, false, false));

        let idle_id = core
            .sessions
            .iter()
            .find(|s| s.state == AgentState::Idle)
            .expect("mock workforce includes at least one idle worker")
            .id
            .clone();

        // Trigger a coffee break and step until the worker reaches the break room & starts brewing.
        assert!(core.worker_sim.force_start_coffee_break(
            &idle_id,
            &core.layout,
            &core.sessions
        ));

        let mut saw_walking = false;
        let mut saw_brewing = false;
        let mut saw_drinking = false;
        let mut saw_desk_coffee = false;
        let mut dyn_mb = MeshBuilder::default();
        let mut dec_mb = MeshBuilder::default();

        for _ in 0..900 {
            core.update(0.05);
            if let Some(m) = core.worker_sim.get(&idle_id).cloned() {
                match m.phase {
                    WorkerBreakPhase::WalkingToBreakRoom => saw_walking = true,
                    WorkerBreakPhase::BrewingCoffee => {
                        if !saw_brewing {
                            saw_brewing = true;
                            // Clicking the worker's live position in the break room selects them
                            // and routes the manager to the break room rather than their empty desk!
                            core.clear_selection();
                            let sp = core
                                .camera
                                .world_to_screen(m.pos, 1280.0, 720.0)
                                .expect("break room worker visible on screen");
                            core.handle_world_click(sp.x, sp.y, 1280.0, 720.0);
                            assert_eq!(core.selected_agent_id.as_deref(), Some(idle_id.as_str()));
                            let walk_goal = core
                                .player
                                .walk_target
                                .expect("manager should walk toward selected break room worker");
                            assert!(
                                walk_goal.distance(Vec2::new(m.pos.x, m.pos.z)) < 1.5,
                                "manager walk target {walk_goal:?} should be near break-room worker {:?}",
                                m.pos
                            );

                            // Exercise 3D dynamic/decal meshes & egui HUD while brewing.
                            build_dynamic_mesh(
                                &mut dyn_mb,
                                &core.layout,
                                &core.sessions,
                                &core.worker_sim,
                                &core.player,
                                core.time_secs,
                            );
                            build_decal_mesh(
                                &mut dec_mb,
                                &core.layout,
                                &core.sessions,
                                &core.worker_sim,
                                &core.player,
                                core.selected_agent_id.as_deref(),
                                core.selected_host.as_deref(),
                                core.selected_cubicle_slot,
                                core.time_secs,
                            );
                            assert!(!dyn_mb.indices.is_empty());
                            assert!(!dec_mb.indices.is_empty());
                            let (mut delta, _) = core.run_egui_frame(1280, 720, 1.0);
                            delta.clear();
                        }
                    }
                    WorkerBreakPhase::DrinkingCoffee => {
                        if !saw_drinking && m.holding_coffee {
                            saw_drinking = true;
                            build_dynamic_mesh(
                                &mut dyn_mb,
                                &core.layout,
                                &core.sessions,
                                &core.worker_sim,
                                &core.player,
                                core.time_secs,
                            );
                            build_decal_mesh(
                                &mut dec_mb,
                                &core.layout,
                                &core.sessions,
                                &core.worker_sim,
                                &core.player,
                                core.selected_agent_id.as_deref(),
                                core.selected_host.as_deref(),
                                core.selected_cubicle_slot,
                                core.time_secs,
                            );
                            let (mut delta, _) = core.run_egui_frame(1280, 720, 1.0);
                            delta.clear();
                        }
                    }
                    WorkerBreakPhase::AtDesk if saw_drinking && m.has_desk_coffee => {
                        saw_desk_coffee = true;
                        build_dynamic_mesh(
                            &mut dyn_mb,
                            &core.layout,
                            &core.sessions,
                            &core.worker_sim,
                            &core.player,
                            core.time_secs,
                        );
                        build_decal_mesh(
                            &mut dec_mb,
                            &core.layout,
                            &core.sessions,
                            &core.worker_sim,
                            &core.player,
                            core.selected_agent_id.as_deref(),
                            core.selected_host.as_deref(),
                            core.selected_cubicle_slot,
                            core.time_secs,
                        );
                        break;
                    }
                    _ => {}
                }
            }
        }

        assert!(saw_walking, "worker should walk to the break room");
        assert!(saw_brewing, "worker should brew coffee at the coffee maker");
        assert!(saw_drinking, "worker should sip coffee in the break room");
        assert!(
            saw_desk_coffee,
            "worker should return to their desk with a fresh coffee mug"
        );
    }

    #[test]
    fn wall_kanban_click_hotkeys_mutual_exclusion_and_hud_flow() {
        let mut core = MidMngmntCore::new(test_mock_cfg(false, false, false));

        // 1. Clicking a machine's 3D Wall Kanban Board raycasts cleanly and walks manager to stand_pos.
        let (primary_pod, primary_kb) = core
            .layout
            .primary_kanban_board()
            .expect("default office has a primary machine kanban board");
        let primary_host = primary_pod.host_name.clone();
        let kb_center = primary_kb.center;
        let stand_xz = Vec2::new(primary_kb.stand_pos.x, primary_kb.stand_pos.z);
        let sp = core
            .camera
            .world_to_screen(kb_center, 1280.0, 720.0)
            .expect("wall kanban board visible from isometric camera");
        core.handle_world_click(sp.x, sp.y, 1280.0, 720.0);
        assert_eq!(
            core.selected_kanban_host.as_deref(),
            Some(primary_host.as_str())
        );
        assert!(core.selected_agent_id.is_none());
        assert!(core.selected_host.is_none());
        let walk_goal = core
            .player
            .walk_target
            .expect("clicking wall kanban board should walk manager to stand_pos");
        assert!(walk_goal.distance(stand_xz) < 0.25);

        // 2. [E] opens full-screen Kanban board when board is selected.
        core.handle_shortcut_key(KeyCode::KeyE);
        assert!(core.kanban_open);
        assert!(!core.inspect_open);

        // 3. Create a card via HudAction, claim it, submit review, and human-approve -> DONE.
        let mut req = NewCardRequest::new("Build metrics wall", "Show live stats", "/tmp");
        req.use_worktree = Some(false);
        req.harness = Some("mock".to_string());
        core.handle_hud_actions(vec![HudAction::KanbanCreateCard(req)]);
        let vis = core.kanban_board_visual();
        assert_eq!(vis.todo, 1);
        assert_eq!(vis.done, 0);

        let card_id = core
            .active_kanban_snapshot()
            .unwrap()
            .cards
            .first()
            .unwrap()
            .id
            .clone();

        // Render full-screen Kanban workspace with create modal closed & open.
        let (mut d1, _) = core.run_egui_frame(1280, 720, 1.0);
        d1.clear();
        core.kanban_ui.create_modal_open = true;
        let (mut d2, _) = core.run_egui_frame(1280, 720, 1.0);
        d2.clear();

        // Esc 1 closes create modal while keeping Kanban board open.
        core.handle_shortcut_key(KeyCode::Escape);
        assert!(!core.kanban_ui.create_modal_open);
        assert!(core.kanban_open);

        // Claim -> Review -> Approve via service/actions.
        let svc = core.active_kanban_service().unwrap();
        let agent = ActorKind::agent("worker-1");
        let _ = svc.claim_card(&card_id, "worker-1", &agent).unwrap();
        let _ = svc
            .submit_review(&card_id, &agent, "Ready for review", Some("diff-1"))
            .unwrap();
        core.refresh_kanban_now();
        assert_eq!(core.kanban_board_visual().in_review, 1);
        let (mut d3, _) = core.run_egui_frame(1280, 720, 1.0);
        d3.clear();

        core.handle_hud_actions(vec![HudAction::KanbanApproveCard {
            card_id: card_id.clone(),
            note: Some("Verified!".to_string()),
        }]);
        assert_eq!(core.kanban_board_visual().done, 1);
        assert_eq!(core.kanban_board_visual().in_review, 0);

        // 4. Mutual exclusivity: opening terminal inspect closes kanban_open.
        let first_agent = core.sessions[0].id.clone();
        core.handle_hud_actions(vec![HudAction::KanbanAttachTerminal(first_agent.clone())]);
        assert!(!core.kanban_open);
        assert!(core.inspect_open);
        assert_eq!(core.selected_agent_id.as_deref(), Some(first_agent.as_str()));

        // Opening Kanban board closes terminal inspect cleanly.
        core.open_kanban_board(false);
        assert!(core.kanban_open);
        assert!(!core.inspect_open);

        // Esc closes Kanban board back to 3D office; second Esc unselects board.
        core.handle_shortcut_key(KeyCode::Escape);
        assert!(!core.kanban_open);
        assert!(core.selected_kanban_host.is_some());
        let (mut d4, _) = core.run_egui_frame(1280, 720, 1.0);
        d4.clear();

        core.handle_shortcut_key(KeyCode::Escape);
        assert!(core.selected_kanban_host.is_none());

        // [B] selects & walks to board, second [B] opens overlay.
        core.handle_shortcut_key(KeyCode::KeyB);
        assert!(core.selected_kanban_host.is_some());
        assert!(!core.kanban_open);
        core.handle_shortcut_key(KeyCode::KeyB);
        assert!(core.kanban_open);

        // 5. UI dispatch persists session & lease state for stateless background reconciliation.
        let active_host = core.active_kanban_host().unwrap();
        let svc = core.active_kanban_service().unwrap();
        let direct_disp = Arc::new(FactoryDispatcher::new(
            Arc::clone(&svc),
            Arc::new(mid_kanban::DirectProcessLauncher::new()),
        ));
        core.set_kanban_board_for_host(&active_host, Arc::clone(&svc), direct_disp);

        let mut disp_req = NewCardRequest::new("Monitor test card", "Verify heartbeat monitor", "/tmp");
        disp_req.use_worktree = Some(false);
        disp_req.harness = Some("mock".to_string());
        core.handle_hud_actions(vec![HudAction::KanbanCreateCard(disp_req)]);
        let cid2 = core
            .active_kanban_snapshot()
            .unwrap()
            .cards
            .iter()
            .find(|c| c.title == "Monitor test card")
            .unwrap()
            .id
            .clone();

        core.handle_hud_actions(vec![HudAction::KanbanDispatchCard(cid2.clone())]);
        let dispatched = svc.get_card(&cid2).unwrap();
        assert_eq!(dispatched.status, CardStatus::InProgress);
        assert!(
            dispatched.herdr_session_id.is_some(),
            "dispatching a card from UI must persist herdr_session_id for stateless reconciliation"
        );
    }

    #[test]
    fn kanban_ui_approve_closes_dispatched_session_and_clears_session_link() {
        let mut core = MidMngmntCore::new(test_mock_cfg(false, false, false));
        let mut fcfg = FactoryConfig::for_dir(
            core.cfg.kanban_state_dir.clone().unwrap(),
            "ui-approve-host",
        );
        fcfg.harnesses.insert(
            "ui-sleep".to_string(),
            mid_kanban::HarnessConfig {
                name: "ui-sleep".to_string(),
                executable: "sh".to_string(),
                args_template: vec!["-c".into(), "sleep 30".into()],
                prompt_delivery: mid_kanban::PromptDelivery::StdinFile,
                resume_flag: None,
                cooldown_secs: 0,
                env: std::collections::BTreeMap::new(),
            },
        );
        let svc = Arc::new(
            BoardService::with_probe(fcfg, Arc::new(mid_kanban::StaticResourceProbe::healthy()))
                .unwrap(),
        );
        let launcher = Arc::new(mid_kanban::DirectProcessLauncher::new());
        let disp = Arc::new(FactoryDispatcher::new(Arc::clone(&svc), launcher.clone()));
        let active_host = core.active_kanban_host().unwrap();
        core.set_kanban_board_for_host(&active_host, Arc::clone(&svc), disp);

        let mut req = NewCardRequest::new("UI Close Session", "Sleep then approve", "/tmp");
        req.use_worktree = Some(false);
        req.harness = Some("ui-sleep".to_string());
        core.handle_hud_actions(vec![HudAction::KanbanCreateCard(req)]);
        let cid = core
            .active_kanban_snapshot()
            .unwrap()
            .cards
            .first()
            .unwrap()
            .id
            .clone();

        core.handle_hud_actions(vec![HudAction::KanbanDispatchCard(cid.clone())]);
        let sid = svc.get_card(&cid).unwrap().herdr_session_id.unwrap();
        assert_eq!(
            launcher.session_state(&sid).unwrap(),
            mid_kanban::SessionState::Running
        );

        // Agent submits for review -> session stays live while awaiting human decision.
        svc.submit_review(&cid, &ActorKind::agent("midmngmnt-ui"), "Ready", None)
            .unwrap();
        core.refresh_kanban_now();
        assert_eq!(
            launcher.session_state(&sid).unwrap(),
            mid_kanban::SessionState::Running
        );

        // Human approves via UI -> card moves to DONE and session is closed.
        core.handle_hud_actions(vec![HudAction::KanbanApproveCard {
            card_id: cid.clone(),
            note: Some("Looks good".to_string()),
        }]);
        let done_card = svc.get_card(&cid).unwrap();
        assert_eq!(done_card.status, mid_kanban::CardStatus::Done);
        assert!(done_card.herdr_session_id.is_none());
        assert!(matches!(
            launcher.session_state(&sid).unwrap(),
            mid_kanban::SessionState::Exited { .. }
        ));
        assert!(
            core.kanban_ui
                .last_status_banner
                .as_deref()
                .is_some_and(|b| b.contains("closed session") && b.contains(&sid))
        );
    }

    #[test]
    fn kanban_ui_auto_detects_blocked_agent_and_renders_red_ticket() {
        let mut core = MidMngmntCore::new(test_mock_cfg(false, false, false));
        let svc = core.active_kanban_service().unwrap();

        // Find the mock blocked agent session (mock workforce includes a Blocked agent!).
        let blocked_sess = core
            .sessions
            .iter()
            .find(|s| s.state == AgentState::Blocked)
            .expect("mock workforce includes a blocked agent")
            .clone();
        let working_sess = core
            .sessions
            .iter()
            .find(|s| s.state == AgentState::Working)
            .expect("mock workforce includes a working agent")
            .clone();

        // Create and claim an IN_PROGRESS card linked to the blocked agent session.
        let mut req = NewCardRequest::new("Needs Permission", "Waiting on approval", "/tmp");
        req.use_worktree = Some(false);
        let card = svc
            .create_card(req, &ActorKind::human("davor"))
            .unwrap();
        svc.claim_card(&card.id, "midmngmnt-ui", &ActorKind::agent("midmngmnt-ui"))
            .unwrap();
        svc.set_session_ids(
            &card.id,
            Some(Some(blocked_sess.id.clone())),
            None,
            &ActorKind::system("dispatcher"),
        )
        .unwrap();
        core.refresh_kanban_now();
        assert_eq!(core.kanban_board_visual().blocked, 0);

        // UI sync automatically detects the linked blocked session and turns the card blocked!
        core.sync_kanban_blocked_states(0.1);
        let updated = svc.get_card(&card.id).unwrap();
        assert!(updated.is_blocked);
        assert_eq!(updated.status, mid_kanban::CardStatus::InProgress);
        assert!(updated.blocked_reason.is_some());
        assert_eq!(core.kanban_board_visual().blocked, 1);

        // Open full-screen Kanban workspace and render a frame with the red blocked ticket.
        core.open_kanban_board(false);
        let (mut d1, _) = core.run_egui_frame(1280, 720, 1.0);
        d1.clear();

        // Re-link card to a Working session -> UI sync automatically clears the blocked state!
        svc.set_session_ids(
            &card.id,
            Some(Some(working_sess.id.clone())),
            None,
            &ActorKind::system("dispatcher"),
        )
        .unwrap();
        core.refresh_kanban_now();
        core.sync_kanban_blocked_states(0.1);
        assert!(!svc.get_card(&card.id).unwrap().is_blocked);
        assert_eq!(core.kanban_board_visual().blocked, 0);

        // Manual UI block & unblock actions work cleanly too.
        core.handle_hud_actions(vec![HudAction::KanbanBlockCard {
            card_id: card.id.clone(),
            reason: "Waiting on external vendor".to_string(),
        }]);
        assert!(svc.get_card(&card.id).unwrap().is_blocked);
        assert_eq!(core.kanban_board_visual().blocked, 1);
        core.handle_hud_actions(vec![HudAction::KanbanUnblockCard(card.id.clone())]);
        assert!(!svc.get_card(&card.id).unwrap().is_blocked);
        assert_eq!(core.kanban_board_visual().blocked, 0);
    }

    #[test]
    fn kanban_auto_dispatch_toggle_dispatches_respects_wip_and_stops_when_disabled() {
        let mut core = MidMngmntCore::new(test_mock_cfg(false, false, false));
        let mut fcfg = FactoryConfig::for_dir(
            core.cfg.kanban_state_dir.clone().unwrap(),
            "ui-auto-dispatch-host",
        );
        fcfg.max_wip = 1;
        fcfg.harnesses.insert(
            "ui-sleep".to_string(),
            mid_kanban::HarnessConfig {
                name: "ui-sleep".to_string(),
                executable: "sh".to_string(),
                args_template: vec!["-c".into(), "sleep 30".into()],
                prompt_delivery: mid_kanban::PromptDelivery::StdinFile,
                resume_flag: None,
                cooldown_secs: 0,
                env: std::collections::BTreeMap::new(),
            },
        );
        let svc = Arc::new(
            BoardService::with_probe(fcfg, Arc::new(mid_kanban::StaticResourceProbe::healthy()))
                .unwrap(),
        );
        let launcher = Arc::new(mid_kanban::DirectProcessLauncher::new());
        let disp = Arc::new(FactoryDispatcher::new(Arc::clone(&svc), launcher.clone()));
        let active_host = core.active_kanban_host().unwrap();
        core.set_kanban_board_for_host(&active_host, Arc::clone(&svc), disp);

        // Auto-dispatch defaults to OFF.
        assert!(!core.active_kanban_snapshot().unwrap().auto_dispatch);

        // Create two TODO cards.
        for title in ["Auto Card 1", "Auto Card 2"] {
            let mut req = NewCardRequest::new(title, "Run automatically", "/tmp");
            req.use_worktree = Some(false);
            req.harness = Some("ui-sleep".to_string());
            core.handle_hud_actions(vec![HudAction::KanbanCreateCard(req)]);
        }
        let cards = svc.list_cards(None).unwrap();
        assert_eq!(cards.len(), 2);
        let cid1 = cards[0].id.clone();
        let cid2 = cards[1].id.clone();

        // Render full-screen board and wall board menu while OFF.
        core.open_kanban_board(false);
        let (mut d1, _) = core.run_egui_frame(1280, 720, 1.0);
        d1.clear();
        core.close_kanban_board();
        core.selected_kanban_host = Some(active_host.clone());
        let (mut d2, _) = core.run_egui_frame(1280, 720, 1.0);
        d2.clear();

        // Tick well past the 2.5s refresh cadence while OFF -> neither card is dispatched.
        for _ in 0..35 {
            core.update(0.1);
        }
        std::thread::sleep(Duration::from_millis(80));
        core.update(0.05);
        assert_eq!(svc.get_card(&cid1).unwrap().status, CardStatus::Todo);
        assert_eq!(svc.get_card(&cid2).unwrap().status, CardStatus::Todo);

        // Toggle Auto-Dispatch ON -> card 1 is automatically dispatched; card 2 stays TODO due to max_wip = 1.
        core.handle_hud_actions(vec![HudAction::KanbanSetAutoDispatch(true)]);
        assert!(svc.auto_dispatch().unwrap());
        assert!(core.active_kanban_snapshot().unwrap().auto_dispatch);

        let mut card1_dispatched = false;
        for _ in 0..40 {
            core.update(0.05);
            let c1 = svc.get_card(&cid1).unwrap();
            if c1.status == CardStatus::InProgress && c1.herdr_session_id.is_some() {
                card1_dispatched = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(
            card1_dispatched,
            "enabling auto-dispatch should dispatch the first eligible TODO card and link its session"
        );
        assert_eq!(
            svc.get_card(&cid2).unwrap().status,
            CardStatus::Todo,
            "max_wip=1 must prevent dispatching the second card while card 1 is IN_PROGRESS"
        );

        // Render full-screen board and wall board menu while ON.
        core.open_kanban_board(false);
        let (mut d3, _) = core.run_egui_frame(1280, 720, 1.0);
        d3.clear();
        core.close_kanban_board();
        core.selected_kanban_host = Some(active_host.clone());
        let (mut d4, _) = core.run_egui_frame(1280, 720, 1.0);
        d4.clear();

        // Free the WIP slot by submitting card 1 for review, and toggle auto-dispatch OFF first.
        let sid1 = svc.get_card(&cid1).unwrap().herdr_session_id.clone();
        svc.submit_review(&cid1, &ActorKind::agent("midmngmnt-ui"), "Ready", None)
            .unwrap();
        core.handle_hud_actions(vec![HudAction::KanbanSetAutoDispatch(false)]);
        assert!(!svc.auto_dispatch().unwrap());

        for _ in 0..35 {
            core.update(0.1);
        }
        std::thread::sleep(Duration::from_millis(80));
        core.update(0.05);
        assert_eq!(
            svc.get_card(&cid2).unwrap().status,
            CardStatus::Todo,
            "disabling auto-dispatch must prevent card 2 from auto-dispatching even with a free WIP slot"
        );

        // Toggle Auto-Dispatch ON again -> card 2 is now dispatched into the free WIP slot!
        core.handle_hud_actions(vec![HudAction::KanbanSetAutoDispatch(true)]);
        let mut card2_dispatched = false;
        for _ in 0..40 {
            core.update(0.05);
            let c2 = svc.get_card(&cid2).unwrap();
            if c2.status == CardStatus::InProgress && c2.herdr_session_id.is_some() {
                card2_dispatched = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(
            card2_dispatched,
            "re-enabling auto-dispatch should dispatch card 2 once a WIP slot is available"
        );

        // Clean up background processes cleanly.
        let sid2 = svc.get_card(&cid2).unwrap().herdr_session_id.clone();
        if let Some(s) = sid1 {
            let _ = launcher.terminate(&s);
        }
        if let Some(s) = sid2 {
            let _ = launcher.terminate(&s);
        }
    }

    #[test]
    fn cfo_office_selection_hotkeys_tabs_and_mutual_exclusion() {
        let mut core = MidMngmntCore::new(test_mock_cfg(false, false, false));
        core.refresh_cfo_now();
        assert!(!core.selected_cfo_office);
        assert!(!core.cfo_open);

        // First [O] selects CFO office and walks manager to CFO stand_pos.
        core.handle_shortcut_key(KeyCode::KeyO);
        assert!(core.selected_cfo_office);
        assert!(!core.cfo_open);
        assert!(core.speech_bubbles.contains_key("cfo"));
        let (mut d0, _) = core.run_egui_frame(1440, 810, 1.0);
        d0.clear();

        // Second [O] (or [E]) opens the full-screen CFO Executive Analytics Briefing.
        core.handle_shortcut_key(KeyCode::KeyO);
        assert!(core.cfo_open);
        assert!(!core.kanban_open);
        assert!(!core.inspect_open);
        assert_eq!(core.cfo_ui.active_tab, CfoTab::Overview);
        assert!(
            !core.cfo_ui.refreshing,
            "freshly computed report must not re-trigger stuck REFRESHING badge"
        );

        // Render all 3 tabs and verify [1]/[2]/[3] and [Tab] switching.
        for (key, expected) in [
            (KeyCode::Digit1, CfoTab::Overview),
            (KeyCode::Digit2, CfoTab::DeliveryQuality),
            (KeyCode::Digit3, CfoTab::FleetCapacity),
            (KeyCode::Tab, CfoTab::Overview),
        ] {
            core.handle_shortcut_key(key);
            assert_eq!(core.cfo_ui.active_tab, expected);
            let (mut d, _) = core.run_egui_frame(1440, 810, 1.0);
            d.clear();
        }

        // Bidirectional jump: [B] inside CFO opens Kanban, [O] inside Kanban returns to CFO.
        core.handle_shortcut_key(KeyCode::KeyB);
        assert!(core.kanban_open);
        assert!(!core.cfo_open);
        core.handle_shortcut_key(KeyCode::KeyO);
        assert!(core.cfo_open);
        assert!(!core.kanban_open);

        // [Esc] closes CFO overlay back to 3D floor; second [Esc] unselects CFO office.
        core.handle_shortcut_key(KeyCode::Escape);
        assert!(!core.cfo_open);
        assert!(core.selected_cfo_office);
        core.handle_shortcut_key(KeyCode::Escape);
        assert!(!core.selected_cfo_office);
    }

    #[test]
    fn kanban_wip_limit_edit_persists_drives_auto_dispatch_and_respects_resource_gates() {
        let mut core = MidMngmntCore::new(test_mock_cfg(false, false, false));
        let mut fcfg = FactoryConfig::for_dir(
            core.cfg.kanban_state_dir.clone().unwrap(),
            "ui-wip-edit-host",
        );
        fcfg.max_wip = 1;
        fcfg.harnesses.insert(
            "ui-sleep".to_string(),
            mid_kanban::HarnessConfig {
                name: "ui-sleep".to_string(),
                executable: "sh".to_string(),
                args_template: vec!["-c".into(), "sleep 30".into()],
                prompt_delivery: mid_kanban::PromptDelivery::StdinFile,
                resume_flag: None,
                cooldown_secs: 0,
                env: std::collections::BTreeMap::new(),
            },
        );
        let svc = Arc::new(
            BoardService::with_probe(
                fcfg.clone(),
                Arc::new(mid_kanban::StaticResourceProbe::healthy()),
            )
            .unwrap(),
        );
        let launcher = Arc::new(mid_kanban::DirectProcessLauncher::new());
        let disp = Arc::new(FactoryDispatcher::new(Arc::clone(&svc), launcher.clone()));
        let active_host = core.active_kanban_host().unwrap();
        core.set_kanban_board_for_host(&active_host, Arc::clone(&svc), disp);

        assert_eq!(core.active_kanban_snapshot().unwrap().max_wip, 1);

        // Create 3 TODO cards.
        for title in ["WIP Card 1", "WIP Card 2", "WIP Card 3"] {
            let mut req = NewCardRequest::new(title, "Test editable WIP", "/tmp");
            req.use_worktree = Some(false);
            req.harness = Some("ui-sleep".to_string());
            core.handle_hud_actions(vec![HudAction::KanbanCreateCard(req)]);
        }
        let cards = svc.list_cards(None).unwrap();
        assert_eq!(cards.len(), 3);
        let cid1 = cards[0].id.clone();
        let cid2 = cards[1].id.clone();
        let cid3 = cards[2].id.clone();

        // Enable auto-dispatch with max_wip=1 -> only Card 1 dispatches.
        core.handle_hud_actions(vec![HudAction::KanbanSetAutoDispatch(true)]);
        let mut card1_dispatched = false;
        for _ in 0..40 {
            core.update(0.05);
            let c1 = svc.get_card(&cid1).unwrap();
            if c1.status == CardStatus::InProgress && c1.herdr_session_id.is_some() {
                card1_dispatched = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(card1_dispatched, "card 1 should dispatch under max_wip=1");
        assert_eq!(svc.get_card(&cid2).unwrap().status, CardStatus::Todo);
        assert_eq!(svc.get_card(&cid3).unwrap().status, CardStatus::Todo);

        // Increase WIP limit from 1 -> 2 via Kanban board UI action -> persists and dispatches Card 2.
        core.handle_hud_actions(vec![HudAction::KanbanSetMaxWip(2)]);
        assert_eq!(svc.max_wip().unwrap(), 2);
        assert_eq!(core.active_kanban_snapshot().unwrap().max_wip, 2);

        let mut card2_dispatched = false;
        for _ in 0..40 {
            core.update(0.05);
            let c2 = svc.get_card(&cid2).unwrap();
            if c2.status == CardStatus::InProgress && c2.herdr_session_id.is_some() {
                card2_dispatched = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(
            card2_dispatched,
            "raising WIP limit to 2 should allow auto-dispatch to claim card 2"
        );
        assert_eq!(
            svc.get_card(&cid3).unwrap().status,
            CardStatus::Todo,
            "max_wip=2 must still cap card 3"
        );

        // Test inline WIP editor Escape behavior: Esc closes inline edit without closing Kanban overlay.
        core.open_kanban_board(false);
        core.kanban_ui.wip_edit_active = true;
        core.kanban_ui.wip_limit_input = "4".to_string();
        let (mut d_edit, _) = core.run_egui_frame(1280, 720, 1.0);
        d_edit.clear();
        core.handle_shortcut_key(KeyCode::Escape);
        assert!(core.kanban_open, "Escape during WIP edit should keep board open");
        assert!(!core.kanban_ui.wip_edit_active);
        core.close_kanban_board();

        // Now switch to an overloaded host probe (CPU 95% > 85%) and raise WIP limit to 8:
        // user WIP limit MUST NOT override processor/memory resource gating!
        let hot_probe = Arc::new(mid_kanban::StaticResourceProbe::new(
            mid_kanban::ResourceSnapshot {
                cpu_pct: 95.0,
                free_ram_gb: 24.0,
                total_ram_gb: 32.0,
                free_vram_gb: Some(12.0),
                total_vram_gb: Some(16.0),
            },
        ));
        let hot_svc = Arc::new(BoardService::with_probe(fcfg, hot_probe).unwrap());
        let hot_disp = Arc::new(FactoryDispatcher::new(Arc::clone(&hot_svc), launcher.clone()));
        core.set_kanban_board_for_host(&active_host, Arc::clone(&hot_svc), hot_disp);
        core.handle_hud_actions(vec![HudAction::KanbanSetMaxWip(8)]);
        assert_eq!(hot_svc.max_wip().unwrap(), 8);
        assert!(
            core.active_kanban_snapshot()
                .unwrap()
                .resource_gate_denial()
                .is_some(),
            "snapshot must report active resource gate denial when CPU exceeds cap"
        );

        // Render full-screen board and wall board menu under active resource cap.
        core.open_kanban_board(false);
        let (mut d_hot_board, _) = core.run_egui_frame(1280, 720, 1.0);
        d_hot_board.clear();
        core.close_kanban_board();
        core.selected_kanban_host = Some(active_host.clone());
        let (mut d_hot_menu, _) = core.run_egui_frame(1280, 720, 1.0);
        d_hot_menu.clear();

        // Tick well past refresh cadence -> Card 3 must NOT dispatch despite WIP 2/8.
        for _ in 0..35 {
            core.update(0.1);
        }
        std::thread::sleep(Duration::from_millis(80));
        core.update(0.05);
        assert_eq!(
            hot_svc.get_card(&cid3).unwrap().status,
            CardStatus::Todo,
            "raising user WIP limit to 8 must NOT override CPU resource gate"
        );

        // Clean up background processes.
        let sid1 = hot_svc.get_card(&cid1).unwrap().herdr_session_id.clone();
        let sid2 = hot_svc.get_card(&cid2).unwrap().herdr_session_id.clone();
        if let Some(s) = sid1 {
            let _ = launcher.terminate(&s);
        }
        if let Some(s) = sid2 {
            let _ = launcher.terminate(&s);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn kanban_ui_restart_recovers_live_session_without_killing_and_detects_exit() {
        let cfg1 = test_mock_cfg(false, false, false);
        let state_dir = cfg1.kanban_state_dir.clone().unwrap();

        let make_factory = |dir: &PathBuf| {
            let mut fcfg = FactoryConfig::for_dir(dir.clone(), "ui-restart-host");
            fcfg.harnesses.insert(
                "ui-sleep".to_string(),
                mid_kanban::HarnessConfig {
                    name: "ui-sleep".to_string(),
                    executable: "sh".to_string(),
                    args_template: vec!["-c".into(), "sleep 30".into()],
                    prompt_delivery: mid_kanban::PromptDelivery::StdinFile,
                    resume_flag: None,
                    cooldown_secs: 0,
                    env: std::collections::BTreeMap::new(),
                },
            );
            let svc = Arc::new(
                BoardService::with_probe(fcfg, Arc::new(mid_kanban::StaticResourceProbe::healthy()))
                    .unwrap(),
            );
            let launcher = Arc::new(mid_kanban::DirectProcessLauncher::new());
            let disp = Arc::new(FactoryDispatcher::new(Arc::clone(&svc), launcher.clone()));
            (svc, launcher, disp)
        };

        // 1. UI instance #1 dispatches a card (launching a real OS child process).
        let mut core1 = MidMngmntCore::new(cfg1);
        let (svc1, launcher1, disp1) = make_factory(&state_dir);
        let host1 = core1.active_kanban_host().unwrap();
        core1.set_kanban_board_for_host(&host1, Arc::clone(&svc1), disp1);

        let mut req = NewCardRequest::new("Survive UI Restart", "Keep running across restart", "/tmp");
        req.use_worktree = Some(false);
        req.harness = Some("ui-sleep".to_string());
        core1.handle_hud_actions(vec![HudAction::KanbanCreateCard(req)]);
        let cid = svc1.list_cards(None).unwrap()[0].id.clone();
        core1.handle_hud_actions(vec![HudAction::KanbanDispatchCard(cid.clone())]);
        let sid = svc1.get_card(&cid).unwrap().herdr_session_id.unwrap();

        // Simulate UI #1 closing and staying closed past the 90s lease window!
        let expired_ts = now_epoch_secs() - 300;
        svc1.heartbeat_at(&cid, "midmngmnt-ui", expired_ts).unwrap();
        assert!(
            svc1.get_card(&cid).unwrap().lease_expires_at.unwrap() < now_epoch_secs(),
            "lease must be expired before UI #2 starts"
        );
        drop(core1);

        // 2. UI instance #2 boots fresh against the same SQLite state with an empty launcher.
        let mut cfg2 = test_mock_cfg(false, false, false);
        cfg2.kanban_state_dir = Some(state_dir.clone());
        let mut core2 = MidMngmntCore::new(cfg2);
        let (svc2, launcher2, disp2) = make_factory(&state_dir);
        let host2 = core2.active_kanban_host().unwrap();
        core2.set_kanban_board_for_host(&host2, Arc::clone(&svc2), disp2);

        // Trigger the periodic sweep/reconcile tick on UI #2 (>= 10s).
        core2.kanban_sweep_timer = 10.0;
        let mut recovered = false;
        for _ in 0..40 {
            core2.update(0.05);
            let c = svc2.get_card(&cid).unwrap();
            if c.status == CardStatus::InProgress
                && c.lease_expires_at.is_some_and(|exp| exp > now_epoch_secs())
            {
                recovered = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(
            recovered,
            "restarted UI must recover expired lease for still-live session instead of killing & requeuing it"
        );
        let after_recover = svc2.get_card(&cid).unwrap();
        assert_eq!(after_recover.status, CardStatus::InProgress);
        assert_eq!(after_recover.retry_count, 0);
        assert_eq!(
            launcher2.session_state_for_card(&sid, &cid).unwrap(),
            mid_kanban::SessionState::Running
        );

        // 3. Kill the process -> UI #2's stateless background reconcile detects exit and requeues card.
        let _ = launcher1.terminate(&sid);
        core2.kanban_refresh_timer = 2.5;
        let mut requeued = false;
        for _ in 0..40 {
            core2.update(0.05);
            if svc2.get_card(&cid).unwrap().status == CardStatus::Todo {
                requeued = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(
            requeued,
            "restarted UI must detect when a recovered session exits and requeue the card"
        );
        assert_eq!(svc2.get_card(&cid).unwrap().retry_count, 1);
    }

    #[test]
    fn kanban_drag_and_drop_reorders_todo_priority_and_supports_escape_cancel() {
        let mut core = MidMngmntCore::new(test_mock_cfg(false, false, false));
        core.open_kanban_board(false);

        for title in ["Low First", "Mid Second", "Urgent Third"] {
            let mut req = NewCardRequest::new(title, "priority test", "/tmp");
            req.use_worktree = Some(false);
            req.harness = Some("mock".to_string());
            core.handle_hud_actions(vec![HudAction::KanbanCreateCard(req)]);
        }

        let svc = core.active_kanban_service().unwrap();
        let initial_ids: Vec<String> = svc
            .list_cards(Some(CardStatus::Todo))
            .unwrap()
            .into_iter()
            .map(|c| c.id)
            .collect();
        assert_eq!(initial_ids.len(), 3);

        let run_frame = |core: &mut MidMngmntCore| {
            let (mut delta, _) = core.run_egui_frame(1280, 720, 1.0);
            delta.clear();
        };

        // Warm up layout for 2 frames so egui has settled card rects.
        for _ in 0..2 {
            run_frame(&mut core);
        }

        let r0 = *core
            .kanban_ui
            .last_card_rects
            .get(&initial_ids[0])
            .expect("card 0 rect");
        let r1 = *core
            .kanban_ui
            .last_card_rects
            .get(&initial_ids[1])
            .expect("card 1 rect");
        let r2 = *core
            .kanban_ui
            .last_card_rects
            .get(&initial_ids[2])
            .expect("card 2 rect");
        assert!(r0.center().y < r1.center().y && r1.center().y < r2.center().y);

        // 0. Simple click (< drag threshold) selects card 1 without activating drag or reordering.
        let click_pos = r1.center();
        core.pending_egui_events
            .push(Event::PointerMoved(click_pos));
        run_frame(&mut core);
        core.pending_egui_events.push(Event::PointerButton {
            pos: click_pos,
            button: PointerButton::Primary,
            pressed: true,
            modifiers: Modifiers::NONE,
        });
        run_frame(&mut core);
        assert!(
            core.kanban_ui.active_drag.is_none(),
            "pressing without moving past threshold must not start drag"
        );
        core.pending_egui_events.push(Event::PointerButton {
            pos: Pos2::new(click_pos.x + 1.0, click_pos.y + 1.0),
            button: PointerButton::Primary,
            pressed: false,
            modifiers: Modifiers::NONE,
        });
        run_frame(&mut core);
        assert_eq!(
            core.kanban_ui.selected_card_id.as_deref(),
            Some(initial_ids[1].as_str())
        );

        // 1. Drag "Urgent Third" from index 2 up above card 0 ("Low First"), then release.
        let start_pos = r2.center();
        let top_drop = Pos2::new(r0.center().x, r0.top() + 4.0);
        core.pending_egui_events
            .push(Event::PointerMoved(start_pos));
        run_frame(&mut core);

        core.pending_egui_events.push(Event::PointerButton {
            pos: start_pos,
            button: PointerButton::Primary,
            pressed: true,
            modifiers: Modifiers::NONE,
        });
        run_frame(&mut core);

        // Move past drag threshold up to the top of the TODO column.
        core.pending_egui_events
            .push(Event::PointerMoved(top_drop));
        run_frame(&mut core);

        let active = core
            .kanban_ui
            .active_drag
            .as_ref()
            .expect("dragging third TODO card past threshold must activate drag state");
        assert_eq!(active.card_id, initial_ids[2]);
        assert_eq!(active.origin_index, 2);
        assert_eq!(active.target_index, 0);

        // Release primary mouse button -> commits reorder to index 0!
        core.pending_egui_events.push(Event::PointerButton {
            pos: top_drop,
            button: PointerButton::Primary,
            pressed: false,
            modifiers: Modifiers::NONE,
        });
        run_frame(&mut core);
        assert!(core.kanban_ui.active_drag.is_none());

        let reordered_ids: Vec<String> = svc
            .list_cards(Some(CardStatus::Todo))
            .unwrap()
            .into_iter()
            .map(|c| c.id)
            .collect();
        assert_eq!(
            reordered_ids,
            vec![
                initial_ids[2].clone(),
                initial_ids[0].clone(),
                initial_ids[1].clone(),
            ]
        );

        // 1b. Drag top card ("Urgent Third") down below bottom card ("Mid Second") -> index 2.
        run_frame(&mut core);
        let new_r0 = *core
            .kanban_ui
            .last_card_rects
            .get(&initial_ids[2])
            .expect("new top rect");
        let new_r2 = *core
            .kanban_ui
            .last_card_rects
            .get(&initial_ids[1])
            .expect("new bottom rect");
        let bot_drop = Pos2::new(new_r2.center().x, new_r2.bottom() + 4.0);
        core.pending_egui_events
            .push(Event::PointerMoved(new_r0.center()));
        run_frame(&mut core);
        core.pending_egui_events.push(Event::PointerButton {
            pos: new_r0.center(),
            button: PointerButton::Primary,
            pressed: true,
            modifiers: Modifiers::NONE,
        });
        run_frame(&mut core);
        core.pending_egui_events
            .push(Event::PointerMoved(bot_drop));
        run_frame(&mut core);
        let active_down = core
            .kanban_ui
            .active_drag
            .as_ref()
            .expect("dragging top card down must activate drag state");
        assert_eq!(active_down.card_id, initial_ids[2]);
        assert_eq!(active_down.origin_index, 0);
        assert_eq!(active_down.target_index, 2);
        core.pending_egui_events.push(Event::PointerButton {
            pos: bot_drop,
            button: PointerButton::Primary,
            pressed: false,
            modifiers: Modifiers::NONE,
        });
        run_frame(&mut core);
        let after_down_ids: Vec<String> = svc
            .list_cards(Some(CardStatus::Todo))
            .unwrap()
            .into_iter()
            .map(|c| c.id)
            .collect();
        assert_eq!(after_down_ids, initial_ids);

        // Move "Urgent Third" back to index 0 via HudAction (as inspector [TOP] button does).
        core.handle_hud_actions(vec![HudAction::KanbanReorderCard {
            card_id: initial_ids[2].clone(),
            target_index: 0,
        }]);
        run_frame(&mut core);
        let reordered_ids: Vec<String> = svc
            .list_cards(Some(CardStatus::Todo))
            .unwrap()
            .into_iter()
            .map(|c| c.id)
            .collect();
        assert_eq!(
            reordered_ids,
            vec![
                initial_ids[2].clone(),
                initial_ids[0].clone(),
                initial_ids[1].clone(),
            ]
        );

        // 2. Starting a drag and pressing Escape cancels the drag without closing the board or reordering.
        let cur_r2 = *core
            .kanban_ui
            .last_card_rects
            .get(&initial_ids[1])
            .expect("bottom card rect");
        let cur_r0 = *core
            .kanban_ui
            .last_card_rects
            .get(&initial_ids[2])
            .expect("top card rect");
        let cancel_drop = Pos2::new(cur_r0.center().x, cur_r0.top() + 4.0);
        core.pending_egui_events
            .push(Event::PointerMoved(cur_r2.center()));
        run_frame(&mut core);
        core.pending_egui_events.push(Event::PointerButton {
            pos: cur_r2.center(),
            button: PointerButton::Primary,
            pressed: true,
            modifiers: Modifiers::NONE,
        });
        run_frame(&mut core);
        core.pending_egui_events
            .push(Event::PointerMoved(cancel_drop));
        run_frame(&mut core);
        assert!(core.kanban_ui.active_drag.is_some());

        core.handle_shortcut_key(KeyCode::Escape);
        assert!(core.kanban_ui.active_drag.is_none());
        assert!(
            core.kanban_open,
            "Escape during drag must cancel drag, not close Kanban board"
        );

        // Release mouse after cancel -> must not reorder.
        core.pending_egui_events.push(Event::PointerButton {
            pos: cancel_drop,
            button: PointerButton::Primary,
            pressed: false,
            modifiers: Modifiers::NONE,
        });
        run_frame(&mut core);
        let after_cancel_ids: Vec<String> = svc
            .list_cards(Some(CardStatus::Todo))
            .unwrap()
            .into_iter()
            .map(|c| c.id)
            .collect();
        assert_eq!(after_cancel_ids, reordered_ids);

        // 3. Verify claim_next picks the newly prioritized top card ("Urgent Third").
        let claimed = svc
            .claim_next("worker-prio", &ActorKind::agent("worker-prio"))
            .unwrap();
        assert_eq!(claimed.id, initial_ids[2]);
    }

    #[test]
    fn kanban_columns_scroll_up_down_with_wheel_trackpad_scrollbar_and_keyboard() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "mid-app-kanban-scroll-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut cfg = test_mock_cfg(false, false, false);
        cfg.kanban_state_dir = Some(tmp_dir.clone());
        cfg.start_kanban = true;
        let mut core = MidMngmntCore::new(cfg);
        core.allow_kanban_auto_dispatch = false;

        let mut fcfg = FactoryConfig::for_dir(tmp_dir, "scroll-test-host");
        fcfg.verification.require_clean_worktree = false;
        let svc = Arc::new(
            BoardService::with_probe(fcfg, Arc::new(mid_kanban::StaticResourceProbe::healthy()))
                .unwrap(),
        );
        let disp = Arc::new(FactoryDispatcher::new(
            Arc::clone(&svc),
            Arc::new(mid_kanban::DirectProcessLauncher::new()),
        ));
        let active_host = core.active_kanban_host().unwrap();
        core.set_kanban_board_for_host(&active_host, Arc::clone(&svc), disp);
        let mut todo_ids = Vec::new();
        for idx in 1..=16 {
            let c = svc
                .create_card(
                    NewCardRequest {
                        title: format!("Backlog ticket #{idx:02}"),
                        spec: format!("Detailed work item #{idx}"),
                        repo_path: ".".into(),
                        base_branch: "main".into(),
                        harness: Some("agy".into()),
                        use_worktree: Some(true),
                        resource_profile: Default::default(),
                        max_retries: Some(2),
                        guardrails: Default::default(),
                        verification_commands: None,
                        is_epic: false,
                        parent_epic_id: None,
                        depends_on: Vec::new(),
                        scope_hints: Vec::new(),
                        branch_off_dep: false,
                        mark_planned: false,
                    },
                    &ActorKind::human("tester"),
                )
                .unwrap();
            todo_ids.push(c.id);
        }

        // Also populate DONE with 14 cards to verify independent per-column scrolling.
        let mut done_ids = Vec::new();
        for idx in 1..=14 {
            let c = svc
                .create_card(
                    NewCardRequest {
                        title: format!("Completed item #{idx:02}"),
                        spec: String::new(),
                        repo_path: ".".into(),
                        base_branch: "main".into(),
                        harness: Some("claude".into()),
                        use_worktree: Some(false),
                        resource_profile: Default::default(),
                        max_retries: Some(1),
                        guardrails: Default::default(),
                        verification_commands: None,
                        is_epic: false,
                        parent_epic_id: None,
                        depends_on: Vec::new(),
                        scope_hints: Vec::new(),
                        branch_off_dep: false,
                        mark_planned: false,
                    },
                    &ActorKind::human("tester"),
                )
                .unwrap();
            svc.claim_card(&c.id, "w-scroll", &ActorKind::agent("w-scroll"))
                .unwrap();
            svc.submit_review(&c.id, &ActorKind::agent("w-scroll"), "done", None)
                .unwrap();
            svc.approve(&c.id, &ActorKind::human("tester"), None)
                .unwrap();
            done_ids.push(c.id);
        }
        core.refresh_kanban_now();
        core.kanban_ui.selected_card_id = Some(todo_ids[0].clone());

        let step = |core: &mut MidMngmntCore| {
            core.time_secs += 1.0 / 60.0;
            let (mut delta, _) = core.run_egui_frame(1280, 720, 1.0);
            delta.clear();
        };

        // Warm up layout across 3 frames so Area & ScrollArea bounds settle.
        for _ in 0..3 {
            step(&mut core);
        }

        let todo_col = *core
            .kanban_ui
            .last_column_rects
            .get(&CardStatus::Todo)
            .expect("TODO column rect");
        let done_col = *core
            .kanban_ui
            .last_column_rects
            .get(&CardStatus::Done)
            .expect("DONE column rect");
        let todo_vp = *core
            .kanban_ui
            .last_column_viewport_rects
            .get(&CardStatus::Todo)
            .expect("TODO viewport rect");
        let first_rect_initial = *core
            .kanban_ui
            .last_card_rects
            .get(&todo_ids[0])
            .expect("first card rect");
        let last_rect_initial = *core
            .kanban_ui
            .last_card_rects
            .get(todo_ids.last().unwrap())
            .expect("last card rect");

        assert!(
            first_rect_initial.top() >= todo_vp.top() - 2.0
                && first_rect_initial.bottom() <= todo_vp.bottom() + 2.0,
            "first TODO card should start visible inside viewport"
        );
        assert!(
            last_rect_initial.top() > todo_vp.bottom(),
            "16th TODO card should start below the viewport fold (top={}, vp_bottom={})",
            last_rect_initial.top(),
            todo_vp.bottom()
        );
        assert_eq!(
            *core
                .kanban_ui
                .last_column_scroll_offsets
                .get(&CardStatus::Todo)
                .unwrap(),
            0.0
        );

        // 1. Mouse wheel scroll DOWN over TODO column reveals lower cards and leaves DONE untouched.
        let todo_hover = todo_col.center();
        core.last_cursor_pos = todo_hover;
        core.pending_egui_events
            .push(Event::PointerMoved(todo_hover));
        step(&mut core);

        for _ in 0..8 {
            core.handle_mouse_wheel(MouseScrollDelta::LineDelta(0.0, -3.0), 1.0);
            step(&mut core);
        }
        // Let wheel smoothing finish over a few frames.
        for _ in 0..12 {
            step(&mut core);
        }

        let todo_offset_down = *core
            .kanban_ui
            .last_column_scroll_offsets
            .get(&CardStatus::Todo)
            .unwrap();
        let done_offset_still_zero = *core
            .kanban_ui
            .last_column_scroll_offsets
            .get(&CardStatus::Done)
            .unwrap();
        let last_rect_after_down = *core
            .kanban_ui
            .last_card_rects
            .get(todo_ids.last().unwrap())
            .expect("last card rect after scroll down");
        assert!(
            todo_offset_down > 300.0,
            "mouse wheel down should scroll TODO column significantly, got offset={todo_offset_down}"
        );
        assert!(
            last_rect_after_down.bottom() <= todo_vp.bottom() + 4.0,
            "scrolling down should bring the last TODO card into view (card_bot={}, vp_bot={})",
            last_rect_after_down.bottom(),
            todo_vp.bottom()
        );
        assert_eq!(
            done_offset_still_zero, 0.0,
            "scrolling TODO must not scroll sibling DONE column"
        );

        // 2. Mouse wheel scroll UP over TODO returns back to the top card.
        for _ in 0..10 {
            core.handle_mouse_wheel(MouseScrollDelta::LineDelta(0.0, 3.0), 1.0);
            step(&mut core);
        }
        for _ in 0..12 {
            step(&mut core);
        }
        let todo_offset_back_up = *core
            .kanban_ui
            .last_column_scroll_offsets
            .get(&CardStatus::Todo)
            .unwrap();
        assert!(
            todo_offset_back_up < 5.0,
            "mouse wheel up should return TODO column to the top, got offset={todo_offset_back_up}"
        );

        // 3. Trackpad PixelDelta scroll (at HiDPI scale 2.0) over DONE column scrolls DONE independently.
        let done_hover = done_col.center();
        core.last_cursor_pos = done_hover;
        core.pending_egui_events
            .push(Event::PointerMoved(done_hover));
        step(&mut core);
        for _ in 0..6 {
            core.handle_mouse_wheel(
                MouseScrollDelta::PixelDelta(winit::dpi::PhysicalPosition::new(0.0, -160.0)),
                2.0,
            );
            step(&mut core);
        }
        for _ in 0..10 {
            step(&mut core);
        }
        let done_offset_after_trackpad = *core
            .kanban_ui
            .last_column_scroll_offsets
            .get(&CardStatus::Done)
            .unwrap();
        assert!(
            done_offset_after_trackpad > 200.0,
            "trackpad PixelDelta should scroll DONE column, got offset={done_offset_after_trackpad}"
        );

        // 3b. Clicking near the bottom of TODO's dedicated vertical scrollbar track jumps to the bottom.
        let todo_vp_now = *core
            .kanban_ui
            .last_column_viewport_rects
            .get(&CardStatus::Todo)
            .expect("current TODO viewport rect");
        let scrollbar_track_bot = Pos2::new(todo_vp_now.right() + 7.5, todo_vp_now.bottom() - 12.0);
        core.last_cursor_pos = scrollbar_track_bot;
        core.pending_egui_events
            .push(Event::PointerMoved(scrollbar_track_bot));
        step(&mut core);
        core.pending_egui_events.push(Event::PointerButton {
            pos: scrollbar_track_bot,
            button: PointerButton::Primary,
            pressed: true,
            modifiers: Modifiers::NONE,
        });
        step(&mut core);
        core.pending_egui_events.push(Event::PointerButton {
            pos: scrollbar_track_bot,
            button: PointerButton::Primary,
            pressed: false,
            modifiers: Modifiers::NONE,
        });
        step(&mut core);
        let todo_offset_scrollbar = *core
            .kanban_ui
            .last_column_scroll_offsets
            .get(&CardStatus::Todo)
            .unwrap();
        assert!(
            todo_offset_scrollbar > 300.0,
            "clicking near bottom of TODO scrollbar track should scroll to bottom, got offset={todo_offset_scrollbar}"
        );

        // Reset TODO back to top before keyboard checks.
        send_key(
            &mut core,
            KeyCode::Home,
            WinitKey::Named(NamedKey::Home),
            None,
        );
        for _ in 0..25 {
            step(&mut core);
        }

        // 4. Keyboard End / Home / PageDown / PageUp / ArrowDown scroll TODO cleanly.
        core.last_cursor_pos = todo_hover;
        core.pending_egui_events
            .push(Event::PointerMoved(todo_hover));
        step(&mut core);

        send_key(&mut core, KeyCode::End, WinitKey::Named(NamedKey::End), None);
        for _ in 0..25 {
            step(&mut core);
        }
        let todo_offset_end = *core
            .kanban_ui
            .last_column_scroll_offsets
            .get(&CardStatus::Todo)
            .unwrap();
        assert!(
            todo_offset_end > 300.0,
            "End key should scroll hovered TODO column to the bottom, got offset={todo_offset_end}"
        );

        send_key(
            &mut core,
            KeyCode::Home,
            WinitKey::Named(NamedKey::Home),
            None,
        );
        for _ in 0..25 {
            step(&mut core);
        }
        let todo_offset_home = *core
            .kanban_ui
            .last_column_scroll_offsets
            .get(&CardStatus::Todo)
            .unwrap();
        assert!(
            todo_offset_home < 5.0,
            "Home key should scroll hovered TODO column back to top, got offset={todo_offset_home}"
        );

        send_key(
            &mut core,
            KeyCode::PageDown,
            WinitKey::Named(NamedKey::PageDown),
            None,
        );
        for _ in 0..25 {
            step(&mut core);
        }
        let todo_offset_pgdn = *core
            .kanban_ui
            .last_column_scroll_offsets
            .get(&CardStatus::Todo)
            .unwrap();
        assert!(
            todo_offset_pgdn > 150.0,
            "PageDown should scroll TODO column down, got offset={todo_offset_pgdn}"
        );

        send_key(
            &mut core,
            KeyCode::PageUp,
            WinitKey::Named(NamedKey::PageUp),
            None,
        );
        for _ in 0..25 {
            step(&mut core);
        }
        let todo_offset_pgup = *core
            .kanban_ui
            .last_column_scroll_offsets
            .get(&CardStatus::Todo)
            .unwrap();
        assert!(
            todo_offset_pgup < 5.0,
            "PageUp should scroll TODO column back up, got offset={todo_offset_pgup}"
        );

        // ArrowDown navigates down through all 16 cards and auto-scrolls the column to keep selection visible.
        core.kanban_ui.selected_card_id = Some(todo_ids[0].clone());
        for _ in 0..15 {
            send_key(
                &mut core,
                KeyCode::ArrowDown,
                WinitKey::Named(NamedKey::ArrowDown),
                None,
            );
            for _ in 0..4 {
                step(&mut core);
            }
        }
        for _ in 0..20 {
            step(&mut core);
        }
        assert_eq!(
            core.kanban_ui.selected_card_id.as_deref(),
            Some(todo_ids[15].as_str())
        );
        let todo_offset_arrow = *core
            .kanban_ui
            .last_column_scroll_offsets
            .get(&CardStatus::Todo)
            .unwrap();
        assert!(
            todo_offset_arrow > 300.0,
            "ArrowDown to last card should auto-scroll column to reveal it, got offset={todo_offset_arrow}"
        );

        // 5. While Create-Card modal is open, keyboard Home/End must NOT scroll the board behind it.
        core.kanban_ui.create_modal_open = true;
        step(&mut core);
        send_key(
            &mut core,
            KeyCode::Home,
            WinitKey::Named(NamedKey::Home),
            None,
        );
        for _ in 0..10 {
            step(&mut core);
        }
        let todo_offset_modal = *core
            .kanban_ui
            .last_column_scroll_offsets
            .get(&CardStatus::Todo)
            .unwrap();
        assert!(
            (todo_offset_modal - todo_offset_arrow).abs() < 2.0,
            "Home while create modal is open must not scroll background column"
        );
    }

    #[test]
    fn kanban_review_surface_diff_preview_gate_config_and_escape_flow() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "mid-app-review-surface-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let repo = tmp_dir.join("repo");
        let state_dir = tmp_dir.join("state");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |dir: &std::path::Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };
        git(&repo, &["init", "-b", "main"]);
        git(&repo, &["config", "user.name", "UI Test"]);
        git(&repo, &["config", "user.email", "ui@example.com"]);
        std::fs::write(repo.join("lib.rs"), "pub fn v() -> i32 { 1 }\n").unwrap();
        git(&repo, &["add", "lib.rs"]);
        git(&repo, &["commit", "-m", "initial"]);

        let mut cfg = test_mock_cfg(false, false, false);
        cfg.kanban_state_dir = Some(state_dir.clone());
        let mut core = MidMngmntCore::new(cfg);
        core.allow_kanban_auto_dispatch = false;

        let svc = core.active_kanban_service().unwrap();
        let card = svc
            .create_card(
                NewCardRequest::new("Review Surface Card", "Update v()", repo.to_string_lossy()),
                &ActorKind::human("davor"),
            )
            .unwrap();
        svc.claim_card(&card.id, "w-ui", &ActorKind::agent("w-ui"))
            .unwrap();
        let wt = svc
            .prepare_workdir(&card.id, &ActorKind::agent("w-ui"))
            .unwrap();
        std::fs::write(wt.join("lib.rs"), "pub fn v() -> i32 { 42 }\n").unwrap();
        git(&wt, &["add", "lib.rs"]);
        git(&wt, &["commit", "-m", "Return 42 from v()"]);
        svc.submit_review(&card.id, &ActorKind::agent("w-ui"), "Updated v() to 42", None)
            .unwrap();

        // Save verification gate config via HudAction and verify persistence.
        let gate_cfg = VerificationConfig {
            require_clean_worktree: true,
            commands: vec![mid_kanban::VerificationCommand::new("check", "true")],
            pre_review: mid_kanban::PreReviewConfig {
                enabled: true,
                harness: Some("mock".to_string()),
                role: "qa-breaker".to_string(),
                instructions: "Audit edge cases".to_string(),
                max_rounds: 2,
            },
        };
        core.handle_hud_actions(vec![HudAction::KanbanSaveVerificationConfig(
            gate_cfg.clone(),
        )]);
        assert_eq!(svc.verification_config().unwrap(), gate_cfg);

        // Open full Review Surface and inspect populated diff/commit preview!
        core.handle_hud_actions(vec![HudAction::KanbanOpenReviewSurface(card.id.clone())]);
        assert!(core.kanban_open);
        assert!(core.kanban_ui.review_surface_open);
        let preview = core
            .kanban_review_preview
            .as_ref()
            .expect("review preview populated");
        assert_eq!(preview.commits.len(), 1);
        assert_eq!(preview.commits[0].subject, "Return 42 from v()");
        assert_eq!(preview.files.len(), 1);
        assert_eq!(preview.files[0].path, "lib.rs");
        assert_eq!(preview.merge_readiness, mid_kanban::MergeReadiness::FastForward);

        // Render egui frames of the Review Surface + Gate Config modal without panicking.
        let (mut d1, _) = core.run_egui_frame(1440, 810, 1.0);
        d1.clear();
        let (mut d2, primitives) = core.run_egui_frame(1440, 810, 1.0);
        d2.clear();
        assert!(!primitives.is_empty());

        // Escape precedence: Gate Config Modal -> Review Surface -> Kanban Board.
        core.kanban_ui.gate_config_modal_open = true;
        let (mut d3, modal_prims) = core.run_egui_frame(1440, 810, 1.0);
        d3.clear();
        assert!(!modal_prims.is_empty());
        core.handle_shortcut_key(KeyCode::Escape);
        assert!(!core.kanban_ui.gate_config_modal_open);
        assert!(core.kanban_ui.review_surface_open);
        assert!(core.kanban_open);

        core.handle_shortcut_key(KeyCode::Escape);
        assert!(!core.kanban_ui.review_surface_open);
        assert!(core.kanban_open);

        core.handle_shortcut_key(KeyCode::Escape);
        assert!(!core.kanban_open);

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    struct MemoryClipboard {
        clipboard: std::sync::Mutex<String>,
        primary: std::sync::Mutex<String>,
    }

    impl MemoryClipboard {
        fn new(clipboard: &str, primary: &str) -> Arc<Self> {
            Arc::new(Self {
                clipboard: std::sync::Mutex::new(clipboard.to_string()),
                primary: std::sync::Mutex::new(primary.to_string()),
            })
        }

        fn clipboard_text(&self) -> String {
            self.clipboard.lock().unwrap().clone()
        }

        fn primary_text(&self) -> String {
            self.primary.lock().unwrap().clone()
        }

        fn set_clipboard_text(&self, text: &str) {
            *self.clipboard.lock().unwrap() = text.to_string();
        }

        fn set_primary_text(&self, text: &str) {
            *self.primary.lock().unwrap() = text.to_string();
        }
    }

    impl ClipboardBackend for MemoryClipboard {
        fn read_text(&self, primary: bool) -> Option<String> {
            if primary {
                let p = self.primary.lock().unwrap().clone();
                if !p.is_empty() {
                    return Some(p);
                }
            }
            let c = self.clipboard.lock().unwrap().clone();
            (!c.is_empty()).then_some(c)
        }

        fn write_text(&self, text: &str, primary: bool) -> bool {
            if text.is_empty() {
                return false;
            }
            if primary {
                *self.primary.lock().unwrap() = text.to_string();
            } else {
                *self.clipboard.lock().unwrap() = text.to_string();
            }
            true
        }
    }

    fn step_ui(core: &mut MidMngmntCore) {
        let (mut delta, _prims) = core.run_egui_frame(1280, 720, 1.0);
        delta.clear();
    }

    fn click_at(core: &mut MidMngmntCore, pos: Pos2) {
        core.last_cursor_pos = pos;
        core.pending_egui_events.push(Event::PointerMoved(pos));
        core.pending_egui_events.push(Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed: true,
            modifiers: core.modifiers,
        });
        step_ui(core);
        core.pending_egui_events.push(Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed: false,
            modifiers: core.modifiers,
        });
        step_ui(core);
    }

    fn send_key(
        core: &mut MidMngmntCore,
        code: KeyCode,
        logical: WinitKey,
        text: Option<&str>,
    ) {
        core.handle_keyboard_input(PhysicalKey::Code(code), &logical, true, false, text);
        step_ui(core);
        core.handle_keyboard_input(PhysicalKey::Code(code), &logical, false, false, None);
        step_ui(core);
    }

    #[test]
    fn egui_copy_cut_paste_works_in_create_card_modal_and_all_text_boxes() {
        let mut core = MidMngmntCore::new(test_mock_cfg(false, false, false));
        let mem = MemoryClipboard::new("Add clipboard support", "primary-snippet");
        core.set_clipboard_backend(mem.clone());

        // 1. Open Kanban Create New Factory Card modal and render once to populate layout rects.
        core.open_kanban_board(true);
        assert!(core.kanban_open);
        assert!(core.kanban_ui.create_modal_open);
        step_ui(&mut core);

        // Find the TITLE TextEdit rect via egui's TextEdit hint/area or Tab into first editable field:
        // Clicking the TITLE field area inside the centered 470px modal (or pressing Tab to focus it).
        // Let's click directly into the modal's TITLE TextEdit using the rendered widget positions,
        // or focus via egui's Tab order / click probe across the modal center.
        let mut title_pos = None;
        for y in (180..360).step_by(8) {
            let p = Pos2::new(640.0, y as f32);
            click_at(&mut core, p);
            if core.egui_ctx.egui_wants_keyboard_input() {
                title_pos = Some(p);
                break;
            }
        }
        let title_pos = title_pos.expect("should focus TITLE TextEdit in Create New Factory Card modal");

        // Paste into TITLE with Ctrl+V (even if winit passes text="v" alongside Ctrl!).
        core.set_modifiers(false, true, false, false);
        send_key(
            &mut core,
            KeyCode::KeyV,
            WinitKey::Character("v".into()),
            Some("v"),
        );
        core.set_modifiers(false, false, false, false);
        assert_eq!(core.kanban_ui.create_form.title, "Add clipboard support");

        // Select All (Ctrl+A) and Copy (Ctrl+C) -> writes to system clipboard via OutputCommand::CopyText.
        mem.set_clipboard_text("stale");
        core.set_modifiers(false, true, false, false);
        send_key(
            &mut core,
            KeyCode::KeyA,
            WinitKey::Character("a".into()),
            Some("a"),
        );
        send_key(
            &mut core,
            KeyCode::KeyC,
            WinitKey::Character("c".into()),
            Some("c"),
        );
        core.set_modifiers(false, false, false, false);
        assert_eq!(mem.clipboard_text(), "Add clipboard support");

        // Cut with Ctrl+X -> clears TITLE and updates clipboard.
        mem.set_clipboard_text("stale2");
        core.set_modifiers(false, true, false, false);
        send_key(
            &mut core,
            KeyCode::KeyX,
            WinitKey::Character("x".into()),
            Some("x"),
        );
        core.set_modifiers(false, false, false, false);
        assert_eq!(core.kanban_ui.create_form.title, "");
        assert_eq!(mem.clipboard_text(), "Add clipboard support");

        // Paste with Shift+Insert (universal X11/Wayland/Hyprland/Omarchy paste!).
        core.set_modifiers(false, false, true, false);
        send_key(
            &mut core,
            KeyCode::Insert,
            WinitKey::Named(NamedKey::Insert),
            None,
        );
        core.set_modifiers(false, false, false, false);
        assert_eq!(core.kanban_ui.create_form.title, "Add clipboard support");

        // Select All + Copy with Ctrl+Insert (universal X11/Wayland/Hyprland/Omarchy copy!).
        mem.set_clipboard_text("stale3");
        core.set_modifiers(false, true, false, false);
        send_key(&mut core, KeyCode::KeyA, WinitKey::Character("a".into()), None);
        send_key(
            &mut core,
            KeyCode::Insert,
            WinitKey::Named(NamedKey::Insert),
            None,
        );
        core.set_modifiers(false, false, false, false);
        assert_eq!(mem.clipboard_text(), "Add clipboard support");

        // Select All + Cut with Shift+Delete -> removes text without deleting extra characters.
        mem.set_clipboard_text("stale4");
        core.set_modifiers(false, true, false, false);
        send_key(&mut core, KeyCode::KeyA, WinitKey::Character("a".into()), None);
        core.set_modifiers(false, false, true, false);
        send_key(
            &mut core,
            KeyCode::Delete,
            WinitKey::Named(NamedKey::Delete),
            None,
        );
        core.set_modifiers(false, false, false, false);
        assert_eq!(core.kanban_ui.create_form.title, "");
        assert_eq!(mem.clipboard_text(), "Add clipboard support");

        // Paste with Ctrl+Shift+V (terminal muscle-memory shortcut) and logical-key Dvorak mapping.
        mem.set_clipboard_text("Card\r\nTitle");
        core.set_modifiers(false, true, true, false);
        send_key(
            &mut core,
            KeyCode::Period, // physical key differs from logical 'v' (e.g. Dvorak)
            WinitKey::Character("v".into()),
            None,
        );
        core.set_modifiers(false, false, false, false);
        assert_eq!(core.kanban_ui.create_form.title, "Card Title");

        // Middle-click paste inserts PRIMARY selection directly into hovered TextEdit.
        // (Prior Ctrl+A already updated PRIMARY via `OutputCommand::TextSelectionSettled`!)
        assert_eq!(mem.primary_text(), "Add clipboard support");
        mem.set_primary_text("primary-snippet");
        core.kanban_ui.create_form.title.clear();
        step_ui(&mut core);
        core.last_cursor_pos = title_pos;
        core.pending_egui_events.push(Event::PointerMoved(title_pos));
        core.handle_middle_click_paste();
        step_ui(&mut core);
        assert_eq!(core.kanban_ui.create_form.title, "primary-snippet");

        // Dedicated hardware/XKB NamedKey::Paste also pastes cleanly.
        core.kanban_ui.create_form.title.clear();
        mem.set_clipboard_text("From XF86Paste");
        step_ui(&mut core);
        click_at(&mut core, title_pos);
        send_key(
            &mut core,
            KeyCode::Paste,
            WinitKey::Named(NamedKey::Paste),
            None,
        );
        assert_eq!(core.kanban_ui.create_form.title, "From XF86Paste");

        // Tab to the multiline SPECIFICATION box and paste multiline CRLF text -> normalized to '\n'.
        send_key(&mut core, KeyCode::Tab, WinitKey::Named(NamedKey::Tab), None);
        mem.set_clipboard_text("Line 1\r\nLine 2\nLine 3");
        core.set_modifiers(false, true, false, false);
        send_key(&mut core, KeyCode::KeyV, WinitKey::Character("v".into()), None);
        core.set_modifiers(false, false, false, false);
        assert_eq!(
            core.kanban_ui.create_form.spec,
            "Line 1\nLine 2\nLine 3",
            "multiline SPEC box should preserve newlines with CRLF normalized"
        );
        // Selecting text inside SPEC settles PRIMARY selection when selection finishes.
        core.set_modifiers(false, true, false, false);
        send_key(&mut core, KeyCode::KeyA, WinitKey::Character("a".into()), None);
        core.set_modifiers(false, false, false, false);
        step_ui(&mut core);
        assert_eq!(mem.primary_text(), "Line 1\nLine 2\nLine 3");
    }

    #[test]
    fn terminal_search_box_and_pty_clipboard_do_not_conflict_and_ctrl_shortcuts_are_isolated() {
        let mut core = MidMngmntCore::new(test_mock_cfg(false, false, true));
        let mem = MemoryClipboard::new("alpha-worker", "prim");
        core.set_clipboard_backend(mem.clone());
        step_ui(&mut core);

        assert!(core.inspect_open);
        assert!(core.is_terminal_focused());

        // 1. Terminal focused: Shift+Insert pastes into PTY (mock_input_line), NOT search box.
        core.set_modifiers(false, false, true, false);
        send_key(
            &mut core,
            KeyCode::Insert,
            WinitKey::Named(NamedKey::Insert),
            None,
        );
        core.set_modifiers(false, false, false, false);
        assert_eq!(
            core.terminal_view.as_ref().unwrap().mock_input_line,
            "alpha-worker"
        );
        assert!(core.term_ui.search_query.is_empty());

        // 2. Focus terminal sidebar search via Ctrl+Shift+P, then paste with Ctrl+V AND Shift+Insert!
        core.set_modifiers(false, true, true, false);
        send_key(&mut core, KeyCode::KeyP, WinitKey::Character("P".into()), None);
        core.set_modifiers(false, false, false, false);
        step_ui(&mut core);
        assert!(
            core.egui_ctx.egui_wants_keyboard_input(),
            "Ctrl+Shift+P should focus the sidebar search TextEdit"
        );

        let pty_before = core.terminal_view.as_ref().unwrap().mock_input_line.clone();
        core.set_modifiers(false, true, false, false);
        send_key(&mut core, KeyCode::KeyV, WinitKey::Character("v".into()), None);
        core.set_modifiers(false, false, false, false);
        assert_eq!(core.term_ui.search_query, "alpha-worker");
        assert_eq!(
            core.terminal_view.as_ref().unwrap().mock_input_line,
            pty_before,
            "pasting into sidebar search box must never leak into PTY"
        );

        // Shift+Insert while search box is focused also pastes into search box, not PTY.
        mem.set_clipboard_text("-2");
        core.set_modifiers(false, false, true, false);
        send_key(
            &mut core,
            KeyCode::Insert,
            WinitKey::Named(NamedKey::Insert),
            None,
        );
        core.set_modifiers(false, false, false, false);
        assert_eq!(core.term_ui.search_query, "alpha-worker-2");
        assert_eq!(
            core.terminal_view.as_ref().unwrap().mock_input_line,
            pty_before
        );

        // 3. In 3D office view, Ctrl+C / Ctrl+V must NOT trigger single-letter camera/voice shortcuts.
        core.close_inspect();
        step_ui(&mut core);
        let cam_before = core.camera.mode;
        core.set_modifiers(false, true, false, false);
        send_key(&mut core, KeyCode::KeyC, WinitKey::Character("c".into()), None);
        send_key(&mut core, KeyCode::KeyV, WinitKey::Character("v".into()), None);
        core.set_modifiers(false, false, false, false);
        assert_eq!(core.camera.mode, cam_before);
        assert!(!core.voice.is_listening());

        // 4. Losing window focus clears held modifiers cleanly.
        core.set_modifiers(true, true, true, true);
        core.set_window_focused(false);
        assert_eq!(core.modifiers, Modifiers::NONE);
        assert!(!core.super_key);
        assert!(!core.window_focused);
    }

    #[test]
    fn kanban_todo_and_in_progress_card_delete_button_modal_shortcuts_and_cleanup() {
        let tmp_root = std::env::temp_dir().join(format!(
            "mid-app-kanban-delete-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let tmp_state = tmp_root.join("state");
        let tmp_repo = tmp_root.join("repo");
        std::fs::create_dir_all(&tmp_repo).unwrap();
        let git = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .arg("-C")
                .arg(&tmp_repo)
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {:?} failed", args);
        };
        git(&["init", "-b", "main"]);
        git(&["config", "user.name", "Test User"]);
        git(&["config", "user.email", "test@example.com"]);
        std::fs::write(tmp_repo.join("README.md"), "# test\n").unwrap();
        git(&["add", "README.md"]);
        git(&["commit", "-m", "initial"]);

        let mut cfg = test_mock_cfg(false, false, false);
        cfg.kanban_state_dir = Some(tmp_state.clone());
        let mut core = MidMngmntCore::new(cfg);
        core.allow_kanban_auto_dispatch = false;

        // Wire a deterministic direct-launcher dispatcher with a sleeper harness so the test
        // verifies live process termination + worktree/branch cleanup in mid-app.
        let mut fcfg = FactoryConfig::for_dir(tmp_state.clone(), "ui-delete-host");
        fcfg.max_wip = 4;
        fcfg.harnesses.insert(
            "sleeper".to_string(),
            mid_kanban::HarnessConfig {
                name: "sleeper".to_string(),
                executable: "sh".to_string(),
                args_template: vec!["-c".into(), "exec sleep 30".into()],
                prompt_delivery: mid_kanban::PromptDelivery::StdinFile,
                resume_flag: None,
                cooldown_secs: 0,
                env: std::collections::BTreeMap::new(),
            },
        );
        let svc = Arc::new(
            BoardService::with_probe(
                fcfg,
                Arc::new(mid_kanban::StaticResourceProbe::healthy()),
            )
            .unwrap(),
        );
        let launcher = Arc::new(mid_kanban::DirectProcessLauncher::new());
        let disp = Arc::new(FactoryDispatcher::new(Arc::clone(&svc), launcher.clone()));
        let active_host = core.active_kanban_host().unwrap();
        core.set_kanban_board_for_host(&active_host, Arc::clone(&svc), Arc::clone(&disp));

        let human = ActorKind::human("davor");
        let agent = ActorKind::agent("worker-ui-del");

        let mut req1 = NewCardRequest::new("Delete Me First", "spec 1", tmp_repo.to_string_lossy());
        req1.use_worktree = Some(false);
        let c1 = svc.create_card(req1, &human).unwrap();

        let mut req2 = NewCardRequest::new("Keep Me Second", "spec 2", tmp_repo.to_string_lossy());
        req2.use_worktree = Some(false);
        let c2 = svc.create_card(req2, &human).unwrap();

        let mut req3 = NewCardRequest::new("Active In Progress", "spec 3", tmp_repo.to_string_lossy());
        req3.use_worktree = Some(true);
        req3.harness = Some("sleeper".to_string());
        let c3 = svc.create_card(req3, &human).unwrap();
        let d3 = disp.dispatch_card(&c3.id, "worker-ui-del").unwrap();
        let c3_sid = d3.session.herdr_session_id.clone().unwrap();
        let c3_wt = d3.workdir.clone();
        let c3_branch = d3.card.branch_name.clone().unwrap();

        let mut req4 = NewCardRequest::new("Protected In Review", "spec 4", tmp_repo.to_string_lossy());
        req4.use_worktree = Some(false);
        let c4 = svc.create_card(req4, &human).unwrap();
        svc.claim_card(&c4.id, "worker-ui-rev", &agent).unwrap();
        svc.submit_review(&c4.id, &agent, "ready for review", None)
            .unwrap();

        core.open_kanban_board(false);
        step_ui(&mut core);
        step_ui(&mut core);

        // Quick-delete [×] buttons appear for TODO AND IN_PROGRESS cards, never for IN_REVIEW cards.
        assert!(core.kanban_ui.last_delete_btn_rects.contains_key(&c1.id));
        assert!(core.kanban_ui.last_delete_btn_rects.contains_key(&c2.id));
        assert!(core.kanban_ui.last_delete_btn_rects.contains_key(&c3.id));
        assert!(!core.kanban_ui.last_delete_btn_rects.contains_key(&c4.id));

        // 1. Clicking the [×] button on an IN_PROGRESS card opens the delete confirmation modal
        //    without starting a drag or immediately deleting the card.
        let del_pos_c3 = core.kanban_ui.last_delete_btn_rects[&c3.id].center();
        click_at(&mut core, del_pos_c3);
        assert_eq!(
            core.kanban_ui.confirm_delete_card_id.as_deref(),
            Some(c3.id.as_str())
        );
        assert!(core.kanban_ui.active_drag.is_none());
        assert!(svc.get_card(&c3.id).is_ok());

        // 2. Pressing Escape closes the delete confirmation modal without closing the board.
        core.handle_shortcut_key(KeyCode::Escape);
        assert!(core.kanban_ui.confirm_delete_card_id.is_none());
        assert!(core.kanban_open);
        assert!(svc.get_card(&c3.id).is_ok());

        // 3. Pressing Delete key opens the confirmation modal for TODO and IN_PROGRESS cards,
        //    whereas pressing Delete with an IN_REVIEW card selected does nothing.
        core.kanban_ui.selected_card_id = Some(c1.id.clone());
        step_ui(&mut core);
        core.handle_shortcut_key(KeyCode::Delete);
        assert_eq!(
            core.kanban_ui.confirm_delete_card_id.as_deref(),
            Some(c1.id.as_str())
        );

        core.kanban_ui.confirm_delete_card_id = None;
        core.kanban_ui.selected_card_id = Some(c3.id.clone());
        step_ui(&mut core);
        core.handle_shortcut_key(KeyCode::Delete);
        assert_eq!(
            core.kanban_ui.confirm_delete_card_id.as_deref(),
            Some(c3.id.as_str())
        );

        core.kanban_ui.confirm_delete_card_id = None;
        core.kanban_ui.selected_card_id = Some(c4.id.clone());
        step_ui(&mut core);
        core.handle_shortcut_key(KeyCode::Delete);
        assert!(core.kanban_ui.confirm_delete_card_id.is_none());

        // 4. Confirming deletion of the TODO card removes it, densifies sort_order, and clears selection.
        core.kanban_ui.selected_card_id = Some(c1.id.clone());
        core.refresh_selected_kanban_events();
        assert!(!core.kanban_selected_events.is_empty());

        core.handle_hud_actions(vec![HudAction::KanbanDeleteCard(c1.id.clone())]);
        assert!(matches!(
            svc.get_card(&c1.id),
            Err(mid_kanban::KanbanError::NotFound(_))
        ));
        assert!(core.kanban_ui.confirm_delete_card_id.is_none());
        assert_ne!(
            core.kanban_ui.selected_card_id.as_deref(),
            Some(c1.id.as_str())
        );
        assert!(
            core.kanban_selected_events
                .iter()
                .all(|e| e.card_id != c1.id)
        );
        assert!(
            core.kanban_ui
                .last_status_banner
                .as_deref()
                .is_some_and(|s| s.contains("DELETED CARD")),
            "expected deletion banner, got {:?}",
            core.kanban_ui.last_status_banner
        );

        let todo_after = svc.list_cards(Some(CardStatus::Todo)).unwrap();
        assert_eq!(todo_after.len(), 1);
        assert_eq!(todo_after[0].id, c2.id);
        assert_eq!(todo_after[0].sort_order, 0);

        // 5. Confirming deletion of the IN_PROGRESS card stops its live agent session, cleans up
        //    its worktree & branch, clears any matching selected_agent_id, and removes it from DB.
        assert!(launcher.session_state(&c3_sid).unwrap().is_live());
        assert!(c3_wt.exists());
        core.kanban_ui.selected_card_id = Some(c3.id.clone());
        core.selected_agent_id = Some(c3_sid.clone());
        core.refresh_selected_kanban_events();

        core.handle_hud_actions(vec![HudAction::KanbanDeleteCard(c3.id.clone())]);
        assert!(matches!(
            svc.get_card(&c3.id),
            Err(mid_kanban::KanbanError::NotFound(_))
        ));
        assert!(!launcher.session_state(&c3_sid).unwrap().is_live());
        assert!(!c3_wt.exists(), "IN_PROGRESS worktree should be cleaned up");
        assert!(
            core.selected_agent_id.is_none(),
            "stale selected_agent_id for stopped session should be cleared"
        );
        assert!(
            core.kanban_ui.last_status_banner.as_deref().is_some_and(|s| {
                s.contains("DELETED CARD")
                    && s.contains("stopped session")
                    && s.contains("removed worktree")
            }),
            "expected IN_PROGRESS deletion summary banner, got {:?}",
            core.kanban_ui.last_status_banner
        );
        let branch_exists = std::process::Command::new("git")
            .arg("-C")
            .arg(&tmp_repo)
            .args([
                "show-ref",
                "--verify",
                "--quiet",
                &format!("refs/heads/{c3_branch}"),
            ])
            .status()
            .unwrap()
            .success();
        assert!(!branch_exists, "factory branch {c3_branch} should be deleted");

        // 6. Attempting HudAction::KanbanDeleteCard on an IN_REVIEW card is refused safely.
        core.handle_hud_actions(vec![HudAction::KanbanDeleteCard(c4.id.clone())]);
        assert_eq!(svc.get_card(&c4.id).unwrap().status, CardStatus::InReview);
        assert!(
            core.kanban_ui
                .last_status_banner
                .as_deref()
                .is_some_and(|s| s.contains("Delete failed")),
            "expected refusal banner, got {:?}",
            core.kanban_ui.last_status_banner
        );

        let _ = std::fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn kanban_ui_approve_on_conflict_queues_auto_merge_and_supports_cancel_and_resolve() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp_root = std::env::temp_dir().join(format!("mid-app-kanban-conflict-{nanos}"));
        let tmp_state = tmp_root.join("state");
        let tmp_repo = tmp_root.join("repo");
        std::fs::create_dir_all(&tmp_repo).unwrap();

        let git = |dir: &std::path::Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };
        git(&tmp_repo, &["init", "-b", "main"]);
        git(&tmp_repo, &["config", "user.name", "Test"]);
        git(&tmp_repo, &["config", "user.email", "test@example.com"]);
        std::fs::write(tmp_repo.join("README.md"), "# Base\n").unwrap();
        git(&tmp_repo, &["add", "README.md"]);
        git(&tmp_repo, &["commit", "-m", "init"]);

        let fcfg = FactoryConfig {
            state_dir: tmp_state.clone(),
            host_id: "ui-conflict-host".to_string(),
            max_wip: 3,
            ..FactoryConfig::default()
        };
        let svc = Arc::new(
            BoardService::with_probe(fcfg, Arc::new(mid_kanban::StaticResourceProbe::healthy()))
                .unwrap(),
        );
        let launcher = Arc::new(mid_kanban::DirectProcessLauncher::new());
        let disp = Arc::new(FactoryDispatcher::new(Arc::clone(&svc), launcher.clone()));

        let mut req1 = mid_kanban::NewCardRequest::new(
            "UI Conflict A",
            "Edit README",
            tmp_repo.to_string_lossy(),
        );
        req1.harness = Some("mock".into());
        let c1 = svc.create_card(req1, &ActorKind::human("davor")).unwrap();
        let d1 = disp.dispatch_card(&c1.id, "midmngmnt-ui").unwrap();
        std::fs::write(d1.workdir.join("README.md"), "# UI Card A\n").unwrap();
        git(&d1.workdir, &["add", "README.md"]);
        git(&d1.workdir, &["commit", "-m", "Card A README"]);
        disp.submit_review(&c1.id, &ActorKind::agent("midmngmnt-ui"), "A ready", None)
            .unwrap();

        // Advance main with a conflicting edit.
        std::fs::write(tmp_repo.join("README.md"), "# Main Changed\n").unwrap();
        git(&tmp_repo, &["add", "README.md"]);
        git(&tmp_repo, &["commit", "-m", "Main conflict"]);

        let mut cfg = test_mock_cfg(false, false, false);
        cfg.kanban_state_dir = Some(tmp_state.clone());
        let mut core = MidMngmntCore::new(cfg);
        core.allow_kanban_auto_dispatch = false;
        let active_host = core.active_kanban_host().unwrap();
        core.set_kanban_board_for_host(&active_host, Arc::clone(&svc), Arc::clone(&disp));
        core.open_kanban_board(false);

        // 1. Approving conflicting card from UI queues auto-merge and moves card to IN_PROGRESS.
        core.handle_hud_actions(vec![HudAction::KanbanApproveCard {
            card_id: c1.id.clone(),
            note: Some("Auto merge me".to_string()),
        }]);
        let after_approve = svc.get_card(&c1.id).unwrap();
        assert_eq!(after_approve.status, CardStatus::InProgress);
        assert_eq!(
            after_approve.review_stage,
            mid_kanban::ReviewStage::ResolvingConflicts
        );
        assert!(after_approve.has_pending_approval());
        assert!(
            core.kanban_ui
                .last_status_banner
                .as_deref()
                .is_some_and(|s| s.contains("CONFLICT ON") && s.contains("AUTO-MERGE QUEUED")),
            "unexpected banner: {:?}",
            core.kanban_ui.last_status_banner
        );

        // 2. Cancelling auto-merge clears pending approval without aborting conflict resolution.
        core.handle_hud_actions(vec![HudAction::KanbanCancelAutoMerge(c1.id.clone())]);
        let after_cancel = svc.get_card(&c1.id).unwrap();
        assert!(!after_cancel.has_pending_approval());
        assert_eq!(after_cancel.status, CardStatus::InProgress);
        assert!(
            core.kanban_ui
                .last_status_banner
                .as_deref()
                .is_some_and(|s| s.contains("CANCELLED AUTO-MERGE")),
            "unexpected cancel banner: {:?}",
            core.kanban_ui.last_status_banner
        );

        // 3. Second conflicting card uses 1-click KanbanResolveConflicts (no auto-merge).
        let mut req2 = mid_kanban::NewCardRequest::new(
            "UI Conflict B",
            "Edit README B",
            tmp_repo.to_string_lossy(),
        );
        req2.harness = Some("mock".into());
        let c2 = svc.create_card(req2, &ActorKind::human("davor")).unwrap();
        let d2 = disp.dispatch_card(&c2.id, "midmngmnt-ui").unwrap();
        std::fs::write(d2.workdir.join("README.md"), "# UI Card B\n").unwrap();
        git(&d2.workdir, &["add", "README.md"]);
        git(&d2.workdir, &["commit", "-m", "Card B README"]);
        disp.submit_review(&c2.id, &ActorKind::agent("midmngmnt-ui"), "B ready", None)
            .unwrap();
        std::fs::write(tmp_repo.join("README.md"), "# Main Changed Again\n").unwrap();
        git(&tmp_repo, &["add", "README.md"]);
        git(&tmp_repo, &["commit", "-m", "Main conflict 2"]);

        core.handle_hud_actions(vec![HudAction::KanbanResolveConflicts(c2.id.clone())]);
        let after_resolve = svc.get_card(&c2.id).unwrap();
        assert_eq!(after_resolve.status, CardStatus::InProgress);
        assert_eq!(
            after_resolve.review_stage,
            mid_kanban::ReviewStage::ResolvingConflicts
        );
        assert!(!after_resolve.has_pending_approval());
        assert!(
            core.kanban_ui
                .last_status_banner
                .as_deref()
                .is_some_and(|s| s.contains("RESOLVE CONFLICTS")),
            "unexpected resolve banner: {:?}",
            core.kanban_ui.last_status_banner
        );

        let _ = std::fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn tts_defaults_off_even_when_app_audio_enabled() {
        let mut cfg = test_mock_cfg(false, false, false);
        cfg.enable_audio = true;
        let mut core = MidMngmntCore::new(cfg);

        assert!(
            !core.voice.tts_enabled(),
            "TTS must start off by default even when audio output is enabled"
        );
        assert!(
            core.voice.hum_enabled(),
            "ambient hum should still follow enable_audio"
        );
        assert_eq!(core.voice.spoken_count(), 0);

        core.select_cfo_office_and_walk();
        assert!(core.speech_bubbles.contains_key("cfo"));
        assert_eq!(
            core.voice.spoken_count(),
            0,
            "chat bubbles must not be spoken aloud while TTS defaults off"
        );
        core.voice.set_hum_enabled(false);
    }

    #[test]
    fn chat_bubble_tts_speaks_coffee_and_dialogue_bubbles_and_respects_mute_toggle() {
        let mut core = MidMngmntCore::new(test_mock_cfg(false, false, false));

        // TTS starts off/muted by default.
        assert!(!core.voice.tts_enabled());
        assert_eq!(core.voice.spoken_count(), 0);

        let idle_id = core
            .sessions
            .iter()
            .find(|s| s.state == AgentState::Idle)
            .expect("mock workforce includes an idle worker")
            .id
            .clone();

        // Unmute via [X] hotkey and verify toast + state.
        core.handle_shortcut_key(KeyCode::KeyX);
        assert!(core.voice.tts_enabled());
        assert_eq!(
            core.memo_toast.as_ref().map(|(s, _)| s.as_str()),
            Some("CHAT BUBBLE TTS: ACTIVE")
        );

        // Trigger a coffee break and step until the worker emits at least one coffee chat bubble.
        assert!(core.worker_sim.force_start_coffee_break(
            &idle_id,
            &core.layout,
            &core.sessions
        ));
        let mut saw_coffee_bubble_spoken = false;
        for _ in 0..600 {
            core.update(0.05);
            if let Some(bubble) = core.speech_bubbles.get(&idle_id)
                && core.voice.spoken_count() > 0
                && core.voice.last_spoken_text().as_deref() == Some(bubble.text.as_str())
            {
                saw_coffee_bubble_spoken = true;
                break;
            }
        }
        assert!(
            saw_coffee_bubble_spoken,
            "coffee break chat bubble should be read aloud via TTS when unmuted"
        );

        // CFO greeting and hurry-up bubbles also speak aloud when unmuted.
        let before_cfo = core.voice.spoken_count();
        core.select_cfo_office_and_walk();
        let cfo_bubble = core
            .speech_bubbles
            .get("cfo")
            .expect("CFO greeting bubble should appear")
            .text
            .clone();
        assert_eq!(core.voice.spoken_count(), before_cfo + 1);
        assert_eq!(core.voice.last_spoken_text().as_deref(), Some(cfo_bubble.as_str()));

        let before_hurry = core.voice.spoken_count();
        core.hurry_up(&idle_id);
        let hurry_bubble = core
            .speech_bubbles
            .get(&idle_id)
            .expect("hurry-up bubble should appear")
            .text
            .clone();
        assert_eq!(core.voice.spoken_count(), before_hurry + 1);
        assert_eq!(
            core.voice.last_spoken_text().as_deref(),
            Some(hurry_bubble.as_str())
        );

        // Mute via HudAction::ToggleTts (same action emitted by both HUD mute buttons).
        core.handle_hud_actions(vec![HudAction::ToggleTts]);
        assert!(!core.voice.tts_enabled());
        assert_eq!(
            core.memo_toast.as_ref().map(|(s, _)| s.as_str()),
            Some("CHAT BUBBLE TTS: MUTED")
        );
        let count_when_muted = core.voice.spoken_count();

        // Bubbles still appear visually when muted, but TTS does not speak them.
        core.speech_bubbles.clear();
        core.select_cfo_office_and_walk();
        assert!(core.speech_bubbles.contains_key("cfo"));
        core.hurry_up(&idle_id);
        assert!(core.speech_bubbles.contains_key(&idle_id));
        for _ in 0..300 {
            core.update(0.05);
        }
        assert_eq!(
            core.voice.spoken_count(),
            count_when_muted,
            "muted TTS must not speak chat bubbles"
        );

        // Unmute again and verify ambient coffee bubbles stay silent while a full-screen overlay is open.
        core.handle_hud_actions(vec![HudAction::ToggleTts]);
        assert!(core.voice.tts_enabled());
        core.open_kanban_board(false);
        let count_before_overlay = core.voice.spoken_count();
        core.show_speech_bubble(&idle_id, "Overlay silent test", 3.0, !core.kanban_open, false);
        assert!(core.speech_bubbles.contains_key(&idle_id));
        assert_eq!(core.voice.spoken_count(), count_before_overlay);
    }

    #[test]
    fn random_office_chatter_fires_across_active_agents_without_repeating_and_pauses_in_overlays() {
        let mut core = MidMngmntCore::new(test_mock_cfg(false, false, false));
        core.allow_kanban_auto_dispatch = false;
        core.office_chatter = dialogue::OfficeChatterDeck::from_seed(1999);
        core.ambient_chatter_timer = 0.2;

        // Force all agents to Working so no coffee breaks occur — chatter must still happen!
        for s in &mut core.sessions {
            s.state = AgentState::Working;
        }
        core.speech_bubbles.clear();

        let mut observed_lines: Vec<String> = Vec::new();
        let mut observed_speakers: Vec<String> = Vec::new();

        // Trigger 6 consecutive ambient chatter emissions.
        for _ in 0..6 {
            core.speech_bubbles.clear();
            core.ambient_chatter_timer = 0.05;
            core.update(0.1);

            assert_eq!(
                core.speech_bubbles.len(),
                1,
                "expected exactly one agent to emit random office chatter"
            );
            let (speaker_id, bubble) = core.speech_bubbles.iter().next().unwrap();
            assert!(
                dialogue::OFFICE_CHATTER.contains(&bubble.text.as_str()),
                "chatter bubble must come from OFFICE_CHATTER, got {:?}",
                bubble.text
            );
            assert!(
                bubble.ttl >= 4.5 && bubble.ttl <= 6.5,
                "unexpected chatter bubble ttl: {}",
                bubble.ttl
            );
            if let Some(prev_speaker) = observed_speakers.last() {
                assert_ne!(
                    prev_speaker, speaker_id,
                    "consecutive chatter bubbles should rotate speakers when multiple agents exist"
                );
            }
            observed_speakers.push(speaker_id.clone());
            observed_lines.push(bubble.text.clone());
        }

        let unique_lines: HashSet<&str> = observed_lines.iter().map(String::as_str).collect();
        assert_eq!(
            unique_lines.len(),
            observed_lines.len(),
            "consecutive office chatter lines must not repeat"
        );

        // Opening Kanban pauses ambient chatter timer so bubbles aren't wasted off-screen.
        core.speech_bubbles.clear();
        core.ambient_chatter_timer = 0.05;
        core.open_kanban_board(false);
        core.update(0.2);
        assert!(
            core.speech_bubbles.is_empty(),
            "ambient office chatter should pause while full-screen Kanban overlay is open"
        );
    }

    #[test]
    fn one_exclusive_kanban_board_per_machine_end_to_end() {
        let mut core = MidMngmntCore::new(test_mock_cfg(false, false, false));
        core.allow_kanban_auto_dispatch = false;

        // 1. Default 3-machine mock office (`alkonost`, `macbookpro`, `matrix`) must provision
        //    exactly 3 exclusive Kanban boards backed by 3 separate SQLite DB files.
        let machine_hosts: Vec<String> = core
            .hosts
            .iter()
            .filter(|h| !mid_core::is_swarm_host_name(&h.name))
            .map(|h| h.name.clone())
            .collect();
        assert_eq!(machine_hosts, vec!["alkonost", "macbookpro", "matrix"]);
        assert_eq!(core.layout.kanban_boards().count(), 3);
        assert_eq!(core.kanban_boards.len(), 3);

        let mut db_paths = HashSet::new();
        for host in &machine_hosts {
            let svc = core
                .kanban_service_for_host(host)
                .expect("every machine must have an exclusive BoardService");
            assert_eq!(svc.config().host_id, *host);
            assert!(
                db_paths.insert(svc.db_path().to_path_buf()),
                "each machine must have a unique SQLite database file"
            );
            assert!(
                core.layout.kanban_board_for_host(host).is_some(),
                "each machine office must contain its own physical Wall Kanban Board"
            );
        }

        // 2. Clicking each machine's 3D Wall Kanban Board selects THAT machine's board exclusively
        //    and walks the manager to THAT board's stand_pos inside THAT machine's office.
        for host in &machine_hosts {
            let kb = *core.layout.kanban_board_for_host(host).unwrap();
            let pod = core.layout.pod_for_host(host).unwrap();
            assert!(pod.bounds.contains_point(Vec2::new(kb.stand_pos.x, kb.stand_pos.z)));

            core.select_kanban_board_for_host_and_walk(host);
            assert_eq!(core.selected_kanban_host.as_deref(), Some(host.as_str()));
            let goal = core.player.walk_target.expect("should walk to machine board");
            assert!(goal.distance(Vec2::new(kb.stand_pos.x, kb.stand_pos.z)) < 0.25);

            // Only the selected machine's 3D visual reports `selected == true`.
            let visuals = core.kanban_board_visuals();
            for other in &machine_hosts {
                assert_eq!(
                    visuals[other].selected,
                    other == host,
                    "only {host}'s wall board should be marked selected"
                );
            }
        }

        // 3. Creating cards & editing WIP/auto-dispatch on `macbookpro` NEVER leaks to `alkonost` or `matrix`.
        core.open_kanban_board_for_host("macbookpro", false);
        assert!(core.kanban_open);
        assert_eq!(core.selected_kanban_host.as_deref(), Some("macbookpro"));
        let mut mbp_req = NewCardRequest::new("MacBook-only ticket", "Exclusive to macbookpro", "/tmp");
        mbp_req.use_worktree = Some(false);
        core.handle_hud_actions(vec![
            HudAction::KanbanCreateCard(mbp_req),
            HudAction::KanbanSetMaxWip(4),
            HudAction::KanbanSetAutoDispatch(true),
        ]);

        let visuals_after_mbp = core.kanban_board_visuals();
        assert_eq!(visuals_after_mbp["macbookpro"].todo, 1);
        assert_eq!(visuals_after_mbp["alkonost"].todo, 0);
        assert_eq!(visuals_after_mbp["matrix"].todo, 0);
        assert_eq!(core.kanban_snapshots["macbookpro"].max_wip, 4);
        assert_eq!(core.kanban_snapshots["alkonost"].max_wip, 2);
        assert_eq!(core.kanban_snapshots["matrix"].max_wip, 2);
        assert!(core.kanban_snapshots["macbookpro"].auto_dispatch);
        assert!(!core.kanban_snapshots["alkonost"].auto_dispatch);
        assert!(!core.kanban_snapshots["matrix"].auto_dispatch);

        // Render full-screen Kanban overlay with machine switcher bar on `macbookpro`.
        let (mut d_mbp, _) = core.run_egui_frame(1280, 720, 1.0);
        d_mbp.clear();

        // 4. Switching to `matrix`'s exclusive board via HudAction clears stale selection & banner
        //    and displays `matrix`'s isolated cards.
        core.handle_hud_actions(vec![HudAction::OpenKanbanBoard {
            host_name: Some("matrix".to_string()),
            open_create_modal: false,
        }]);
        assert_eq!(core.selected_kanban_host.as_deref(), Some("matrix"));
        assert!(core.kanban_ui.selected_card_id.is_none());
        assert!(core.active_kanban_snapshot().unwrap().cards.is_empty());

        let mut mtx_req = NewCardRequest::new("Matrix-only ticket", "Exclusive to matrix", "/tmp");
        mtx_req.use_worktree = Some(false);
        core.handle_hud_actions(vec![HudAction::KanbanCreateCard(mtx_req)]);
        assert_eq!(core.kanban_snapshots["matrix"].cards.len(), 1);
        assert_eq!(core.kanban_snapshots["macbookpro"].cards.len(), 1);
        assert_eq!(core.kanban_snapshots["alkonost"].cards.len(), 0);
        assert_eq!(core.kanban_snapshots["matrix"].cards[0].host_id, "matrix");
        assert_eq!(
            core.kanban_snapshots["macbookpro"].cards[0].host_id,
            "macbookpro"
        );

        // Render 3D office HUD frame showing all 3 machine world labels & minimap board icons.
        core.close_kanban_board();
        let (mut d_3d, _) = core.run_egui_frame(1280, 720, 1.0);
        d_3d.clear();
    }

    #[test]
    fn kanban_planner_dag_epics_and_auto_plan_ui_end_to_end() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp_root = std::env::temp_dir().join(format!("mid-app-kanban-planner-{nanos}"));
        let repo = tmp_root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let state_dir = tmp_root.join("state");

        let mut fcfg = FactoryConfig::for_dir(&state_dir, "ui-planner-host");
        fcfg.max_wip = 3;
        fcfg.verification.require_clean_worktree = false;
        fcfg.default_harness = "mock".into();
        let svc = Arc::new(
            BoardService::with_probe(fcfg, Arc::new(mid_kanban::StaticResourceProbe::healthy()))
                .unwrap(),
        );
        let disp = Arc::new(FactoryDispatcher::new(
            Arc::clone(&svc),
            Arc::new(mid_kanban::DirectProcessLauncher::new()),
        ));

        let mut cfg = test_mock_cfg(false, false, false);
        cfg.kanban_state_dir = Some(state_dir.clone());
        let mut core = MidMngmntCore::new(cfg);
        core.allow_kanban_auto_dispatch = false;
        let active_host = core.active_kanban_host().unwrap();
        core.set_kanban_board_for_host(&active_host, Arc::clone(&svc), Arc::clone(&disp));
        core.open_kanban_board(false);

        // 1. Toggle AUTO-PLAN via HudAction & save custom planner config.
        core.handle_hud_actions(vec![HudAction::KanbanSavePlannerConfig(PlannerConfig {
            auto_plan: true,
            harness: Some("mock".into()),
            instructions: "Keep tasks small".into(),
        })]);
        assert!(core.active_kanban_snapshot().unwrap().planner.auto_plan);

        // 2. Create an Epic and two scoped child cards with a dependency edge.
        let mut epic_req = NewCardRequest::new(
            "UI Epic PRD",
            "Ship planner workspace",
            repo.to_string_lossy(),
        );
        epic_req.is_epic = true;
        epic_req.use_worktree = Some(false);
        core.handle_hud_actions(vec![HudAction::KanbanCreateCard(epic_req)]);
        let epic_id = svc.list_cards(None).unwrap()[0].id.clone();

        let mut c1_req = NewCardRequest::new("Subtask 1", "Core", repo.to_string_lossy());
        c1_req.parent_epic_id = Some(epic_id.clone());
        c1_req.scope_hints = vec!["crates/mid-kanban/src/planner.rs".into()];
        c1_req.use_worktree = Some(false);
        c1_req.mark_planned = true;
        core.handle_hud_actions(vec![HudAction::KanbanCreateCard(c1_req)]);
        let c1_id = svc
            .list_cards(None)
            .unwrap()
            .into_iter()
            .find(|c| c.title == "Subtask 1")
            .unwrap()
            .id;

        let mut c2_req = NewCardRequest::new("Subtask 2", "UI", repo.to_string_lossy());
        c2_req.parent_epic_id = Some(epic_id.clone());
        c2_req.depends_on = vec![c1_id.clone()];
        c2_req.scope_hints = vec!["crates/mid-app/src/kanban_view.rs".into()];
        c2_req.use_worktree = Some(false);
        c2_req.mark_planned = true;
        core.handle_hud_actions(vec![HudAction::KanbanCreateCard(c2_req)]);
        let c2_id = svc
            .list_cards(None)
            .unwrap()
            .into_iter()
            .find(|c| c.title == "Subtask 2")
            .unwrap()
            .id;

        // 3. Patch DAG/scope via HudAction and render the Kanban workspace with epic + child selected
        //    and planner modal open to ensure zero egui layout panics.
        core.handle_hud_actions(vec![HudAction::KanbanPatchCardPlan {
            card_id: c2_id.clone(),
            patch: CardPlanPatch {
                scope_hints: Some(vec!["crates/mid-app/src/".into()]),
                branch_off_dep: Some(true),
                mark_planned: true,
                ..Default::default()
            },
        }]);
        assert!(svc.get_card(&c2_id).unwrap().branch_off_dep);

        core.kanban_ui.selected_card_id = Some(epic_id.clone());
        let (mut d1, _) = core.run_egui_frame(1440, 900, 1.0);
        d1.clear();

        core.kanban_ui.selected_card_id = Some(c2_id.clone());
        core.kanban_ui.planner_modal_open = true;
        let (mut d2, _) = core.run_egui_frame(1440, 900, 1.0);
        d2.clear();
        core.kanban_ui.planner_modal_open = false;

        // 4. Dispatch planner via HudAction and verify active run state + cancel.
        core.handle_hud_actions(vec![HudAction::KanbanPlanBoard]);
        assert!(
            core.active_kanban_snapshot()
                .unwrap()
                .planner_run
                .started_at
                .is_some()
        );
        core.handle_hud_actions(vec![HudAction::KanbanCancelPlanner]);
        assert!(
            !core
                .active_kanban_snapshot()
                .unwrap()
                .planner_run
                .active
        );

        // 5. Complete children and close epic via HudAction::KanbanCompleteEpic.
        let worker = ActorKind::agent("w1");
        let human = ActorKind::human("davor");
        svc.claim_card(&c1_id, "w1", &worker).unwrap();
        svc.submit_review(&c1_id, &worker, "ok", None).unwrap();
        svc.approve(&c1_id, &human, None).unwrap();
        svc.claim_card(&c2_id, "w1", &worker).unwrap();
        svc.submit_review(&c2_id, &worker, "ok", None).unwrap();
        svc.approve(&c2_id, &human, None).unwrap();

        core.handle_hud_actions(vec![HudAction::KanbanCompleteEpic(epic_id.clone())]);
        assert_eq!(svc.get_card(&epic_id).unwrap().status, CardStatus::Done);
        let _ = std::fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn kanban_auto_approve_toggle_approves_and_merges_in_review_cards_in_ui() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp_root = std::env::temp_dir().join(format!("mid-app-kanban-auto-approve-{nanos}"));
        let repo = tmp_root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();

        let run_git = |dir: &std::path::Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(dir)
                .output()
                .expect("run git");
            assert!(
                out.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run_git(&repo, &["init", "-b", "main"]);
        run_git(&repo, &["config", "user.email", "test@example.com"]);
        run_git(&repo, &["config", "user.name", "Test"]);
        std::fs::write(repo.join("README.md"), "init\n").unwrap();
        run_git(&repo, &["add", "README.md"]);
        run_git(&repo, &["commit", "-m", "Initial commit"]);

        let state_dir = tmp_root.join("state");
        let mut cfg = test_mock_cfg(false, false, false);
        cfg.kanban_state_dir = Some(state_dir.clone());
        let mut core = MidMngmntCore::new(cfg);
        core.allow_kanban_auto_dispatch = false;

        let fcfg = FactoryConfig::for_dir(&state_dir, "ui-auto-approve-host");
        let svc = Arc::new(
            BoardService::with_probe(fcfg, Arc::new(mid_kanban::StaticResourceProbe::healthy()))
                .unwrap(),
        );
        let disp = Arc::new(FactoryDispatcher::new(
            Arc::clone(&svc),
            Arc::new(mid_kanban::DirectProcessLauncher::new()),
        ));
        let active_host = core.active_kanban_host().unwrap();
        core.set_kanban_board_for_host(&active_host, Arc::clone(&svc), disp);

        // Auto-approve defaults to OFF.
        assert!(!core.active_kanban_snapshot().unwrap().auto_approve);

        // Create card 1 on a real worktree branch, commit a file, and submit to IN_REVIEW.
        let human = ActorKind::human("davor");
        let worker = ActorKind::agent("midmngmnt-ui");
        let card1 = svc
            .create_card(
                NewCardRequest::new("Auto Ship 1", "Ship shipped1.txt", repo.to_string_lossy()),
                &human,
            )
            .unwrap();
        svc.claim_card(&card1.id, "midmngmnt-ui", &worker).unwrap();
        let wt1 = svc.prepare_workdir(&card1.id, &worker).unwrap();
        std::fs::write(wt1.join("shipped1.txt"), "hello from auto approve\n").unwrap();
        run_git(&wt1, &["add", "shipped1.txt"]);
        run_git(&wt1, &["commit", "-m", "Add shipped1.txt"]);
        svc.submit_review(&card1.id, &worker, "Ready to ship", None)
            .unwrap();
        core.refresh_kanban_now();
        assert_eq!(svc.get_card(&card1.id).unwrap().status, CardStatus::InReview);

        // Render full-screen Kanban workspace and 3D wall board popup while OFF.
        core.open_kanban_board(false);
        let (mut d1, _) = core.run_egui_frame(1280, 720, 1.0);
        d1.clear();
        core.close_kanban_board();
        core.selected_kanban_host = Some(active_host.clone());
        let (mut d2, _) = core.run_egui_frame(1280, 720, 1.0);
        d2.clear();

        // While OFF, card stays in IN_REVIEW and is not merged into main.
        for _ in 0..30 {
            core.update(0.1);
        }
        std::thread::sleep(Duration::from_millis(80));
        core.update(0.05);
        assert_eq!(svc.get_card(&card1.id).unwrap().status, CardStatus::InReview);
        assert!(!repo.join("shipped1.txt").exists());

        // Toggle AUTO-APPROVE ON -> card 1 is automatically approved & merged to main -> DONE!
        core.handle_hud_actions(vec![HudAction::KanbanSetAutoApprove(true)]);
        assert!(svc.auto_approve().unwrap());
        assert!(core.active_kanban_snapshot().unwrap().auto_approve);

        let mut merged_done = false;
        for _ in 0..60 {
            core.update(0.05);
            if svc.get_card(&card1.id).unwrap().status == CardStatus::Done {
                merged_done = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(
            merged_done,
            "enabling auto-approve should auto-approve and merge eligible IN_REVIEW cards to DONE"
        );
        assert!(repo.join("shipped1.txt").exists());
        assert_eq!(
            std::fs::read_to_string(repo.join("shipped1.txt")).unwrap(),
            "hello from auto approve\n"
        );

        // Render full-screen Kanban workspace and 3D wall board popup while ON.
        core.open_kanban_board(false);
        let (mut d3, _) = core.run_egui_frame(1280, 720, 1.0);
        d3.clear();
        core.close_kanban_board();
        core.selected_kanban_host = Some(active_host.clone());
        let (mut d4, _) = core.run_egui_frame(1280, 720, 1.0);
        d4.clear();

        // Toggle AUTO-APPROVE OFF -> new IN_REVIEW card stays in IN_REVIEW.
        core.handle_hud_actions(vec![HudAction::KanbanSetAutoApprove(false)]);
        assert!(!svc.auto_approve().unwrap());
        let card2 = svc
            .create_card(
                NewCardRequest::new("Manual Ship 2", "Wait for human", repo.to_string_lossy()),
                &human,
            )
            .unwrap();
        svc.claim_card(&card2.id, "midmngmnt-ui", &worker).unwrap();
        let wt2 = svc.prepare_workdir(&card2.id, &worker).unwrap();
        std::fs::write(wt2.join("manual2.txt"), "wait\n").unwrap();
        run_git(&wt2, &["add", "manual2.txt"]);
        run_git(&wt2, &["commit", "-m", "Add manual2.txt"]);
        svc.submit_review(&card2.id, &worker, "Ready for manual review", None)
            .unwrap();

        for _ in 0..30 {
            core.update(0.1);
        }
        std::thread::sleep(Duration::from_millis(80));
        core.update(0.05);
        assert_eq!(svc.get_card(&card2.id).unwrap().status, CardStatus::InReview);
        assert!(!repo.join("manual2.txt").exists());

        let _ = std::fs::remove_dir_all(&tmp_root);
    }

    struct MockFolderPicker {
        next_result: std::sync::Mutex<Option<PathBuf>>,
        seen_starts: std::sync::Mutex<Vec<Option<PathBuf>>>,
    }

    impl MockFolderPicker {
        fn new(initial: Option<PathBuf>) -> Arc<Self> {
            Arc::new(Self {
                next_result: std::sync::Mutex::new(initial),
                seen_starts: std::sync::Mutex::new(Vec::new()),
            })
        }

        fn set_next(&self, next: Option<PathBuf>) {
            *self.next_result.lock().unwrap() = next;
        }

        fn starts(&self) -> Vec<Option<PathBuf>> {
            self.seen_starts.lock().unwrap().clone()
        }
    }

    impl FolderPickerBackend for MockFolderPicker {
        fn pick_folder(&self, starting_dir: Option<&Path>) -> Option<PathBuf> {
            self.seen_starts
                .lock()
                .unwrap()
                .push(starting_dir.map(Path::to_path_buf));
            self.next_result.lock().unwrap().clone()
        }
    }

    #[test]
    fn create_card_modal_repo_dropdown_shows_five_recent_and_native_folder_picker() {
        let tmp_root = std::env::temp_dir().join(format!(
            "mid-app-repo-picker-ui-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_root);
        let state_dir = tmp_root.join("state");
        let picked_dir = tmp_root.join("picked-new-repo");
        std::fs::create_dir_all(&picked_dir).unwrap();

        let mut cfg = test_mock_cfg(false, false, false);
        cfg.kanban_state_dir = Some(state_dir.clone());
        let mut core = MidMngmntCore::new(cfg);
        let mock_picker = MockFolderPicker::new(Some(picked_dir.clone()));
        core.set_folder_picker_backend(mock_picker.clone());

        let active_host = core
            .resolve_default_kanban_host()
            .expect("default kanban host");
        let svc = core
            .kanban_service_for_host(&active_host)
            .expect("kanban service");
        let human = ActorKind::human("davor");

        // Seed 6 historical repos so the dropdown must show only the 5 most recent (newest first).
        let mut seeded_repos = Vec::new();
        for i in 1..=6 {
            let dir = tmp_root.join(format!("repo-{i}"));
            std::fs::create_dir_all(&dir).unwrap();
            let dir_str = dir.to_string_lossy().to_string();
            svc.create_card(
                NewCardRequest::new(format!("Seed {i}"), "spec", &dir_str),
                &human,
            )
            .unwrap();
            seeded_repos.push(dir_str);
        }

        // Open Create New Factory Card modal -> defaults to most recent repo (#6).
        core.open_kanban_board_for_host(&active_host, true);
        assert!(core.kanban_ui.create_modal_open);
        assert_eq!(core.kanban_ui.create_form.repo_path, seeded_repos[5]);
        assert!(!core.kanban_ui.repo_dropdown_open);
        // Settle egui centered modal layout across two frames.
        step_ui(&mut core);
        step_ui(&mut core);

        // Click the dropdown toggle button -> opens dropdown with 5 most recent folders + `...`.
        let toggle_rect = core
            .kanban_ui
            .last_repo_dropdown_toggle_rect
            .expect("dropdown toggle rect");
        click_at(&mut core, toggle_rect.center());
        assert!(core.kanban_ui.repo_dropdown_open);
        // Settle the newly opened dropdown Area's initial egui sizing pass.
        step_ui(&mut core);

        let items = core.kanban_ui.last_repo_dropdown_item_rects.clone();
        assert_eq!(items.len(), 5, "dropdown must list exactly 5 most recent folders");
        assert_eq!(
            items.iter().map(|(p, _)| p.as_str()).collect::<Vec<_>>(),
            vec![
                seeded_repos[5].as_str(),
                seeded_repos[4].as_str(),
                seeded_repos[3].as_str(),
                seeded_repos[2].as_str(),
                seeded_repos[1].as_str(),
            ]
        );
        let browse_rect = core
            .kanban_ui
            .last_repo_browse_rect
            .expect("bottom `...` browse row rect");
        assert!(
            browse_rect.top() > items.last().unwrap().1.bottom(),
            "`...` native folder selector row must sit at the bottom of the dropdown"
        );

        // Click the 3rd recent folder (repo-4) -> updates repo_path, closes dropdown, doesn't hit widgets underneath.
        let harness_before = core.kanban_ui.create_form.harness.clone();
        click_at(&mut core, items[2].1.center());
        assert_eq!(core.kanban_ui.create_form.repo_path, seeded_repos[3]);
        assert!(!core.kanban_ui.repo_dropdown_open);
        assert_eq!(core.kanban_ui.create_form.harness, harness_before);

        // Clicking directly on the repository path field also opens the dropdown.
        let text_rect = core
            .kanban_ui
            .last_repo_text_rect
            .expect("repo text rect");
        click_at(&mut core, text_rect.center());
        assert!(core.kanban_ui.repo_dropdown_open);

        // Pressing Escape while dropdown is open closes ONLY the dropdown, keeping the modal open.
        send_key(
            &mut core,
            KeyCode::Escape,
            WinitKey::Named(NamedKey::Escape),
            None,
        );
        assert!(!core.kanban_ui.repo_dropdown_open);
        assert!(core.kanban_ui.create_modal_open);

        // Reopen dropdown and click `...` at the bottom -> invokes native folder selector.
        let toggle_rect = core
            .kanban_ui
            .last_repo_dropdown_toggle_rect
            .expect("dropdown toggle rect");
        click_at(&mut core, toggle_rect.center());
        assert!(core.kanban_ui.repo_dropdown_open);
        let browse_rect = core
            .kanban_ui
            .last_repo_browse_rect
            .expect("browse rect");
        click_at(&mut core, browse_rect.center());
        assert!(!core.kanban_ui.repo_dropdown_open);

        // Wait for background folder picker thread to complete and drain into core state.
        let picked_str = picked_dir.to_string_lossy().to_string();
        for _ in 0..40 {
            core.update(0.05);
            if !core.kanban_ui.repo_picker_in_flight
                && core.kanban_ui.create_form.repo_path == picked_str
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!core.kanban_ui.repo_picker_in_flight);
        assert_eq!(core.kanban_ui.create_form.repo_path, picked_str);
        assert_eq!(mock_picker.starts().len(), 1);
        assert_eq!(
            core.active_kanban_snapshot().unwrap().recent_repo_paths[0],
            picked_str
        );
        assert_eq!(
            svc.recent_repo_paths().unwrap().len(),
            5,
            "recent list remains capped at 5 after native folder selection"
        );
        assert_eq!(svc.recent_repo_paths().unwrap()[0], picked_str);

        // Cancelling the native folder selector (`None`) keeps repo_path unchanged.
        mock_picker.set_next(None);
        core.handle_hud_actions(vec![HudAction::KanbanPickRepoFolder {
            starting_dir: picked_str.clone(),
        }]);
        for _ in 0..40 {
            core.update(0.05);
            if !core.kanban_ui.repo_picker_in_flight {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!core.kanban_ui.repo_picker_in_flight);
        assert_eq!(core.kanban_ui.create_form.repo_path, picked_str);

        let _ = std::fs::remove_dir_all(&tmp_root);
    }
}
