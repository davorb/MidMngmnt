use crate::hud::{HudAction, HudState};
use egui::{
    Align2, Color32, Context, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Frame,
    Margin, Pos2, Rect, RichText, Stroke, StrokeKind, Vec2,
};
use mid_core::{AgentCounts, AgentSession, AgentState, HostInfo};
use mid_term::{Cell, Rgb};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use winit::keyboard::KeyCode;

pub const TERM_FONT_SIZE_DEFAULT: f32 = 14.0;
pub const TERM_FONT_SIZE_MIN: f32 = 9.0;
pub const TERM_FONT_SIZE_MAX: f32 = 24.0;
pub const SIDEBAR_WIDTH: f32 = 252.0;
pub const SIDEBAR_COLLAPSE_MIN_WIDTH: f32 = 820.0;

// Herdr-inspired dark workspace palette (pure black terminal surface, refined dark slate chrome).
const CHROME_BG: Color32 = Color32::from_rgb(9, 11, 15);
const SIDEBAR_CARD_BG: Color32 = Color32::from_rgb(14, 18, 24);
const SIDEBAR_INPUT_BG: Color32 = Color32::from_rgb(17, 21, 28);
const SIDEBAR_PILL_HOVER_BG: Color32 = Color32::from_rgb(24, 31, 42);
const SIDEBAR_PILL_ACTIVE_BG: Color32 = Color32::from_rgb(28, 38, 54);
const GHOST_BTN_BG: Color32 = Color32::from_rgba_premultiplied(8, 8, 8, 8);
const KEYCAP_BG: Color32 = Color32::from_rgba_premultiplied(7, 7, 7, 7);
const TERM_BG_PURE: Color32 = Color32::from_rgb(0, 0, 0);
const TERM_HEADER_BG: Color32 = Color32::from_rgb(8, 10, 14);
const BORDER_SUBTLE: Color32 = Color32::from_rgb(31, 38, 49);
const BORDER_CARD: Color32 = Color32::from_rgb(40, 50, 65);
const BORDER_FOCUSED: Color32 = Color32::from_rgb(56, 94, 154);
const SELECTION_ROW_BG: Color32 = Color32::from_rgb(47, 86, 168);
const SELECTION_ROW_BORDER: Color32 = Color32::from_rgb(96, 144, 238);
const TEXT_BRIGHT: Color32 = Color32::from_rgb(236, 242, 248);
const TEXT_SECONDARY: Color32 = Color32::from_rgb(166, 178, 194);
const TEXT_SUBTITLE: Color32 = Color32::from_rgb(138, 150, 168);
const TEXT_DIM: Color32 = Color32::from_rgb(104, 116, 134);
const ACCENT_BLUE: Color32 = Color32::from_rgb(96, 165, 250);
const ACCENT_GREEN: Color32 = Color32::from_rgb(74, 222, 128);
const ACCENT_AMBER: Color32 = Color32::from_rgb(250, 204, 21);
const ACCENT_RED: Color32 = Color32::from_rgb(248, 113, 113);
const ACCENT_VIOLET: Color32 = Color32::from_rgb(176, 132, 248);
const TEXT_SELECT_BG: Color32 = Color32::from_rgba_premultiplied(38, 82, 152, 145);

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
    pub is_alt_screen: bool,
    pub application_cursor_keys: bool,
    pub title: String,
}

/// Text selection coordinates in absolute terminal line space
/// (`abs_line = max_scroll_offset - scroll_offset + viewport_row`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GridPoint {
    pub col: usize,
    pub abs_line: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalSelection {
    pub anchor: GridPoint,
    pub focus: GridPoint,
    pub active_drag: bool,
}

impl TerminalSelection {
    pub fn normalized(&self) -> (GridPoint, GridPoint) {
        if (self.anchor.abs_line, self.anchor.col) <= (self.focus.abs_line, self.focus.col) {
            (self.anchor, self.focus)
        } else {
            (self.focus, self.anchor)
        }
    }

    pub fn is_empty(&self) -> bool {
        self.anchor == self.focus && !self.active_drag
    }

    pub fn contains(&self, col: usize, abs_line: usize) -> bool {
        let (start, end) = self.normalized();
        if abs_line < start.abs_line || abs_line > end.abs_line {
            return false;
        }
        if start.abs_line == end.abs_line {
            col >= start.col && col <= end.col
        } else if abs_line == start.abs_line {
            col >= start.col
        } else if abs_line == end.abs_line {
            col <= end.col
        } else {
            true
        }
    }
}

/// Persistent UI state for the herdr-inspired full-screen inspect terminal workspace.
#[derive(Debug, Clone)]
pub struct FullscreenTerminalUiState {
    pub sidebar_open: bool,
    pub search_query: String,
    pub focus_search_requested: bool,
    pub host_filter: Option<String>,
    pub font_size: f32,
    pub selection: Option<TerminalSelection>,
    pub last_click_time: f32,
    pub last_click_pos: Option<GridPoint>,
    pub click_streak: u8,
    pub last_input_time: f32,
    pub copied_id_until: f32,
    pub copied_text_until: f32,
    pub last_reported_grid: (usize, usize),
    pub last_scrolled_agent_id: Option<String>,
    pub scroll_frames_remaining: u8,
}

impl Default for FullscreenTerminalUiState {
    fn default() -> Self {
        Self {
            sidebar_open: true,
            search_query: String::new(),
            focus_search_requested: false,
            host_filter: None,
            font_size: TERM_FONT_SIZE_DEFAULT,
            selection: None,
            last_click_time: -10.0,
            last_click_pos: None,
            click_streak: 0,
            last_input_time: -10.0,
            copied_id_until: -10.0,
            copied_text_until: -10.0,
            last_reported_grid: (0, 0),
            last_scrolled_agent_id: None,
            scroll_frames_remaining: 0,
        }
    }
}

/// Load crisp system UI sans-serif (`AdwaitaSans` / `Inter` / `NotoSans` / `LiberationSans`)
/// and programming monospace fonts (`JetBrainsMono` / `CaskaydiaMono` / `Hack`) into egui
/// with built-in fonts kept as fallbacks so both sidebar chrome and terminal grids look native.
pub fn install_terminal_fonts(ctx: &Context) {
    let mut defs = FontDefinitions::default();

    let sans_candidates = [
        "/usr/share/fonts/Adwaita/AdwaitaSans-Regular.ttf",
        "/usr/share/fonts/TTF/Inter-Regular.ttf",
        "/usr/share/fonts/inter/Inter-Regular.ttf",
        "/usr/share/fonts/noto/NotoSans-Regular.ttf",
        "/usr/share/fonts/liberation/LiberationSans-Regular.ttf",
        "/usr/share/fonts/TTF/DejaVuSans.ttf",
    ];
    let regular_candidates = [
        "/usr/share/fonts/TTF/JetBrainsMonoNerdFont-Regular.ttf",
        "/usr/share/fonts/TTF/CaskaydiaMonoNerdFontMono-Regular.ttf",
        "/usr/share/fonts/TTF/Hack-Regular.ttf",
        "/usr/share/fonts/Adwaita/AdwaitaMono-Regular.ttf",
        "/usr/share/fonts/liberation/LiberationMono-Regular.ttf",
        "/usr/share/fonts/TTF/DejaVuSansMono.ttf",
        "/System/Library/Fonts/SFNSMono.ttf",
    ];
    let bold_candidates = [
        "/usr/share/fonts/TTF/JetBrainsMonoNerdFont-Bold.ttf",
        "/usr/share/fonts/TTF/CaskaydiaMonoNerdFontMono-Bold.ttf",
        "/usr/share/fonts/TTF/Hack-Bold.ttf",
        "/usr/share/fonts/Adwaita/AdwaitaMono-Bold.ttf",
        "/usr/share/fonts/liberation/LiberationMono-Bold.ttf",
    ];
    let italic_candidates = [
        "/usr/share/fonts/TTF/JetBrainsMonoNerdFont-Italic.ttf",
        "/usr/share/fonts/TTF/CaskaydiaMonoNerdFontMono-Italic.ttf",
        "/usr/share/fonts/TTF/Hack-Italic.ttf",
        "/usr/share/fonts/Adwaita/AdwaitaMono-Italic.ttf",
        "/usr/share/fonts/liberation/LiberationMono-Italic.ttf",
    ];

    let sans_loaded = load_first_font(&mut defs, "ui_sans_regular", &sans_candidates);
    let regular_loaded = load_first_font(&mut defs, "term_mono_regular", &regular_candidates);
    let bold_loaded = load_first_font(&mut defs, "term_mono_bold", &bold_candidates);
    let italic_loaded = load_first_font(&mut defs, "term_mono_italic", &italic_candidates);

    if let Some(prop) = defs.families.get_mut(&FontFamily::Proportional) {
        if sans_loaded {
            prop.insert(0, "ui_sans_regular".to_string());
        }
        if regular_loaded {
            prop.push("term_mono_regular".to_string());
        }
    }

    if regular_loaded
        && let Some(mono) = defs.families.get_mut(&FontFamily::Monospace)
    {
        mono.insert(0, "term_mono_regular".to_string());
    }

    let mut bold_chain = Vec::new();
    if bold_loaded {
        bold_chain.push("term_mono_bold".to_string());
    }
    if regular_loaded {
        bold_chain.push("term_mono_regular".to_string());
    }
    if let Some(mono) = defs.families.get(&FontFamily::Monospace) {
        for name in mono {
            if !bold_chain.contains(name) {
                bold_chain.push(name.clone());
            }
        }
    }
    defs.families
        .insert(FontFamily::Name("term_bold".into()), bold_chain);

    let mut italic_chain = Vec::new();
    if italic_loaded {
        italic_chain.push("term_mono_italic".to_string());
    }
    if regular_loaded {
        italic_chain.push("term_mono_regular".to_string());
    }
    if let Some(mono) = defs.families.get(&FontFamily::Monospace) {
        for name in mono {
            if !italic_chain.contains(name) {
                italic_chain.push(name.clone());
            }
        }
    }
    defs.families
        .insert(FontFamily::Name("term_italic".into()), italic_chain);

    ctx.set_fonts(defs);
}

fn load_first_font(defs: &mut FontDefinitions, key: &str, candidates: &[&str]) -> bool {
    for path in candidates {
        if Path::new(path).exists()
            && let Ok(bytes) = std::fs::read(path)
        {
            defs.font_data
                .insert(key.to_string(), FontData::from_owned(bytes).into());
            return true;
        }
    }
    false
}

/// Copy text asynchronously to the system clipboard (or Linux PRIMARY selection) without ever
/// blocking the render loop. Respects `WAYLAND_DISPLAY` so X11 sessions fall back cleanly.
pub fn copy_to_clipboard(text: &str, primary: bool) -> bool {
    if text.is_empty() {
        return false;
    }
    let text = text.to_string();
    let is_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
    std::thread::spawn(move || {
        let mut candidates: Vec<(&str, &[&str])> = if primary {
            if is_wayland {
                vec![
                    ("wl-copy", &["--primary"]),
                    ("xclip", &["-selection", "primary"]),
                    ("xsel", &["--primary", "--input"]),
                ]
            } else {
                vec![
                    ("xclip", &["-selection", "primary"]),
                    ("xsel", &["--primary", "--input"]),
                    ("wl-copy", &["--primary"]),
                ]
            }
        } else if is_wayland {
            vec![
                ("wl-copy", &[]),
                ("xclip", &["-selection", "clipboard"]),
                ("xsel", &["--clipboard", "--input"]),
            ]
        } else {
            vec![
                ("xclip", &["-selection", "clipboard"]),
                ("xsel", &["--clipboard", "--input"]),
                ("wl-copy", &[]),
            ]
        };
        if cfg!(target_os = "macos") && !primary {
            candidates.insert(0, ("pbcopy", &[]));
        }

        for (bin, args) in candidates {
            if let Ok(mut child) = Command::new(bin)
                .args(args)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                if let Some(mut stdin) = child.stdin.take() {
                    let _ = stdin.write_all(text.as_bytes());
                }
                if let Ok(status) = child.wait()
                    && status.success()
                {
                    return;
                }
            }
        }
    });
    true
}

