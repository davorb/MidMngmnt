//! `mid-term`: Ghostty-compatible VT100/xterm-256color/truecolor terminal emulator
//! and live `herdr-core` framed PTY streaming client for MidMngmnt.
//!
//! # Architecture & Ghostty Compatibility
//! On systems where `libghostty-vt` is not installed as a standalone C library
//! (e.g. desktop Ghostty packages that ship only the GTK/macOS app binary),
//! `mid-term` provides a zero-external-dependency, pure-Rust VT500/xterm/Ghostty-compatible
//! emulator (`TerminalEmulator` / `TerminalGrid`) supporting:
//! - 16-color, 256-color, and 24-bit RGB truecolor SGR (both `;` and `:` subparameter forms)
//! - Primary and alternate screen buffers (`?1049h`/`?1049l`, `?1047`, `?47`) with scrollback
//! - Full CSI/ESC/OSC/DCS/APC/PM/SOS state machine (including DECSTR `\x1b[!p`, Kitty keyboard
//!   `\x1b[=...u`, HTS `\x1bH`, OSC 7501/7577/8/0/2 stripping so raw escape noise never leaks)
//! - Streaming UTF-8 decoding (box-drawing, bullets, braille spinners, wide glyphs)
//!
//! The public API (`TerminalEmulator`, `TerminalGrid`, `Cell`, `Rgb`, `Palette`) is intentionally
//! backend-agnostic so an optional `libghostty-vt` FFI backend can be plugged in behind a feature
//! flag in the future without changing callers in `mid-app`.

pub mod cell;
pub mod emulator;
pub mod herdr;
pub mod palette;

pub use cell::{Cell, CellStyle};
pub use emulator::{TerminalEmulator, TerminalGrid};
pub use herdr::{HerdrAttachClient, HerdrAttachConfig, HerdrAttachStatus};
pub use palette::{Palette, Rgb};
