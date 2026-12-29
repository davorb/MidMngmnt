<div align="center">

# MidMngmnt

### Walk a fluorescent-lit 1990s cubicle farm to micromanage your AI coding agents.

> *"THE WORK IS IMPORTANT."*

A lightweight, walkable 3D isometric office front-end written in Rust for **`herdr-core`** persistent terminals, local **Antigravity** agent swarms, and a host-local SQLite **Wall Kanban Software Factory**.

[![Rust](https://img.shields.io/badge/Rust-wgpu%20%2B%20egui-orange?style=flat-square)](#architecture--workspace-layout)
[![Assets](https://img.shields.io/badge/Assets-100%25%20Procedural-6e56cf?style=flat-square)](#architecture--workspace-layout)
[![Factory](https://img.shields.io/badge/Kanban-SQLite%20Software%20Factory-f2c24e?style=flat-square)](#wall-kanban-software-factory)
[![Voice](https://img.shields.io/badge/Voice-100%25%20Local-2ea043?style=flat-square)](#configuration-environment-variables-optional)
[![Demo](https://img.shields.io/badge/Try%20Now---mock%20ready-blue?style=flat-square)](#try-it-in-10-seconds)

<br />

![MidMngmnt 3D Isometric Office](docs/screenshots/office-iso.png)

*Mock office view — 10 agents across 3 `herdr-core` hosts and 1 live Antigravity swarm pod, with CRT status glow, break room, local voice HUD, and minimap.*

</div>

---

## Why stare at a tmux grid when you can patrol the floor?

Running half a dozen Claude Code, Codex, build, and swarm sessions across local and remote machines turns into tab-roulette fast. **MidMngmnt** puts every live terminal at a beige CRT desk on a sterile 1990s corporate floor so you can see who is shipping, who is idling, and who is stuck waiting for middle-management approval — at a single glance.

- **Your entire agent fleet, spatialized** — Local and remote `herdr-core` hosts automatically group into color-coded cubicle pods. Glowing CRT monitors pulse amber while working, green when idle, and red when blocked on a permission prompt.
- **Walk the aisles like it's 1999** — Patrol with `WASD` or click anywhere for A* pathfinding around partitions. Switch between isometric overview and third-person chase cam (`[C]`), and soak in procedural 60Hz fluorescent ballast hum (`[U]`).
- **One keypress from cubicle to full-screen terminal** — Press `[E]` at any desk to jump straight into a crisp, `herdr`-inspired full-screen VT500 terminal with 24-bit truecolor, scrollback, host filters, and live PTY input — or stay on the floor and hit `[H]` to send a deadpan corporate nudge (`"Per my last message..."`) and `[F]` to unblock a permission prompt.
- **Live Antigravity swarm pods** — Automatically discovers active local Antigravity swarms on disk and seats every coordinator and worker in a violet-accented Swarm Pod with live plan, message board, and transcript feeds (strictly observe-only).
- **Wall Kanban Software Factory** — A 3D Wall Kanban Board mounted on the north back wall is backed by a per-host SQLite WAL queue (`<state_dir>/kanban-<host_id>.db`) with WIP & CPU/RAM/VRAM gating, per-card git worktrees, pluggable harnesses (`agy`, `claude`, `codex`, `mock`), lease heartbeats, and a mandatory human Approve / Reject-and-Resume gate.
- **Zero external assets, 100% local voice** — Every 3D mesh, pixel-art texture, and ambient ballast tone is procedurally generated in 5 lean Rust crates. Push-to-talk (`[V]`) runs locally via Whisper / `voxtype`, and chat-bubble read-aloud (`[X]`, off by default) uses a built-in neural local TTS voice (`KittenTTS` + pure-Rust `espeak-ng` offline fallback), with optional `piper` or local Kokoro HTTP overrides.

---

## Try It in 10 Seconds

The workspace builds two binaries: `midmngmnt` (the 3D office + built-in `factory` CLI) and `mid-factory` (standalone Kanban CLI). No `herdr-core` daemon or configuration is required — launch with `--mock` to walk a simulated 10-agent, 4-pod corporate floor immediately:

```bash
cargo run --release --bin midmngmnt -- --mock
```

Already running `herdr-core` or local Antigravity swarms? Just drop `--mock`:

```bash
cargo run --release --bin midmngmnt
```

Or build both release binaries once and invoke them directly:

```bash
cargo build --release
./target/release/midmngmnt --mock
./target/release/mid-factory board status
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
cargo run --release --bin midmngmnt

# Run explicitly in simulated mock workforce mode (includes demo swarm pod if no real swarm is active)
cargo run --release --bin midmngmnt -- --mock

# Cap steady foreground FPS (default 30; bursts to 60 on input, holds 30 unfocused, 0 GPU FPS occluded)
cargo run --release --bin midmngmnt -- --fps 60

# Launch directly into the full-screen Wall Kanban Board (optionally pointing at a custom state dir)
cargo run --release --bin midmngmnt -- --kanban --kanban-state-dir /tmp/mid-factory-demo

# Hide Antigravity swarm pods at startup (toggle anytime in-app with [G])
cargo run --release --bin midmngmnt -- --no-swarm

# Connect to a specific herdr-core session
cargo run --release --bin midmngmnt -- --session my-session

# Render headless GPU screenshots (no display server required)
cargo run --release --bin midmngmnt -- --mock --screenshot /tmp/midmngmnt.png
cargo run --release --bin midmngmnt -- --mock --inspect --screenshot /tmp/midmngmnt-inspect.png
cargo run --release --bin midmngmnt -- --mock --select-swarm --inspect --screenshot /tmp/midmngmnt-swarm-inspect.png
cargo run --release --bin midmngmnt -- --mock --select-kanban --screenshot /tmp/midmngmnt-kanban-wall.png
cargo run --release --bin midmngmnt -- --mock --kanban --screenshot /tmp/midmngmnt-kanban-open.png
cargo run --release --bin midmngmnt -- --mock --camera chase --screenshot /tmp/midmngmnt-chase.png
```

---

## Wall Kanban Software Factory

MidMngmnt includes a host-local, SQLite-backed Kanban Software Factory that lives both **on the 3D office wall** and as a **scriptable CLI**.

### In-Office Wall Kanban Board

- **Walk to & select the board** — Press `[B]`, or left-click the 3D Wall Kanban Board on the north back wall, its floating world-space nameplate, the top HUD Kanban pill, or the Wall Kanban icon on the minimap. Your avatar walks to the board and highlights its live column counts (`TODO`, `IN_PROGRESS`, `IN_REVIEW`, `DONE`) and attention alerts.
- **Open the full-screen workspace** — Press `[B]` again or `[E]` while the board is selected (or click the selected nameplate / `[E] OPEN BOARD`), or launch directly with `--kanban`.
- **Create & dispatch cards** — Click `[+ NEW CARD]` to fill in title, specification, repo path, base branch, harness preset (`agy`, `claude`, `codex`, `mock`), git worktree isolation toggle, and optional weight / RAM / VRAM estimates. Use `[DISPATCH NEXT]` in the header or `[DISPATCH CARD]` / `[CLAIM ONLY]` in the right-hand Card Inspector. `[SWEEP]` reclaims expired leases; `[CLEAR ATTENTION & REQUEUE -> TODO]` resets cards that hit `max_retries`.
- **Mandatory human review gate** — Cards in `IN_REVIEW` can only move out via a human operator: click `[APPROVE -> DONE]` (optional note) or enter a required review note and click `[REJECT & RESUME -> IN_PROGRESS]` (which attempts a context-preserving harness resume, falling back to a history-seeded re-dispatch).
- **Attach live terminals & clean up worktrees** — When a dispatched card maps to an active `herdr-core` session, click `[ATTACH LIVE TERMINAL: <id>]` to jump straight into its full-screen VT500 terminal. Once a card is `DONE`, click `[CLEANUP WORKTREE]` to remove its git worktree.
- **Close** — Press `[Esc]` (closes the Create Card modal first if open, then closes the Kanban workspace back to the 3D floor; a second `[Esc]` unselects the board), press `[B]` (when not focused in a text input), or click `[OFFICE (ESC)]`.

### Factory CLI (`mid-factory` & `midmngmnt factory`)

Both entry points expose the exact same `board` subcommands and global flags:

- Standalone binary: `mid-factory [GLOBAL_OPTS] board <SUBCOMMAND>` (or `cargo run -p mid-kanban --bin mid-factory -- board <SUBCOMMAND>`)
- Integrated subcommand: `midmngmnt factory [GLOBAL_OPTS] board <SUBCOMMAND>` (or `cargo run --bin midmngmnt -- factory board <SUBCOMMAND>`)

Each host stores its own SQLite WAL database at `<state_dir>/kanban-<host_id>.db` (alongside `worktrees/`, `prompts/`, and `logs/`). State directory resolution order is `MID_FACTORY_STATE_DIR` > `dirs::state_dir()/mid-factory` > `dirs::data_local_dir()/mid-factory`; host ID resolution order is `MID_FACTORY_HOST_ID` > `/etc/hostname` > `HOSTNAME` > `localhost`. Defaults: `max_wip = 2`, CPU cap `85%`, free RAM floor `4.0 GB`, free VRAM floor `1.0 GB`, lease `90s` (heartbeat `30s`), default harness `agy`.

```bash
# Optional: isolate state directory / host ID
export MID_FACTORY_STATE_DIR="$HOME/.local/state/mid-factory"

# Create a TODO card (defaults: --base-branch main, --harness agy, worktree enabled, --weight 1, --max-retries 2)
cargo run -p mid-kanban --bin mid-factory -- board create \
  --title "Add metrics endpoint" \
  --spec "Expose /metrics with unit tests" \
  --repo /path/to/repo \
  --harness agy

# Dispatch the next eligible TODO card (or pass an explicit <CARD_ID>; add --wait to keep heartbeating until exit)
mid-factory board dispatch --owner factory-worker
# Equivalent via the main binary:
midmngmnt factory board dispatch --owner factory-worker

# Inspect board summary, host resource telemetry, and card inventory (human-readable or JSON)
mid-factory board status --json

# Human-only review gate: approve IN_REVIEW -> DONE, or reject with a required note and resume
mid-factory board approve <CARD_ID> --note "LGTM, tests verified"
mid-factory board reject <CARD_ID> --note "Handle empty payload edge case" --owner factory-worker --resume

# Reclaim expired IN_PROGRESS leases (requeues up to max_retries, then flags needs_human_attention)
mid-factory board sweep

# Remove the git worktree attached to a completed card
mid-factory board cleanup-worktree <CARD_ID>

# Permanently delete a card from TODO or IN_PROGRESS (human-only; stops active agent sessions and cleans up worktree, branch, and logs)
mid-factory board delete <CARD_ID>
```

**Global Factory CLI flags** (accepted before or after `board`): `--state-dir <DIR>`, `--host-id <ID>`, `--max-wip <N>` (default `2`), and `--direct` (force direct OS process launch instead of auto-detecting `herdr-core`).

**All `board` subcommands** (every subcommand supports `--json`): `create`, `delete`, `list` (`--status`), `claim`, `heartbeat`, `review`, `fail`, `approve`, `reject` (`--note`, `--owner`, `--resume`), `dispatch` (`--owner`, `--wait`), `sweep`, `status`, `events` (`--limit`), and `cleanup-worktree`.

---

## Controls

| Input | Action |
|---|---|
| `W A S D` / Arrow Keys | Walk around the office floor |
| Left Click | Walk to floor tile (A*), select & walk to an agent/cubicle, or select the 3D Wall Kanban Board (also clickable via its nameplate, HUD pill, or minimap icon) |
| Mouse Wheel | Zoom isometric camera (or scroll terminal scrollback in inspect view) |
| `Tab` | Cycle through active agents (physical hosts and swarm workers) |
| `B` | Select & walk to the 3D Wall Kanban Board; press `[B]` again to open/close the full-screen **Factory Kanban Board** |
| `O` | Select & walk to the 3D **CFO Executive Office**; press `[O]` again (or `[E]`) to open/close the tabbed **CFO Agent Analytics Briefing** (`[1-3]` / `Tab` to switch tabs) |
| `E` | Open `[E] INSPECT` full-screen VT500 live terminal / swarm feed (or open the full-screen Kanban Board when the board is selected) |
| `R` | Refresh the open terminal or Antigravity swarm feed (`[E] INSPECT`) |
| `H` | `[H] HURRY UP` — send a dry corporate-speak nudge straight to a `herdr-core` agent |
| `F` | Force-send approval (`y`) when a `herdr-core` agent is `[BLOCKED]` on a permission dialog |
| `T` | Open `[E] INSPECT` terminal view for the selected agent |
| `V` | Push-to-talk local voice input (`[V]` start / `[V]` stop & transcribe -> send to agent) |
| `K` | Send stop/interrupt (`terminal.interrupt`) to selected `herdr-core` agent |
| `N` | Onboard a new persistent worker (`herdr-core terminal.run`) |
| `G` | Toggle **Antigravity Swarm** pods visible / hidden (`[G] SWARM`) |
| `C` | Toggle camera mode (`ISO` orthographic ↔ `CHASE` third-person) |
| `U` | Mute / unmute fluorescent ballast ambient hum |
| `X` | Unmute / mute TTS read-aloud for floating agent & CFO chat bubbles (off by default) |
| `M` | Switch between live `herdr-core` and simulated mock workforce (preserves `[G]` swarm setting) |
| `Esc` | Close active modal, exit full-screen Kanban or terminal/swarm overlay, or unselect agent / board |

---

## CLI Flags (`midmngmnt`)

| Flag | Description |
|---|---|
| `--mock` | Run with simulated multi-host mock workforce (and simulated Antigravity swarm fallback if no real swarm is active) |
| `--herdr-bin <PATH>` | Explicit path to the `herdr-core` / `hc` binary |
| `--session <NAME>` | Explicit `HC_SESSION` name to connect to |
| `--camera <iso\|chase>` | Initial camera mode (`iso` default) |
| `--mute` | Disable ambient fluorescent ballast hum and audio output |
| `--inspect` | Open the `[E] INSPECT` full-screen VT500 terminal overlay immediately on launch |
| `--kanban` | Open the full-screen inspected Wall Kanban Board overlay immediately on launch |
| `--select-kanban` | Focus and highlight the 3D Wall Kanban Board on launch (handy with `--screenshot`) |
| `--cfo` | Open the full-screen tabbed CFO Agent Analytics Briefing overlay immediately on launch (`--cfo-tab overview\|delivery\|fleet`) |
| `--select-cfo` | Focus and walk to the 3D CFO Executive Office on launch (handy with `--screenshot`) |
| `--kanban-state-dir <DIR>` | Override persistent state directory for the host-local Kanban SQLite DB |
| `--no-swarm` | Disable Antigravity swarm pod discovery on launch (toggle in-app with `[G]`) |
| `--select-swarm` | Focus the first active Antigravity swarm worker on launch (handy with `--inspect` / `--screenshot`) |
| `--screenshot <PATH>` | Render a single GPU frame offscreen to PNG and exit (no display server required) |
| `--sim-secs <SECS>` | Simulation seconds to fast-forward before capturing a `--screenshot` (default `0.4`) |
| `--width <PX>` / `--height <PX>` | Window / screenshot resolution (default `1440x810`) |
| `--fps <FPS>` | Steady foreground frame rate cap, clamped `10..=120` (default `30`; bursts to `60` FPS on input, holds smooth `30` FPS unfocused / lower if `--fps < 30`, and `0` FPS GPU when occluded) |
| `factory board <SUBCMD>` | Run the host-local SQLite Kanban Software Factory CLI directly from `midmngmnt` |

---

## Architecture & Workspace Layout

MidMngmnt is organized as a lean 5-crate Rust workspace built on `wgpu 30`, `winit 0.30`, `egui 0.37` (with a custom zero-bloat `wgpu` overlay renderer), `rusqlite 0.32`, `glam`, and `cpal`:

- **`crates/mid-core`** — Domain model, dynamic host-grouped open-entrance office floorplan, A* click-to-walk pathfinding, deadpan corporate dialogue bank, and backend adapters:
  - **Dynamic Host Pods & Open-Entrance Cubicles**: Automatically groups connected machines (local + remote `herdr-core` hosts and active Antigravity swarm pods) into color-accented cubicle pods with guaranteed walkable aisles and open cubicle entrances.
  - **A* Pathfinding**: Click anywhere on the floor or any cubicle to navigate smoothly around partitions, desks, and break-room doorways with glowing breadcrumb waypoints.
  - `LiveHerdrAdapter`: Speaks real **`herdr-core`** OpenRPC JSON-RPC 2.0 over `herdr-core connect` (`hello`, `terminal.list`, `terminal.read`, `terminal.send`, `terminal.interrupt`, `terminal.run`) plus a dedicated background `events.subscribe` stream for real-time state updates (`working`, `blocked`/`error`, `idle`/`done`).
  - `AntigravitySwarmMonitor` & `CompositeAdapter`: Automatically discovers active local **Antigravity** swarms (`swarm.json`, `members.json`, `plan.json`, `board.jsonl`, and live `transcript.jsonl` tails) under `~/.gemini/antigravity-cli/brain/` and `~/.gemini/antigravity/brain/` (configurable via `MID_AG_BRAIN_DIR`), placing active swarm workers into crisp violet-accented Swarm Pods alongside `herdr-core` machines. Swarm workers are observed strictly read-only while `herdr-core` terminals remain fully interactive.
  - `MockHerdrAdapter`: Deterministic simulated multi-host workforce (with optional simulated Antigravity demo swarm fallback under `--mock` when no real swarm is active on disk).
- **`crates/mid-kanban`** (`mid-factory` binary + library) — Host-local SQLite Kanban Software Factory:
  - **SQLite WAL Store (`KanbanStore`)**: Per-host database (`<state_dir>/kanban-<host_id>.db`) with `BEGIN IMMEDIATE` atomic card claims, lease expiration sweeps, retry counters, `needs_human_attention` flags, and an append-only `card_events` audit trail.
  - **Resource & WIP Gating (`BoardService`, `SystemResourceProbe`)**: Enforces `max_wip`, CPU %, free RAM, and optional VRAM floors before claiming or dispatching work.
  - **Worktrees, Harnesses & Dispatch (`WorktreeManager`, `ConfigurableHarness`, `FactoryDispatcher`)**: Creates isolated per-card git worktrees, renders structured assignment prompts with lifecycle CLI commands and review history, launches via `herdr-core` (`AutoSessionLauncher`) or direct OS process (`DirectProcessLauncher`), maintains background heartbeats, and enforces the human-only `IN_REVIEW -> DONE` / `Reject & Resume` gate.
  - **Reusable CLI (`mid_kanban::cli`)**: Powers both the standalone `mid-factory` binary and `midmngmnt factory`.
- **`crates/mid-term`** — Ghostty-compatible VT500 terminal emulator & live PTY attachment:
  - Full `vte` escape-sequence parser with 24-bit truecolor, 256-color palette, bold/dim/underline attributes, scrollback history, and alternate-screen buffer support rendered directly into the `[E] INSPECT` full-screen terminal.
  - `HerdrAttachClient`: Streams live PTY output and forwards interactive keystrokes/special keys (`ESC`, `CTRL+C`, arrows, `ENTER`, etc.) over `herdr-core connect`.
- **`crates/mid-voice`** — Strict local-only voice I/O and lightweight UI text helpers (**never replaces** the underlying coding agents):
  - **Local STT (`[V]` Push-to-Talk)**: `cpal` mono mic capture + area-averaged 16kHz resampling & WAV export, auto-detecting local Whisper/OpenAI-compatible HTTP server (`MID_WHISPER_URL`), local `whisper-cli` / `whisper` + GGML model (`MID_WHISPER_MODEL`), local `voxtype` (`voxtype --source local -q transcribe`), or built-in local voice command simulator when no engine is installed.
  - **Local TTS**: Built-in in-process neural `KittenTTS` (24 kHz ONNX + pure-Rust `espeak-ng` `en-us` phonemizer, model cached automatically in HuggingFace Hub cache) with 100% offline embedded `espeak-ng` fallback, plus optional explicit overrides for local `piper` (`MID_PIPER_MODEL`) or a local Kokoro HTTP server (`MID_KOKORO_URL`).
  - **Local Text/UI Helpers**: Auto-detecting lightweight local Ollama (`MID_OLLAMA_URL`, `MID_OLLAMA_MODEL`, e.g. `qwen2.5:1.5b` / `llama3.2:1b`) or instant deterministic corporate-speak log summarizer & TTS text cleaner.
  - **Ambient Audio**: Procedural 60Hz/120Hz fluorescent ballast office hum and retro CRT chimes (toggleable with `[U]`).
- **`crates/mid-app`** (`midmngmnt` binary) — Procedural PS1/PS2 low-poly 3D engine:
  - 100% procedurally generated 3D meshes (tiled carpet & break room linoleum, cutaway walls, `"THE WORK IS IMPORTANT"` banner, north-wall 3D Kanban Board with live card tiles, filing cabinets, kitchenette with fridge/microwave/coffee maker/clock, desks, keyboards, chunky beige CRTs with live state-driven glowing phosphor screens, articulated low-poly agents with violet lanyard/tie accents for Antigravity swarm workers, and walkable middle-manager avatar).
  - Procedurally generated 512×512 nearest-neighbor pixel-art texture atlas.
  - Custom WGSL fluorescent-lit office shader with CRT scanlines and ballast micro-flicker.
  - Orthographic isometric camera with scroll zoom + A* click-to-walk/select, plus toggleable third-person chase camera (`[C]`), auto-scaling isometric minimap, full-screen VT500 terminal & Factory Kanban overlays, adaptive frame pacing (`--fps`), and headless GPU screenshot mode (`--screenshot <path>`).

---

## Configuration Environment Variables (Optional)

```bash
# Host-local Kanban Software Factory (DB stored at <state_dir>/kanban-<host_id>.db)
export MID_FACTORY_STATE_DIR="$HOME/.local/state/mid-factory"
export MID_FACTORY_HOST_ID="workstation-01"

# Override or prepend Antigravity brain directories (colon-separated on Unix)
export MID_AG_BRAIN_DIR="$HOME/.gemini/antigravity-cli/brain:$HOME/.gemini/antigravity/brain"
# Optionally include swarms older than 6 hours:
export MID_AG_INCLUDE_STALE=1

# Local Whisper.cpp STT
export MID_WHISPER_MODEL="$HOME/.local/share/whisper/ggml-base.en.bin"
# or local whisper.cpp HTTP server:
export MID_WHISPER_URL="http://127.0.0.1:8080/inference"

# Built-in local KittenTTS neural voice (works out of the box; optional overrides below)
export MID_KITTENTTS_MODEL="KittenML/kitten-tts-micro-0.8" # or KittenML/kitten-tts-mini-0.8
export MID_KITTENTTS_VOICE="Jasper"                        # Bella, Jasper, Luna, Bruno, Rosie, Hugo, Kiki, Leo
export MID_KITTENTTS_SPEED="1.0"
# export MID_KITTENTTS_DIR="/path/to/local/kittentts-dir"  # optional pre-downloaded offline dir

# Optional external local Piper or Kokoro TTS overrides (take priority if configured)
export MID_PIPER_MODEL="$HOME/.local/share/piper/en_US-ryan-medium.onnx"
# or local Kokoro HTTP server:
export MID_KOKORO_URL="http://127.0.0.1:8880/v1/audio/speech"

# Local Ollama lightweight UI log summarizer (UI summaries only, never replaces agents)
export MID_OLLAMA_URL="http://127.0.0.1:11434"
export MID_OLLAMA_MODEL="qwen2.5:1.5b"
```