/// Read plain UTF-8 text from the system clipboard (or Linux PRIMARY selection with clipboard
/// fallback). Requests explicit text MIME types on Wayland/X11 so binary clipboard entries
/// (such as copied screenshots) are never pasted as raw bytes into text inputs.
pub fn paste_from_clipboard(primary: bool) -> Option<String> {
    let is_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
    let mut candidates: Vec<(&str, &[&str])> = Vec::new();
    if cfg!(target_os = "macos") && !primary {
        candidates.push(("pbpaste", &[]));
    }
    if primary {
        if is_wayland {
            candidates.push((
                "wl-paste",
                &["--primary", "--no-newline", "--type", "text/plain;charset=utf-8"],
            ));
            candidates.push((
                "wl-paste",
                &["--primary", "--no-newline", "--type", "text/plain"],
            ));
            candidates.push((
                "wl-paste",
                &["--primary", "--no-newline", "--type", "UTF8_STRING"],
            ));
            candidates.push((
                "wl-paste",
                &["--no-newline", "--type", "text/plain;charset=utf-8"],
            ));
            candidates.push(("wl-paste", &["--no-newline", "--type", "text/plain"]));
            candidates.push(("wl-paste", &["--no-newline", "--type", "UTF8_STRING"]));
            candidates.push(("xclip", &["-selection", "primary", "-o", "-t", "UTF8_STRING"]));
            candidates.push(("xclip", &["-selection", "primary", "-o"]));
            candidates.push((
                "xclip",
                &["-selection", "clipboard", "-o", "-t", "UTF8_STRING"],
            ));
            candidates.push(("xclip", &["-selection", "clipboard", "-o"]));
        } else {
            candidates.push(("xclip", &["-selection", "primary", "-o", "-t", "UTF8_STRING"]));
            candidates.push(("xclip", &["-selection", "primary", "-o"]));
            candidates.push(("xsel", &["--primary", "--output"]));
            candidates.push((
                "xclip",
                &["-selection", "clipboard", "-o", "-t", "UTF8_STRING"],
            ));
            candidates.push(("xclip", &["-selection", "clipboard", "-o"]));
            candidates.push((
                "wl-paste",
                &["--primary", "--no-newline", "--type", "text/plain;charset=utf-8"],
            ));
            candidates.push((
                "wl-paste",
                &["--primary", "--no-newline", "--type", "text/plain"],
            ));
        }
    } else if is_wayland {
        candidates.push((
            "wl-paste",
            &["--no-newline", "--type", "text/plain;charset=utf-8"],
        ));
        candidates.push(("wl-paste", &["--no-newline", "--type", "text/plain"]));
        candidates.push(("wl-paste", &["--no-newline", "--type", "UTF8_STRING"]));
        candidates.push((
            "xclip",
            &["-selection", "clipboard", "-o", "-t", "UTF8_STRING"],
        ));
        candidates.push(("xclip", &["-selection", "clipboard", "-o"]));
        candidates.push(("xsel", &["--clipboard", "--output"]));
    } else {
        candidates.push((
            "xclip",
            &["-selection", "clipboard", "-o", "-t", "UTF8_STRING"],
        ));
        candidates.push(("xclip", &["-selection", "clipboard", "-o"]));
        candidates.push(("xsel", &["--clipboard", "--output"]));
        candidates.push((
            "wl-paste",
            &["--no-newline", "--type", "text/plain;charset=utf-8"],
        ));
        candidates.push(("wl-paste", &["--no-newline", "--type", "text/plain"]));
    }

    for (bin, args) in candidates {
        if let Ok(out) = Command::new(bin)
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            && out.status.success()
        {
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            if !text.is_empty() {
                return Some(text);
            }
        }
    }
    None
}

/// Format pasted text cleanly for a PTY:
/// - In bracketed paste mode (`?2004h`), strips any embedded `\x1b[201~` terminator before wrapping.
/// - In normal mode, normalizes `\r\n` and `\n` to single `\r` (never double-Enter!).
pub fn format_paste_payload(text: &str, bracketed: bool) -> Vec<u8> {
    if bracketed {
        let sanitized = text.replace("\x1b[201~", "");
        let mut buf = Vec::with_capacity(sanitized.len() + 12);
        buf.extend_from_slice(b"\x1b[200~");
        buf.extend_from_slice(sanitized.as_bytes());
        buf.extend_from_slice(b"\x1b[201~");
        buf
    } else {
        text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
    }
}

/// Extract selected text from the terminal viewport snapshot (trimming trailing whitespace per row).
pub fn extract_selected_text(
    snap: &TerminalRenderSnapshot,
    sel: TerminalSelection,
) -> Option<String> {
    let (start, end) = sel.normalized();
    let base_abs = snap.max_scroll_offset.saturating_sub(snap.scroll_offset);
    let mut out_lines = Vec::new();

    for (row_idx, row) in snap.lines.iter().enumerate() {
        let abs_line = base_abs + row_idx;
        if abs_line < start.abs_line || abs_line > end.abs_line {
            continue;
        }
        let col_start = if abs_line == start.abs_line {
            start.col
        } else {
            0
        };
        let col_end = if abs_line == end.abs_line {
            end.col.min(row.len().saturating_sub(1))
        } else {
            row.len().saturating_sub(1)
        };
        if col_start > col_end || row.is_empty() {
            out_lines.push(String::new());
            continue;
        }
        let mut s = String::new();
        for cell in &row[col_start..=col_end] {
            if !cell.wide_continuation {
                s.push(cell.ch);
            }
        }
        while s.ends_with(' ') {
            s.pop();
        }
        out_lines.push(s);
    }

    let joined = out_lines.join("\n");
    if joined.is_empty() {
        None
    } else {
        Some(joined)
    }
}

/// Encode a keyboard press into raw VT/xterm PTY bytes, respecting `DECCKM` application cursor
/// keys, Kitty keyboard protocol (`Shift+Enter`), `Alt` / `AltGr`, `Ctrl`, `Shift`, arrows,
/// navigation, and `F1`-`F12` keys.
pub fn encode_terminal_key(
    code: KeyCode,
    text: Option<&str>,
    ctrl: bool,
    alt: bool,
    shift: bool,
    app_cursor: bool,
    kitty_keyboard: bool,
) -> Option<Vec<u8>> {
    let xterm_mod = 1u8
        + if shift { 1 } else { 0 }
        + if alt { 2 } else { 0 }
        + if ctrl { 4 } else { 0 };
    let has_mod = xterm_mod > 1;

    match code {
        KeyCode::Escape => {
            return Some(if alt {
                vec![0x1b, 0x1b]
            } else {
                vec![0x1b]
            });
        }
        KeyCode::Enter | KeyCode::NumpadEnter => {
            if shift && !ctrl && !alt {
                return Some(if kitty_keyboard {
                    b"\x1b[13;2u".to_vec()
                } else {
                    b"\x1b\r".to_vec()
                });
            }
            if alt {
                return Some(b"\x1b\r".to_vec());
            }
            return Some(vec![b'\r']);
        }
        KeyCode::Tab => {
            if shift {
                return Some(b"\x1b[Z".to_vec());
            }
            return Some(if alt { vec![0x1b, b'\t'] } else { vec![b'\t'] });
        }
        KeyCode::Backspace => {
            let byte = if ctrl { 0x08 } else { 0x7f };
            return Some(if alt { vec![0x1b, byte] } else { vec![byte] });
        }
        KeyCode::ArrowUp => {
            return Some(encode_cursor_or_home_end(b'A', app_cursor, xterm_mod));
        }
        KeyCode::ArrowDown => {
            return Some(encode_cursor_or_home_end(b'B', app_cursor, xterm_mod));
        }
        KeyCode::ArrowRight => {
            return Some(encode_cursor_or_home_end(b'C', app_cursor, xterm_mod));
        }
        KeyCode::ArrowLeft => {
            return Some(encode_cursor_or_home_end(b'D', app_cursor, xterm_mod));
        }
        KeyCode::Home => {
            return Some(encode_cursor_or_home_end(b'H', app_cursor, xterm_mod));
        }
        KeyCode::End => {
            return Some(encode_cursor_or_home_end(b'F', app_cursor, xterm_mod));
        }
        KeyCode::Insert => return Some(encode_tilde_key(2, xterm_mod)),
        KeyCode::Delete => return Some(encode_tilde_key(3, xterm_mod)),
        KeyCode::PageUp => return Some(encode_tilde_key(5, xterm_mod)),
        KeyCode::PageDown => return Some(encode_tilde_key(6, xterm_mod)),
        KeyCode::F1 => return Some(encode_ss3_fn_key(b'P', xterm_mod)),
        KeyCode::F2 => return Some(encode_ss3_fn_key(b'Q', xterm_mod)),
        KeyCode::F3 => return Some(encode_ss3_fn_key(b'R', xterm_mod)),
        KeyCode::F4 => return Some(encode_ss3_fn_key(b'S', xterm_mod)),
        KeyCode::F5 => return Some(encode_tilde_key(15, xterm_mod)),
        KeyCode::F6 => return Some(encode_tilde_key(17, xterm_mod)),
        KeyCode::F7 => return Some(encode_tilde_key(18, xterm_mod)),
        KeyCode::F8 => return Some(encode_tilde_key(19, xterm_mod)),
        KeyCode::F9 => return Some(encode_tilde_key(20, xterm_mod)),
        KeyCode::F10 => return Some(encode_tilde_key(21, xterm_mod)),
        KeyCode::F11 => return Some(encode_tilde_key(23, xterm_mod)),
        KeyCode::F12 => return Some(encode_tilde_key(24, xterm_mod)),
        _ => {}
    }

    // Ctrl + key control codes (Ctrl+A..Ctrl+Z, Ctrl+Space, Ctrl+[, Ctrl+\, Ctrl+], Ctrl+6, Ctrl+-).
    if ctrl {
        let ctrl_byte: Option<u8> = match code {
            KeyCode::KeyA => Some(0x01),
            KeyCode::KeyB => Some(0x02),
            KeyCode::KeyC => Some(0x03),
            KeyCode::KeyD => Some(0x04),
            KeyCode::KeyE => Some(0x05),
            KeyCode::KeyF => Some(0x06),
            KeyCode::KeyG => Some(0x07),
            KeyCode::KeyH => Some(0x08),
            KeyCode::KeyI => Some(0x09),
            KeyCode::KeyJ => Some(0x0A),
            KeyCode::KeyK => Some(0x0B),
            KeyCode::KeyL => Some(0x0C),
            KeyCode::KeyM => Some(0x0D),
            KeyCode::KeyN => Some(0x0E),
            KeyCode::KeyO => Some(0x0F),
            KeyCode::KeyP => Some(0x10),
            KeyCode::KeyQ => Some(0x11),
            KeyCode::KeyR => Some(0x12),
            KeyCode::KeyS => Some(0x13),
            KeyCode::KeyT => Some(0x14),
            KeyCode::KeyU => Some(0x15),
            KeyCode::KeyV => Some(0x16),
            KeyCode::KeyW => Some(0x17),
            KeyCode::KeyX => Some(0x18),
            KeyCode::KeyY => Some(0x19),
            KeyCode::KeyZ => Some(0x1A),
            KeyCode::Space | KeyCode::Digit2 => Some(0x00),
            KeyCode::BracketLeft => Some(0x1B),
            KeyCode::Backslash => Some(0x1C),
            KeyCode::BracketRight => Some(0x1D),
            KeyCode::Digit6 => Some(0x1E),
            KeyCode::Minus | KeyCode::Slash => Some(0x1F),
            _ => None,
        };
        if let Some(b) = ctrl_byte {
            return Some(if alt { vec![0x1B, b] } else { vec![b] });
        }
        return None;
    }

    // Alt + key (readline / emacs / zsh / vim meta sequences), with AltGr support for European
    // keyboard layouts where AltGr produces composed characters like `{ } [ ] @ \ | ~ €`.
    if alt {
        if let Some(txt) = text {
            let clean: String = txt.chars().filter(|c| !c.is_control()).collect();
            if !clean.is_empty() {
                let is_altgr_composed = is_likely_altgr_composed(code, shift, &clean);
                if is_altgr_composed {
                    return Some(clean.into_bytes());
                }
                let mut out = Vec::with_capacity(1 + clean.len());
                out.push(0x1B);
                out.extend_from_slice(clean.as_bytes());
                return Some(out);
            }
        }
        if let Some(ch) = keycode_ascii_fallback(code, shift) {
            return Some(vec![0x1B, ch]);
        }
        return None;
    }

    // Normal printable UTF-8 text (including shifted symbols and dead keys).
    if let Some(txt) = text {
        let clean: String = txt.chars().filter(|c| !c.is_control()).collect();
        if !clean.is_empty() {
            return Some(clean.into_bytes());
        }
    }

    if !has_mod && code == KeyCode::Space {
        return Some(vec![b' ']);
    }

    None
}

fn is_likely_altgr_composed(code: KeyCode, shift: bool, clean: &str) -> bool {
    let mut chars = clean.chars();
    let Some(ch) = chars.next() else {
        return false;
    };
    if chars.next().is_some() {
        return false;
    }
    if !ch.is_ascii() {
        return true;
    }
    if let Some(base) = keycode_ascii_fallback(code, shift) {
        return ch as u8 != base && !ch.is_ascii_alphabetic();
    }
    false
}

fn encode_cursor_or_home_end(final_byte: u8, app_cursor: bool, xterm_mod: u8) -> Vec<u8> {
    if xterm_mod > 1 {
        format!("\x1b[1;{xterm_mod}{}", final_byte as char).into_bytes()
    } else if app_cursor {
        vec![0x1b, b'O', final_byte]
    } else {
        vec![0x1b, b'[', final_byte]
    }
}

fn encode_tilde_key(num: u8, xterm_mod: u8) -> Vec<u8> {
    if xterm_mod > 1 {
        format!("\x1b[{num};{xterm_mod}~").into_bytes()
    } else {
        format!("\x1b[{num}~").into_bytes()
    }
}

