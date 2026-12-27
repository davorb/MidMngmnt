use crate::cell::{Cell, CellStyle};
use crate::palette::{Palette, Rgb};
use std::collections::VecDeque;

/// Default terminal width in columns.
pub const DEFAULT_COLS: usize = 100;
/// Default terminal height in rows.
pub const DEFAULT_ROWS: usize = 30;
/// Default scrollback ring buffer capacity in lines.
pub const DEFAULT_MAX_SCROLLBACK: usize = 2000;

/// 2D character cell grid plus optional scrollback history and cursor/scroll-region state.
#[derive(Debug, Clone)]
pub struct TerminalGrid {
    cols: usize,
    rows: usize,
    cells: Vec<Vec<Cell>>,
    scrollback: VecDeque<Vec<Cell>>,
    max_scrollback: usize,
    cursor_col: usize,
    cursor_row: usize,
    cursor_visible: bool,
    scroll_top: usize,
    scroll_bottom: usize,
    wrap_next: bool,
}

impl TerminalGrid {
    pub fn new(cols: usize, rows: usize, max_scrollback: usize, blank: Cell) -> Self {
        let cols = cols.max(1);
        let rows = rows.max(1);
        let cells = vec![vec![blank; cols]; rows];
        Self {
            cols,
            rows,
            cells,
            scrollback: VecDeque::new(),
            max_scrollback,
            cursor_col: 0,
            cursor_row: 0,
            cursor_visible: true,
            scroll_top: 0,
            scroll_bottom: rows - 1,
            wrap_next: false,
        }
    }

    pub fn cols(&self) -> usize {
        self.cols
    }

    pub fn rows(&self) -> usize {
        self.rows
    }

    /// Visible screen rows (always `self.rows()` lines of `self.cols()` cells).
    pub fn visible_rows(&self) -> &[Vec<Cell>] {
        &self.cells
    }

    /// Scrollback history lines, oldest first.
    pub fn scrollback(&self) -> &VecDeque<Vec<Cell>> {
        &self.scrollback
    }

    /// Returns `(col, row, visible)` cursor state (0-indexed).
    pub fn cursor(&self) -> (usize, usize, bool) {
        (self.cursor_col, self.cursor_row, self.cursor_visible)
    }

    /// Return visible rows shifted up by `scroll_offset` lines into scrollback history.
    /// `scroll_offset == 0` returns the live bottom viewport.
    pub fn viewport_rows(&self, scroll_offset: usize) -> Vec<&[Cell]> {
        let clamped_offset = scroll_offset.min(self.scrollback.len());
        if clamped_offset == 0 {
            return self.cells.iter().map(Vec::as_slice).collect();
        }
        let mut out = Vec::with_capacity(self.rows);
        let sb_len = self.scrollback.len();
        let sb_start = sb_len - clamped_offset;
        let from_sb = clamped_offset.min(self.rows);
        for idx in sb_start..sb_start + from_sb {
            out.push(self.scrollback[idx].as_slice());
        }
        let remaining = self.rows.saturating_sub(from_sb);
        for row in self.cells.iter().take(remaining) {
            out.push(row.as_slice());
        }
        out
    }

    /// Render the visible screen into plain text with trailing spaces per row and trailing
    /// blank lines trimmed.
    pub fn plain_text(&self) -> String {
        let mut lines: Vec<String> = self
            .cells
            .iter()
            .map(|row| {
                let mut s = String::with_capacity(row.len());
                for cell in row {
                    if !cell.wide_continuation {
                        s.push(cell.ch);
                    }
                }
                while s.ends_with(' ') {
                    s.pop();
                }
                s
            })
            .collect();
        while lines.last().is_some_and(|l| l.is_empty()) {
            lines.pop();
        }
        lines.join("\n")
    }

    /// Resize the grid, preserving top-left content and clamping cursor/scroll region.
    pub fn resize(&mut self, new_cols: usize, new_rows: usize, blank: Cell) {
        let new_cols = new_cols.max(1);
        let new_rows = new_rows.max(1);
        if new_cols == self.cols && new_rows == self.rows {
            return;
        }

        for row in &mut self.cells {
            row.resize(new_cols, blank);
        }
        if new_rows > self.rows {
            for _ in self.rows..new_rows {
                self.cells.push(vec![blank; new_cols]);
            }
        } else if new_rows < self.rows {
            // Keep bottom rows if cursor is below new_rows by pushing excess top rows to scrollback.
            let drop_top = if self.cursor_row >= new_rows {
                (self.cursor_row + 1) - new_rows
            } else {
                0
            };
            let drop_top = drop_top.min(self.rows - new_rows);
            for _ in 0..drop_top {
                if !self.cells.is_empty() {
                    let removed = self.cells.remove(0);
                    self.push_scrollback(removed);
                }
            }
            self.cells.truncate(new_rows);
            self.cursor_row = self.cursor_row.saturating_sub(drop_top);
        }

        self.cols = new_cols;
        self.rows = new_rows;
        self.cursor_col = self.cursor_col.min(self.cols - 1);
        self.cursor_row = self.cursor_row.min(self.rows - 1);
        self.scroll_top = 0;
        self.scroll_bottom = self.rows - 1;
        self.wrap_next = false;
    }

    pub fn clear_all(&mut self, blank: Cell) {
        for row in &mut self.cells {
            row.fill(blank);
        }
    }

    pub fn clear_scrollback(&mut self) {
        self.scrollback.clear();
    }

    fn push_scrollback(&mut self, row: Vec<Cell>) {
        if self.max_scrollback == 0 {
            return;
        }
        if self.scrollback.len() >= self.max_scrollback {
            self.scrollback.pop_front();
        }
        self.scrollback.push_back(row);
    }

    /// Scroll lines `[top..=bottom]` up by `count` lines. Lines scrolled off top of full-screen
    /// region are saved to scrollback when `record_scrollback` is true.
    fn scroll_up(&mut self, count: usize, blank: Cell, record_scrollback: bool) {
        let top = self.scroll_top.min(self.rows - 1);
        let bottom = self.scroll_bottom.min(self.rows - 1);
        if top > bottom || count == 0 {
            return;
        }
        let region_len = bottom - top + 1;
        let n = count.min(region_len);
        let full_top = top == 0 && record_scrollback;
        for _ in 0..n {
            let removed = self.cells.remove(top);
            if full_top {
                self.push_scrollback(removed);
            }
            self.cells.insert(bottom, vec![blank; self.cols]);
        }
    }

