# MidMngmnt v1.0.0

> *"THE WORK IS IMPORTANT."*

**MidMngmnt** is a lightweight, walkable 3D isometric office management front-end written in Rust for **`herdr-core`** persistent terminals and local **Antigravity** swarm subagents. Instead of staring at a terminal multiplexer, walk a sterile 1990s fluorescent-lit corporate floor as a middle manager inspecting live agents at their CRT cubicles, assigning tasks, observing Antigravity swarm pods, and telling idle terminals to hurry up.

---

## Architecture & Workspace Layout

MidMngmnt is organized as a lean 4-crate Rust workspace built on `wgpu 30`, `winit 0.30`, `egui 0.37` (with a custom zero-bloat `wgpu` overlay renderer), `glam`, and `cpal`:

- **`crates/mid-core`** — Domain model, dynamic host-grouped open-entrance office floorplan, A* click-to-walk pathfinding, deadpan corporate dialogue bank, and backend adapters:
  - **Dynamic Host Pods & Open-Entrance Cubicles**: Automatically groups connected machines (local + remote `herdr-core` hosts and active Antigravity swarm pods) into color-accented cubicle pods with guaranteed walkable aisles and open cubicle entrances.
  - **A* Pathfinding**: Click anywhere on the floor or any cubicle to navigate smoothly around partitions, desks, and break-room doorways with glowing breadcrumb waypoints.
  - `LiveHerdrAdapter`: Speaks real **`herdr-core`** OpenRPC JSON-RPC 2.0 over `herdr-core connect` (`hello`, `terminal.list`, `terminal.read`, `terminal.send`, `terminal.interrupt`, `terminal.run`) plus a dedicated background `events.subscribe` stream for real-time state updates (`working`, `blocked`/`error`, `idle`/`done`).
  - `AntigravitySwarmMonitor` & `CompositeAdapter`: Automatically discovers active local **Antigravity** swarms (`swarm.json`, `members.json`, `plan.json`, `board.jsonl`, and live `transcript.jsonl` tails) under `~/.gemini/antigravity-cli/brain/` and `~/.gemini/antigravity/brain/` (configurable via `MID_AG_BRAIN_DIR`), placing active swarm workers into crisp violet-accented Swarm Pods alongside `herdr-core` machines. Swarm workers are observed strictly read-only (`VT500 // SWARM FEED`) while `herdr-core` terminals remain fully interactive.
  - `MockHerdrAdapter`: Deterministic simulated multi-host workforce (with optional simulated Antigravity demo swarm fallback under `--mock` when no real swarm is active on disk).
- **`crates/mid-term`** — Ghostty-compatible VT500 terminal emulator & live PTY attachment:
  - Full `vte` escape-sequence parser with 24-bit truecolor, 256-color palette, bold/dim/underline attributes, scrollback history, and alternate-screen buffer support rendered directly into the `[E] INSPECT` retro CRT cell grid.
  - `HerdrAttachClient`: Streams live PTY output and forwards interactive keystrokes/special keys (`ESC`, `CTRL+C`, arrows, `ENTER`, etc.) over `herdr-core connect`.
- **`crates/mid-voice`** — Strict local-only voice I/O and lightweight UI text helpers (**never replaces** the underlying coding agents):
  - **Local STT (`[V]` Push-to-Talk)**: `cpal` mono mic capture + area-averaged 16kHz resampling & WAV export, auto-detecting local Whisper/OpenAI-compatible HTTP server (`MID_WHISPER_URL`), local `whisper-cli` / `whisper` + GGML model (`MID_WHISPER_MODEL`), local `voxtype` (`voxtype --source local -q transcribe`), or built-in local voice command simulator when no engine is installed.
  - **Local TTS**: Auto-detecting local `piper` (`MID_PIPER_MODEL`), local Kokoro HTTP server (`MID_KOKORO_URL`), `espeak-ng`, or built-in procedural 90s retro corporate intercom formant synth over `cpal` (including `READ ALOUD` executive summaries for both `herdr-core` terminals and Antigravity swarm workers).
  - **Local Text/UI Helpers**: Auto-detecting lightweight local Ollama (`MID_OLLAMA_URL`, `MID_OLLAMA_MODEL`, e.g. `qwen2.5:1.5b` / `llama3.2:1b`) or instant deterministic corporate-speak log summarizer & TTS text cleaner.
  - **Ambient Audio**: Procedural 60Hz/120Hz fluorescent ballast office hum and retro CRT chimes (toggleable with `[U]`).
- **`crates/mid-app`** (`midmngmnt` binary) — Procedural PS1/PS2 low-poly 3D engine:
  - 100% procedurally generated 3D meshes (tiled carpet & break room linoleum, cutaway walls, `"THE WORK IS IMPORTANT"` banner, filing cabinets, kitchenette with fridge/microwave/coffee maker/clock, desks, keyboards, chunky beige CRTs with live state-driven glowing phosphor screens, articulated low-poly agents with violet lanyard/tie accents for Antigravity swarm workers, and walkable middle-manager avatar).
  - Procedurally generated 512×512 nearest-neighbor pixel-art texture atlas.
  - Custom WGSL fluorescent-lit office shader with CRT scanlines, ballast micro-flicker, and toggleable PS1 vertex/color quantization (`[P]`).
  - Orthographic isometric camera with scroll zoom + A* click-to-walk/select, plus toggleable third-person chase camera (`[C]`), auto-scaling isometric minimap, and headless GPU screenshot mode (`--screenshot <path>`).