fn encode_ss3_fn_key(final_byte: u8, xterm_mod: u8) -> Vec<u8> {
    if xterm_mod > 1 {
        format!("\x1b[1;{xterm_mod}{}", final_byte as char).into_bytes()
    } else {
        vec![0x1b, b'O', final_byte]
    }
}

fn keycode_ascii_fallback(code: KeyCode, shift: bool) -> Option<u8> {
    let lower = match code {
        KeyCode::KeyA => b'a',
        KeyCode::KeyB => b'b',
        KeyCode::KeyC => b'c',
        KeyCode::KeyD => b'd',
        KeyCode::KeyE => b'e',
        KeyCode::KeyF => b'f',
        KeyCode::KeyG => b'g',
        KeyCode::KeyH => b'h',
        KeyCode::KeyI => b'i',
        KeyCode::KeyJ => b'j',
        KeyCode::KeyK => b'k',
        KeyCode::KeyL => b'l',
        KeyCode::KeyM => b'm',
        KeyCode::KeyN => b'n',
        KeyCode::KeyO => b'o',
        KeyCode::KeyP => b'p',
        KeyCode::KeyQ => b'q',
        KeyCode::KeyR => b'r',
        KeyCode::KeyS => b's',
        KeyCode::KeyT => b't',
        KeyCode::KeyU => b'u',
        KeyCode::KeyV => b'v',
        KeyCode::KeyW => b'w',
        KeyCode::KeyX => b'x',
        KeyCode::KeyY => b'y',
        KeyCode::KeyZ => b'z',
        KeyCode::Digit0 => return Some(if shift { b')' } else { b'0' }),
        KeyCode::Digit1 => return Some(if shift { b'!' } else { b'1' }),
        KeyCode::Digit2 => return Some(if shift { b'@' } else { b'2' }),
        KeyCode::Digit3 => return Some(if shift { b'#' } else { b'3' }),
        KeyCode::Digit4 => return Some(if shift { b'$' } else { b'4' }),
        KeyCode::Digit5 => return Some(if shift { b'%' } else { b'5' }),
        KeyCode::Digit6 => return Some(if shift { b'^' } else { b'6' }),
        KeyCode::Digit7 => return Some(if shift { b'&' } else { b'7' }),
        KeyCode::Digit8 => return Some(if shift { b'*' } else { b'8' }),
        KeyCode::Digit9 => return Some(if shift { b'(' } else { b'9' }),
        KeyCode::Period => return Some(if shift { b'>' } else { b'.' }),
        KeyCode::Comma => return Some(if shift { b'<' } else { b',' }),
        KeyCode::Slash => return Some(if shift { b'?' } else { b'/' }),
        KeyCode::Minus => return Some(if shift { b'_' } else { b'-' }),
        KeyCode::Equal => return Some(if shift { b'+' } else { b'=' }),
        _ => return None,
    };
    Some(if shift { lower - 32 } else { lower })
}

/// Estimate initial `(cols, rows)` for a newly opened full-screen terminal before the first layout pass.
pub fn estimate_fullscreen_grid(
    viewport_w: f32,
    viewport_h: f32,
    sidebar_open: bool,
    font_size: f32,
) -> (usize, usize) {
    let gutter = if viewport_w < 900.0 { 8.0 } else { 12.0 };
    let sidebar_w = if sidebar_open && viewport_w >= SIDEBAR_COLLAPSE_MIN_WIDTH {
        SIDEBAR_WIDTH + gutter
    } else {
        0.0
    };
    let avail_w = (viewport_w - sidebar_w - gutter * 2.0 - 26.0).max(240.0);
    let avail_h = (viewport_h - gutter * 2.0 - 40.0 - 26.0).max(160.0);
    let est_char_w = (font_size * 0.60).max(5.5);
    let est_cell_h = (font_size * 1.24).max(12.0);
    let cols = ((avail_w / est_char_w).floor() as usize).clamp(40, 320);
    let rows = ((avail_h / est_cell_h).floor() as usize).clamp(12, 120);
    (cols, rows)
}

/// Draw the full-screen, herdr-inspired interactive terminal workspace when Inspect is open.
pub fn draw_fullscreen_terminal_workspace(
    ctx: &Context,
    state: &mut HudState<'_>,
    actions: &mut Vec<HudAction>,
) {
    let Some(sel_id) = state.selected_agent_id.map(str::to_string) else {
        return;
    };
    let Some(agent) = state.sessions.iter().find(|a| a.id == sel_id).cloned() else {
        return;
    };

    let screen_rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(state.viewport_w, state.viewport_h));

    egui::Area::new(egui::Id::unique("fullscreen_terminal_workspace"))
        .fade_in(false)
        .fixed_pos(Pos2::ZERO)
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            // Paint crisp full-screen dark backdrop so zero 3D world clutter bleeds through.
            ui.painter()
                .rect_filled(screen_rect, CornerRadius::ZERO, CHROME_BG);

            let gutter = if state.viewport_w < 900.0 { 8.0 } else { 12.0 };
            let inner_rect = screen_rect.shrink2(Vec2::new(gutter, gutter));
            let show_sidebar =
                state.term_ui.sidebar_open && state.viewport_w >= SIDEBAR_COLLAPSE_MIN_WIDTH;

            let (sidebar_rect, main_rect) = if show_sidebar {
                let sb_w = SIDEBAR_WIDTH.min((inner_rect.width() * 0.27).max(220.0));
                let sb = Rect::from_min_size(inner_rect.min, Vec2::new(sb_w, inner_rect.height()));
                let mn = Rect::from_min_max(
                    Pos2::new(sb.right() + gutter, inner_rect.top()),
                    inner_rect.max,
                );
                (Some(sb), mn)
            } else {
                (None, inner_rect)
            };

            if let Some(sb_rect) = sidebar_rect {
                let mut sb_ui = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(sb_rect)
                        .layout(egui::Layout::top_down(egui::Align::LEFT)),
                );
                sb_ui.set_clip_rect(sb_rect);
                draw_herdr_sidebar(&mut sb_ui, sb_rect, state, &sel_id, actions);
            }

            let mut main_ui = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(main_rect)
                    .layout(egui::Layout::top_down(egui::Align::LEFT)),
            );
            main_ui.set_clip_rect(main_rect);
            draw_herdr_terminal_pane(
                &mut main_ui,
                main_rect,
                state,
                &agent,
                show_sidebar,
                actions,
            );
        });
}

