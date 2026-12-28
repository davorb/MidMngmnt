<div align="center">

# MidMngmnt

### Walk a fluorescent-lit 1990s cubicle farm to micromanage your AI coding agents.

> *"THE WORK IS IMPORTANT."*

A lightweight, walkable 3D isometric office front-end written in Rust for **`herdr-core`** persistent terminals and local **Antigravity** agent swarms.

[![Rust](https://img.shields.io/badge/Rust-wgpu%20%2B%20egui-orange?style=flat-square)](#architecture--workspace-layout)
[![Assets](https://img.shields.io/badge/Assets-100%25%20Procedural-6e56cf?style=flat-square)](#architecture--workspace-layout)
[![Voice](https://img.shields.io/badge/Voice-100%25%20Local-2ea043?style=flat-square)](#antigravity-swarm--local-voice-configuration-optional)
[![Demo](https://img.shields.io/badge/Try%20Now---mock%20ready-blue?style=flat-square)](#try-it-in-10-seconds)

<br />

![MidMngmnt 3D Isometric Office](docs/screenshots/office-iso.png)

*Mock office view — 10 agents across 3 `herdr-core` hosts and 1 live Antigravity swarm pod, with CRT status glow, break room, local voice HUD, and minimap.*

</div>

---

## Why stare at a tmux grid when you can patrol the floor?

Running half a dozen Claude Code, Codex, build, and swarm sessions across local and remote machines turns into tab-roulette fast. **MidMngmnt** puts every live terminal at a beige CRT desk on a sterile 1990s corporate floor so you can see who is shipping, who is idling, and who is stuck waiting for middle-management approval — at a single glance.

- **Your entire agent fleet, spatialized** — Local and remote `herdr-core` hosts automatically group into color-coded cubicle pods. Glowing CRT monitors pulse amber while working, green when idle, and red when blocked on a permission prompt.
- **Walk the aisles like it's 1999** — Patrol with `WASD` or click anywhere for A* pathfinding around partitions. Switch between isometric overview and third-person chase cam (`[C]`), flip on retro PS1 vertex & 5-bit color quantization (`[P]`), and soak in procedural 60Hz fluorescent ballast hum (`[U]`).
- **One keypress from cubicle to full-screen terminal** — Press `[E]` at any desk to jump straight into a crisp, `herdr`-inspired full-screen VT500 terminal with 24-bit truecolor, scrollback, host filters, and live PTY input — or stay on the floor and hit `[H]` to send a deadpan corporate nudge (`"Per my last message..."`) and `[F]` to unblock a permission prompt.
- **Live Antigravity swarm pods** — Automatically discovers active local Antigravity swarms on disk and seats every coordinator and worker in a violet-accented Swarm Pod with live plan, message board, and transcript feeds (strictly observe-only).
- **Zero external assets, 100% local voice** — Every 3D mesh, pixel-art texture, and ambient ballast tone is procedurally generated in 4 lean Rust crates. Push-to-talk (`[V]`) runs locally via Whisper / `voxtype` with Piper, Kokoro, or a built-in retro corporate intercom synth.

---

## Try It in 10 Seconds

No `herdr-core` daemon or configuration required — launch with `--mock` to walk a simulated 10-agent, 4-pod corporate floor immediately:

```bash
cargo run --release -- --mock
```

Already running `herdr-core` or local Antigravity swarms? Just drop `--mock`:

```bash
cargo run --release
```

---

## Screenshots

### Full-Screen VT500 Live Terminal (`[E] INSPECT`)
Drop straight from any cubicle into an interactive truecolor terminal with multi-host grouping, status counters, host filter pills, and one-click return to the 3D floor.

![Full-Screen Terminal View](docs/screenshots/terminal-inspect.png)

<table>
  <tr>
    <td width="50%" valign="top">
      <strong>Antigravity Swarm Live Feed</strong><br />
      Violet-accented swarm pods surface each worker's assigned plan task, board activity, and live transcript tool-call tail read-only.<br /><br />
      <img src="docs/screenshots/swarm-inspect.png" alt="Antigravity Swarm Live Feed" />
    </td>
    <td width="50%" valign="top">
      <strong>Third-Person Chase Camera (<code>[C]</code>)</strong><br />
      Switch out of isometric view to walk the cubicle aisles right behind your middle-manager avatar.<br /><br />
      <img src="docs/screenshots/office-chase.png" alt="Third-Person Chase Camera" />
    </td>
  </tr>
</table>

---

## Quick Start & Headless Capture

```bash
# Attach to live herdr-core + local Antigravity swarm pods (auto-falls back to mock if herdr-core is unavailable)
cargo run --release

# Run explicitly in simulated mock workforce mode (includes demo swarm pod if no real swarm is active)
cargo run --release -- --mock

# Hide Antigravity swarm pods at startup (toggle anytime in-app with [G])
cargo run --release -- --no-swarm

# Connect to a specific herdr-core session
cargo run --release -- --session my-session

# Render headless GPU screenshots (no display server required)
cargo run --release -- --mock --screenshot /tmp/midmngmnt.png
cargo run --release -- --mock --inspect --screenshot /tmp/midmngmnt-inspect.png
cargo run --release -- --mock --select-swarm --inspect --screenshot /tmp/midmngmnt-swarm-inspect.png
cargo run --release -- --mock --camera chase --screenshot /tmp/midmngmnt-chase.png
```

---

## Controls

| Input | Action |
|---|---|
| `W A S D` / Arrow Keys | Walk around the office floor |
| Left Click (Floor / Cubicle) | A* click-to-walk around cubicles or select & walk to an agent |
| Mouse Wheel | Zoom isometric camera (or scroll terminal scrollback in inspect view) |
| `Tab` | Cycle through active agents (physical hosts and swarm workers) |
| `E` | Open / close `[E] INSPECT` full-screen VT500 live terminal / swarm feed |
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
| `Esc` | Release terminal keyboard focus, unselect agent, or close active overlay |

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
| `--inspect` | Open the `[E] INSPECT` full-screen VT500 terminal view immediately on launch |
| `--screenshot <PATH>` | Render a single GPU frame offscreen to PNG and exit (no display server required) |
| `--width <PX>` / `--height <PX>` | Window / screenshot resolution (default `1440x810`) |

---

## Architecture & Workspace Layout

MidMngmnt is organized as a lean 4-crate Rust workspace built on `wgpu 30`, `winit 0.30`, `egui 0.37` (with a custom zero-bloat `wgpu` overlay renderer), `glam`, and `cpal`:

- **`crates/mid-core`** — Domain model, dynamic host-grouped open-entrance office floorplan, A* click-to-walk pathfinding, deadpan corporate dialogue bank, and backend adapters:
  - **Dynamic Host Pods & Open-Entrance Cubicles**: Automatically groups connected machines (local + remote `herdr-core` hosts and active Antigravity swarm pods) into color-accented cubicle pods with guaranteed walkable aisles and open cubicle entrances.
  - **A* Pathfinding**: Click anywhere on the floor or any cubicle to navigate smoothly around partitions, desks, and break-room doorways with glowing breadcrumb waypoints.
  - `LiveHerdrAdapter`: Speaks real **`herdr-core`** OpenRPC JSON-RPC 2.0 over `herdr-core connect` (`hello`, `terminal.list`, `terminal.read`, `terminal.send`, `terminal.interrupt`, `terminal.run`) plus a dedicated background `events.subscribe` stream for real-time state updates (`working`, `blocked`/`error`, `idle`/`done`).
  - `AntigravitySwarmMonitor` & `CompositeAdapter`: Automatically discovers active local **Antigravity** swarms (`swarm.json`, `members.json`, `plan.json`, `board.jsonl`, and live `transcript.jsonl` tails) under `~/.gemini/antigravity-cli/brain/` and `~/.gemini/antigravity/brain/` (configurable via `MID_AG_BRAIN_DIR`), placing active swarm workers into crisp violet-accented Swarm Pods alongside `herdr-core` machines. Swarm workers are observed strictly read-only while `herdr-core` terminals remain fully interactive.
  - `MockHerdrAdapter`: Deterministic simulated multi-host workforce (with optional simulated Antigravity demo swarm fallback under `--mock` when no real swarm is active on disk).
- **`crates/mid-term`** — Ghostty-compatible VT500 terminal emulator & live PTY attachment:
  - Full `vte` escape-sequence parser with 24-bit truecolor, 256-color palette, bold/dim/underline attributes, scrollback history, and alternate-screen buffer support rendered directly into the `[E] INSPECT` full-screen terminal.
  - `HerdrAttachClient`: Streams live PTY output and forwards interactive keystrokes/special keys (`ESC`, `CTRL+C`, arrows, `ENTER`, etc.) over `herdr-core connect`.
- **`crates/mid-voice`** — Strict local-only voice I/O and lightweight UI text helpers (**never replaces** the underlying coding agents):
  - **Local STT (`[V]` Push-to-Talk)**: `cpal` mono mic capture + area-averaged 16kHz resampling & WAV export, auto-detecting local Whisper/OpenAI-compatible HTTP server (`MID_WHISPER_URL`), local `whisper-cli` / `whisper` + GGML model (`MID_WHISPER_MODEL`), local `voxtype` (`voxtype --source local -q transcribe`), or built-in local voice command simulator when no engine is installed.
  - **Local TTS**: Auto-detecting local `piper` (`MID_PIPER_MODEL`), local Kokoro HTTP server (`MID_KOKORO_URL`), `espeak-ng`, or built-in procedural 90s retro corporate intercom formant synth over `cpal`.
  - **Local Text/UI Helpers**: Auto-detecting lightweight local Ollama (`MID_OLLAMA_URL`, `MID_OLLAMA_MODEL`, e.g. `qwen2.5:1.5b` / `llama3.2:1b`) or instant deterministic corporate-speak log summarizer & TTS text cleaner.
  - **Ambient Audio**: Procedural 60Hz/120Hz fluorescent ballast office hum and retro CRT chimes (toggleable with `[U]`).
- **`crates/mid-app`** (`midmngmnt` binary) — Procedural PS1/PS2 low-poly 3D engine:
  - 100% procedurally generated 3D meshes (tiled carpet & break room linoleum, cutaway walls, `"THE WORK IS IMPORTANT"` banner, filing cabinets, kitchenette with fridge/microwave/coffee maker/clock, desks, keyboards, chunky beige CRTs with live state-driven glowing phosphor screens, articulated low-poly agents with violet lanyard/tie accents for Antigravity swarm workers, and walkable middle-manager avatar).
  - Procedurally generated 512×512 nearest-neighbor pixel-art texture atlas.
  - Custom WGSL fluorescent-lit office shader with CRT scanlines, ballast micro-flicker, and toggleable PS1 vertex/color quantization (`[P]`).
  - Orthographic isometric camera with scroll zoom + A* click-to-walk/select, plus toggleable third-person chase camera (`[C]`), auto-scaling isometric minimap, and headless GPU screenshot mode (`--screenshot <path>`).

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
