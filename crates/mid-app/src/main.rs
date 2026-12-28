mod app;
mod camera;
mod hud;
mod renderer;
mod terminal_view;

use anyhow::Result;
use app::{AppConfig, run_headless_screenshot, run_windowed};
use camera::CameraMode;
use clap::Parser;
use std::path::PathBuf;
use tracing_subscriber::EnvFilter;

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

    /// Maximum steady foreground frame rate cap (default 30 FPS; bursts to 60 FPS on input, 5 FPS unfocused, 0 FPS GPU occluded).
    #[arg(long, default_value_t = 30)]
    fps: u32,
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info,wgpu=warn,naga=warn")),
        )
        .init();

    let cli = Cli::parse();
    let initial_camera = if cli.camera.eq_ignore_ascii_case("chase") {
        CameraMode::ChaseThirdPerson
    } else {
        CameraMode::Isometric
    };

    let cfg = AppConfig {
        force_mock: cli.mock,
        herdr_bin: cli.herdr_bin,
        herdr_session: cli.session,
        initial_camera,
        ps1_mode: cli.ps1,
        enable_audio: !cli.mute && cli.screenshot.is_none(),
        start_inspect: cli.inspect,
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