fn draw_herdr_sidebar(
    ui: &mut egui::Ui,
    rect: Rect,
    state: &mut HudState<'_>,
    selected_id: &str,
    actions: &mut Vec<HudAction>,
) {
    let counts = AgentCounts::from_sessions(state.sessions);
    let w = rect.width();
    ui.spacing_mut().item_spacing.y = 0.0;

    // 1. Top bar: fixed 40px height so `[grid] MidMngmnt` & `[+]` share the exact horizontal centerline of the 40px terminal header!
    let (top_rect, _) = ui.allocate_exact_size(Vec2::new(w, 40.0), egui::Sense::hover());
    let mut top_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(top_rect)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    top_ui.spacing_mut().item_spacing.x = 8.0;
    let (icon_r, _) = top_ui.allocate_exact_size(Vec2::new(16.0, 16.0), egui::Sense::hover());
    paint_grid_icon(top_ui.painter(), icon_r, TEXT_BRIGHT);
    top_ui.label(
        RichText::new("MidMngmnt")
            .font(FontId::proportional(14.5))
            .strong()
            .color(TEXT_BRIGHT),
    );
    top_ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        if draw_icon_chrome_button(ui, Vec2::new(24.0, 24.0), "New terminal (Ctrl+Shift+N)", |p, r, col| {
            paint_plus_icon(p, r, col);
        }) {
            actions.push(HudAction::OpenSpawnModal { host: None });
        }
    });

    ui.add_space(4.0);

    // Compute filtered sessions upfront so pressing Enter in Search jumps straight to the first match!
    let query_lower = state.term_ui.search_query.trim().to_ascii_lowercase();
    let host_filter_snapshot = state.term_ui.host_filter.clone();
    let first_search_match: Option<String> = if query_lower.is_empty() {
        None
    } else {
        state
            .sessions
            .iter()
            .filter(|s| {
                host_filter_snapshot
                    .as_deref()
                    .is_none_or(|hf| hf == s.host)
            })
            .find(|s| session_matches_query(s, &query_lower))
            .map(|s| s.id.clone())
    };

    // 2. Search input pill (exact full sidebar width, r6, 1px stroke, crisp keycap badge)
    Frame::new()
        .fill(SIDEBAR_INPUT_BG)
        .stroke(Stroke::new(1.0, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.set_width((w - 20.0).max(120.0));
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let (mag_r, _) =
                    ui.allocate_exact_size(Vec2::new(13.0, 13.0), egui::Sense::hover());
                paint_search_icon(ui.painter(), mag_r, TEXT_DIM);

                let search_id = egui::Id::unique("terminal_sidebar_search");
                let hint_reserve = if state.term_ui.search_query.is_empty() {
                    108.0
                } else {
                    44.0
                };
                let edit = ui.add(
                    egui::TextEdit::singleline(&mut state.term_ui.search_query)
                        .id(search_id)
                        .frame(Frame::NONE)
                        .desired_width((w - hint_reserve).max(60.0))
                        .font(FontId::proportional(12.0))
                        .hint_text(RichText::new("Search").color(TEXT_DIM)),
                );
                if state.term_ui.focus_search_requested {
                    edit.request_focus();
                    state.term_ui.focus_search_requested = false;
                }
                if edit.gained_focus() && state.terminal_focused {
                    actions.push(HudAction::SetTerminalFocus(false));
                }
                if edit.has_focus() {
                    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        state.term_ui.search_query.clear();
                        edit.surrender_focus();
                        actions.push(HudAction::SetTerminalFocus(true));
                    } else if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        if let Some(ref target_id) = first_search_match {
                            actions.push(HudAction::InspectAgent(target_id.clone()));
                        }
                        state.term_ui.search_query.clear();
                        edit.surrender_focus();
                        actions.push(HudAction::SetTerminalFocus(true));
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if !state.term_ui.search_query.is_empty() {
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("x")
                                        .font(FontId::monospace(10.5))
                                        .color(TEXT_SECONDARY),
                                )
                                .fill(Color32::TRANSPARENT)
                                .stroke(Stroke::NONE),
                            )
                            .clicked()
                        {
                            state.term_ui.search_query.clear();
                            actions.push(HudAction::SetTerminalFocus(true));
                        }
                    } else {
                        Frame::new()
                            .fill(KEYCAP_BG)
                            .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                            .corner_radius(CornerRadius::same(4))
                            .inner_margin(Margin::symmetric(5, 1))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new("Ctrl+Shift+P")
                                        .font(FontId::monospace(9.0))
                                        .color(TEXT_DIM),
                                );
                            });
                    }
                });
            });
        });

    ui.add_space(8.0);

    // 3. Status Summary Bar (exact full sidebar width, r6, 1px stroke, unified 6px inner spacing)
    let (status_col, is_clear, status_headline) = if counts.blocked > 0 {
        (ACCENT_RED, false, format!("{} blocked", counts.blocked))
    } else if counts.working > 0 {
        (ACCENT_AMBER, false, format!("{} working", counts.working))
    } else {
        (ACCENT_GREEN, true, "All clear".to_string())
    };
    let status_sub = format!("· {} working · {} idle", counts.working, counts.idle);
    Frame::new()
        .fill(SIDEBAR_CARD_BG)
        .stroke(Stroke::new(1.0, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.set_width((w - 20.0).max(120.0));
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let (ic_r, _) =
                    ui.allocate_exact_size(Vec2::new(12.0, 12.0), egui::Sense::hover());
                if is_clear {
                    paint_check_icon(ui.painter(), ic_r, status_col);
                } else {
                    ui.painter().circle_filled(ic_r.center(), 3.6, status_col);
                }
                ui.label(
                    RichText::new(status_headline)
                        .font(FontId::proportional(11.5))
                        .strong()
                        .color(TEXT_BRIGHT),
                );
                ui.label(
                    RichText::new(status_sub)
                        .font(FontId::proportional(11.0))
                        .color(TEXT_SECONDARY),
                );
            });
        });

    ui.add_space(8.0);

    // 4. Compact Wrapping Single-Line Host Filter Chips (r6, 1px stroke, hover lift, 6px gap, exact 8px bottom gap)
    let filter_hosts = build_filter_pills(state.hosts);
    let mut rows: Vec<Vec<usize>> = Vec::new();
    let mut cur_row: Vec<usize> = Vec::new();
    let mut cur_w = 0.0f32;
    let max_row_w = (w - 2.0).max(160.0);
    for (idx, (_, label, _, _)) in filter_hosts.iter().enumerate() {
        let est_w = (label.chars().count() as f32 * 6.4) + 30.0;
        if !cur_row.is_empty() && cur_w + 6.0 + est_w > max_row_w {
            rows.push(cur_row);
            cur_row = vec![idx];
            cur_w = est_w;
        } else {
            if !cur_row.is_empty() {
                cur_w += 6.0;
            }
            cur_row.push(idx);
            cur_w += est_w;
        }
    }
    if !cur_row.is_empty() {
        rows.push(cur_row);
    }

    let num_chip_rows = rows.len();
    for (row_idx, row_indices) in rows.into_iter().enumerate() {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            for idx in row_indices {
                let (filter_key, ref label, dot_col, online) = filter_hosts[idx];
                let is_all = filter_key.is_empty();
                let is_active = if is_all {
                    state.term_ui.host_filter.is_none()
                } else {
                    state.term_ui.host_filter.as_deref() == Some(filter_key)
                };

                let chip_text_w = ui
                    .painter()
                    .layout_no_wrap(
                        label.clone(),
                        FontId::proportional(11.0),
                        TEXT_BRIGHT,
                    )
                    .size()
                    .x;
                let chip_size = Vec2::new((chip_text_w + 26.0).ceil(), 24.0);
                let (chip_rect, chip_resp) =
                    ui.allocate_exact_size(chip_size, egui::Sense::click());
                let chip_resp = chip_resp.on_hover_cursor(egui::CursorIcon::PointingHand);

                let (fill, border, text_col) = if is_active {
                    (
                        SIDEBAR_PILL_ACTIVE_BG,
                        Color32::from_rgb(84, 122, 184),
                        TEXT_BRIGHT,
                    )
                } else if chip_resp.hovered() {
                    (SIDEBAR_PILL_HOVER_BG, BORDER_CARD, TEXT_BRIGHT)
                } else {
                    (SIDEBAR_CARD_BG, BORDER_SUBTLE, TEXT_SECONDARY)
                };
                ui.painter().rect(
                    chip_rect,
                    CornerRadius::same(6),
                    fill,
                    Stroke::new(1.0, border),
                    StrokeKind::Inside,
                );
                let dot_center = Pos2::new(chip_rect.left() + 11.0, chip_rect.center().y);
                ui.painter().circle_filled(
                    dot_center,
                    2.8,
                    if online { dot_col } else { TEXT_DIM },
                );
                ui.painter().text(
                    Pos2::new(chip_rect.left() + 18.0, chip_rect.center().y),
                    Align2::LEFT_CENTER,
                    label,
                    FontId::proportional(11.0),
                    text_col,
                );

                if chip_resp.clicked() {
                    if is_all || is_active {
                        state.term_ui.host_filter = None;
                    } else {
                        state.term_ui.host_filter = Some(filter_key.to_string());
                    }
                    actions.push(HudAction::SetTerminalFocus(true));
                }
            }
        });
        if row_idx + 1 < num_chip_rows {
            ui.add_space(6.0);
        }
    }

    ui.add_space(8.0);

    // 5. Scrollable Host Cards & Terminal Rows (instant snap-to-selected across 2 frames)
    if state.term_ui.last_scrolled_agent_id.as_deref() != Some(selected_id) {
        state.term_ui.last_scrolled_agent_id = Some(selected_id.to_string());
        state.term_ui.scroll_frames_remaining = 2;
    }
    let should_scroll_to_selected = state.term_ui.scroll_frames_remaining > 0;
    if state.term_ui.scroll_frames_remaining > 0 {
        state.term_ui.scroll_frames_remaining -= 1;
    }

    let footer_h = 36.0;
    let list_h = (rect.bottom() - ui.cursor().top() - footer_h).max(80.0);
    let host_filter = state.term_ui.host_filter.clone();

    egui::ScrollArea::vertical()
        .id_salt("herdr_sidebar_sessions")
        .max_height(list_h)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.set_width(w);
            ui.spacing_mut().item_spacing.y = 0.0;
            for (h_idx, host) in state.hosts.iter().enumerate() {
                if let Some(ref f) = host_filter
                    && f != &host.name
                {
                    continue;
                }

                let host_sessions: Vec<&AgentSession> = state
                    .sessions
                    .iter()
                    .filter(|s| s.host == host.name)
                    .filter(|s| query_lower.is_empty() || session_matches_query(s, &query_lower))
                    .collect();

                if !query_lower.is_empty() && host_sessions.is_empty() {
                    continue;
                }

                let is_swarm_host = mid_core::is_swarm_host_name(&host.name);
                let (card_fill, card_border, header_accent) =
                    host_card_palette(host, is_swarm_host, h_idx);

                Frame::new()
                    .fill(card_fill)
                    .stroke(Stroke::new(1.0, card_border))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::same(8))
                    .show(ui, |ui| {
                        ui.set_width((w - 16.0).max(160.0));
                        ui.spacing_mut().item_spacing.y = 0.0;

                        // Host Card Header with crisp vector icon
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            let host_title = if is_swarm_host {
                                host.name
                                    .strip_prefix("swarm:")
                                    .unwrap_or(&host.name)
                                    .to_string()
                            } else if host.is_local {
                                format!("{} (local)", host.name)
                            } else {
                                host.name.clone()
                            };
                            let (ic_r, _) = ui
                                .allocate_exact_size(Vec2::new(13.0, 13.0), egui::Sense::hover());
                            paint_host_icon(
                                ui.painter(),
                                ic_r,
                                host.is_local,
                                is_swarm_host,
                                header_accent,
                            );
                            ui.add(
                                egui::Label::new(
                                    RichText::new(host_title)
                                        .font(FontId::proportional(12.0))
                                        .strong()
                                        .color(TEXT_BRIGHT),
                                )
                                .truncate(),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if !is_swarm_host && host.connected {
                                        if draw_text_chrome_button(
                                            ui,
                                            "+ New",
                                            20.0,
                                            10.5,
                                            &format!("Spawn new terminal on {}", host.name),
                                        ) {
                                            actions.push(HudAction::OpenSpawnModal {
                                                host: Some(host.name.clone()),
                                            });
                                        }
                                    } else {
                                        let count_txt = if !host.connected {
                                            "offline".to_string()
                                        } else {
                                            format!("{} active", host_sessions.len())
                                        };
                                        ui.label(
                                            RichText::new(count_txt)
                                                .font(FontId::proportional(10.0))
                                                .color(if host.connected {
                                                    TEXT_SUBTITLE
                                                } else {
                                                    ACCENT_RED
                                                }),
                                        );
                                    }
                                },
                            );
                        });

                        if host_sessions.is_empty() {
                            ui.add_space(6.0);
                            ui.label(
                                RichText::new("No active terminals")
                                    .font(FontId::proportional(10.5))
                                    .color(TEXT_DIM),
                            );
                        } else {
                            ui.add_space(6.0);
                            let count = host_sessions.len();
                            for (row_idx, sess) in host_sessions.into_iter().enumerate() {
                                let is_sel = sess.id == selected_id;
                                draw_sidebar_session_row(
                                    ui,
                                    sess,
                                    is_sel,
                                    is_sel && should_scroll_to_selected,
                                    actions,
                                );
                                if row_idx + 1 < count {
                                    ui.add_space(4.0);
                                }
                            }
                        }
                    });

                ui.add_space(8.0);
            }
        });

    // 6. Bottom Sidebar Footer Bar (unified 24x24 r6 1px buttons with crisp hover states)
    let footer_rect = Rect::from_min_max(
        Pos2::new(rect.left(), rect.bottom() - footer_h + 4.0),
        rect.max,
    );
    ui.painter().line_segment(
        [
            Pos2::new(footer_rect.left(), footer_rect.top()),
            Pos2::new(footer_rect.right(), footer_rect.top()),
        ],
        Stroke::new(1.0, BORDER_SUBTLE),
    );
    let mut foot_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(Rect::from_min_max(
                Pos2::new(footer_rect.left(), footer_rect.top() + 4.0),
                footer_rect.max,
            ))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    foot_ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        if draw_sidebar_toggle_button(ui, "Hide sidebar (Ctrl+Shift+B)") {
            actions.push(HudAction::ToggleSidebar);
        }

        let mode_txt = if state.adapter_status.is_live() {
            "LIVE"
        } else {
            "MOCK"
        };
        let mode_col = if state.adapter_status.is_live() {
            ACCENT_GREEN
        } else {
            ACCENT_AMBER
        };
        ui.label(
            RichText::new(mode_txt)
                .font(FontId::monospace(9.5))
                .strong()
                .color(mode_col),
        );

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            if draw_icon_chrome_button(
                ui,
                Vec2::new(24.0, 24.0),
                "Increase font size (Ctrl+=)",
                |p, r, col| paint_plus_icon(p, r, col),
            ) {
                actions.push(HudAction::SetFontSize(
                    (state.term_ui.font_size + 1.0).clamp(TERM_FONT_SIZE_MIN, TERM_FONT_SIZE_MAX),
                ));
            }

            let cur_sz = state.term_ui.font_size.round() as i32;
            let reset_btn = egui::Button::new(
                RichText::new(format!("{cur_sz}px"))
                    .font(FontId::monospace(10.0))
                    .color(TEXT_SUBTITLE),
            )
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::NONE);
            if ui
                .add(reset_btn)
                .on_hover_text("Reset font size (Ctrl+0)")
                .clicked()
            {
                actions.push(HudAction::SetFontSize(TERM_FONT_SIZE_DEFAULT));
            }

            if draw_icon_chrome_button(
                ui,
                Vec2::new(24.0, 24.0),
                "Decrease font size (Ctrl+-)",
                |p, r, col| paint_minus_icon(p, r, col),
            ) {
                actions.push(HudAction::SetFontSize(
                    (state.term_ui.font_size - 1.0).clamp(TERM_FONT_SIZE_MIN, TERM_FONT_SIZE_MAX),
                ));
            }
        });
    });
}

fn session_matches_query(s: &AgentSession, query_lower: &str) -> bool {
    s.codename.to_ascii_lowercase().contains(query_lower)
        || s.id.to_ascii_lowercase().contains(query_lower)
        || s.cwd.to_ascii_lowercase().contains(query_lower)
        || s.foreground_app.to_ascii_lowercase().contains(query_lower)
        || s.host.to_ascii_lowercase().contains(query_lower)
}

fn draw_sidebar_session_row(
    ui: &mut egui::Ui,
    sess: &AgentSession,
    is_selected: bool,
    scroll_into_view: bool,
    actions: &mut Vec<HudAction>,
) {
    let short_id = short_terminal_id(&sess.id);
    let short_path = shorten_home_path(&sess.cwd);
    let dot_col = match sess.state {
        AgentState::Working => ACCENT_AMBER,
        AgentState::Blocked => ACCENT_RED,
        AgentState::Idle => ACCENT_GREEN,
    };

    let row_id = ui.make_persistent_id(("sidebar_row_hover", &sess.id));
    let hovered = ui
        .ctx()
        .data(|d| d.get_temp::<bool>(row_id).unwrap_or(false));

    let row_fill = if is_selected {
        if sess.is_swarm() {
            Color32::from_rgb(80, 54, 136)
        } else {
            SELECTION_ROW_BG
        }
    } else if hovered {
        Color32::from_rgba_unmultiplied(255, 255, 255, 14)
    } else {
        GHOST_BTN_BG
    };
    let row_stroke = if is_selected {
        Stroke::new(
            1.0,
            if sess.is_swarm() {
                ACCENT_VIOLET
            } else {
                SELECTION_ROW_BORDER
            },
        )
    } else if hovered {
        Stroke::new(1.0, BORDER_CARD)
    } else {
        Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 11))
    };

    let (badge_fill, badge_border) = if is_selected {
        if sess.is_swarm() {
            (Color32::from_rgb(48, 30, 88), ACCENT_VIOLET)
        } else {
            (Color32::from_rgb(20, 34, 68), Color32::from_rgb(82, 126, 214))
        }
    } else {
        (Color32::from_rgb(22, 27, 36), BORDER_SUBTLE)
    };

    let resp = Frame::new()
        .fill(row_fill)
        .stroke(row_stroke)
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(8, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing = Vec2::new(6.0, 2.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let (dot_r, _) =
                    ui.allocate_exact_size(Vec2::new(8.0, 8.0), egui::Sense::hover());
                if sess.state == AgentState::Idle {
                    ui.painter().circle_stroke(
                        dot_r.center(),
                        3.2,
                        Stroke::new(1.3, if is_selected { TEXT_BRIGHT } else { dot_col }),
                    );
                } else {
                    ui.painter().circle_filled(dot_r.center(), 3.4, dot_col);
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    Frame::new()
                        .fill(badge_fill)
                        .stroke(Stroke::new(1.0, badge_border))
                        .corner_radius(CornerRadius::same(4))
                        .inner_margin(Margin::symmetric(5, 1))
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new(&short_id)
                                    .font(FontId::monospace(9.5))
                                    .strong()
                                    .color(if is_selected {
                                        TEXT_BRIGHT
                                    } else {
                                        TEXT_SECONDARY
                                    }),
                            );
                        });

                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(&sess.codename)
                                    .font(FontId::proportional(12.0))
                                    .strong()
                                    .color(if is_selected {
                                        Color32::WHITE
                                    } else {
                                        TEXT_BRIGHT
                                    }),
                            )
                            .truncate(),
                        );
                    });
                });
            });

            let sub = if !short_path.is_empty() {
                short_path
            } else {
                sess.foreground_app.clone()
            };
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                // Exact 8px spacer matching dot width so subtitle aligns pixel-for-pixel under codename!
                let _ = ui.allocate_exact_size(Vec2::new(8.0, 1.0), egui::Sense::hover());
                ui.add(
                    egui::Label::new(
                        RichText::new(sub)
                            .font(FontId::monospace(9.8))
                            .color(if is_selected {
                                Color32::from_rgb(214, 230, 255)
                            } else {
                                TEXT_SUBTITLE
                            }),
                    )
                    .truncate(),
                );
            });
        })
        .response
        .interact(egui::Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);

    ui.ctx()
        .data_mut(|d| d.insert_temp(row_id, resp.hovered()));

    if scroll_into_view {
        ui.scroll_to_rect_animation(
            resp.rect,
            Some(egui::Align::Center),
            egui::style::ScrollAnimation::none(),
        );
    }

    if resp.clicked() {
        actions.push(HudAction::InspectAgent(sess.id.clone()));
    }
}