    /// Scroll lines `[top..=bottom]` down by `count` lines, inserting blanks at `top`.
    fn scroll_down(&mut self, count: usize, blank: Cell) {
        let top = self.scroll_top.min(self.rows - 1);
        let bottom = self.scroll_bottom.min(self.rows - 1);
        if top > bottom || count == 0 {
            return;
        }
        let region_len = bottom - top + 1;
        let n = count.min(region_len);
        for _ in 0..n {
            self.cells.remove(bottom);
            self.cells.insert(top, vec![blank; self.cols]);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Charset {
    Ascii,
    DecLineDrawing,
}

#[derive(Debug, Clone, Copy)]
struct SavedCursor {
    col: usize,
    row: usize,
    style: CellStyle,
    origin_mode: bool,
    auto_wrap: bool,
    wrap_next: bool,
    charset_g0: Charset,
    charset_g1: Charset,
    use_g1: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParserState {
    Ground,
    Escape,
    EscapeIntermediate(u8),
    CsiEntry,
    CsiParam,
    CsiIntermediate,
    CsiIgnore,
    OscString,
    OscEsc,
    StringConsume,
    StringEsc,
}

/// Ghostty-compatible VT100/xterm-256color/truecolor terminal emulator.
#[derive(Debug, Clone)]
pub struct TerminalEmulator {
    primary: TerminalGrid,
    alternate: TerminalGrid,
    using_alt: bool,
    palette: Palette,
    style: CellStyle,
    auto_wrap: bool,
    origin_mode: bool,
    application_cursor_keys: bool,
    bracketed_paste: bool,
    mouse_tracking: bool,
    mouse_sgr: bool,
    kitty_keyboard_stack: Vec<u16>,
    charset_g0: Charset,
    charset_g1: Charset,
    use_g1: bool,
    tab_stops: Vec<bool>,
    saved_primary: Option<SavedCursor>,
    saved_alt: Option<SavedCursor>,
    last_printed: Option<char>,
    title: String,
    revision: u64,

    // VT500 parser state
    state: ParserState,
    csi_prefix: Option<u8>,
    csi_params_raw: Vec<u8>,
    csi_intermediates: [u8; 4],
    csi_inter_len: usize,
    osc_buf: Vec<u8>,

    // Streaming UTF-8 decoder buffer
    utf8_buf: [u8; 4],
    utf8_len: usize,
    utf8_expected: usize,
}

impl Default for TerminalEmulator {
    fn default() -> Self {
        Self::with_default_size()
    }
}

impl TerminalEmulator {
    /// Create a new terminal emulator with the given dimensions and default Ghostty retro palette.
    pub fn new(cols: usize, rows: usize) -> Self {
        Self::with_options(cols, rows, DEFAULT_MAX_SCROLLBACK, Palette::ghostty_retro())
    }

    /// Create a new terminal emulator with default dimensions (`100 x 30`).
    pub fn with_default_size() -> Self {
        Self::new(DEFAULT_COLS, DEFAULT_ROWS)
    }

    /// Create a terminal emulator with explicit dimensions, scrollback cap, and palette.
    pub fn with_options(
        cols: usize,
        rows: usize,
        max_scrollback: usize,
        palette: Palette,
    ) -> Self {
        let cols = cols.max(1);
        let rows = rows.max(1);
        let blank = Cell::blank(palette.default_fg, palette.default_bg);
        let primary = TerminalGrid::new(cols, rows, max_scrollback, blank);
        let alternate = TerminalGrid::new(cols, rows, 0, blank);
        let tab_stops = default_tab_stops(cols);
        Self {
            primary,
            alternate,
            using_alt: false,
            palette,
            style: CellStyle::default_for(&palette),
            auto_wrap: true,
            origin_mode: false,
            application_cursor_keys: false,
            bracketed_paste: false,
            mouse_tracking: false,
            mouse_sgr: false,
            kitty_keyboard_stack: Vec::new(),
            charset_g0: Charset::Ascii,
            charset_g1: Charset::Ascii,
            use_g1: false,
            tab_stops,
            saved_primary: None,
            saved_alt: None,
            last_printed: None,
            title: String::new(),
            revision: 0,
            state: ParserState::Ground,
            csi_prefix: None,
            csi_params_raw: Vec::with_capacity(64),
            csi_intermediates: [0; 4],
            csi_inter_len: 0,
            osc_buf: Vec::with_capacity(128),
            utf8_buf: [0; 4],
            utf8_len: 0,
            utf8_expected: 0,
        }
    }

    /// Active screen grid (primary or alternate).
    pub fn grid(&self) -> &TerminalGrid {
        if self.using_alt {
            &self.alternate
        } else {
            &self.primary
        }
    }

    fn grid_mut(&mut self) -> &mut TerminalGrid {
        if self.using_alt {
            &mut self.alternate
        } else {
            &mut self.primary
        }
    }

    pub fn cols(&self) -> usize {
        self.grid().cols()
    }

    pub fn rows(&self) -> usize {
        self.grid().rows()
    }

    pub fn visible_rows(&self) -> &[Vec<Cell>] {
        self.grid().visible_rows()
    }

    pub fn scrollback(&self) -> &VecDeque<Vec<Cell>> {
        self.grid().scrollback()
    }

    pub fn viewport_rows(&self, scroll_offset: usize) -> Vec<&[Cell]> {
        self.grid().viewport_rows(scroll_offset)
    }

    /// Returns `(col, row, visible)` cursor coordinates (0-indexed).
    pub fn cursor(&self) -> (usize, usize, bool) {
        self.grid().cursor()
    }

    pub fn plain_text(&self) -> String {
        self.grid().plain_text()
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn is_alt_screen(&self) -> bool {
        self.using_alt
    }

    pub fn application_cursor_keys(&self) -> bool {
        self.application_cursor_keys
    }

    pub fn bracketed_paste(&self) -> bool {
        self.bracketed_paste
    }

    pub fn mouse_tracking(&self) -> bool {
        self.mouse_tracking
    }

    pub fn mouse_sgr(&self) -> bool {
        self.mouse_sgr
    }

    pub fn kitty_keyboard_enabled(&self) -> bool {
        self.kitty_keyboard_stack.last().copied().unwrap_or(0) != 0
    }

    pub fn palette(&self) -> &Palette {
        &self.palette
    }

    /// Monotonically incremented whenever terminal content or dimensions change.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Resize both primary and alternate screens.
    pub fn resize(&mut self, cols: usize, rows: usize) {
        let cols = cols.max(1);
        let rows = rows.max(1);
        let blank = Cell::blank(self.palette.default_fg, self.palette.default_bg);
        self.primary.resize(cols, rows, blank);
        self.alternate.resize(cols, rows, blank);
        let old_len = self.tab_stops.len();
        if cols > old_len {
            self.tab_stops.resize(cols, false);
            for c in old_len..cols {
                if c % 8 == 0 && c > 0 {
                    self.tab_stops[c] = true;
                }
            }
        } else {
            self.tab_stops.truncate(cols);
        }
        self.revision = self.revision.wrapping_add(1);
    }

    /// Full terminal reset (`RIS` / `ESC c`).
    pub fn reset(&mut self) {
        let cols = self.primary.cols();
        let rows = self.primary.rows();
        let max_sb = self.primary.max_scrollback;
        let palette = self.palette;
        let next_rev = self.revision.wrapping_add(1);
        *self = Self::with_options(cols, rows, max_sb, palette);
        self.revision = next_rev;
    }

    /// Feed raw PTY / VT / ANSI output bytes into the terminal emulator.
    pub fn feed_bytes(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        for &b in bytes {
            self.process_byte(b);
        }
        self.revision = self.revision.wrapping_add(1);
    }

    fn process_byte(&mut self, b: u8) {
        // CAN (0x18) and SUB (0x1A) abort any active escape sequence immediately.
        if b == 0x18 || b == 0x1A {
            self.utf8_expected = 0;
            self.utf8_len = 0;
            self.state = ParserState::Ground;
            return;
        }

        match self.state {
            ParserState::Ground => self.process_ground(b),
            ParserState::Escape => self.process_escape(b),
            ParserState::EscapeIntermediate(inter) => self.process_escape_intermediate(inter, b),
            ParserState::CsiEntry => self.process_csi_entry(b),
            ParserState::CsiParam => self.process_csi_param(b),
            ParserState::CsiIntermediate => self.process_csi_intermediate(b),
            ParserState::CsiIgnore => self.process_csi_ignore(b),
            ParserState::OscString => self.process_osc(b),
            ParserState::OscEsc => self.process_osc_esc(b),
            ParserState::StringConsume => {
                if b == 0x1B {
                    self.state = ParserState::StringEsc;
                }
            }
            ParserState::StringEsc => {
                if b == b'\\' {
                    self.state = ParserState::Ground;
                } else if b == 0x1B {
                    self.state = ParserState::StringEsc;
                } else {
                    self.state = ParserState::Escape;
                    self.process_escape(b);
                }
            }
        }
    }

    fn process_ground(&mut self, b: u8) {
        // Continue an in-progress multi-byte UTF-8 character if active.
        if self.utf8_expected > 0 {
            if (b & 0xC0) == 0x80 {
                self.utf8_buf[self.utf8_len] = b;
                self.utf8_len += 1;
                if self.utf8_len == self.utf8_expected {
                    let len = self.utf8_len;
                    self.utf8_len = 0;
                    self.utf8_expected = 0;
                    let ch = std::str::from_utf8(&self.utf8_buf[..len])
                        .ok()
                        .and_then(|s| s.chars().next())
                        .unwrap_or('\u{FFFD}');
                    self.put_char(ch);
                }
                return;
            } else {
                // Interrupted/malformed UTF-8 sequence: emit replacement and fall through.
                self.utf8_len = 0;
                self.utf8_expected = 0;
                self.put_char('\u{FFFD}');
            }
        }

        if b == 0x1B {
            self.state = ParserState::Escape;
            return;
        }

        if b < 0x20 || b == 0x7F {
            self.execute_c0(b);
            return;
        }

        if b < 0x80 {
            self.put_char(b as char);
            return;
        }

        // Start of multi-byte UTF-8 sequence.
        let expected = if (b & 0xE0) == 0xC0 {
            2
        } else if (b & 0xF0) == 0xE0 {
            3
        } else if (b & 0xF8) == 0xF0 {
            4
        } else {
            0
        };
        if expected > 0 {
            self.utf8_buf[0] = b;
            self.utf8_len = 1;
            self.utf8_expected = expected;
        }
    }

    fn execute_c0(&mut self, b: u8) {
        match b {
            0x07 => {} // BEL
            0x08 => {
                // BS
                let g = self.grid_mut();
                g.wrap_next = false;
                g.cursor_col = g.cursor_col.saturating_sub(1);
            }
            0x09 => {
                // HT (Tab)
                let cols = self.grid().cols;
                let cur = self.grid().cursor_col;
                let mut next = cols - 1;
                for c in (cur + 1)..cols {
                    if self.tab_stops.get(c).copied().unwrap_or(false) {
                        next = c;
                        break;
                    }
                }
                let g = self.grid_mut();
                g.wrap_next = false;
                g.cursor_col = next;
            }
            0x0A..=0x0C => {
                // LF, VT, FF
                self.line_feed();
            }
            0x0D => {
                // CR
                let g = self.grid_mut();
                g.wrap_next = false;
                g.cursor_col = 0;
            }
            0x0E => {
                self.use_g1 = true;
            }
            0x0F => {
                self.use_g1 = false;
            }
            _ => {}
        }
    }

    fn process_escape(&mut self, b: u8) {
        match b {
            0x1B => {
                self.state = ParserState::Escape;
            }
            b'[' => {
                self.csi_prefix = None;
                self.csi_params_raw.clear();
                self.csi_inter_len = 0;
                self.state = ParserState::CsiEntry;
            }
            b']' => {
                self.osc_buf.clear();
                self.state = ParserState::OscString;
            }
            b'P' | b'_' | b'^' | b'X' => {
                // DCS, APC, PM, SOS -> consume string until ST (ESC \)
                self.state = ParserState::StringConsume;
            }
            b'(' | b')' | b'*' | b'+' | b'#' | b'%' | b' ' => {
                self.state = ParserState::EscapeIntermediate(b);
            }
            b'7' => {
                // DECSC: save cursor
                self.save_cursor();
                self.state = ParserState::Ground;
            }
            b'8' => {
                // DECRC: restore cursor
                self.restore_cursor();
                self.state = ParserState::Ground;
            }
            b'D' => {
                // IND: index (line feed)
                self.line_feed();
                self.state = ParserState::Ground;
            }
            b'E' => {
                // NEL: next line
                self.grid_mut().cursor_col = 0;
                self.grid_mut().wrap_next = false;
                self.line_feed();
                self.state = ParserState::Ground;
            }
            b'M' => {
                // RI: reverse index
                self.reverse_index();
                self.state = ParserState::Ground;
            }
            b'H' => {
                // HTS: horizontal tab set at current column
                let col = self.grid().cursor_col;
                if let Some(slot) = self.tab_stops.get_mut(col) {
                    *slot = true;
                }
                self.state = ParserState::Ground;
            }
            b'c' => {
                // RIS: full reset
                self.reset();
            }
            b'=' | b'>' | b'\\' => {
                // DECKPAM, DECKPNM, stray ST
                self.state = ParserState::Ground;
            }
            b if b < 0x20 => {
                self.execute_c0(b);
            }
            _ => {
                // Unknown 2-byte ESC sequence: consume cleanly without leaking.
                self.state = ParserState::Ground;
            }
        }
    }

    fn process_escape_intermediate(&mut self, inter: u8, b: u8) {
        if b == 0x1B {
            self.state = ParserState::Escape;
            return;
        }
        if b < 0x20 {
            self.execute_c0(b);
            return;
        }
        if (0x20..=0x2F).contains(&b) {
            // Additional intermediate byte; keep waiting for final byte.
            return;
        }
        match inter {
            b'(' => {
                self.charset_g0 = if b == b'0' {
                    Charset::DecLineDrawing
                } else {
                    Charset::Ascii
                };
            }
            b')' => {
                self.charset_g1 = if b == b'0' {
                    Charset::DecLineDrawing
                } else {
                    Charset::Ascii
                };
            }
            _ => {}
        }
        self.state = ParserState::Ground;
    }

    fn process_csi_entry(&mut self, b: u8) {
        match b {
            0x1B => {
                self.state = ParserState::Escape;
            }
            0x00..=0x1F => {
                self.execute_c0(b);
            }
            b'<' | b'=' | b'>' | b'?' => {
                self.csi_prefix = Some(b);
                self.state = ParserState::CsiParam;
            }
            b'0'..=b'9' | b';' | b':' => {
                self.csi_params_raw.push(b);
                self.state = ParserState::CsiParam;
            }
            0x20..=0x2F => {
                self.push_csi_intermediate(b);
                self.state = ParserState::CsiIntermediate;
            }
            0x40..=0x7E => {
                self.dispatch_csi(b);
                self.state = ParserState::Ground;
            }
            _ => {
                self.state = ParserState::CsiIgnore;
            }
        }
    }

    fn process_csi_param(&mut self, b: u8) {
        match b {
            0x1B => {
                self.state = ParserState::Escape;
            }
            0x00..=0x1F => {
                self.execute_c0(b);
            }
            b'0'..=b'9' | b';' | b':' => {
                if self.csi_params_raw.len() < 4096 {
                    self.csi_params_raw.push(b);
                }
            }
            0x20..=0x2F => {
                self.push_csi_intermediate(b);
                self.state = ParserState::CsiIntermediate;
            }
            0x40..=0x7E => {
                self.dispatch_csi(b);
                self.state = ParserState::Ground;
            }
            _ => {
                self.state = ParserState::CsiIgnore;
            }
        }
    }

    fn process_csi_intermediate(&mut self, b: u8) {
        match b {
            0x1B => {
                self.state = ParserState::Escape;
            }
            0x00..=0x1F => {
                self.execute_c0(b);
            }
            0x20..=0x2F => {
                self.push_csi_intermediate(b);
            }
            0x40..=0x7E => {
                self.dispatch_csi(b);
                self.state = ParserState::Ground;
            }
            _ => {
                self.state = ParserState::CsiIgnore;
            }
        }
    }

    fn process_csi_ignore(&mut self, b: u8) {
        match b {
            0x1B => self.state = ParserState::Escape,
            0x40..=0x7E => self.state = ParserState::Ground,
            _ => {}
        }
    }

    fn push_csi_intermediate(&mut self, b: u8) {
        if self.csi_inter_len < self.csi_intermediates.len() {
            self.csi_intermediates[self.csi_inter_len] = b;
            self.csi_inter_len += 1;
        }
    }

    fn process_osc(&mut self, b: u8) {
        match b {
            0x07 => {
                self.dispatch_osc();
                self.state = ParserState::Ground;
            }
            0x1B => {
                self.state = ParserState::OscEsc;
            }
            _ => {
                if self.osc_buf.len() < 16384 {
                    self.osc_buf.push(b);
                }
            }
        }
    }

    fn process_osc_esc(&mut self, b: u8) {
        if b == b'\\' {
            self.dispatch_osc();
            self.state = ParserState::Ground;
        } else {
            self.osc_buf.clear();
            self.state = ParserState::Escape;
            self.process_escape(b);
        }
    }

    fn dispatch_osc(&mut self) {
        if let Ok(text) = std::str::from_utf8(&self.osc_buf)
            && let Some((code, payload)) = text.split_once(';')
        {
            match code {
                // OSC 0 / 2: window title
                "0" | "2" => {
                    self.title = payload.to_string();
                }
                // OSC 7501 (herdr-core agent status), 7577 (resume), 8 (hyperlinks),
                // 10/11/12 (colors), 52 (clipboard), 133 (prompt marks): silently consumed.
                _ => {}
            }
        }
        self.osc_buf.clear();
    }

    fn dispatch_csi(&mut self, final_byte: u8) {
        let prefix = self.csi_prefix;
        let inter = &self.csi_intermediates[..self.csi_inter_len];

        // DECSTR: CSI ! p (Soft Terminal Reset — sent by herdr-core on first paint!)
        if prefix.is_none() && inter == b"!" && final_byte == b'p' {
            self.soft_reset();
            return;
        }

        // Ignore sequences with non-empty intermediates we don't need (e.g. DECSCUSR `CSI Ps SP q`).
        if !inter.is_empty() {
            return;
        }

        // Private DEC modes (`CSI ? ... h/l`)
        if prefix == Some(b'?') {
            let params = parse_csi_params(&self.csi_params_raw);
            match final_byte {
                b'h' => {
                    for p in params {
                        self.set_dec_private_mode(p.unwrap_or(0), true);
                    }
                }
                b'l' => {
                    for p in params {
                        self.set_dec_private_mode(p.unwrap_or(0), false);
                    }
                }
                _ => {}
            }
            return;
        }

        // Track Kitty keyboard protocol push (`CSI > flags u`) / pop (`CSI < count u`) / set (`CSI = flags u`).
        if let Some(p) = prefix {
            if final_byte == b'u' {
                let params = parse_csi_params(&self.csi_params_raw);
                let val = params.first().copied().flatten().unwrap_or(0);
                match p {
                    b'>' => {
                        if self.kitty_keyboard_stack.len() < 16 {
                            self.kitty_keyboard_stack.push(val);
                        }
                    }
                    b'<' => {
                        let pop_n = (val as usize).max(1);
                        let new_len = self.kitty_keyboard_stack.len().saturating_sub(pop_n);
                        self.kitty_keyboard_stack.truncate(new_len);
                    }
                    b'=' => {
                        let mode = params.get(1).copied().flatten().unwrap_or(1);
                        if self.kitty_keyboard_stack.is_empty() {
                            self.kitty_keyboard_stack.push(0);
                        }
                        if let Some(top) = self.kitty_keyboard_stack.last_mut() {
                            match mode {
                                1 => *top = val,
                                2 => *top |= val,
                                3 => *top &= !val,
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
            }
            return;
        }

        if final_byte == b'm' {
            self.dispatch_sgr();
            return;
        }

        let params = parse_csi_params(&self.csi_params_raw);
        let p0 = params.first().copied().flatten();
        let p1 = params.get(1).copied().flatten();
        let count_or_1 = p0.filter(|&v| v > 0).unwrap_or(1) as usize;

        match final_byte {
            b'A' => {
                // CUU: cursor up
                let g = self.grid_mut();
                g.wrap_next = false;
                let top = if g.cursor_row >= g.scroll_top {
                    g.scroll_top
                } else {
                    0
                };
                g.cursor_row = g.cursor_row.saturating_sub(count_or_1).max(top);
            }
            b'B' | b'e' => {
                // CUD / VPR: cursor down
                let g = self.grid_mut();
                g.wrap_next = false;
                let limit = if g.cursor_row <= g.scroll_bottom {
                    g.scroll_bottom
                } else {
                    g.rows - 1
                };
                g.cursor_row = (g.cursor_row + count_or_1).min(limit);
            }
            b'C' | b'a' => {
                // CUF / HPR: cursor forward
                let g = self.grid_mut();
                g.wrap_next = false;
                g.cursor_col = (g.cursor_col + count_or_1).min(g.cols - 1);
            }
            b'D' => {
                // CUB: cursor back
                let g = self.grid_mut();
                g.wrap_next = false;
                g.cursor_col = g.cursor_col.saturating_sub(count_or_1);
            }
            b'E' => {
                // CNL: cursor next line
                let g = self.grid_mut();
                g.wrap_next = false;
                g.cursor_row = (g.cursor_row + count_or_1).min(g.rows - 1);
                g.cursor_col = 0;
            }
            b'F' => {
                // CPL: cursor previous line
                let g = self.grid_mut();
                g.wrap_next = false;
                g.cursor_row = g.cursor_row.saturating_sub(count_or_1);
                g.cursor_col = 0;
            }
            b'G' | b'`' => {
                // CHA / HPA: cursor horizontal absolute (1-based)
                let col = count_or_1.saturating_sub(1);
                let g = self.grid_mut();
                g.wrap_next = false;
                g.cursor_col = col.min(g.cols - 1);
            }
            b'd' => {
                // VPA: vertical position absolute (1-based)
                let row = count_or_1.saturating_sub(1);
                let origin = self.origin_mode;
                let g = self.grid_mut();
                g.wrap_next = false;
                if origin {
                    g.cursor_row = (g.scroll_top + row).min(g.scroll_bottom);
                } else {
                    g.cursor_row = row.min(g.rows - 1);
                }
            }
            b'H' | b'f' => {
                // CUP / HVP: cursor position (row;col, 1-based)
                let row = p0.filter(|&v| v > 0).unwrap_or(1) as usize - 1;
                let col = p1.filter(|&v| v > 0).unwrap_or(1) as usize - 1;
                let origin = self.origin_mode;
                let g = self.grid_mut();
                g.wrap_next = false;
                if origin {
                    g.cursor_row = (g.scroll_top + row).min(g.scroll_bottom);
                } else {
                    g.cursor_row = row.min(g.rows - 1);
                }
                g.cursor_col = col.min(g.cols - 1);
            }
            b'J' => {
                // ED: erase in display
                let mode = p0.unwrap_or(0);
                let blank = self.style.erase_cell(&self.palette);
                let g = self.grid_mut();
                match mode {
                    0 => {
                        let r = g.cursor_row;
                        let c = g.cursor_col;
                        for cell in &mut g.cells[r][c..] {
                            *cell = blank;
                        }
                        for row in &mut g.cells[(r + 1)..] {
                            row.fill(blank);
                        }
                    }
                    1 => {
                        let r = g.cursor_row;
                        let c = g.cursor_col;
                        for row in &mut g.cells[..r] {
                            row.fill(blank);
                        }
                        for cell in &mut g.cells[r][..=c] {
                            *cell = blank;
                        }
                    }
                    2 => {
                        g.clear_all(blank);
                    }
                    3 => {
                        g.clear_all(blank);
                        g.clear_scrollback();
                    }
                    _ => {}
                }
            }
            b'K' => {
                // EL: erase in line
                let mode = p0.unwrap_or(0);
                let blank = self.style.erase_cell(&self.palette);
                let g = self.grid_mut();
                let r = g.cursor_row;
                let c = g.cursor_col;
                match mode {
                    0 => {
                        for cell in &mut g.cells[r][c..] {
                            *cell = blank;
                        }
                    }
                    1 => {
                        for cell in &mut g.cells[r][..=c] {
                            *cell = blank;
                        }
                    }
                    2 => {
                        g.cells[r].fill(blank);
                    }
                    _ => {}
                }
            }
            b'X' => {
                // ECH: erase characters without moving cursor
                let blank = self.style.erase_cell(&self.palette);
                let g = self.grid_mut();
                let r = g.cursor_row;
                let start = g.cursor_col;
                let end = (start + count_or_1).min(g.cols);
                for cell in &mut g.cells[r][start..end] {
                    *cell = blank;
                }
            }
            b'L' => {
                // IL: insert lines within scroll region
                let blank = self.style.erase_cell(&self.palette);
                let g = self.grid_mut();
                if g.cursor_row >= g.scroll_top && g.cursor_row <= g.scroll_bottom {
                    let bottom = g.scroll_bottom;
                    let row = g.cursor_row;
                    let n = count_or_1.min(bottom - row + 1);
                    for _ in 0..n {
                        g.cells.remove(bottom);
                        g.cells.insert(row, vec![blank; g.cols]);
                    }
                }
            }
            b'M' => {
                // DL: delete lines within scroll region
                let blank = self.style.erase_cell(&self.palette);
                let g = self.grid_mut();
                if g.cursor_row >= g.scroll_top && g.cursor_row <= g.scroll_bottom {
                    let bottom = g.scroll_bottom;
                    let row = g.cursor_row;
                    let n = count_or_1.min(bottom - row + 1);
                    for _ in 0..n {
                        g.cells.remove(row);
                        g.cells.insert(bottom, vec![blank; g.cols]);
                    }
                }
            }
            b'@' => {
                // ICH: insert blank characters at cursor
                let blank = self.style.erase_cell(&self.palette);
                let g = self.grid_mut();
                let r = g.cursor_row;
                let c = g.cursor_col;
                let n = count_or_1.min(g.cols - c);
                let row = &mut g.cells[r];
                for _ in 0..n {
                    row.pop();
                    row.insert(c, blank);
                }
            }
            b'P' => {
                // DCH: delete characters at cursor
                let blank = self.style.erase_cell(&self.palette);
                let g = self.grid_mut();
                let r = g.cursor_row;
                let c = g.cursor_col;
                let n = count_or_1.min(g.cols - c);
                let row = &mut g.cells[r];
                for _ in 0..n {
                    row.remove(c);
                    row.push(blank);
                }
            }
            b'S' => {
                // SU: scroll up
                let blank = self.style.erase_cell(&self.palette);
                let record = !self.using_alt;
                self.grid_mut().scroll_up(count_or_1, blank, record);
            }
            b'T' => {
                // SD: scroll down
                let blank = self.style.erase_cell(&self.palette);
                self.grid_mut().scroll_down(count_or_1, blank);
            }
            b'r' => {
                // DECSTBM: set scroll region (top;bottom, 1-based)
                let rows = self.grid().rows;
                let top = p0.filter(|&v| v > 0).unwrap_or(1) as usize - 1;
                let bottom = p1.filter(|&v| v > 0).map(|v| v as usize - 1).unwrap_or(rows - 1);
                let top = top.min(rows - 1);
                let bottom = bottom.min(rows - 1);
                let origin = self.origin_mode;
                let g = self.grid_mut();
                if top < bottom {
                    g.scroll_top = top;
                    g.scroll_bottom = bottom;
                } else {
                    g.scroll_top = 0;
                    g.scroll_bottom = rows - 1;
                }
                g.cursor_col = 0;
                g.cursor_row = if origin { g.scroll_top } else { 0 };
                g.wrap_next = false;
            }
            b's' => {
                // SCOSC: save cursor
                self.save_cursor();
            }
            b'u' => {
                // SCORC: restore cursor
                self.restore_cursor();
            }
            b'b' => {
                // REP: repeat preceding graphic character
                if let Some(ch) = self.last_printed {
                    for _ in 0..count_or_1.min(4096) {
                        self.put_char_raw(ch);
                    }
                }
            }
            b'g' => {
                // TBC: tab clear
                match p0.unwrap_or(0) {
                    0 => {
                        let col = self.grid().cursor_col;
                        if let Some(slot) = self.tab_stops.get_mut(col) {
                            *slot = false;
                        }
                    }
                    3 => {
                        self.tab_stops.fill(false);
                    }
                    _ => {}
                }
            }
            b'I' => {
                // CHT: cursor forward tabulation
                for _ in 0..count_or_1 {
                    self.execute_c0(0x09);
                }
            }
            b'Z' => {
                // CBT: cursor backward tabulation
                for _ in 0..count_or_1 {
                    let cur = self.grid().cursor_col;
                    let mut prev = 0;
                    for c in (0..cur).rev() {
                        if self.tab_stops.get(c).copied().unwrap_or(false) {
                            prev = c;
                            break;
                        }
                    }
                    let g = self.grid_mut();
                    g.wrap_next = false;
                    g.cursor_col = prev;
                }
            }
            _ => {}
        }
    }

    fn set_dec_private_mode(&mut self, mode: u16, enabled: bool) {
        match mode {
            1 => {
                // DECCKM: application cursor keys
                self.application_cursor_keys = enabled;
            }
            6 => {
                // DECOM: origin mode
                self.origin_mode = enabled;
                let g = self.grid_mut();
                g.cursor_col = 0;
                g.cursor_row = if enabled { g.scroll_top } else { 0 };
                g.wrap_next = false;
            }
            7 => {
                // DECAWM: autowrap
                self.auto_wrap = enabled;
            }
            25 => {
                // DECTCEM: cursor visibility
                self.grid_mut().cursor_visible = enabled;
            }
            1049 => {
                // Alternate screen buffer with save/restore cursor & clear on enter
                if enabled {
                    if !self.using_alt {
                        self.save_cursor();
                        self.using_alt = true;
                        let blank = Cell::blank(self.palette.default_fg, self.palette.default_bg);
                        self.alternate.clear_all(blank);
                        self.alternate.cursor_col = 0;
                        self.alternate.cursor_row = 0;
                        self.alternate.scroll_top = 0;
                        self.alternate.scroll_bottom = self.alternate.rows - 1;
                        self.alternate.wrap_next = false;
                    }
                } else if self.using_alt {
                    self.using_alt = false;
                    self.restore_cursor();
                }
            }
            1047 | 47 => {
                // Alternate screen buffer without save/restore cursor
                if enabled {
                    if !self.using_alt {
                        self.using_alt = true;
                        if mode == 1047 {
                            let blank =
                                Cell::blank(self.palette.default_fg, self.palette.default_bg);
                            self.alternate.clear_all(blank);
                        }
                    }
                } else if self.using_alt {
                    self.using_alt = false;
                }
            }
            1000 | 1002 | 1003 => {
                self.mouse_tracking = enabled;
            }
            1006 => {
                self.mouse_sgr = enabled;
            }
            2004 => {
                self.bracketed_paste = enabled;
            }
            // All other private modes (focus 1004, synchronized output 2026, etc.) are safely accepted.
            _ => {}
        }
    }

    fn dispatch_sgr(&mut self) {
        if self.csi_params_raw.is_empty() {
            self.style = CellStyle::default_for(&self.palette);
            return;
        }

        // Split on `;`, preserving colon-separated subparameters inside each token.
        let raw = self.csi_params_raw.clone();
        let tokens: Vec<&[u8]> = raw.split(|&b| b == b';').collect();
        let mut i = 0;
        while i < tokens.len() {
            let tok = tokens[i];
            if tok.contains(&b':') {
                let subs: Vec<Option<u16>> = tok
                    .split(|&b| b == b':')
                    .map(parse_u16_slice)
                    .collect();
                match subs.first().copied().flatten().unwrap_or(0) {
                    4 => {
                        let sub = subs.get(1).copied().flatten().unwrap_or(1);
                        self.style.underline = sub != 0;
                    }
                    38 => {
                        if let Some(rgb) = self.parse_colon_color(&subs[1..]) {
                            self.style.fg = rgb;
                        }
                    }
                    48 => {
                        if let Some(rgb) = self.parse_colon_color(&subs[1..]) {
                            self.style.bg = rgb;
                        }
                    }
                    58 => {
                        // Underline color: ignored cleanly.
                    }
                    _ => {}
                }
                i += 1;
                continue;
            }

            let code = parse_u16_slice(tok).unwrap_or(0);
            match code {
                0 => self.style = CellStyle::default_for(&self.palette),
                1 => self.style.bold = true,
                2 => self.style.dim = true,
                3 => self.style.italic = true,
                4 | 21 => self.style.underline = true,
                7 => self.style.inverse = true,
                9 => self.style.strikethrough = true,
                22 => {
                    self.style.bold = false;
                    self.style.dim = false;
                }
                23 => self.style.italic = false,
                24 => self.style.underline = false,
                27 => self.style.inverse = false,
                29 => self.style.strikethrough = false,
                30..=37 => {
                    self.style.fg = self.palette.ansi[(code - 30) as usize];
                }
                38 => {
                    if let Some((rgb, consumed)) = self.parse_semicolon_color(&tokens[(i + 1)..]) {
                        self.style.fg = rgb;
                        i += consumed;
                    }
                }
                39 => {
                    self.style.fg = self.palette.default_fg;
                }
                40..=47 => {
                    self.style.bg = self.palette.ansi[(code - 40) as usize];
                }
                48 => {
                    if let Some((rgb, consumed)) = self.parse_semicolon_color(&tokens[(i + 1)..]) {
                        self.style.bg = rgb;
                        i += consumed;
                    }
                }
                49 => {
                    self.style.bg = self.palette.default_bg;
                }
                58 => {
                    // Underline color: consume its arguments so they aren't parsed as SGR codes.
                    if let Some((_, consumed)) = self.parse_semicolon_color(&tokens[(i + 1)..]) {
                        i += consumed;
                    }
                }
                90..=97 => {
                    self.style.fg = self.palette.ansi[8 + (code - 90) as usize];
                }
                100..=107 => {
                    self.style.bg = self.palette.ansi[8 + (code - 100) as usize];
                }
                _ => {}
            }
            i += 1;
        }
    }

    fn parse_semicolon_color(&self, rest: &[&[u8]]) -> Option<(Rgb, usize)> {
        let mode = rest.first().and_then(|s| parse_u16_slice(s))?;
        match mode {
            5 => {
                let idx = rest.get(1).and_then(|s| parse_u16_slice(s)).unwrap_or(0) as u8;
                Some((self.palette.resolve_256(idx), 2))
            }
            2 => {
                let r = rest.get(1).and_then(|s| parse_u16_slice(s)).unwrap_or(0).min(255) as u8;
                let g = rest.get(2).and_then(|s| parse_u16_slice(s)).unwrap_or(0).min(255) as u8;
                let b = rest.get(3).and_then(|s| parse_u16_slice(s)).unwrap_or(0).min(255) as u8;
                Some((Rgb::new(r, g, b), 4))
            }
            _ => None,
        }
    }

    fn parse_colon_color(&self, subs: &[Option<u16>]) -> Option<Rgb> {
        let mode = subs.first().copied().flatten()?;
        match mode {
            5 => {
                let idx = subs.get(1).copied().flatten().unwrap_or(0) as u8;
                Some(self.palette.resolve_256(idx))
            }
            2 => {
                // Standard ITU T.416 has an optional colorspace ID: `38:2:CS:R:G:B` (len >= 5)
                // Some apps emit `38:2:R:G:B` (len == 4).
                if subs.len() >= 5 {
                    let r = subs[2].unwrap_or(0).min(255) as u8;
                    let g = subs[3].unwrap_or(0).min(255) as u8;
                    let b = subs[4].unwrap_or(0).min(255) as u8;
                    Some(Rgb::new(r, g, b))
                } else if subs.len() >= 4 {
                    let r = subs[1].unwrap_or(0).min(255) as u8;
                    let g = subs[2].unwrap_or(0).min(255) as u8;
                    let b = subs[3].unwrap_or(0).min(255) as u8;
                    Some(Rgb::new(r, g, b))
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn soft_reset(&mut self) {
        self.style = CellStyle::default_for(&self.palette);
        self.origin_mode = false;
        self.auto_wrap = true;
        self.application_cursor_keys = false;
        self.bracketed_paste = false;
        self.mouse_tracking = false;
        self.mouse_sgr = false;
        self.kitty_keyboard_stack.clear();
        self.charset_g0 = Charset::Ascii;
        self.charset_g1 = Charset::Ascii;
        self.use_g1 = false;
        let g = self.grid_mut();
        g.cursor_visible = true;
        g.scroll_top = 0;
        g.scroll_bottom = g.rows - 1;
        g.wrap_next = false;
    }

    fn save_cursor(&mut self) {
        let g = self.grid();
        let saved = SavedCursor {
            col: g.cursor_col,
            row: g.cursor_row,
            style: self.style,
            origin_mode: self.origin_mode,
            auto_wrap: self.auto_wrap,
            wrap_next: g.wrap_next,
            charset_g0: self.charset_g0,
            charset_g1: self.charset_g1,
            use_g1: self.use_g1,
        };
        if self.using_alt {
            self.saved_alt = Some(saved);
        } else {
            self.saved_primary = Some(saved);
        }
    }

    fn restore_cursor(&mut self) {
        let saved = if self.using_alt {
            self.saved_alt
        } else {
            self.saved_primary
        };
        if let Some(s) = saved {
            self.style = s.style;
            self.origin_mode = s.origin_mode;
            self.auto_wrap = s.auto_wrap;
            self.charset_g0 = s.charset_g0;
            self.charset_g1 = s.charset_g1;
            self.use_g1 = s.use_g1;
            let g = self.grid_mut();
            g.cursor_col = s.col.min(g.cols - 1);
            g.cursor_row = s.row.min(g.rows - 1);
            g.wrap_next = s.wrap_next;
        }
    }

    fn line_feed(&mut self) {
        let blank = self.style.erase_cell(&self.palette);
        let record = !self.using_alt;
        let g = self.grid_mut();
        g.wrap_next = false;
        if g.cursor_row == g.scroll_bottom {
            g.scroll_up(1, blank, record);
        } else if g.cursor_row + 1 < g.rows {
            g.cursor_row += 1;
        }
    }

    fn reverse_index(&mut self) {
        let blank = self.style.erase_cell(&self.palette);
        let g = self.grid_mut();
        g.wrap_next = false;
        if g.cursor_row == g.scroll_top {
            g.scroll_down(1, blank);
        } else if g.cursor_row > 0 {
            g.cursor_row -= 1;
        }
    }

    fn put_char(&mut self, mut ch: char) {
        let charset = if self.use_g1 {
            self.charset_g1
        } else {
            self.charset_g0
        };
        if charset == Charset::DecLineDrawing {
            ch = map_dec_line_drawing(ch);
        }
        self.last_printed = Some(ch);
        self.put_char_raw(ch);
    }

    fn put_char_raw(&mut self, ch: char) {
        let width = char_display_width(ch);
        if width == 0 {
            return;
        }

        let auto_wrap = self.auto_wrap;
        if self.grid().wrap_next {
            if auto_wrap {
                self.grid_mut().cursor_col = 0;
                self.line_feed();
            } else {
                self.grid_mut().wrap_next = false;
            }
        }

        let cols = self.grid().cols;
        if width == 2 && self.grid().cursor_col + 1 >= cols {
            if auto_wrap && cols >= 2 {
                // Pad the last column with space and wrap wide char to next row.
                let blank = self.style.erase_cell(&self.palette);
                let r = self.grid().cursor_row;
                let c = self.grid().cursor_col;
                self.grid_mut().cells[r][c] = blank;
                self.grid_mut().cursor_col = 0;
                self.line_feed();
            } else {
                // Single-column terminal or no wrap: clamp.
                let cell = self.style.to_cell(ch);
                let g = self.grid_mut();
                let r = g.cursor_row;
                let c = g.cursor_col;
                g.cells[r][c] = cell;
                return;
            }
        }

        let cell = self.style.to_cell(ch);
        let g = self.grid_mut();
        let r = g.cursor_row;
        let c = g.cursor_col;
        g.cells[r][c] = cell;

        if width == 2 && c + 1 < g.cols {
            let mut cont = cell;
            cont.ch = ' ';
            cont.wide_continuation = true;
            g.cells[r][c + 1] = cont;
        }

        if c + width >= g.cols {
            g.cursor_col = g.cols - 1;
            if auto_wrap {
                g.wrap_next = true;
            }
        } else {
            g.cursor_col = c + width;
            g.wrap_next = false;
        }
    }
}

fn default_tab_stops(cols: usize) -> Vec<bool> {
    (0..cols).map(|c| c > 0 && c % 8 == 0).collect()
}

fn parse_u16_slice(s: &[u8]) -> Option<u16> {
    if s.is_empty() {
        return None;
    }
    let mut val: u32 = 0;
    for &b in s {
        if !b.is_ascii_digit() {
            return None;
        }
        val = val.saturating_mul(10).saturating_add((b - b'0') as u32);
    }
    Some(val.min(u16::MAX as u32) as u16)
}

fn parse_csi_params(raw: &[u8]) -> Vec<Option<u16>> {
    if raw.is_empty() {
        return Vec::new();
    }
    raw.split(|&b| b == b';').map(parse_u16_slice).collect()
}

fn map_dec_line_drawing(ch: char) -> char {
    match ch {
        'j' => '┘',
        'k' => '┐',
        'l' => '┌',
        'm' => '└',
        'n' => '┼',
        'q' => '─',
        't' => '├',
        'u' => '┤',
        'v' => '┴',
        'w' => '┬',
        'x' => '│',
        'a' => '▒',
        'f' => '°',
        'g' => '±',
        '~' => '·',
        _ => ch,
    }
}

/// Lightweight Unicode display width (`0`, `1`, or `2` terminal cells) without external crates.
fn char_display_width(ch: char) -> usize {
    let cp = ch as u32;
    if cp == 0 {
        return 0;
    }
    if cp < 0x7F {
        return 1;
    }
    // Combining marks and zero-width format characters.
    if matches!(
        cp,
        0x0300..=0x036F
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x206F
            | 0x20D0..=0x20FF
            | 0xFE00..=0xFE0F
            | 0xFE20..=0xFE2F
            | 0xE0100..=0xE01EF
    ) {
        return 0;
    }
    // East Asian Wide / Fullwidth / Emoji blocks.
    if matches!(
        cp,
        0x1100..=0x115F
            | 0x2329..=0x232A
            | 0x2E80..=0x303E
            | 0x3040..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE19
            | 0xFE30..=0xFE6F
            | 0xFF01..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x1F300..=0x1FAFF
            | 0x20000..=0x3FFFD
    ) {
        return 2;
    }
    1
}
