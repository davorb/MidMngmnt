use crate::palette::{Palette, Rgb};

/// A single styled character cell in the terminal grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cell {
    pub ch: char,
    pub fg: Rgb,
    pub bg: Rgb,
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: bool,
    pub strikethrough: bool,
    pub inverse: bool,
    /// True when this cell is the right-hand placeholder of a double-width character.
    pub wide_continuation: bool,
}

impl Cell {
    /// Blank space cell with the given foreground and background colors and cleared attributes.
    pub const fn blank(fg: Rgb, bg: Rgb) -> Self {
        Self {
            ch: ' ',
            fg,
            bg,
            bold: false,
            dim: false,
            italic: false,
            underline: false,
            strikethrough: false,
            inverse: false,
            wide_continuation: false,
        }
    }

    /// Return the effective `(fg, bg)` colors after applying `inverse` and `dim` attributes.
    pub const fn effective_colors(&self) -> (Rgb, Rgb) {
        let (fg, bg) = if self.inverse {
            (self.bg, self.fg)
        } else {
            (self.fg, self.bg)
        };
        let fg = if self.dim { fg.dimmed() } else { fg };
        (fg, bg)
    }
}

/// Active pen / SGR style used when writing new characters or erasing cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellStyle {
    pub fg: Rgb,
    pub bg: Rgb,
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: bool,
    pub strikethrough: bool,
    pub inverse: bool,
}

impl CellStyle {
    pub const fn default_for(palette: &Palette) -> Self {
        Self {
            fg: palette.default_fg,
            bg: palette.default_bg,
            bold: false,
            dim: false,
            italic: false,
            underline: false,
            strikethrough: false,
            inverse: false,
        }
    }

    pub const fn to_cell(self, ch: char) -> Cell {
        Cell {
            ch,
            fg: self.fg,
            bg: self.bg,
            bold: self.bold,
            dim: self.dim,
            italic: self.italic,
            underline: self.underline,
            strikethrough: self.strikethrough,
            inverse: self.inverse,
            wide_continuation: false,
        }
    }

    /// Blank cell carrying the current background color (xterm BCE / Background Color Erase).
    pub const fn erase_cell(self, palette: &Palette) -> Cell {
        Cell {
            ch: ' ',
            fg: palette.default_fg,
            bg: self.bg,
            bold: false,
            dim: false,
            italic: false,
            underline: false,
            strikethrough: false,
            inverse: false,
            wide_continuation: false,
        }
    }
}