fn draw_herdr_terminal_pane(
    ui: &mut egui::Ui,
    rect: Rect,
    state: &mut HudState<'_>,
    agent: &AgentSession,
    sidebar_visible: bool,
    actions: &mut Vec<HudAction>,
) {
    let is_swarm = agent.is_swarm();
    let card_stroke = if is_swarm {
        Stroke::new(1.0, Color32::from_rgb(94, 68, 152))
    } else if state.terminal_focused {
        Stroke::new(1.0, BORDER_FOCUSED)
    } else {
        Stroke::new(1.0, BORDER_CARD)
    };

    Frame::new()
        .fill(TERM_BG_PURE)
        .stroke(card_stroke)
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(0))
        .show(ui, |ui| {
            ui.set_min_size(rect.size());
            ui.set_max_size(rect.size());

            // 1. Slim 40px Top Header Bar inside the terminal card (all controls locked to 24px / 20px heights!)
            let header_h = 40.0;
            let (header_rect, _) =
                ui.allocate_exact_size(Vec2::new(rect.width(), header_h), egui::Sense::hover());
            ui.painter().rect_filled(
                header_rect,
                CornerRadius {
                    nw: 10,
                    ne: 10,
                    sw: 0,
                    se: 0,
                },
                TERM_HEADER_BG,
            );
            ui.painter().line_segment(
                [
                    Pos2::new(header_rect.left(), header_rect.bottom()),
                    Pos2::new(header_rect.right(), header_rect.bottom()),
                ],
                Stroke::new(1.0, BORDER_SUBTLE),
            );

            let mut hdr_ui = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(header_rect.shrink2(Vec2::new(12.0, 0.0)))
                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
            );

            hdr_ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;

                // Sidebar expand toggle when collapsed (exact 24x24)
                if !sidebar_visible && draw_sidebar_toggle_button(ui, "Show sidebar (Ctrl+Shift+B)")
                {
                    actions.push(HudAction::ToggleSidebar);
                }

                // Terminal ID pill locked to exact 24px height with hover brighten & crisp copy/check icon
                let short_id = short_terminal_id(&agent.id);
                let copied_id = state.time_secs < state.term_ui.copied_id_until;
                let base_pill_fill = if is_swarm {
                    Color32::from_rgb(92, 62, 160)
                } else {
                    Color32::from_rgb(48, 102, 212)
                };
                let hover_pill_fill = if is_swarm {
                    Color32::from_rgb(108, 76, 182)
                } else {
                    Color32::from_rgb(60, 118, 232)
                };
                let id_text_w = ui
                    .painter()
                    .layout_no_wrap(
                        short_id.clone(),
                        FontId::monospace(11.0),
                        Color32::WHITE,
                    )
                    .size()
                    .x;
                let id_size = Vec2::new((id_text_w + 32.0).ceil(), 24.0);
                let (id_rect, id_resp) = ui.allocate_exact_size(id_size, egui::Sense::click());
                let id_resp = id_resp
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text(format!("Copy terminal ID: {}", agent.id));
                let pill_fill = if id_resp.hovered() {
                    hover_pill_fill
                } else {
                    base_pill_fill
                };
                ui.painter()
                    .rect_filled(id_rect, CornerRadius::same(6), pill_fill);
                ui.painter().text(
                    Pos2::new(id_rect.left() + 8.0, id_rect.center().y),
                    Align2::LEFT_CENTER,
                    &short_id,
                    FontId::monospace(11.0),
                    Color32::WHITE,
                );
                let ic_rect = Rect::from_center_size(
                    Pos2::new(id_rect.right() - 13.0, id_rect.center().y),
                    Vec2::new(11.0, 11.0),
                );
                if copied_id {
                    paint_check_icon(ui.painter(), ic_rect, Color32::WHITE);
                } else {
                    paint_copy_icon(ui.painter(), ic_rect, Color32::from_rgb(220, 232, 255));
                }
                if id_resp.clicked() {
                    actions.push(HudAction::CopyTerminalId(agent.id.clone()));
                }

                // Status indicator dot
                let status_col = match agent.state {
                    AgentState::Working => ACCENT_AMBER,
                    AgentState::Blocked => ACCENT_RED,
                    AgentState::Idle => ACCENT_GREEN,
                };
                let (dot_r, _) =
                    ui.allocate_exact_size(Vec2::new(10.0, 10.0), egui::Sense::hover());
                if agent.state == AgentState::Idle {
                    ui.painter()
                        .circle_stroke(dot_r.center(), 3.8, Stroke::new(1.4, status_col));
                } else {
                    ui.painter().circle_filled(dot_r.center(), 4.0, status_col);
                }

                if agent.state == AgentState::Blocked {
                    draw_micro_badge(
                        ui,
                        "BLOCKED",
                        Color32::from_rgba_unmultiplied(248, 113, 113, 24),
                        ACCENT_RED,
                        ACCENT_RED,
                        true,
                    );
                } else if let Some(lbl) = state
                    .worker_sim
                    .get(&agent.id)
                    .and_then(|m| m.phase.label_short())
                {
                    let coffee = Color32::from_rgb(226, 178, 114);
                    draw_micro_badge(
                        ui,
                        lbl,
                        Color32::from_rgba_unmultiplied(226, 178, 114, 24),
                        coffee,
                        coffee,
                        true,
                    );
                }

                // Path (~/Work/...) + optional live title
                let display_path = shorten_home_path(&agent.cwd);
                let title_extra = state
                    .terminal_snapshot
                    .map(|s| s.title.trim())
                    .filter(|t| !t.is_empty() && *t != agent.cwd && *t != display_path);

                ui.add(
                    egui::Label::new(
                        RichText::new(if display_path.is_empty() {
                            agent.codename.as_str()
                        } else {
                            display_path.as_str()
                        })
                        .font(FontId::proportional(12.5))
                        .strong()
                        .color(TEXT_BRIGHT),
                    )
                    .truncate(),
                );

                if let Some(t) = title_extra {
                    ui.label(
                        RichText::new("·")
                            .font(FontId::proportional(12.0))
                            .color(TEXT_DIM),
                    );
                    let short_title: String = t.chars().take(36).collect();
                    ui.add(
                        egui::Label::new(
                            RichText::new(short_title)
                                .font(FontId::monospace(11.0))
                                .color(TEXT_SECONDARY),
                        )
                        .truncate(),
                    );
                }

                // Right-aligned metadata + painted hairline dividers + cohesive ghost `← Office` button
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;

                    if draw_office_back_button(ui) {
                        actions.push(HudAction::CloseInspect);
                    }

                    draw_header_divider(ui);

                    // Brief Copied confirmation badge on Ctrl+Shift+C / right-click copy
                    if state.time_secs < state.term_ui.copied_text_until {
                        draw_micro_badge(
                            ui,
                            "Copied",
                            Color32::from_rgba_unmultiplied(74, 222, 128, 22),
                            ACCENT_GREEN,
                            ACCENT_GREEN,
                            false,
                        );
                    }

                    // Live-stream reconnect button if live herdr-core session dropped to snapshot fallback
                    if !is_swarm
                        && state.adapter_status.is_live()
                        && state.terminal_snapshot.is_some_and(|s| !s.is_live_stream)
                    {
                        if draw_accent_chrome_button(
                            ui,
                            "Reconnect",
                            24.0,
                            Color32::from_rgba_unmultiplied(250, 204, 21, 20),
                            ACCENT_AMBER,
                            ACCENT_AMBER,
                            "Live stream dropped — click to reattach interactive PTY",
                        ) {
                            actions.push(HudAction::RefreshTerminal(agent.id.clone()));
                        }
                    }

                    // Jump-to-bottom button when scrolled up in history
                    if let Some(snap) = state.terminal_snapshot
                        && snap.scroll_offset > 0
                    {
                        if draw_accent_chrome_button(
                            ui,
                            &format!("Bottom (-{})", snap.scroll_offset),
                            24.0,
                            Color32::from_rgb(20, 32, 54),
                            ACCENT_BLUE,
                            ACCENT_BLUE,
                            "Jump to live bottom (Shift+End)",
                        ) {
                            actions.push(HudAction::ScrollTerminalToBottom);
                        }
                    }

                    // Dimensions indicator (hidden below 700px pane width so narrow headers stay spacious)
                    if rect.width() >= 700.0
                        && let Some(snap) = state.terminal_snapshot
                    {
                        ui.label(
                            RichText::new(format!("{}x{}", snap.cols, snap.rows))
                                .font(FontId::monospace(10.5))
                                .color(TEXT_DIM),
                        );
                        draw_header_divider(ui);
                    }

                    // Foreground app / Observe-only pill
                    if is_swarm {
                        draw_micro_badge(
                            ui,
                            "Observe-only swarm",
                            Color32::from_rgba_unmultiplied(176, 132, 248, 20),
                            ACCENT_VIOLET,
                            ACCENT_VIOLET,
                            false,
                        );
                    } else {
                        ui.label(
                            RichText::new(&agent.foreground_app)
                                .font(FontId::proportional(11.5))
                                .color(TEXT_SECONDARY),
                        );
                    }

                    draw_header_divider(ui);

                    let host_lbl = if is_swarm {
                        agent
                            .host
                            .strip_prefix("swarm:")
                            .unwrap_or(&agent.host)
                            .to_string()
                    } else if agent.is_local_host {
                        format!("{} · local", agent.host)
                    } else {
                        agent.host.clone()
                    };
                    ui.label(
                        RichText::new(host_lbl)
                            .font(FontId::proportional(11.5))
                            .color(TEXT_SECONDARY),
                    );
                });
            });

            // 2. Full-Height Interactive Terminal Canvas
            let canvas_rect = Rect::from_min_max(
                Pos2::new(rect.left() + 1.0, header_rect.bottom() + 1.0),
                Pos2::new(rect.right() - 1.0, rect.bottom() - 1.0),
            );
            let mut canvas_ui = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(canvas_rect)
                    .layout(egui::Layout::top_down(egui::Align::LEFT)),
            );
            canvas_ui.set_clip_rect(canvas_rect);
            draw_fullscreen_cell_grid(&mut canvas_ui, canvas_rect, state, is_swarm, actions);
        });
}

