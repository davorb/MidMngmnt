mod app;
mod camera;
mod cfo_metrics;
mod cfo_view;
mod hud;
mod kanban_view;
mod renderer;
mod terminal_view;

use anyhow::Result;
use app::{AppConfig, run_headless_screenshot, run_windowed};
use camera::CameraMode;
use cfo_view::CfoTab;
use clap::{Parser, Subcommand};
use std::path::PathBuf;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Subcommand)]
enum AppCommand {
    /// Host-local SQLite Kanban Software Factory CLI (`midmngmnt factory board ...`).
    Factory(mid_kanban::cli::FactoryArgs),
}

#[derive(Debug, Parser)]
#[command(
    name = "midmngmnt",
    version = "1.0.0",
    about = "MidMngmnt — Walkable 3D isometric 90s corporate office front-end for herdr-core"
)]
struct Cli {
    /// Run with simulated mock workforce instead of attaching to live herdr-core.
    #[arg(long)]
    mock: bool,

    /// Explicit path to `herdr-core` / `hc` binary.
    #[arg(long)]
    herdr_bin: Option<PathBuf>,

    /// Explicit `HC_SESSION` name to connect to.
    #[arg(long)]
    session: Option<String>,

    /// Initial camera mode (`iso` or `chase`).
    #[arg(long, default_value = "iso")]
    camera: String,

    /// Enable retro PS1 vertex & color quantization (off by default; toggle in-app with `[P]`).
    #[arg(long)]
    ps1: bool,

    /// Disable ambient fluorescent hum and audio output.
    #[arg(long)]
    mute: bool,

    /// Open the `[E] INSPECT` terminal overlay immediately on launch.
    #[arg(long)]
    inspect: bool,

    /// Open the full-screen inspected Wall Kanban Board overlay immediately on launch.
    #[arg(long)]
    kanban: bool,

    /// Focus and highlight the 3D Wall Kanban Board on launch (useful with `--screenshot`).
    #[arg(long)]
    select_kanban: bool,

    /// Open the full-screen CFO Executive Analytics Briefing overlay immediately on launch.
    #[arg(long)]
    cfo: bool,

    /// Focus and walk to the 3D CFO Office on launch (useful with `--screenshot`).
    #[arg(long)]
    select_cfo: bool,

    /// Initial CFO analytics tab (`overview`, `delivery`, or `fleet`).
    #[arg(long, default_value = "overview")]
    cfo_tab: String,

    /// Override persistent state directory for the host-local Kanban SQLite DB.
    #[arg(long)]
    kanban_state_dir: Option<PathBuf>,

    /// Disable local Antigravity swarm subagent pod discovery (toggle in-app with `[G]`).
    #[arg(long)]
    no_swarm: bool,

    /// Focus the first active Antigravity swarm worker on launch (useful with `--inspect` / `--screenshot`).
    #[arg(long)]
    select_swarm: bool,

    /// Render a single frame offscreen to a PNG file and exit (no display server required).
    #[arg(long)]
    screenshot: Option<PathBuf>,

    /// Simulation seconds to fast-forward before capturing a `--screenshot` (default: 0.4s).
    #[arg(long)]
    sim_secs: Option<f32>,

    /// Window / render width in pixels.
    #[arg(long, default_value_t = 1440)]
    width: u32,

    /// Window / render height in pixels.
    #[arg(long, default_value_t = 810)]
    height: u32,

    /// Maximum steady foreground frame rate cap (default 30 FPS; bursts to 60 FPS on input, 30 FPS unfocused, 0 FPS GPU occluded).
    #[arg(long, default_value_t = 30)]
    fps: u32,

    #[command(subcommand)]
    command: Option<AppCommand>,
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info,wgpu=warn,naga=warn")),
        )
        .init();

    let cli = Cli::parse();

    if let Some(AppCommand::Factory(factory_args)) = cli.command {
        let out = mid_kanban::cli::execute(factory_args)?;
        if !out.is_empty() {
            println!("{out}");
        }
        return Ok(());
    }

    let initial_camera = if cli.camera.eq_ignore_ascii_case("chase") {
        CameraMode::ChaseThirdPerson
    } else {
        CameraMode::Isometric
    };

    let initial_cfo_tab = match cli.cfo_tab.trim().to_ascii_lowercase().as_str() {
        "delivery" | "quality" | "2" => CfoTab::DeliveryQuality,
        "fleet" | "capacity" | "3" => CfoTab::FleetCapacity,
        _ => CfoTab::Overview,
    };

    let cfg = AppConfig {
        force_mock: cli.mock,
        herdr_bin: cli.herdr_bin,
        herdr_session: cli.session,
        initial_camera,
        ps1_mode: cli.ps1,
        enable_audio: !cli.mute && cli.screenshot.is_none(),
        start_inspect: cli.inspect,
        start_kanban: cli.kanban,
        select_kanban: cli.select_kanban,
        start_cfo: cli.cfo,
        select_cfo: cli.select_cfo,
        initial_cfo_tab,
        kanban_state_dir: cli.kanban_state_dir,
        enable_swarm: !cli.no_swarm,
        select_swarm: cli.select_swarm,
        width: cli.width,
        height: cli.height,
        max_fps: cli.fps.clamp(10, 120),
        sim_secs: cli.sim_secs,
    };

    if let Some(path) = cli.screenshot {
        run_headless_screenshot(cfg, path)
    } else {
        run_windowed(cfg)
    }
}
