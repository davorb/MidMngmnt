use serde::{Deserialize, Serialize};

/// 24-bit sRGB color for terminal cells and palettes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    pub const fn to_array(self) -> [u8; 3] {
        [self.r, self.g, self.b]
    }

    /// Blend toward black for SGR `dim` rendering if a renderer chooses to apply it.
    pub const fn dimmed(self) -> Self {
        Self {
            r: (self.r as u16 * 65 / 100) as u8,
            g: (self.g as u16 * 65 / 100) as u8,
            b: (self.b as u16 * 65 / 100) as u8,
        }
    }
}

/// 16-color ANSI + default foreground/background/cursor palette.
/// Also resolves xterm 256-color indices (16..=231 cube, 232..=255 grayscale ramp).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    pub default_fg: Rgb,
    pub default_bg: Rgb,
    pub cursor: Rgb,
    pub ansi: [Rgb; 16],
}

impl Default for Palette {
    fn default() -> Self {
        Self::ghostty_retro()
    }
}

impl Palette {
    /// Retro CRT-slate / Ghostty-inspired palette tuned for MidMngmnt's Personnel File overlay.
    /// Deep corporate-slate background (`#0b1116`), crisp phosphor-tinted foreground, and vivid
    /// Ghostty-style 16 ANSI colors.
    pub const fn ghostty_retro() -> Self {
        Self {
            default_fg: Rgb::new(224, 236, 232),
            default_bg: Rgb::new(11, 17, 22),
            cursor: Rgb::new(126, 246, 168),
            ansi: [
                // Normal 0..7
                Rgb::new(26, 36, 44),    // 0: Black
                Rgb::new(230, 92, 86),   // 1: Red
                Rgb::new(98, 214, 134),  // 2: Green
                Rgb::new(238, 192, 88),  // 3: Yellow
                Rgb::new(96, 168, 236),  // 4: Blue
                Rgb::new(198, 126, 226), // 5: Magenta
                Rgb::new(86, 206, 214),  // 6: Cyan
                Rgb::new(196, 212, 210), // 7: White
                // Bright 8..15
                Rgb::new(102, 122, 132), // 8: Bright Black (Gray)
                Rgb::new(250, 124, 118), // 9: Bright Red
                Rgb::new(134, 244, 168), // 10: Bright Green
                Rgb::new(252, 218, 126), // 11: Bright Yellow
                Rgb::new(134, 198, 252), // 12: Bright Blue
                Rgb::new(224, 164, 248), // 13: Bright Magenta
                Rgb::new(126, 236, 242), // 14: Bright Cyan
                Rgb::new(240, 248, 246), // 15: Bright White
            ],
        }
    }

    /// Clean pure-black high-contrast terminal palette inspired by the official `herdr` app.
    pub const fn herdr_dark() -> Self {
        Self {
            default_fg: Rgb::new(230, 237, 243),
            default_bg: Rgb::new(0, 0, 0),
            cursor: Rgb::new(230, 237, 243),
            ansi: [
                // Normal 0..7
                Rgb::new(30, 35, 42),    // 0: Black
                Rgb::new(248, 113, 113), // 1: Red
                Rgb::new(74, 222, 128),  // 2: Green
                Rgb::new(250, 204, 21),  // 3: Yellow
                Rgb::new(96, 165, 250),  // 4: Blue
                Rgb::new(192, 132, 252), // 5: Magenta
                Rgb::new(56, 189, 248),  // 6: Cyan
                Rgb::new(209, 213, 219), // 7: White
                // Bright 8..15
                Rgb::new(107, 114, 128), // 8: Bright Black (Gray)
                Rgb::new(252, 165, 165), // 9: Bright Red
                Rgb::new(134, 239, 172), // 10: Bright Green
                Rgb::new(253, 224, 71),  // 11: Bright Yellow
                Rgb::new(147, 197, 253), // 12: Bright Blue
                Rgb::new(216, 180, 254), // 13: Bright Magenta
                Rgb::new(125, 211, 252), // 14: Bright Cyan
                Rgb::new(249, 250, 251), // 15: Bright White
            ],
        }
    }

    /// Stock Ghostty default terminal palette (`#282c34` background, `#ffffff` foreground).
    pub const fn ghostty_default() -> Self {
        Self {
            default_fg: Rgb::new(255, 255, 255),
            default_bg: Rgb::new(40, 44, 52),
            cursor: Rgb::new(255, 255, 255),
            ansi: [
                Rgb::new(29, 31, 33),    // 0
                Rgb::new(204, 102, 102), // 1
                Rgb::new(181, 189, 104), // 2
                Rgb::new(240, 198, 116), // 3
                Rgb::new(129, 162, 190), // 4
                Rgb::new(178, 148, 187), // 5
                Rgb::new(138, 190, 183), // 6
                Rgb::new(197, 200, 198), // 7
                Rgb::new(102, 102, 102), // 8
                Rgb::new(213, 78, 83),   // 9
                Rgb::new(185, 202, 74),  // 10
                Rgb::new(231, 197, 71),  // 11
                Rgb::new(122, 166, 218), // 12
                Rgb::new(195, 151, 216), // 13
                Rgb::new(112, 192, 177), // 14
                Rgb::new(234, 234, 234), // 15
            ],
        }
    }

    /// Resolve a standard xterm 256-color index (`0..=255`) into 24-bit `Rgb`.
    pub const fn resolve_256(&self, index: u8) -> Rgb {
        if index < 16 {
            return self.ansi[index as usize];
        }
        if index < 232 {
            const CUBE: [u8; 6] = [0, 95, 135, 175, 215, 255];
            let idx = (index - 16) as usize;
            let r = CUBE[idx / 36];
            let g = CUBE[(idx / 6) % 6];
            let b = CUBE[idx % 6];
            return Rgb::new(r, g, b);
        }
        let gray = 8 + (index - 232) * 10;
        Rgb::new(gray, gray, gray)
    }
}