/// Full-screen, high-craft terminal cell grid renderer with dynamic PTY sizing,
/// real bold/italic font faces, gapless vector box-drawing & block elements, exact column
/// anchoring for non-ASCII glyphs, mouse drag/word/line selection, right/middle-click copy/paste,
/// accurate raw wheel scrolling, and crisp centered block cursor rendering.
fn draw_fullscreen_cell_grid(
    ui: &mut egui::Ui,
    outer_rect: Rect,
    state: &mut HudState<'_>,
    read_only: bool,
    actions: &mut Vec<HudAction>,
) {
    let pad_x = 12.0;
    let pad_y = 12.0;
    let inner_rect = Rect::from_min_max(
        Pos2::new(outer_rect.left() + pad_x, outer_rect.top() + pad_y),
        Pos2::new(outer_rect.right() - pad_x, outer_rect.bottom() - pad_y),
    );

    let font_size = state
        .term_ui
        .font_size
        .clamp(TERM_FONT_SIZE_MIN, TERM_FONT_SIZE_MAX);
    let font_regular = FontId::new(font_size, FontFamily::Monospace);
    let font_bold = FontId::new(font_size, FontFamily::Name("term_bold".into()));
    let font_italic = FontId::new(font_size, FontFamily::Name("term_italic".into()));

    let probe = ui.painter().layout_no_wrap(
        "MMMMMMMMMM".to_string(),
        font_regular.clone(),
        Color32::WHITE,
    );
    let cell_w = (probe.size().x / 10.0).max(5.0);
    let glyph_h = probe.size().y.max(10.0);
    let cell_h = (glyph_h * 1.12).max(12.0);
    let glyph_y_offset = ((cell_h - glyph_h) * 0.5).max(0.0);

    let target_cols = ((inner_rect.width() / cell_w).floor() as usize).clamp(32, 320);
    let target_rows = ((inner_rect.height() / cell_h).floor() as usize).clamp(10, 140);

    if (target_cols, target_rows) != state.term_ui.last_reported_grid {
        state.term_ui.last_reported_grid = (target_cols, target_rows);
        actions.push(HudAction::ResizeTerminal {
            cols: target_cols,
            rows: target_rows,
        });
    }

    let (_, resp) = ui.allocate_exact_size(outer_rect.size(), egui::Sense::click_and_drag());
    let painter = ui.painter_at(outer_rect);

    let Some(snap) = state.terminal_snapshot else {
        painter.rect_filled(outer_rect, CornerRadius::ZERO, TERM_BG_PURE);
        painter.text(
            inner_rect.center(),
            Align2::CENTER_CENTER,
            if read_only {
                "Loading Antigravity swarm feed..."
            } else {
                "Connecting to terminal..."
            },
            font_regular,
            TEXT_DIM,
        );
        return;
    };

    let default_bg_c = rgb_to_color32(snap.default_bg);
    painter.rect_filled(
        outer_rect,
        CornerRadius {
            nw: 0,
            ne: 0,
            sw: 9,
            se: 9,
        },
        default_bg_c,
    );

    let cols = snap.cols.max(1);
    let visible_rows = snap.lines.len().min(target_rows.max(snap.rows));
    let base_abs_line = snap.max_scroll_offset.saturating_sub(snap.scroll_offset);

    let pos_to_grid = |p: Pos2| -> GridPoint {
        let rel_x = (p.x - inner_rect.left()).max(0.0);
        let rel_y = (p.y - inner_rect.top()).max(0.0);
        let col = ((rel_x / cell_w).floor() as usize).min(cols.saturating_sub(1));
        let row = ((rel_y / cell_h).floor() as usize).min(visible_rows.saturating_sub(1));
        GridPoint {
            col,
            abs_line: base_abs_line + row,
        }
    };

    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Text);
    }

    if resp.drag_started_by(egui::PointerButton::Primary)
        && let Some(pos) = resp.interact_pointer_pos()
    {
        if !read_only {
            actions.push(HudAction::SetTerminalFocus(true));
        }
        let pt = pos_to_grid(pos);
        state.term_ui.selection = Some(TerminalSelection {
            anchor: pt,
            focus: pt,
            active_drag: true,
        });
    } else if resp.dragged_by(egui::PointerButton::Primary)
        && let Some(pos) = resp.interact_pointer_pos()
        && let Some(sel) = state.term_ui.selection.as_mut()
        && sel.active_drag
    {
        sel.focus = pos_to_grid(pos);
    } else if resp.drag_stopped_by(egui::PointerButton::Primary)
        && let Some(sel) = state.term_ui.selection.as_mut()
    {
        sel.active_drag = false;
        if sel.anchor == sel.focus {
            state.term_ui.selection = None;
        } else {
            // Populate Linux PRIMARY selection on drag release (standard X11/Wayland terminal UX).
            let finished_sel = *sel;
            if let Some(txt) = extract_selected_text(snap, finished_sel) {
                copy_to_clipboard(&txt, true);
            }
        }
    }

    if resp.clicked_by(egui::PointerButton::Primary)
        && let Some(pos) = resp.interact_pointer_pos()
    {
        if !read_only {
            actions.push(HudAction::SetTerminalFocus(true));
        }
        let pt = pos_to_grid(pos);
        let dt_click = state.time_secs - state.term_ui.last_click_time;
        let same_cell = state
            .term_ui
            .last_click_pos
            .is_some_and(|prev| prev.abs_line == pt.abs_line && prev.col.abs_diff(pt.col) <= 1);
        if dt_click < 0.38 && same_cell {
            state.term_ui.click_streak = (state.term_ui.click_streak % 3) + 1;
        } else {
            state.term_ui.click_streak = 1;
        }
        state.term_ui.last_click_time = state.time_secs;
        state.term_ui.last_click_pos = Some(pt);

        match state.term_ui.click_streak {
            2 => {
                let row_idx = pt.abs_line.saturating_sub(base_abs_line);
                if let Some(row) = snap.lines.get(row_idx) {
                    let (w_start, w_end) = word_bounds_in_row(row, pt.col);
                    let sel = TerminalSelection {
                        anchor: GridPoint {
                            col: w_start,
                            abs_line: pt.abs_line,
                        },
                        focus: GridPoint {
                            col: w_end,
                            abs_line: pt.abs_line,
                        },
                        active_drag: false,
                    };
                    state.term_ui.selection = Some(sel);
                    if let Some(txt) = extract_selected_text(snap, sel) {
                        copy_to_clipboard(&txt, true);
                    }
                }
            }
            3 => {
                let sel = TerminalSelection {
                    anchor: GridPoint {
                        col: 0,
                        abs_line: pt.abs_line,
                    },
                    focus: GridPoint {
                        col: cols.saturating_sub(1),
                        abs_line: pt.abs_line,
                    },
                    active_drag: false,
                };
                state.term_ui.selection = Some(sel);
                if let Some(txt) = extract_selected_text(snap, sel) {
                    copy_to_clipboard(&txt, true);
                }
            }
            _ => {
                state.term_ui.selection = None;
            }
        }
    }

    // Right click: copy if text selected, otherwise paste from CLIPBOARD.
    if resp.secondary_clicked() {
        if let Some(sel) = state.term_ui.selection
            && !sel.is_empty()
        {
            actions.push(HudAction::CopySelection);
            state.term_ui.selection = None;
        } else if !read_only {
            actions.push(HudAction::SetTerminalFocus(true));
            actions.push(HudAction::PasteClipboard { primary: false });
        }
    }

    // Middle click: paste from Linux PRIMARY selection (with CLIPBOARD fallback).
    if resp.middle_clicked() && !read_only {
        actions.push(HudAction::SetTerminalFocus(true));
        actions.push(HudAction::PasteClipboard { primary: true });
    }

    // Mouse wheel: read exact unsmoothed `Event::MouseWheel` deltas (NOT `smooth_scroll_delta.y`)
    // so 1 wheel notch scrolls cleanly by 3 lines instead of decaying across 8 frames!
    if resp.hovered() {
        let raw_y: f32 = ui.input(|i| {
            i.events
                .iter()
                .filter_map(|ev| match ev {
                    egui::Event::MouseWheel { delta, .. } => Some(delta.y),
                    _ => None,
                })
                .sum()
        });
        if raw_y.abs() > 0.01 {
            let steps = (raw_y.abs().round() as i32).clamp(1, 5);
            let lines_delta = if raw_y > 0.0 { steps * 3 } else { -(steps * 3) };
            if snap.is_alt_screen && !read_only {
                let seq_one: &[u8] = if raw_y > 0.0 {
                    if snap.application_cursor_keys {
                        b"\x1bOA"
                    } else {
                        b"\x1b[A"
                    }
                } else if snap.application_cursor_keys {
                    b"\x1bOB"
                } else {
                    b"\x1b[B"
                };
                let mut buf = Vec::with_capacity(seq_one.len() * (steps as usize) * 3);
                for _ in 0..(steps * 3) {
                    buf.extend_from_slice(seq_one);
                }
                actions.push(HudAction::SendRawTerminalBytes(buf));
            } else {
                actions.push(HudAction::ScrollTerminal(lines_delta));
            }
        }
    }

    let selection = state.term_ui.selection;
    let (cur_col, cur_row, cur_vis) = snap.cursor;
    let typing_recently = (state.time_secs - state.term_ui.last_input_time) < 0.55;
    let cursor_blink_on = typing_recently || ((state.time_secs * 2.1).sin() >= -0.2);

    for (draw_r, row) in snap.lines.iter().take(visible_rows).enumerate() {
        let abs_line = base_abs_line + draw_r;
        let y = inner_rect.top() + draw_r as f32 * cell_h;
        let glyph_y = y + glyph_y_offset;

        // Pass 1: Non-default cell background rectangles (merged into contiguous spans).
        let row_cols = row.len().min(cols);
        let mut c = 0usize;
        while c < row_cols {
            let (_, bg) = row[c].effective_colors();
            if bg == snap.default_bg {
                c += 1;
                continue;
            }
            let start_c = c;
            while c < row_cols && row[c].effective_colors().1 == bg {
                c += 1;
            }
            let bg_rect = Rect::from_min_size(
                Pos2::new(inner_rect.left() + start_c as f32 * cell_w, y),
                Vec2::new((c - start_c) as f32 * cell_w + 0.6, cell_h + 0.6),
            );
            painter.rect_filled(bg_rect, CornerRadius::ZERO, rgb_to_color32(bg));
        }

        // Pass 1b: Mouse selection highlight overlay on this row.
        if let Some(sel) = selection
            && !sel.is_empty()
        {
            let mut sc = 0usize;
            while sc < cols {
                if !sel.contains(sc, abs_line) {
                    sc += 1;
                    continue;
                }
                let run_s = sc;
                while sc < cols && sel.contains(sc, abs_line) {
                    sc += 1;
                }
                let sel_rect = Rect::from_min_size(
                    Pos2::new(inner_rect.left() + run_s as f32 * cell_w, y),
                    Vec2::new((sc - run_s) as f32 * cell_w + 0.5, cell_h + 0.5),
                );
                painter.rect_filled(sel_rect, CornerRadius::ZERO, TEXT_SELECT_BG);
            }
        }

        // Pass 2: Contiguous ASCII text runs + gapless vector box-drawing/blocks + exact-column non-ASCII glyphs.
        let mut run_start = 0usize;
        let mut run_text = String::new();
        let mut run_fg = Color32::TRANSPARENT;
        let mut run_bold = false;
        let mut run_italic = false;
        let mut run_underline = false;
        let mut run_strike = false;

        let flush_run = |painter: &egui::Painter,
                         start_col: usize,
                         text: &mut String,
                         fg: Color32,
                         bold: bool,
                         italic: bool,
                         underline: bool,
                         strike: bool| {
            if text.is_empty() {
                return;
            }
            let x = inner_rect.left() + start_col as f32 * cell_w;
            let fid = if bold {
                font_bold.clone()
            } else if italic {
                font_italic.clone()
            } else {
                font_regular.clone()
            };
            let draw_col = if bold { brighten_color(fg) } else { fg };
            painter.text(
                Pos2::new(x, glyph_y),
                Align2::LEFT_TOP,
                text.as_str(),
                fid,
                draw_col,
            );

            let run_w = text.chars().count() as f32 * cell_w;
            if underline {
                let uy = y + cell_h - 1.8;
                painter.line_segment(
                    [Pos2::new(x, uy), Pos2::new(x + run_w, uy)],
                    Stroke::new(1.0, draw_col),
                );
            }
            if strike {
                let sy = y + cell_h * 0.52;
                painter.line_segment(
                    [Pos2::new(x, sy), Pos2::new(x + run_w, sy)],
                    Stroke::new(1.0, draw_col),
                );
            }
            text.clear();
        };

        for (col_idx, cell) in row.iter().take(cols).enumerate() {
            if cell.wide_continuation {
                flush_run(
                    &painter,
                    run_start,
                    &mut run_text,
                    run_fg,
                    run_bold,
                    run_italic,
                    run_underline,
                    run_strike,
                );
                continue;
            }
            let (fg_rgb, _) = cell.effective_colors();
            let fg_c = rgb_to_color32(fg_rgb);
            let is_blank = cell.ch == ' ' && !cell.underline && !cell.strikethrough;

            if is_blank {
                flush_run(
                    &painter,
                    run_start,
                    &mut run_text,
                    run_fg,
                    run_bold,
                    run_italic,
                    run_underline,
                    run_strike,
                );
                continue;
            }

            // Paint common box-drawing & block elements as gapless vector strokes spanning exact cell_w x cell_h!
            let cell_rect = Rect::from_min_size(
                Pos2::new(inner_rect.left() + col_idx as f32 * cell_w, y),
                Vec2::new(cell_w, cell_h),
            );
            let draw_col = if cell.bold {
                brighten_color(fg_c)
            } else {
                fg_c
            };
            if paint_box_or_block_glyph(&painter, cell.ch, cell_rect, draw_col) {
                flush_run(
                    &painter,
                    run_start,
                    &mut run_text,
                    run_fg,
                    run_bold,
                    run_italic,
                    run_underline,
                    run_strike,
                );
                continue;
            }

            // Anchor non-ASCII glyphs (Nerd icons, bullets, spinners, emojis) at exact cell_x so
            // subsequent columns never drift!
            if !cell.ch.is_ascii() {
                flush_run(
                    &painter,
                    run_start,
                    &mut run_text,
                    run_fg,
                    run_bold,
                    run_italic,
                    run_underline,
                    run_strike,
                );
                let fid = if cell.bold {
                    font_bold.clone()
                } else if cell.italic {
                    font_italic.clone()
                } else {
                    font_regular.clone()
                };
                let mut tmp = [0u8; 4];
                let s = cell.ch.encode_utf8(&mut tmp);
                painter.text(
                    Pos2::new(cell_rect.left(), glyph_y),
                    Align2::LEFT_TOP,
                    s,
                    fid,
                    draw_col,
                );
                if cell.underline {
                    let uy = y + cell_h - 1.8;
                    painter.line_segment(
                        [
                            Pos2::new(cell_rect.left(), uy),
                            Pos2::new(cell_rect.right(), uy),
                        ],
                        Stroke::new(1.0, draw_col),
                    );
                }
                continue;
            }

            if run_text.is_empty() {
                run_start = col_idx;
                run_fg = fg_c;
                run_bold = cell.bold;
                run_italic = cell.italic;
                run_underline = cell.underline;
                run_strike = cell.strikethrough;
                run_text.push(cell.ch);
            } else if fg_c == run_fg
                && cell.bold == run_bold
                && cell.italic == run_italic
                && cell.underline == run_underline
                && cell.strikethrough == run_strike
            {
                run_text.push(cell.ch);
            } else {
                flush_run(
                    &painter,
                    run_start,
                    &mut run_text,
                    run_fg,
                    run_bold,
                    run_italic,
                    run_underline,
                    run_strike,
                );
                run_start = col_idx;
                run_fg = fg_c;
                run_bold = cell.bold;
                run_italic = cell.italic;
                run_underline = cell.underline;
                run_strike = cell.strikethrough;
                run_text.push(cell.ch);
            }
        }
        flush_run(
            &painter,
            run_start,
            &mut run_text,
            run_fg,
            run_bold,
            run_italic,
            run_underline,
            run_strike,
        );

        // Pass 3: Crisp terminal block cursor aligned cleanly with text baseline
        if !read_only
            && snap.scroll_offset == 0
            && cur_vis
            && draw_r == cur_row
            && cur_col < cols
        {
            let cx = inner_rect.left() + cur_col as f32 * cell_w;
            let cur_rect = Rect::from_min_size(
                Pos2::new(cx, glyph_y),
                Vec2::new(cell_w, glyph_h),
            );
            if state.terminal_focused {
                if cursor_blink_on {
                    painter.rect_filled(cur_rect, CornerRadius::ZERO, TEXT_BRIGHT);
                    if let Some(cell) = row.get(cur_col)
                        && cell.ch != ' '
                        && !cell.wide_continuation
                    {
                        painter.text(
                            Pos2::new(cx, glyph_y),
                            Align2::LEFT_TOP,
                            cell.ch.to_string(),
                            if cell.bold {
                                font_bold.clone()
                            } else {
                                font_regular.clone()
                            },
                            TERM_BG_PURE,
                        );
                    }
                }
            } else {
                painter.rect_stroke(
                    cur_rect,
                    CornerRadius::ZERO,
                    Stroke::new(1.2, Color32::from_rgba_unmultiplied(200, 214, 230, 175)),
                    StrokeKind::Inside,
                );
            }
        }
    }

    // Subtle right-edge scrollback thumb when scrollback history exists.
    if snap.max_scroll_offset > 0 {
        let track_top = outer_rect.top() + 8.0;
        let track_h = (outer_rect.height() - 16.0).max(24.0);
        let frac = 1.0 - (snap.scroll_offset as f32 / snap.max_scroll_offset as f32);
        let ratio = (visible_rows as f32 / (visible_rows + snap.max_scroll_offset) as f32)
            .clamp(0.06, 0.45);
        let thumb_h = (track_h * ratio).max(24.0);
        let thumb_y = track_top + frac * (track_h - thumb_h);
        let bar = Rect::from_min_size(
            Pos2::new(outer_rect.right() - 7.0, thumb_y),
            Vec2::new(3.0, thumb_h),
        );
        painter.rect_filled(
            bar,
            CornerRadius::same(2),
            Color32::from_rgba_unmultiplied(
                156,
                174,
                198,
                if snap.scroll_offset > 0 { 190 } else { 85 },
            ),
        );
    }
}