---

## Quick Start

```bash
# Run attached to live herdr-core + local Antigravity swarm pods (auto-falls back to mock if herdr-core is unavailable)
cargo run --release

# Run explicitly in simulated mock workforce mode (includes demo swarm pod if no real swarm is active)
cargo run --release -- --mock

# Hide Antigravity swarm pods at startup (toggle anytime in-app with [G])
cargo run --release -- --no-swarm

# Connect to a specific herdr-core session
cargo run --release -- --session my-session

# Render headless GPU screenshots (iso, chase, inspect, or directly inspecting an Antigravity swarm worker)
cargo run -- --mock --screenshot /tmp/midmngmnt.png
cargo run -- --mock --inspect --screenshot /tmp/midmngmnt-inspect.png
cargo run -- --mock --select-swarm --inspect --screenshot /tmp/midmngmnt-swarm-inspect.png
cargo run -- --mock --camera chase --screenshot /tmp/midmngmnt-chase.png
```

---

## CLI Flags

| Flag | Description |
|---|---|
| `--mock` | Run with simulated multi-host mock workforce (and simulated Antigravity swarm fallback if no real swarm is active) |
| `--herdr-bin <PATH>` | Explicit path to the `herdr-core` / `hc` binary |
| `--session <NAME>` | Explicit `HC_SESSION` name to connect to |
| `--no-swarm` | Disable Antigravity swarm pod discovery on launch (toggle in-app with `[G]`) |
| `--select-swarm` | Focus the first active Antigravity swarm worker on launch (handy with `--inspect` / `--screenshot`) |
| `--camera <iso\|chase>` | Initial camera mode (`iso` default) |
| `--ps1` | Enable retro PS1 vertex & color quantization on launch (`[P]` toggles live) |
| `--mute` | Disable ambient fluorescent ballast hum and audio output |
| `--inspect` | Open the `[E] INSPECT` personnel file & VT500 terminal overlay immediately on launch |
| `--screenshot <PATH>` | Render a single GPU frame offscreen to PNG and exit (no display server required) |
| `--width <PX>` / `--height <PX>` | Window / screenshot resolution (default `1440x810`) |

---

## Controls

| Input | Action |
|---|---|
| `W A S D` / Arrow Keys | Walk around the office floor |
| Left Click (Floor / Cubicle) | A* click-to-walk around cubicles or select & walk to an agent |
| Mouse Wheel | Zoom isometric camera (or scroll CRT scrollback while hovering terminal) |
| `Tab` | Cycle through active agents (physical hosts and swarm workers) |
| `E` | Open / close `[E] INSPECT` personnel file & VT500 live terminal / swarm feed overlay |
| `R` | Refresh the open terminal or Antigravity swarm feed (`[E] INSPECT`) |
| `H` | `[H] HURRY UP` — send a dry corporate-speak nudge straight to a `herdr-core` agent |
| `F` | Force-send approval (`y`) when a `herdr-core` agent is `[BLOCKED]` on a permission dialog |
| `T` | Open terminal directive prompt to assign a new task |
| `V` | Push-to-talk local voice input (`[V]` start / `[V]` stop & transcribe -> send to agent) |
| `K` | Send stop/interrupt (`terminal.interrupt`) to selected `herdr-core` agent |
| `N` | Onboard a new persistent worker (`herdr-core terminal.run`) |
| `G` | Toggle **Antigravity Swarm** pods visible / hidden (`[G] SWARM`) |
| `C` | Toggle camera mode (`ISO` orthographic ↔ `CHASE` third-person) |
| `P` | Toggle PS1 vertex & 5-bit color quantization vs smooth PS2 mode |
| `U` | Mute / unmute fluorescent ballast ambient hum |
| `M` | Switch between live `herdr-core` and simulated mock workforce (preserves `[G]` swarm setting) |
| `Esc` | Release CRT keyboard focus or close active overlay |

---

## Antigravity Swarm & Local Voice Configuration (Optional)

```bash
# Override or prepend Antigravity brain directories (colon-separated on Unix)
export MID_AG_BRAIN_DIR="$HOME/.gemini/antigravity-cli/brain:$HOME/.gemini/antigravity/brain"
# Optionally include swarms older than 6 hours:
export MID_AG_INCLUDE_STALE=1

# Local Whisper.cpp STT
export MID_WHISPER_MODEL="$HOME/.local/share/whisper/ggml-base.en.bin"
# or local whisper.cpp HTTP server:
export MID_WHISPER_URL="http://127.0.0.1:8080/inference"

# Local Piper or Kokoro TTS
export MID_PIPER_MODEL="$HOME/.local/share/piper/en_US-ryan-medium.onnx"
# or local Kokoro HTTP server:
export MID_KOKORO_URL="http://127.0.0.1:8880/v1/audio/speech"

# Local Ollama lightweight UI log summarizer (UI summaries only, never replaces agents)
export MID_OLLAMA_URL="http://127.0.0.1:11434"
export MID_OLLAMA_MODEL="qwen2.5:1.5b"
```