/// Paint box-drawing and block-element characters as crisp gapless vector geometry filling exact
/// `cell_rect` bounds so TUI borders (`Claude Code`, `Neovim`, `tmux`, swarm banners) connect cleanly.
fn paint_box_or_block_glyph(
    painter: &egui::Painter,
    ch: char,
    r: Rect,
    color: Color32,
) -> bool {
    let cx = r.center().x;
    let cy = r.center().y;
    let st = Stroke::new(1.15, color);
    let st_heavy = Stroke::new(2.0, color);

    match ch {
        '─' => {
            painter.line_segment([Pos2::new(r.left(), cy), Pos2::new(r.right(), cy)], st);
        }
        '━' => {
            painter.line_segment([Pos2::new(r.left(), cy), Pos2::new(r.right(), cy)], st_heavy);
        }
        '│' => {
            painter.line_segment([Pos2::new(cx, r.top()), Pos2::new(cx, r.bottom())], st);
        }
        '┃' => {
            painter.line_segment([Pos2::new(cx, r.top()), Pos2::new(cx, r.bottom())], st_heavy);
        }
        '┌' | '╭' => {
            painter.line_segment([Pos2::new(cx, cy), Pos2::new(r.right(), cy)], st);
            painter.line_segment([Pos2::new(cx, cy), Pos2::new(cx, r.bottom())], st);
        }
        '┐' | '╮' => {
            painter.line_segment([Pos2::new(r.left(), cy), Pos2::new(cx, cy)], st);
            painter.line_segment([Pos2::new(cx, cy), Pos2::new(cx, r.bottom())], st);
        }
        '└' | '╰' => {
            painter.line_segment([Pos2::new(cx, r.top()), Pos2::new(cx, cy)], st);
            painter.line_segment([Pos2::new(cx, cy), Pos2::new(r.right(), cy)], st);
        }
        '┘' | '╯' => {
            painter.line_segment([Pos2::new(cx, r.top()), Pos2::new(cx, cy)], st);
            painter.line_segment([Pos2::new(r.left(), cy), Pos2::new(cx, cy)], st);
        }
        '├' => {
            painter.line_segment([Pos2::new(cx, r.top()), Pos2::new(cx, r.bottom())], st);
            painter.line_segment([Pos2::new(cx, cy), Pos2::new(r.right(), cy)], st);
        }
        '┤' => {
            painter.line_segment([Pos2::new(cx, r.top()), Pos2::new(cx, r.bottom())], st);
            painter.line_segment([Pos2::new(r.left(), cy), Pos2::new(cx, cy)], st);
        }
        '┬' => {
            painter.line_segment([Pos2::new(r.left(), cy), Pos2::new(r.right(), cy)], st);
            painter.line_segment([Pos2::new(cx, cy), Pos2::new(cx, r.bottom())], st);
        }
        '┴' => {
            painter.line_segment([Pos2::new(r.left(), cy), Pos2::new(r.right(), cy)], st);
            painter.line_segment([Pos2::new(cx, r.top()), Pos2::new(cx, cy)], st);
        }
        '┼' => {
            painter.line_segment([Pos2::new(r.left(), cy), Pos2::new(r.right(), cy)], st);
            painter.line_segment([Pos2::new(cx, r.top()), Pos2::new(cx, r.bottom())], st);
        }
        '█' => {
            painter.rect_filled(r.expand(0.3), CornerRadius::ZERO, color);
        }
        '▀' => {
            let top = Rect::from_min_max(r.min, Pos2::new(r.right() + 0.3, cy));
            painter.rect_filled(top, CornerRadius::ZERO, color);
        }
        '▄' => {
            let bot = Rect::from_min_max(Pos2::new(r.left(), cy), Pos2::new(r.right() + 0.3, r.bottom() + 0.3));
            painter.rect_filled(bot, CornerRadius::ZERO, color);
        }
        '▌' => {
            let left = Rect::from_min_max(r.min, Pos2::new(cx, r.bottom() + 0.3));
            painter.rect_filled(left, CornerRadius::ZERO, color);
        }
        '▐' => {
            let right = Rect::from_min_max(Pos2::new(cx, r.top()), Pos2::new(r.right() + 0.3, r.bottom() + 0.3));
            painter.rect_filled(right, CornerRadius::ZERO, color);
        }
        _ => return false,
    }
    true
}

// --- Crisp Vector UI Icons (Lucide/herdr-style, zero font/tofu dependency) ---

fn paint_grid_icon(painter: &egui::Painter, rect: Rect, color: Color32) {
    let r = rect.shrink(1.5);
    let gap = 2.0;
    let cw = (r.width() - gap) * 0.5;
    let ch = (r.height() - gap) * 0.5;
    let st = Stroke::new(1.3, color);
    for row in 0..2 {
        for col in 0..2 {
            let cell = Rect::from_min_size(
                Pos2::new(
                    r.left() + col as f32 * (cw + gap),
                    r.top() + row as f32 * (ch + gap),
                ),
                Vec2::new(cw, ch),
            );
            painter.rect_stroke(cell, CornerRadius::same(1), st, StrokeKind::Inside);
        }
    }
}

fn paint_arrow_left_icon(painter: &egui::Painter, rect: Rect, color: Color32) {
    let c = rect.center();
    let st = Stroke::new(1.25, color);
    let left = rect.left() + 1.5;
    let right = rect.right() - 1.5;
    painter.line_segment([Pos2::new(left, c.y), Pos2::new(right, c.y)], st);
    painter.line_segment(
        [Pos2::new(left + 3.4, c.y - 3.2), Pos2::new(left, c.y)],
        st,
    );
    painter.line_segment(
        [Pos2::new(left + 3.4, c.y + 3.2), Pos2::new(left, c.y)],
        st,
    );
}

fn paint_plus_icon(painter: &egui::Painter, rect: Rect, color: Color32) {
    let c = rect.center();
    let half = (rect.width().min(rect.height()) * 0.24).max(3.5);
    let st = Stroke::new(1.4, color);
    painter.line_segment([Pos2::new(c.x - half, c.y), Pos2::new(c.x + half, c.y)], st);
    painter.line_segment([Pos2::new(c.x, c.y - half), Pos2::new(c.x, c.y + half)], st);
}

fn paint_minus_icon(painter: &egui::Painter, rect: Rect, color: Color32) {
    let c = rect.center();
    let half = (rect.width().min(rect.height()) * 0.24).max(3.5);
    let st = Stroke::new(1.4, color);
    painter.line_segment([Pos2::new(c.x - half, c.y), Pos2::new(c.x + half, c.y)], st);
}

fn paint_search_icon(painter: &egui::Painter, rect: Rect, color: Color32) {
    let st = Stroke::new(1.3, color);
    let center = Pos2::new(rect.left() + rect.width() * 0.42, rect.top() + rect.height() * 0.42);
    let rad = (rect.width() * 0.30).max(2.5);
    painter.circle_stroke(center, rad, st);
    let d = rad * 0.72;
    painter.line_segment(
        [
            Pos2::new(center.x + d, center.y + d),
            Pos2::new(rect.right() - 1.5, rect.bottom() - 1.5),
        ],
        st,
    );
}

fn paint_copy_icon(painter: &egui::Painter, rect: Rect, color: Color32) {
    let st = Stroke::new(1.15, color);
    let front = Rect::from_min_size(
        Pos2::new(rect.left() + 3.0, rect.top() + 3.0),
        Vec2::new(rect.width() - 3.5, rect.height() - 3.5),
    );
    painter.rect_stroke(front, CornerRadius::same(1), st, StrokeKind::Inside);
    // Back overlapping corner
    let bx0 = rect.left() + 0.5;
    let by0 = rect.top() + 0.5;
    let bx1 = rect.right() - 3.5;
    let by1 = rect.bottom() - 3.5;
    painter.line_segment([Pos2::new(bx0, by0), Pos2::new(bx1, by0)], st);
    painter.line_segment([Pos2::new(bx0, by0), Pos2::new(bx0, by1)], st);
}

fn paint_check_icon(painter: &egui::Painter, rect: Rect, color: Color32) {
    let st = Stroke::new(1.6, color);
    let p0 = Pos2::new(rect.left() + 1.5, rect.center().y + 0.3);
    let p1 = Pos2::new(rect.left() + rect.width() * 0.42, rect.bottom() - 2.2);
    let p2 = Pos2::new(rect.right() - 1.2, rect.top() + 2.2);
    painter.line_segment([p0, p1], st);
    painter.line_segment([p1, p2], st);
}

fn paint_sidebar_icon(painter: &egui::Painter, rect: Rect, color: Color32) {
    let r = rect.shrink(1.5);
    let st = Stroke::new(1.25, color);
    painter.rect_stroke(r, CornerRadius::same(2), st, StrokeKind::Inside);
    let split_x = r.left() + r.width() * 0.36;
    painter.line_segment([Pos2::new(split_x, r.top()), Pos2::new(split_x, r.bottom())], st);
}

fn paint_host_icon(
    painter: &egui::Painter,
    rect: Rect,
    is_local: bool,
    is_swarm: bool,
    color: Color32,
) {
    let st = Stroke::new(1.25, color);
    if is_swarm {
        // Crisp 4-point diamond/sparkle for Antigravity Swarm
        let c = rect.center();
        let rx = rect.width() * 0.38;
        let ry = rect.height() * 0.38;
        let pts = vec![
            Pos2::new(c.x, c.y - ry),
            Pos2::new(c.x + rx, c.y),
            Pos2::new(c.x, c.y + ry),
            Pos2::new(c.x - rx, c.y),
        ];
        painter.add(egui::Shape::convex_polygon(
            pts,
            Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 60),
            st,
        ));
    } else if is_local {
        // Crisp monitor icon
        let scr = Rect::from_min_max(
            Pos2::new(rect.left() + 1.0, rect.top() + 1.5),
            Pos2::new(rect.right() - 1.0, rect.bottom() - 3.5),
        );
        painter.rect_stroke(scr, CornerRadius::same(1), st, StrokeKind::Inside);
        let cx = rect.center().x;
        painter.line_segment(
            [Pos2::new(cx, scr.bottom()), Pos2::new(cx, rect.bottom() - 1.2)],
            st,
        );
        painter.line_segment(
            [
                Pos2::new(cx - 3.0, rect.bottom() - 1.2),
                Pos2::new(cx + 3.0, rect.bottom() - 1.2),
            ],
            st,
        );
    } else {
        // Crisp stacked server icon
        let top_box = Rect::from_min_max(
            Pos2::new(rect.left() + 1.2, rect.top() + 1.5),
            Pos2::new(rect.right() - 1.2, rect.center().y - 0.6),
        );
        let bot_box = Rect::from_min_max(
            Pos2::new(rect.left() + 1.2, rect.center().y + 0.8),
            Pos2::new(rect.right() - 1.2, rect.bottom() - 1.5),
        );
        painter.rect_stroke(top_box, CornerRadius::same(1), st, StrokeKind::Inside);
        painter.rect_stroke(bot_box, CornerRadius::same(1), st, StrokeKind::Inside);
    }
}

/// Shared unified chrome button states (rest / hover / pressed) for all 24px / 20px toolbar buttons.
fn chrome_button_colors(hovered: bool, pressed: bool) -> (Color32, Color32, Color32) {
    if pressed {
        (SIDEBAR_PILL_ACTIVE_BG, BORDER_FOCUSED, TEXT_BRIGHT)
    } else if hovered {
        (SIDEBAR_PILL_HOVER_BG, BORDER_CARD, TEXT_BRIGHT)
    } else {
        (GHOST_BTN_BG, BORDER_SUBTLE, TEXT_SECONDARY)
    }
}

fn draw_icon_chrome_button(
    ui: &mut egui::Ui,
    size: Vec2,
    tooltip: &str,
    paint_icon: impl FnOnce(&egui::Painter, Rect, Color32),
) -> bool {
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    let resp = resp
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(tooltip);
    let (fill, border, fg) = chrome_button_colors(resp.hovered(), resp.is_pointer_button_down_on());
    ui.painter().rect(
        rect,
        CornerRadius::same(6),
        fill,
        Stroke::new(1.0, border),
        StrokeKind::Inside,
    );
    paint_icon(ui.painter(), rect, fg);
    resp.clicked()
}

fn draw_text_chrome_button(
    ui: &mut egui::Ui,
    label: &str,
    height: f32,
    font_size: f32,
    tooltip: &str,
) -> bool {
    let text_w = ui
        .painter()
        .layout_no_wrap(label.to_string(), FontId::proportional(font_size), TEXT_BRIGHT)
        .size()
        .x;
    let size = Vec2::new((text_w + 14.0).ceil().max(40.0), height);
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    let resp = resp
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(tooltip);
    let (fill, border, fg) = chrome_button_colors(resp.hovered(), resp.is_pointer_button_down_on());
    ui.painter().rect(
        rect,
        CornerRadius::same(6),
        fill,
        Stroke::new(1.0, border),
        StrokeKind::Inside,
    );
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(font_size),
        fg,
    );
    resp.clicked()
}

fn draw_accent_chrome_button(
    ui: &mut egui::Ui,
    label: &str,
    height: f32,
    fill: Color32,
    border: Color32,
    fg: Color32,
    tooltip: &str,
) -> bool {
    let text_w = ui
        .painter()
        .layout_no_wrap(label.to_string(), FontId::proportional(10.5), fg)
        .size()
        .x;
    let size = Vec2::new((text_w + 16.0).ceil(), height);
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    let resp = resp
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(tooltip);
    let draw_fill = if resp.hovered() {
        brighten_color(fill)
    } else {
        fill
    };
    ui.painter().rect(
        rect,
        CornerRadius::same(6),
        draw_fill,
        Stroke::new(1.0, border),
        StrokeKind::Inside,
    );
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(10.5),
        fg,
    );
    resp.clicked()
}

/// Cohesive 24px ghost-chrome `<- Office` button matching every other toolbar control.
fn draw_office_back_button(ui: &mut egui::Ui) -> bool {
    let label = "Office";
    let text_w = ui
        .painter()
        .layout_no_wrap(label.to_string(), FontId::proportional(11.5), TEXT_BRIGHT)
        .size()
        .x;
    // 8px left pad + 11px arrow + 5px gap + text_w + 8px right pad
    let size = Vec2::new((text_w + 32.0).ceil(), 24.0);
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    let resp = resp
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text("Return to 3D Office (Ctrl+Shift+O or Ctrl+Shift+Esc)");
    let (fill, border, fg) = chrome_button_colors(resp.hovered(), resp.is_pointer_button_down_on());
    ui.painter().rect(
        rect,
        CornerRadius::same(6),
        fill,
        Stroke::new(1.0, border),
        StrokeKind::Inside,
    );
    let arrow_rect = Rect::from_center_size(
        Pos2::new(rect.left() + 8.0 + 5.5, rect.center().y),
        Vec2::new(11.0, 11.0),
    );
    paint_arrow_left_icon(ui.painter(), arrow_rect, fg);
    ui.painter().text(
        Pos2::new(rect.left() + 8.0 + 11.0 + 5.0, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        FontId::proportional(11.5),
        fg,
    );
    resp.clicked()
}

/// Crisp 1px x 12px painted vertical hairline divider for the terminal header.
fn draw_header_divider(ui: &mut egui::Ui) {
    let (r, _) = ui.allocate_exact_size(Vec2::new(1.0, 12.0), egui::Sense::hover());
    ui.painter().line_segment(
        [Pos2::new(r.center().x, r.top()), Pos2::new(r.center().x, r.bottom())],
        Stroke::new(1.0, BORDER_SUBTLE),
    );
}

/// Unified 20px micro status/info badge (`BLOCKED`, `Observe-only swarm`, `Copied`).
fn draw_micro_badge(
    ui: &mut egui::Ui,
    label: &str,
    fill: Color32,
    border: Color32,
    fg: Color32,
    mono: bool,
) {
    let font = if mono {
        FontId::monospace(9.5)
    } else {
        FontId::proportional(10.5)
    };
    let text_w = ui
        .painter()
        .layout_no_wrap(label.to_string(), font.clone(), fg)
        .size()
        .x;
    let size = Vec2::new((text_w + 12.0).ceil(), 20.0);
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    ui.painter().rect(
        rect,
        CornerRadius::same(4),
        fill,
        Stroke::new(1.0, border),
        StrokeKind::Inside,
    );
    ui.painter()
        .text(rect.center(), Align2::CENTER_CENTER, label, font, fg);
}

fn draw_sidebar_toggle_button(ui: &mut egui::Ui, tooltip: &str) -> bool {
    draw_icon_chrome_button(ui, Vec2::new(24.0, 24.0), tooltip, |p, r, col| {
        paint_sidebar_icon(p, r.shrink(3.5), col);
    })
}

fn word_bounds_in_row(row: &[Cell], col: usize) -> (usize, usize) {
    if row.is_empty() {
        return (0, 0);
    }
    let col = col.min(row.len() - 1);
    let is_word = |ch: char| -> bool {
        ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.' | '/' | ':' | '~' | '@' | '+')
    };
    let target_word = is_word(row[col].ch);
    let mut start = col;
    while start > 0 && is_word(row[start - 1].ch) == target_word {
        start -= 1;
    }
    let mut end = col;
    while end + 1 < row.len() && is_word(row[end + 1].ch) == target_word {
        end += 1;
    }
    (start, end)
}

fn build_filter_pills(hosts: &[HostInfo]) -> Vec<(&str, String, Color32, bool)> {
    let mut out = vec![("", "All".to_string(), ACCENT_BLUE, true)];
    for (idx, h) in hosts.iter().enumerate() {
        let is_swarm = mid_core::is_swarm_host_name(&h.name);
        let label = if is_swarm {
            "Swarm".to_string()
        } else {
            h.name.clone()
        };
        let col = if is_swarm {
            ACCENT_VIOLET
        } else if h.is_local {
            ACCENT_BLUE
        } else if idx % 2 == 1 {
            ACCENT_GREEN
        } else {
            ACCENT_AMBER
        };
        out.push((h.name.as_str(), label, col, h.connected));
    }
    out
}

fn host_card_palette(host: &HostInfo, is_swarm: bool, idx: usize) -> (Color32, Color32, Color32) {
    if is_swarm {
        (
            Color32::from_rgb(18, 15, 28),
            Color32::from_rgb(66, 48, 108),
            ACCENT_VIOLET,
        )
    } else if host.is_local {
        (
            Color32::from_rgb(13, 19, 30),
            Color32::from_rgb(41, 66, 110),
            ACCENT_BLUE,
        )
    } else if !host.connected {
        (
            Color32::from_rgb(16, 17, 21),
            Color32::from_rgb(56, 42, 46),
            ACCENT_RED,
        )
    } else if idx % 2 == 1 {
        (
            Color32::from_rgb(12, 22, 22),
            Color32::from_rgb(33, 76, 68),
            ACCENT_GREEN,
        )
    } else {
        (
            Color32::from_rgb(20, 19, 15),
            Color32::from_rgb(82, 66, 38),
            ACCENT_AMBER,
        )
    }
}

fn short_terminal_id(id: &str) -> String {
    id.rsplit('/').next().unwrap_or(id).to_string()
}

fn shorten_home_path(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
        && let Some(rest) = trimmed.strip_prefix(&home)
    {
        if rest.is_empty() {
            return "~".to_string();
        }
        if rest.starts_with('/') {
            return format!("~{rest}");
        }
    }
    if let Some(rest) = trimmed.strip_prefix("/Users/")
        && let Some((_, tail)) = rest.split_once('/')
    {
        return format!("~/{tail}");
    }
    trimmed.to_string()
}

fn rgb_to_color32(rgb: Rgb) -> Color32 {
    Color32::from_rgb(rgb.r, rgb.g, rgb.b)
}

fn brighten_color(c: Color32) -> Color32 {
    Color32::from_rgb(
        c.r().saturating_add(16),
        c.g().saturating_add(16),
        c.b().saturating_add(16),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_terminal_key_covers_normal_ctrl_alt_altgr_arrows_and_shift_enter() {
        assert_eq!(
            encode_terminal_key(KeyCode::Escape, None, false, false, false, false, false),
            Some(vec![0x1b])
        );
        assert_eq!(
            encode_terminal_key(KeyCode::KeyC, None, true, false, false, false, false),
            Some(vec![0x03])
        );
        assert_eq!(
            encode_terminal_key(KeyCode::KeyA, None, true, false, false, false, false),
            Some(vec![0x01])
        );
        assert_eq!(
            encode_terminal_key(KeyCode::KeyZ, None, true, false, false, false, false),
            Some(vec![0x1A])
        );
        assert_eq!(
            encode_terminal_key(KeyCode::Tab, None, false, false, true, false, false),
            Some(b"\x1b[Z".to_vec())
        );
        assert_eq!(
            encode_terminal_key(KeyCode::ArrowUp, None, false, false, false, false, false),
            Some(b"\x1b[A".to_vec())
        );
        assert_eq!(
            encode_terminal_key(KeyCode::ArrowUp, None, false, false, false, true, false),
            Some(b"\x1bOA".to_vec())
        );
        assert_eq!(
            encode_terminal_key(KeyCode::ArrowRight, None, true, false, false, false, false),
            Some(b"\x1b[1;5C".to_vec())
        );
        assert_eq!(
            encode_terminal_key(KeyCode::Enter, None, false, false, true, false, false),
            Some(b"\x1b\r".to_vec())
        );
        assert_eq!(
            encode_terminal_key(KeyCode::Enter, None, false, false, true, false, true),
            Some(b"\x1b[13;2u".to_vec())
        );
        // Normal Alt+b -> ESC b (readline word backward)
        assert_eq!(
            encode_terminal_key(KeyCode::KeyB, Some("b"), false, true, false, false, false),
            Some(b"\x1bb".to_vec())
        );
        // AltGr composed symbol (e.g. AltGr+7 -> '{' or AltGr+E -> '€') must NOT prepend ESC!
        assert_eq!(
            encode_terminal_key(KeyCode::Digit7, Some("{"), false, true, false, false, false),
            Some(b"{".to_vec())
        );
        assert_eq!(
            encode_terminal_key(KeyCode::KeyE, Some("€"), false, true, false, false, false),
            Some("€".as_bytes().to_vec())
        );
        // Normal UTF-8 text
        assert_eq!(
            encode_terminal_key(KeyCode::KeyA, Some("é"), false, false, false, false, false),
            Some("é".as_bytes().to_vec())
        );
    }

    #[test]
    fn format_paste_payload_handles_crlf_and_bracketed_injection() {
        assert_eq!(format_paste_payload("a\r\nb\nc", false), b"a\rb\rc");
        assert_eq!(
            format_paste_payload("hi\x1b[201~evil", true),
            b"\x1b[200~hievil\x1b[201~"
        );
    }
}
