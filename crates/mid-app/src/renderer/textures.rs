use image::{Rgba, RgbaImage};

/// Atlas dimensions (512x512 crisp nearest-neighbor pixel art, 8x8 grid of 64px cells).
pub const ATLAS_SIZE: u32 = 512;
pub const CELL_PX: u32 = 64;

/// Individual procedural room-slogan banner pixel dimensions (matching the original 512x64 sign).
pub const BANNER_TEX_W: u32 = ATLAS_SIZE;
pub const BANNER_TEX_H: u32 = CELL_PX;

/// UV rectangle `[u0, v0, u1, v1]` inside the procedural texture atlas.
#[derive(Debug, Clone, Copy)]
pub struct AtlasUv {
    pub u0: f32,
    pub v0: f32,
    pub u1: f32,
    pub v1: f32,
}

impl AtlasUv {
    /// Grid cell `(col, row)` with small half-texel inset to prevent nearest-neighbor bleed.
    pub const fn cell(col: u32, row: u32) -> Self {
        Self::span(col, row, 1, 1)
    }

    pub const fn span(col: u32, row: u32, cols: u32, rows: u32) -> Self {
        let s = ATLAS_SIZE as f32;
        let pad = 0.5 / s;
        Self {
            u0: (col * CELL_PX) as f32 / s + pad,
            v0: (row * CELL_PX) as f32 / s + pad,
            u1: ((col + cols) * CELL_PX) as f32 / s - pad,
            v1: ((row + rows) * CELL_PX) as f32 / s - pad,
        }
    }
}

pub mod tiles {
    use super::AtlasUv;

    pub const CARPET: AtlasUv = AtlasUv::cell(0, 0);
    pub const BREAK_FLOOR: AtlasUv = AtlasUv::cell(1, 0);
    pub const WALL_PLASTER: AtlasUv = AtlasUv::cell(2, 0);
    pub const CUBICLE_FABRIC: AtlasUv = AtlasUv::cell(3, 0);
    pub const DESK_LAMINATE: AtlasUv = AtlasUv::cell(4, 0);
    pub const CRT_BEIGE: AtlasUv = AtlasUv::cell(5, 0);
    pub const FILING_CABINET: AtlasUv = AtlasUv::cell(6, 0);
    pub const WOOD_DOOR: AtlasUv = AtlasUv::cell(7, 0);

    pub const CRT_WORKING: AtlasUv = AtlasUv::cell(0, 1);
    pub const CRT_BLOCKED: AtlasUv = AtlasUv::cell(1, 1);
    pub const CRT_IDLE: AtlasUv = AtlasUv::cell(2, 1);
    pub const CRT_OFF: AtlasUv = AtlasUv::cell(3, 1);
    pub const FLUORESCENT: AtlasUv = AtlasUv::cell(4, 1);
    pub const KITCHEN_CABINET: AtlasUv = AtlasUv::cell(5, 1);
    pub const FRIDGE_FRONT: AtlasUv = AtlasUv::cell(6, 1);
    pub const CLOCK_FACE: AtlasUv = AtlasUv::cell(7, 1);

    pub const KEYBOARD: AtlasUv = AtlasUv::cell(0, 2);
    pub const SUIT_FABRIC: AtlasUv = AtlasUv::cell(1, 2);
    pub const SOLID_WHITE: AtlasUv = AtlasUv::cell(2, 2);
    pub const SHADOW_DISC: AtlasUv = AtlasUv::cell(3, 2);
    pub const CORK_MEMO: AtlasUv = AtlasUv::cell(4, 2);
    pub const MICROWAVE: AtlasUv = AtlasUv::cell(5, 2);
    pub const COFFEE_MAKER: AtlasUv = AtlasUv::cell(6, 2);
    pub const WALK_RETICLE: AtlasUv = AtlasUv::cell(7, 2);
    pub const COFFEE_STEAM: AtlasUv = AtlasUv::cell(0, 3);
    pub const CFO_FLOOR: AtlasUv = AtlasUv::cell(1, 3);
    pub const CFO_MAHOGANY: AtlasUv = AtlasUv::cell(2, 3);
    pub const CRT_CFO_CHART: AtlasUv = AtlasUv::cell(3, 3);

    // Wide signage banners:
    pub const CFO_SIGN: AtlasUv = AtlasUv::span(4, 3, 4, 1);
    pub const BREAK_SIGN: AtlasUv = AtlasUv::span(0, 5, 4, 1);
    pub const COFFEE_SIGN: AtlasUv = AtlasUv::span(4, 5, 4, 1);

    // 4-column physical Wall Kanban Board & CFO Executive Metrics Wall Chart (256x128 each):
    pub const KANBAN_BOARD: AtlasUv = AtlasUv::span(0, 6, 4, 2);
    pub const CFO_WALL_CHART: AtlasUv = AtlasUv::span(4, 6, 4, 2);
}

/// Generate the entire retro PS1/PS2 procedural nearest-neighbor texture atlas in memory.
pub fn build_office_atlas() -> RgbaImage {
    let mut img = RgbaImage::from_pixel(ATLAS_SIZE, ATLAS_SIZE, Rgba([220, 220, 215, 255]));

    paint_carpet(&mut img, 0, 0);
    paint_break_floor(&mut img, 1, 0);
    paint_wall_plaster(&mut img, 2, 0);
    paint_cubicle_fabric(&mut img, 3, 0);
    paint_desk_laminate(&mut img, 4, 0);
    paint_crt_beige(&mut img, 5, 0);
    paint_filing_cabinet(&mut img, 6, 0);
    paint_wood_door(&mut img, 7, 0);

    paint_crt_screen(&mut img, 0, 1, CrtStyle::Working);
    paint_crt_screen(&mut img, 1, 1, CrtStyle::Blocked);
    paint_crt_screen(&mut img, 2, 1, CrtStyle::Idle);
    paint_crt_screen(&mut img, 3, 1, CrtStyle::Off);
    paint_fluorescent(&mut img, 4, 1);
    paint_kitchen_cabinet(&mut img, 5, 1);
    paint_fridge(&mut img, 6, 1);
    paint_clock(&mut img, 7, 1);

    paint_keyboard(&mut img, 0, 2);
    paint_suit_fabric(&mut img, 1, 2);
    paint_solid(&mut img, 2, 2, Rgba([242, 242, 238, 255]));
    paint_shadow_disc(&mut img, 3, 2);
    paint_cork_memo(&mut img, 4, 2);
    paint_microwave(&mut img, 5, 2);
    paint_coffee_maker(&mut img, 6, 2);
    paint_walk_reticle(&mut img, 7, 2);
    paint_coffee_steam(&mut img, 0, 3);
    paint_cfo_floor(&mut img, 1, 3);
    paint_cfo_mahogany(&mut img, 2, 3);
    paint_crt_cfo_chart(&mut img, 3, 3);

    paint_cfo_office_sign(&mut img, 4, 3);
    paint_work_is_important_banner(&mut img, 0, 4);
    paint_break_room_sign(&mut img, 0, 5);
    paint_coffee_station_sign(&mut img, 4, 5);
    paint_kanban_board(&mut img, 0, 6);
    paint_cfo_wall_chart(&mut img, 4, 6);

    img
}

fn cell_origin(col: u32, row: u32) -> (u32, u32) {
    (col * CELL_PX, row * CELL_PX)
}

fn hash2(x: u32, y: u32) -> u32 {
    let mut h = x.wrapping_mul(374_761_393).wrapping_add(y.wrapping_mul(668_265_263));
    h = (h ^ (h >> 13)).wrapping_mul(1_274_126_177);
    h ^ (h >> 16)
}

fn paint_solid(img: &mut RgbaImage, col: u32, row: u32, c: Rgba<u8>) {
    let (ox, oy) = cell_origin(col, row);
    for y in 0..CELL_PX {
        for x in 0..CELL_PX {
            img.put_pixel(ox + x, oy + y, c);
        }
    }
}

fn paint_carpet(img: &mut RgbaImage, col: u32, row: u32) {
    let (ox, oy) = cell_origin(col, row);
    // Muted sage-teal Severance office carpet tile with subtle weave + tile seam.
    for y in 0..CELL_PX {
        for x in 0..CELL_PX {
            let n = (hash2(x, y) & 15) as i16 - 7;
            let checker = if ((x / 32) + (y / 32)) % 2 == 0 { 4 } else { -4 };
            let seam = if x == 0 || y == 0 || x == 32 || y == 32 {
                -15
            } else {
                0
            };
            let weave = if (x + y) % 2 == 0 { 2 } else { -2 };
            let r = (96 + checker + seam + weave + n / 2).clamp(40, 200) as u8;
            let g = (113 + checker + seam + weave + n / 2).clamp(45, 210) as u8;
            let b = (108 + checker + seam + weave + n / 2).clamp(45, 210) as u8;
            img.put_pixel(ox + x, oy + y, Rgba([r, g, b, 255]));
        }
    }
}

fn paint_break_floor(img: &mut RgbaImage, col: u32, row: u32) {
    let (ox, oy) = cell_origin(col, row);
    for y in 0..CELL_PX {
        for x in 0..CELL_PX {
            let tx = x % 32;
            let ty = y % 32;
            let alt = if ((x / 32) + (y / 32)) % 2 == 0 { 6 } else { -6 };
            let grout = if tx == 0 || ty == 0 { -24 } else { 0 };
            let grain = (hash2(x, y) & 7) as i16 - 3;
            let r = (162 + alt + grout + grain).clamp(70, 220) as u8;
            let g = (155 + alt + grout + grain).clamp(70, 220) as u8;
            let b = (138 + alt + grout + grain).clamp(65, 210) as u8;
            img.put_pixel(ox + x, oy + y, Rgba([r, g, b, 255]));
        }
    }
}

fn paint_wall_plaster(img: &mut RgbaImage, col: u32, row: u32) {
    let (ox, oy) = cell_origin(col, row);
    for y in 0..CELL_PX {
        for x in 0..CELL_PX {
            let n = (hash2(x / 2, y / 2) & 7) as i16 - 3;
            let c = if y >= CELL_PX - 7 {
                // Dark institutional charcoal baseboard
                Rgba([62, 65, 63, 255])
            } else if y == CELL_PX - 8 {
                Rgba([95, 97, 92, 255])
            } else if y < 3 {
                // Subtle top molding line
                Rgba([162, 160, 148, 255])
            } else {
                let panel_seam = if x == 0 { -8 } else { 0 };
                let r = (206 + n + panel_seam).clamp(120, 235) as u8;
                let g = (203 + n + panel_seam).clamp(120, 235) as u8;
                let b = (188 + n + panel_seam).clamp(115, 225) as u8;
                Rgba([r, g, b, 255])
            };
            img.put_pixel(ox + x, oy + y, c);
        }
    }
}

fn paint_cubicle_fabric(img: &mut RgbaImage, col: u32, row: u32) {
    let (ox, oy) = cell_origin(col, row);
    for y in 0..CELL_PX {
        for x in 0..CELL_PX {
            let border = x < 2 || x >= CELL_PX - 2 || y < 3 || y >= CELL_PX - 3;
            let c = if border {
                Rgba([102, 105, 100, 255])
            } else {
                let weave = if (x % 2 == 0) ^ (y % 2 == 0) { 4 } else { -4 };
                let n = (hash2(x, y) & 7) as i16 - 3;
                let r = (186 + weave + n).clamp(110, 225) as u8;
                let g = (181 + weave + n).clamp(110, 225) as u8;
                let b = (165 + weave + n).clamp(100, 215) as u8;
                Rgba([r, g, b, 255])
            };
            img.put_pixel(ox + x, oy + y, c);
        }
    }
}

fn paint_desk_laminate(img: &mut RgbaImage, col: u32, row: u32) {
    let (ox, oy) = cell_origin(col, row);
    for y in 0..CELL_PX {
        for x in 0..CELL_PX {
            let edge = x < 2 || y < 2 || x >= CELL_PX - 2 || y >= CELL_PX - 2;
            let n = (hash2(x, y / 4) & 5) as i16 - 2;
            let base = if edge { 155 } else { 196 };
            let r = (base + n).clamp(100, 230) as u8;
            let g = (base - 2 + n).clamp(100, 230) as u8;
            let b = (base - 11 + n).clamp(95, 220) as u8;
            img.put_pixel(ox + x, oy + y, Rgba([r, g, b, 255]));
        }
    }
}

fn paint_crt_beige(img: &mut RgbaImage, col: u32, row: u32) {
    let (ox, oy) = cell_origin(col, row);
    for y in 0..CELL_PX {
        for x in 0..CELL_PX {
            let n = (hash2(x, y) & 5) as i16 - 2;
            let is_vent = y > 8 && y < 24 && (y % 3 == 0) && x > 10 && x < 54;
            let is_edge = x < 2 || y < 2 || x >= CELL_PX - 2 || y >= CELL_PX - 2;
            let c = if is_vent {
                Rgba([115, 111, 98, 255])
            } else if is_edge {
                Rgba([162, 156, 138, 255])
            } else {
                Rgba([
                    (207 + n).clamp(140, 235) as u8,
                    (200 + n).clamp(135, 230) as u8,
                    (178 + n).clamp(120, 215) as u8,
                    255,
                ])
            };
            img.put_pixel(ox + x, oy + y, c);
        }
    }
}

fn paint_filing_cabinet(img: &mut RgbaImage, col: u32, row: u32) {
    let (ox, oy) = cell_origin(col, row);
    for y in 0..CELL_PX {
        for x in 0..CELL_PX {
            let drawer_y = y % 16;
            let is_frame = x < 3 || x >= CELL_PX - 3 || y < 2 || y >= CELL_PX - 2;
            let is_gap = drawer_y == 0 || drawer_y == 15;
            let is_label = drawer_y >= 4 && drawer_y <= 7 && x >= 22 && x <= 41;
            let is_handle = drawer_y >= 10 && drawer_y <= 11 && x >= 25 && x <= 38;
            let c = if is_frame {
                Rgba([144, 140, 126, 255])
            } else if is_gap {
                Rgba([92, 90, 82, 255])
            } else if is_handle {
                Rgba([76, 78, 76, 255])
            } else if is_label {
                if drawer_y == 4 || drawer_y == 7 || x == 22 || x == 41 {
                    Rgba([112, 110, 102, 255])
                } else {
                    Rgba([232, 229, 218, 255])
                }
            } else {
                Rgba([186, 181, 164, 255])
            };
            img.put_pixel(ox + x, oy + y, c);
        }
    }
}

fn paint_wood_door(img: &mut RgbaImage, col: u32, row: u32) {
    let (ox, oy) = cell_origin(col, row);
    for y in 0..CELL_PX {
        for x in 0..CELL_PX {
            let grain = (hash2(x / 2, y / 8) & 11) as i16 - 5;
            let frame = x < 4 || x >= CELL_PX - 4 || y < 3 || y >= CELL_PX - 2;
            let knob = x >= 49 && x <= 55 && y >= 31 && y <= 37;
            let c = if knob {
                Rgba([206, 178, 96, 255])
            } else if frame {
                Rgba([118, 86, 58, 255])
            } else {
                Rgba([
                    (158 + grain).clamp(90, 210) as u8,
                    (120 + grain).clamp(70, 175) as u8,
                    (82 + grain).clamp(50, 140) as u8,
                    255,
                ])
            };
            img.put_pixel(ox + x, oy + y, c);
        }
    }
}

#[derive(Clone, Copy)]
enum CrtStyle {
    Working,
    Blocked,
    Idle,
    Off,
}

fn paint_crt_screen(img: &mut RgbaImage, col: u32, row: u32, style: CrtStyle) {
    let (ox, oy) = cell_origin(col, row);
    let (bg, fg, accent) = match style {
        CrtStyle::Working => (
            Rgba([18, 30, 18, 255]),
            Rgba([238, 194, 72, 255]),
            Rgba([106, 232, 128, 255]),
        ),
        CrtStyle::Blocked => (
            Rgba([42, 14, 14, 255]),
            Rgba([248, 88, 72, 255]),
            Rgba([255, 196, 92, 255]),
        ),
        CrtStyle::Idle => (
            Rgba([14, 34, 22, 255]),
            Rgba([76, 236, 134, 255]),
            Rgba([164, 252, 196, 255]),
        ),
        CrtStyle::Off => (
            Rgba([36, 42, 40, 255]),
            Rgba([54, 62, 58, 255]),
            Rgba([48, 54, 52, 255]),
        ),
    };

    for y in 0..CELL_PX {
        for x in 0..CELL_PX {
            let bezel = x < 4 || x >= CELL_PX - 4 || y < 4 || y >= CELL_PX - 4;
            if bezel {
                img.put_pixel(ox + x, oy + y, Rgba([44, 46, 44, 255]));
            } else {
                let scan = if y % 2 == 0 { 1.0 } else { 0.80 };
                let c = Rgba([
                    (bg[0] as f32 * scan) as u8,
                    (bg[1] as f32 * scan) as u8,
                    (bg[2] as f32 * scan) as u8,
                    255,
                ]);
                img.put_pixel(ox + x, oy + y, c);
            }
        }
    }

    match style {
        CrtStyle::Working => {
            // Glowing code/log lines + progress bar at bottom.
            for (idx, line_y) in [10u32, 16, 22, 28, 34, 40].iter().enumerate() {
                let len = 18 + ((idx * 11 + 7) % 30) as u32;
                let col_c = if idx % 3 == 0 { accent } else { fg };
                for x in 8..(8 + len).min(56) {
                    if (x + idx as u32) % 9 != 0 {
                        img.put_pixel(ox + x, oy + *line_y, col_c);
                        img.put_pixel(ox + x, oy + *line_y + 1, col_c);
                    }
                }
            }
            for x in 8..46 {
                img.put_pixel(ox + x, oy + 50, fg);
                img.put_pixel(ox + x, oy + 51, fg);
                img.put_pixel(ox + x, oy + 52, fg);
            }
        }
        CrtStyle::Blocked => {
            // Urgent crimson border + exclamation emblem + warning bars.
            for i in 7..57 {
                img.put_pixel(ox + i, oy + 7, fg);
                img.put_pixel(ox + i, oy + 56, fg);
                img.put_pixel(ox + 7, oy + i, fg);
                img.put_pixel(ox + 56, oy + i, fg);
            }
            draw_text_5x7(img, ox + 11, oy + 16, "BLOCKED", fg, 1);
            draw_text_5x7(img, ox + 15, oy + 32, "! HOLD", accent, 1);
            for x in 12..52 {
                img.put_pixel(ox + x, oy + 46, fg);
                img.put_pixel(ox + x, oy + 47, fg);
            }
        }
        CrtStyle::Idle => {
            draw_text_5x7(img, ox + 10, oy + 14, "READY", fg, 1);
            draw_text_5x7(img, ox + 10, oy + 28, "> IDLE", accent, 1);
            for y in 42..49 {
                for x in 10..16 {
                    img.put_pixel(ox + x, oy + y, fg);
                }
            }
        }
        CrtStyle::Off => {
            // Subtle glass reflection diagonal.
            for i in 10..26 {
                img.put_pixel(ox + i, oy + (34 - i), accent);
            }
        }
    }
}

fn paint_fluorescent(img: &mut RgbaImage, col: u32, row: u32) {
    let (ox, oy) = cell_origin(col, row);
    for y in 0..CELL_PX {
        for x in 0..CELL_PX {
            let rim = y < 6 || y >= CELL_PX - 6;
            let c = if rim {
                Rgba([196, 204, 200, 255])
            } else {
                Rgba([244, 252, 248, 255])
            };
            img.put_pixel(ox + x, oy + y, c);
        }
    }
}

fn paint_kitchen_cabinet(img: &mut RgbaImage, col: u32, row: u32) {
    let (ox, oy) = cell_origin(col, row);
    for y in 0..CELL_PX {
        for x in 0..CELL_PX {
            let c = if y < 10 {
                // Dark slate countertop
                Rgba([78, 82, 80, 255])
            } else if y < 14 {
                Rgba([112, 92, 68, 255])
            } else if x % 32 == 0 || x % 32 == 31 || y == 62 {
                Rgba([110, 86, 58, 255])
            } else if y >= 24 && y <= 34 && (x % 32 == 26 || x % 32 == 27) {
                // Handle
                Rgba([188, 192, 194, 255])
            } else {
                Rgba([176, 144, 102, 255])
            };
            img.put_pixel(ox + x, oy + y, c);
        }
    }
}

fn paint_fridge(img: &mut RgbaImage, col: u32, row: u32) {
    let (ox, oy) = cell_origin(col, row);
    for y in 0..CELL_PX {
        for x in 0..CELL_PX {
            let c = if x < 3 || x >= CELL_PX - 3 || y < 3 || y >= CELL_PX - 3 {
                Rgba([138, 142, 142, 255])
            } else if y == 21 || y == 22 {
                Rgba([88, 92, 92, 255])
            } else if x >= 48 && x <= 51 && ((y >= 8 && y <= 17) || (y >= 28 && y <= 44)) {
                Rgba([226, 232, 234, 255])
            } else {
                let sheen = if x > 10 && x < 22 { 10 } else { 0 };
                Rgba([186 + sheen, 190 + sheen, 188 + sheen, 255])
            };
            img.put_pixel(ox + x, oy + y, c);
        }
    }
}

fn paint_clock(img: &mut RgbaImage, col: u32, row: u32) {
    let (ox, oy) = cell_origin(col, row);
    for y in 0..CELL_PX {
        for x in 0..CELL_PX {
            let dx = x as f32 - 31.5;
            let dy = y as f32 - 31.5;
            let r = (dx * dx + dy * dy).sqrt();
            let c = if r > 30.0 {
                Rgba([0, 0, 0, 0])
            } else if r > 26.5 {
                Rgba([56, 58, 56, 255])
            } else {
                Rgba([236, 234, 224, 255])
            };
            img.put_pixel(ox + x, oy + y, c);
        }
    }
    // 12 / 3 / 6 / 9 markers + clock hands.
    for &(tx, ty) in &[(31, 9), (31, 52), (9, 31), (52, 31)] {
        for dy in 0..3 {
            for dx in 0..3 {
                img.put_pixel(ox + tx + dx, oy + ty + dy, Rgba([44, 46, 44, 255]));
            }
        }
    }
    for i in 0..16 {
        img.put_pixel(ox + 32, oy + 32 - i, Rgba([38, 40, 38, 255]));
        img.put_pixel(ox + 32 + i * 3 / 4, oy + 32 + i / 3, Rgba([38, 40, 38, 255]));
    }
}

fn paint_keyboard(img: &mut RgbaImage, col: u32, row: u32) {
    let (ox, oy) = cell_origin(col, row);
    for y in 0..CELL_PX {
        for x in 0..CELL_PX {
            let border = x < 4 || x >= CELL_PX - 4 || y < 6 || y >= CELL_PX - 6;
            let key_gap = (x % 6 == 0) || (y % 10 == 0);
            let c = if border {
                Rgba([176, 170, 152, 255])
            } else if key_gap {
                Rgba([112, 108, 96, 255])
            } else {
                Rgba([218, 212, 194, 255])
            };
            img.put_pixel(ox + x, oy + y, c);
        }
    }
}

fn paint_suit_fabric(img: &mut RgbaImage, col: u32, row: u32) {
    let (ox, oy) = cell_origin(col, row);
    for y in 0..CELL_PX {
        for x in 0..CELL_PX {
            let weave = if (x + y) % 2 == 0 { 242 } else { 232 };
            img.put_pixel(ox + x, oy + y, Rgba([weave, weave, weave, 255]));
        }
    }
}

fn paint_shadow_disc(img: &mut RgbaImage, col: u32, row: u32) {
    let (ox, oy) = cell_origin(col, row);
    for y in 0..CELL_PX {
        for x in 0..CELL_PX {
            let dx = (x as f32 - 31.5) / 29.0;
            let dy = (y as f32 - 31.5) / 29.0;
            let d = (dx * dx + dy * dy).sqrt();
            let a = ((1.0 - d).clamp(0.0, 1.0).powf(1.5) * 145.0) as u8;
            img.put_pixel(ox + x, oy + y, Rgba([18, 24, 22, a]));
        }
    }
}

fn paint_cork_memo(img: &mut RgbaImage, col: u32, row: u32) {
    let (ox, oy) = cell_origin(col, row);
    for y in 0..CELL_PX {
        for x in 0..CELL_PX {
            let border = x < 3 || x >= CELL_PX - 3 || y < 3 || y >= CELL_PX - 3;
            let memo_a = x >= 8 && x <= 28 && y >= 10 && y <= 34;
            let memo_b = x >= 34 && x <= 54 && y >= 16 && y <= 46;
            let sticky = x >= 12 && x <= 26 && y >= 38 && y <= 54;
            let c = if border {
                Rgba([118, 114, 102, 255])
            } else if memo_a || memo_b {
                if y % 5 == 0 {
                    Rgba([150, 152, 148, 255])
                } else {
                    Rgba([234, 232, 224, 255])
                }
            } else if sticky {
                Rgba([234, 214, 118, 255])
            } else {
                Rgba([164, 134, 98, 255])
            };
            img.put_pixel(ox + x, oy + y, c);
        }
    }
}

fn paint_microwave(img: &mut RgbaImage, col: u32, row: u32) {
    let (ox, oy) = cell_origin(col, row);
    for y in 0..CELL_PX {
        for x in 0..CELL_PX {
            let win = x >= 6 && x <= 42 && y >= 10 && y <= 52;
            let led = x >= 47 && x <= 57 && y >= 14 && y <= 22;
            let c = if win {
                Rgba([42, 46, 48, 255])
            } else if led {
                Rgba([72, 210, 128, 255])
            } else {
                Rgba([206, 202, 190, 255])
            };
            img.put_pixel(ox + x, oy + y, c);
        }
    }
}

fn paint_coffee_maker(img: &mut RgbaImage, col: u32, row: u32) {
    let (ox, oy) = cell_origin(col, row);
    for y in 0..CELL_PX {
        for x in 0..CELL_PX {
            let trim = !(4..CELL_PX - 4).contains(&y) || !(4..CELL_PX - 4).contains(&x);
            let brew_head = (4..=20).contains(&y);
            let carafe = (13..=49).contains(&x) && (27..=57).contains(&y);
            let carafe_rim = carafe && (x == 13 || x == 49 || y == 27 || y == 57);
            let highlight = (18..=21).contains(&x) && (31..=53).contains(&y);
            let led = (45..=53).contains(&x) && (9..=15).contains(&y);
            let switch = (11..=22).contains(&x) && (10..=14).contains(&y);
            let c = if led {
                Rgba([232, 74, 58, 255])
            } else if switch {
                Rgba([164, 168, 166, 255])
            } else if carafe_rim {
                Rgba([146, 156, 158, 255])
            } else if carafe {
                if y > 38 {
                    if highlight {
                        Rgba([96, 66, 48, 255])
                    } else {
                        Rgba([48, 28, 18, 255])
                    }
                } else if highlight {
                    Rgba([186, 198, 200, 255])
                } else {
                    Rgba([116, 128, 130, 255])
                }
            } else if trim {
                Rgba([42, 44, 46, 255])
            } else if brew_head {
                Rgba([76, 80, 82, 255])
            } else {
                Rgba([54, 56, 58, 255])
            };
            img.put_pixel(ox + x, oy + y, c);
        }
    }
}

fn paint_coffee_steam(img: &mut RgbaImage, col: u32, row: u32) {
    let (ox, oy) = cell_origin(col, row);
    for y in 0..CELL_PX {
        for x in 0..CELL_PX {
            // Soft wispy curling steam puff with smooth edge falloff.
            let nx = (x as f32 - 31.5) / 26.0;
            let ny = (y as f32 - 31.5) / 28.0;
            let curl = (ny * 3.1).sin() * 0.22;
            let dx = nx - curl;
            let d = (dx * dx * 1.45 + ny * ny).sqrt();
            let puff = (1.0 - d).clamp(0.0, 1.0).powf(1.65);
            let grain = 0.88 + 0.12 * (((hash2(x / 2, y / 2) & 15) as f32) / 15.0);
            let a = (puff * grain * 155.0).clamp(0.0, 255.0) as u8;
            img.put_pixel(ox + x, oy + y, Rgba([244, 240, 232, a]));
        }
    }
}

fn paint_coffee_station_sign(img: &mut RgbaImage, col: u32, row: u32) {
    let (ox, oy) = cell_origin(col, row);
    let w = CELL_PX * 4;
    let h = CELL_PX;
    for y in 0..h {
        for x in 0..w {
            let border = !(4..h - 4).contains(&y) || !(4..w - 4).contains(&x);
            let accent = (4..10).contains(&y) && (4..w - 4).contains(&x);
            let c = if border {
                Rgba([72, 62, 54, 255])
            } else if accent {
                Rgba([118, 78, 48, 255])
            } else {
                Rgba([230, 224, 210, 255])
            };
            img.put_pixel(ox + x, oy + y, c);
        }
    }
    draw_text_5x7(img, ox + 16, oy + 16, "COFFEE STATION", Rgba([46, 38, 32, 255]), 2);
    draw_text_5x7(
        img,
        ox + 42,
        oy + 42,
        "FUEL IS MANDATORY",
        Rgba([112, 82, 54, 255]),
        1,
    );
}

fn paint_walk_reticle(img: &mut RgbaImage, col: u32, row: u32) {
    let (ox, oy) = cell_origin(col, row);
    for y in 0..CELL_PX {
        for x in 0..CELL_PX {
            let dx = x as f32 - 31.5;
            let dy = y as f32 - 31.5;
            let r = (dx * dx + dy * dy).sqrt();
            let ring = (r > 22.0 && r < 27.0) || (r > 6.0 && r < 10.0);
            let c = if ring {
                Rgba([92, 238, 148, 235])
            } else {
                Rgba([0, 0, 0, 0])
            };
            img.put_pixel(ox + x, oy + y, c);
        }
    }
}

/// Build a dedicated procedural pixel-art banner atlas containing one crisp institutional
/// wall sign per host room slogan, plus each banner's inset UV rectangle.
pub fn build_room_banner_atlas(slogans: &[&str]) -> (RgbaImage, Vec<AtlasUv>) {
    let count = slogans.len().max(1);
    let max_rows_per_col = 32usize;
    let cols = count.div_ceil(max_rows_per_col).max(1) as u32;
    let rows = count.min(max_rows_per_col).max(1) as u32;
    let tex_w = cols * BANNER_TEX_W;
    let tex_h = rows * BANNER_TEX_H;

    let mut img = RgbaImage::from_pixel(tex_w, tex_h, Rgba([234, 231, 220, 255]));
    let mut uvs = Vec::with_capacity(slogans.len());

    if slogans.is_empty() {
        paint_slogan_banner(&mut img, 0, 0, "THE WORK IS IMPORTANT");
        return (img, uvs);
    }

    let pad_u = 0.5 / tex_w as f32;
    let pad_v = 0.5 / tex_h as f32;
    for (i, &slogan) in slogans.iter().enumerate() {
        let col = (i / rows as usize) as u32;
        let row = (i % rows as usize) as u32;
        let ox = col * BANNER_TEX_W;
        let oy = row * BANNER_TEX_H;
        paint_slogan_banner(&mut img, ox, oy, slogan);
        uvs.push(AtlasUv {
            u0: ox as f32 / tex_w as f32 + pad_u,
            v0: oy as f32 / tex_h as f32 + pad_v,
            u1: (ox + BANNER_TEX_W) as f32 / tex_w as f32 - pad_u,
            v1: (oy + BANNER_TEX_H) as f32 / tex_h as f32 - pad_v,
        });
    }

    (img, uvs)
}

fn paint_work_is_important_banner(img: &mut RgbaImage, col: u32, row: u32) {
    let (ox, oy) = cell_origin(col, row);
    paint_slogan_banner(img, ox, oy, "THE WORK IS IMPORTANT");
}

fn text_pixel_width(text: &str, scale: u32) -> u32 {
    let len = text.chars().count() as u32;
    if len == 0 {
        0
    } else {
        len * 6 * scale - scale
    }
}

/// Split a long slogan into two visually balanced uppercase lines at a word boundary.
fn split_two_balanced_lines(text: &str) -> (String, String) {
    let words: Vec<&str> = text.split_whitespace().collect();
    if words.len() <= 1 {
        return (text.trim().to_string(), String::new());
    }
    let mut best_split = 1usize;
    let mut best_score = (usize::MAX, usize::MAX);
    for split in 1..words.len() {
        let l1: usize = words[..split].iter().map(|w| w.len()).sum::<usize>() + (split - 1);
        let l2: usize =
            words[split..].iter().map(|w| w.len()).sum::<usize>() + (words.len() - split - 1);
        let score = (l1.max(l2), l1.abs_diff(l2));
        if score < best_score {
            best_score = score;
            best_split = split;
        }
    }
    (words[..best_split].join(" "), words[best_split..].join(" "))
}

/// Paint one 512x64 framed institutional wall banner with crisp centered 1-line or 2-line lettering.
fn paint_slogan_banner(img: &mut RgbaImage, ox: u32, oy: u32, text: &str) {
    let w = BANNER_TEX_W;
    let h = BANNER_TEX_H;
    for y in 0..h {
        for x in 0..w {
            let border = y < 4 || y >= h - 4 || x < 4 || x >= w - 4;
            let inner = y == 7 || y == h - 8;
            let c = if border {
                Rgba([78, 82, 78, 255])
            } else if inner {
                Rgba([150, 152, 144, 255])
            } else {
                Rgba([234, 231, 220, 255])
            };
            img.put_pixel(ox + x, oy + y, c);
        }
    }

    let ink = Rgba([40, 44, 42, 255]);
    let usable_w = w - 24;
    let cleaned = text.trim();

    if text_pixel_width(cleaned, 3) <= usable_w {
        let scale = 3u32;
        let tw = text_pixel_width(cleaned, scale);
        let start_x = ox + (w.saturating_sub(tw)) / 2;
        let start_y = oy + (h.saturating_sub(7 * scale)) / 2;
        draw_text_5x7(img, start_x, start_y, cleaned, ink, scale);
        return;
    }

    let (line1, line2) = split_two_balanced_lines(cleaned);
    let max_line_w_2 = text_pixel_width(&line1, 2).max(text_pixel_width(&line2, 2));
    if !line2.is_empty() && max_line_w_2 <= usable_w {
        let scale = 2u32;
        let x1 = ox + (w.saturating_sub(text_pixel_width(&line1, scale))) / 2;
        let x2 = ox + (w.saturating_sub(text_pixel_width(&line2, scale))) / 2;
        draw_text_5x7(img, x1, oy + 15, &line1, ink, scale);
        draw_text_5x7(img, x2, oy + 35, &line2, ink, scale);
    } else if text_pixel_width(cleaned, 2) <= usable_w {
        let scale = 2u32;
        let tw = text_pixel_width(cleaned, scale);
        let start_x = ox + (w.saturating_sub(tw)) / 2;
        let start_y = oy + (h.saturating_sub(7 * scale)) / 2;
        draw_text_5x7(img, start_x, start_y, cleaned, ink, scale);
    } else {
        let scale = 1u32;
        let x1 = ox + (w.saturating_sub(text_pixel_width(&line1, scale))) / 2;
        if line2.is_empty() {
            draw_text_5x7(img, x1, oy + (h - 7) / 2, &line1, ink, scale);
        } else {
            let x2 = ox + (w.saturating_sub(text_pixel_width(&line2, scale))) / 2;
            draw_text_5x7(img, x1, oy + 21, &line1, ink, scale);
            draw_text_5x7(img, x2, oy + 35, &line2, ink, scale);
        }
    }
}

fn paint_break_room_sign(img: &mut RgbaImage, col: u32, row: u32) {
    let (ox, oy) = cell_origin(col, row);
    let w = CELL_PX * 4;
    let h = CELL_PX;
    for y in 0..h {
        for x in 0..w {
            let border = y < 4 || y >= h - 4 || x < 4 || x >= w - 4;
            let c = if border {
                Rgba([72, 78, 76, 255])
            } else {
                Rgba([226, 224, 214, 255])
            };
            img.put_pixel(ox + x, oy + y, c);
        }
    }
    draw_text_5x7(img, ox + 22, oy + 14, "BREAK ROOM", Rgba([44, 48, 46, 255]), 3);
    draw_text_5x7(
        img,
        ox + 36,
        oy + 44,
        "15 MIN MANDATORY",
        Rgba([88, 96, 92, 255]),
        1,
    );
}

/// Procedural 256x128 retro corporate 4-column Wall Kanban Board (`TODO / PROG / REV / DONE`).
fn paint_kanban_board(img: &mut RgbaImage, col: u32, row: u32) {
    let (ox, oy) = cell_origin(col, row);
    let w = CELL_PX * 4; // 256
    let h = CELL_PX * 2; // 128

    // Base dark slate frame + matte off-white magnetic board interior.
    for y in 0..h {
        for x in 0..w {
            let outer_frame = x < 6 || x >= w - 6 || y < 6 || y >= h - 6;
            let inner_bevel = !outer_frame && (x == 6 || x == w - 7 || y == 6 || y == h - 7);
            let top_banner = !outer_frame && !inner_bevel && y < 23;
            let c = if outer_frame {
                let n = (hash2(x, y) & 3) as i16 - 1;
                Rgba([
                    (40 + n).clamp(24, 70) as u8,
                    (48 + n).clamp(30, 80) as u8,
                    (52 + n).clamp(34, 86) as u8,
                    255,
                ])
            } else if inner_bevel {
                Rgba([76, 88, 92, 255])
            } else if top_banner {
                if y == 22 {
                    Rgba([74, 92, 96, 255])
                } else {
                    Rgba([22, 32, 38, 255])
                }
            } else {
                // Subtle matte whiteboard enamel with faint horizontal tracking lines.
                let n = (hash2(x / 2, y / 2) & 3) as i16 - 1;
                let rule = if y > 40 && (y - 40) % 14 == 0 { -8 } else { 0 };
                Rgba([
                    (212 + n + rule).clamp(170, 235) as u8,
                    (215 + n + rule).clamp(172, 238) as u8,
                    (206 + n + rule).clamp(165, 230) as u8,
                    255,
                ])
            };
            img.put_pixel(ox + x, oy + y, c);
        }
    }

    // Institutional board title strip.
    let title = "FACTORY KANBAN";
    let title_w = (title.len() as u32) * 6;
    draw_text_5x7(
        img,
        ox + (w - title_w) / 2,
        oy + 11,
        title,
        Rgba([224, 236, 232, 255]),
        1,
    );
    // Decorative status pips on left & right of title strip.
    for &(px, col_rgb) in &[
        (14u32, Rgba([96, 165, 250, 255])),
        (22, Rgba([242, 194, 78, 255])),
        (30, Rgba([176, 132, 248, 255])),
        (38, Rgba([82, 224, 134, 255])),
    ] {
        for dy in 0..4 {
            for dx in 0..4 {
                img.put_pixel(ox + px + dx, oy + 12 + dy, col_rgb);
            }
        }
    }

    // 4 equal columns spanning x = 8..248 (60px each): TODO | PROG | REV | DONE.
    let cols_meta: [(&str, Rgba<u8>, Rgba<u8>); 4] = [
        ("TODO", Rgba([86, 148, 232, 255]), Rgba([34, 46, 58, 255])),
        ("PROG", Rgba([238, 188, 66, 255]), Rgba([52, 46, 30, 255])),
        ("REV", Rgba([168, 122, 240, 255]), Rgba([44, 36, 56, 255])),
        ("DONE", Rgba([74, 212, 126, 255]), Rgba([28, 50, 40, 255])),
    ];

    for (idx, &(label, accent, hdr_bg)) in cols_meta.iter().enumerate() {
        let cx0 = 8 + (idx as u32) * 60;
        let cx1 = cx0 + 60;

        // Column header band (y = 23..40): top 4px accent bar + dark slate header plate.
        for y in 23..40 {
            for x in cx0..cx1 {
                let c = if y < 27 {
                    accent
                } else if y == 39 {
                    Rgba([88, 98, 100, 255])
                } else {
                    hdr_bg
                };
                img.put_pixel(ox + x, oy + y, c);
            }
        }

        // Centered 5x7 column label.
        let lw = (label.len() as u32) * 6;
        let lx = cx0 + (60 - lw) / 2;
        draw_text_5x7(img, ox + lx, oy + 30, label, Rgba([234, 240, 236, 255]), 1);

        // Subtle vertical column divider rail between columns.
        if idx > 0 {
            for y in 23..(h - 7) {
                img.put_pixel(ox + cx0, oy + y, Rgba([66, 76, 80, 255]));
                img.put_pixel(ox + cx0 - 1, oy + y, Rgba([138, 144, 138, 255]));
            }
        }
    }
}

fn paint_cfo_floor(img: &mut RgbaImage, col: u32, row: u32) {
    let (ox, oy) = cell_origin(col, row);
    // Warm executive walnut wood parquet tiles with staggered plank joints.
    for y in 0..CELL_PX {
        for x in 0..CELL_PX {
            let plank_h = 16u32;
            let plank_row = y / plank_h;
            let shift = (plank_row % 2) * 32;
            let px = (x + shift) % 64;
            let py = y % plank_h;
            let seam = if py == 0 || px == 0 { -22 } else { 0 };
            let tone = match (plank_row + ((x + shift) / 64)) % 3 {
                0 => 6,
                1 => -5,
                _ => 1,
            };
            let grain = (hash2(x / 3, y) & 11) as i16 - 5;
            let r = (122 + tone + seam + grain).clamp(55, 175) as u8;
            let g = (88 + tone + seam + grain * 3 / 4).clamp(40, 135) as u8;
            let b = (60 + tone + seam + grain / 2).clamp(28, 102) as u8;
            img.put_pixel(ox + x, oy + y, Rgba([r, g, b, 255]));
        }
    }
}

fn paint_cfo_mahogany(img: &mut RgbaImage, col: u32, row: u32) {
    let (ox, oy) = cell_origin(col, row);
    for y in 0..CELL_PX {
        for x in 0..CELL_PX {
            let edge = x < 2 || y < 2 || x >= CELL_PX - 2 || y >= CELL_PX - 2;
            let grain = (hash2(x / 2, y / 6) & 9) as i16 - 4;
            let (br, bg, bb) = if edge {
                (72, 40, 28)
            } else {
                (104, 58, 40)
            };
            let r = (br + grain).clamp(40, 150) as u8;
            let g = (bg + grain / 2).clamp(24, 100) as u8;
            let b = (bb + grain / 3).clamp(16, 75) as u8;
            img.put_pixel(ox + x, oy + y, Rgba([r, g, b, 255]));
        }
    }
}

fn paint_crt_cfo_chart(img: &mut RgbaImage, col: u32, row: u32) {
    let (ox, oy) = cell_origin(col, row);
    for y in 0..CELL_PX {
        for x in 0..CELL_PX {
            let bezel = x < 4 || x >= CELL_PX - 4 || y < 4 || y >= CELL_PX - 4;
            if bezel {
                img.put_pixel(ox + x, oy + y, Rgba([40, 44, 42, 255]));
            } else {
                let scan = if y % 2 == 0 { 1.0 } else { 0.82 };
                let grid = if y % 12 == 0 || x % 12 == 0 { 10 } else { 0 };
                let c = Rgba([
                    (((12 + grid) as f32) * scan) as u8,
                    (((32 + grid) as f32) * scan) as u8,
                    (((26 + grid) as f32) * scan) as u8,
                    255,
                ]);
                img.put_pixel(ox + x, oy + y, c);
            }
        }
    }
    // Header ticker
    draw_text_5x7(img, ox + 9, oy + 8, "CFO KPI", Rgba([242, 206, 86, 255]), 1);
    // Rising financial emerald/amber bar chart inside CRT
    let heights: [(u32, Rgba<u8>); 7] = [
        (10, Rgba([72, 220, 146, 255])),
        (15, Rgba([72, 220, 146, 255])),
        (13, Rgba([242, 198, 78, 255])),
        (21, Rgba([72, 220, 146, 255])),
        (26, Rgba([72, 220, 146, 255])),
        (24, Rgba([242, 198, 78, 255])),
        (32, Rgba([126, 248, 174, 255])),
    ];
    for (i, &(bh, col_c)) in heights.iter().enumerate() {
        let bx0 = 9 + (i as u32) * 7;
        for y in (54 - bh)..54 {
            for x in bx0..(bx0 + 5) {
                img.put_pixel(ox + x, oy + y, col_c);
            }
        }
    }
    // Baseline axis
    for x in 8..56 {
        img.put_pixel(ox + x, oy + 54, Rgba([168, 214, 192, 255]));
    }
}

fn paint_cfo_office_sign(img: &mut RgbaImage, col: u32, row: u32) {
    let (ox, oy) = cell_origin(col, row);
    let w = CELL_PX * 4;
    let h = CELL_PX;
    for y in 0..h {
        for x in 0..w {
            let outer = y < 4 || y >= h - 4 || x < 4 || x >= w - 4;
            let brass_trim = !outer && (y == 4 || y == 5 || y == h - 6 || y == h - 5 || x == 4 || x == 5 || x == w - 6 || x == w - 5);
            let c = if outer {
                Rgba([30, 38, 36, 255])
            } else if brass_trim {
                Rgba([212, 174, 82, 255])
            } else {
                Rgba([22, 46, 40, 255])
            };
            img.put_pixel(ox + x, oy + y, c);
        }
    }
    draw_text_5x7(img, ox + 36, oy + 13, "CFO OFFICE", Rgba([242, 212, 118, 255]), 3);
    draw_text_5x7(
        img,
        ox + 44,
        oy + 43,
        "AGENT ANALYTICS",
        Rgba([164, 228, 192, 255]),
        1,
    );
}

/// Procedural 256x128 executive analytics wall board (`Q4 AGENT METRICS`) for the CFO Office.
fn paint_cfo_wall_chart(img: &mut RgbaImage, col: u32, row: u32) {
    let (ox, oy) = cell_origin(col, row);
    let w = CELL_PX * 4;
    let h = CELL_PX * 2;
    for y in 0..h {
        for x in 0..w {
            let frame = x < 6 || x >= w - 6 || y < 6 || y >= h - 6;
            let brass = !frame && (x == 6 || x == w - 7 || y == 6 || y == h - 7);
            let top_bar = !frame && !brass && y < 24;
            let c = if frame {
                Rgba([62, 38, 26, 255])
            } else if brass {
                Rgba([206, 168, 82, 255])
            } else if top_bar {
                Rgba([18, 34, 32, 255])
            } else {
                let grid_h = y > 28 && y < 108 && (y - 28) % 16 == 0 && x > 18 && x < w - 16;
                let grid_v = x > 18 && x < w - 16 && (x - 18) % 24 == 0 && y > 28 && y < 108;
                if grid_h || grid_v {
                    Rgba([30, 48, 46, 255])
                } else {
                    Rgba([16, 26, 28, 255])
                }
            };
            img.put_pixel(ox + x, oy + y, c);
        }
    }
    let title = "Q4 AGENT METRICS // ROI";
    let tw = (title.len() as u32) * 6;
    draw_text_5x7(
        img,
        ox + (w - tw) / 2,
        oy + 11,
        title,
        Rgba([242, 212, 118, 255]),
        1,
    );

    // Axes
    for x in 20..(w - 16) {
        img.put_pixel(ox + x, oy + 106, Rgba([130, 162, 156, 255]));
    }
    for y in 30..107 {
        img.put_pixel(ox + 20, oy + y, Rgba([130, 162, 156, 255]));
    }

    // Dual-series bars: emerald (commits) & amber (tickets)
    let bars: [(u32, u32); 9] = [
        (22, 12),
        (30, 18),
        (26, 15),
        (42, 24),
        (38, 22),
        (54, 32),
        (48, 28),
        (64, 38),
        (70, 44),
    ];
    for (i, &(h_a, h_b)) in bars.iter().enumerate() {
        let bx = 28 + (i as u32) * 23;
        for y in (106 - h_a)..106 {
            for x in bx..(bx + 8) {
                img.put_pixel(ox + x, oy + y, Rgba([72, 218, 138, 255]));
            }
        }
        for y in (106 - h_b)..106 {
            for x in (bx + 9)..(bx + 16) {
                img.put_pixel(ox + x, oy + y, Rgba([242, 194, 78, 255]));
            }
        }
    }

    // Trendline connecting peak centers
    for i in 0..(bars.len() - 1) {
        let x0 = (34 + i * 23) as f32;
        let y0 = (100 - bars[i].0) as f32;
        let x1 = (34 + (i + 1) * 23) as f32;
        let y1 = (100 - bars[i + 1].0) as f32;
        for step in 0..=24 {
            let t = step as f32 / 24.0;
            let px = (x0 + (x1 - x0) * t).round() as u32;
            let py = (y0 + (y1 - y0) * t).round() as u32;
            for dy in 0..2 {
                if px < w - 8 && py + dy < h - 8 {
                    img.put_pixel(ox + px, oy + py + dy, Rgba([255, 228, 128, 255]));
                }
            }
        }
    }
    draw_text_5x7(
        img,
        ox + 22,
        oy + 111,
        "COMMITS   TICKETS   VELOCITY+",
        Rgba([176, 206, 198, 255]),
        1,
    );
}

/// Crisp embedded 5x7 uppercase bitmap font painter for signage & CRT textures.
fn draw_text_5x7(
    img: &mut RgbaImage,
    start_x: u32,
    start_y: u32,
    text: &str,
    color: Rgba<u8>,
    scale: u32,
) {
    let mut cx = start_x;
    for ch in text.chars() {
        let rows = glyph_5x7(ch);
        for (ry, &bits) in rows.iter().enumerate() {
            for rx in 0..5u32 {
                if (bits & (1 << (4 - rx))) != 0 {
                    for sy in 0..scale {
                        for sx in 0..scale {
                            let px = cx + rx * scale + sx;
                            let py = start_y + (ry as u32) * scale + sy;
                            if px < img.width() && py < img.height() {
                                img.put_pixel(px, py, color);
                            }
                        }
                    }
                }
            }
        }
        cx += 6 * scale;
    }
}

fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch.to_ascii_uppercase() {
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x12, 0x12, 0x0C],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x06, 0x08, 0x10, 0x1F],
        '3' => [0x1E, 0x01, 0x01, 0x0E, 0x01, 0x01, 0x1E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x0E, 0x10, 0x1E, 0x11, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        '+' => [0x00, 0x04, 0x04, 0x1F, 0x04, 0x04, 0x00],
        '$' => [0x04, 0x0F, 0x14, 0x0E, 0x05, 0x1E, 0x04],
        '%' => [0x18, 0x19, 0x02, 0x04, 0x08, 0x13, 0x03],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        '/' => [0x01, 0x02, 0x02, 0x04, 0x08, 0x08, 0x10],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        ':' => [0x00, 0x04, 0x04, 0x00, 0x04, 0x04, 0x00],
        '!' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04],
        '?' => [0x0E, 0x11, 0x01, 0x06, 0x04, 0x00, 0x04],
        '\'' => [0x04, 0x04, 0x08, 0x00, 0x00, 0x00, 0x00],
        ',' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x08],
        '>' => [0x10, 0x08, 0x04, 0x02, 0x04, 0x08, 0x10],
        _ => [0; 7],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn room_banner_atlas_paints_all_slogans_with_distinct_textures_and_valid_uvs() {
        let (img, uvs) = build_room_banner_atlas(mid_core::WALL_SLOGANS);
        assert_eq!(uvs.len(), mid_core::WALL_SLOGANS.len());
        assert!(img.width() >= BANNER_TEX_W);
        assert!(img.height() >= BANNER_TEX_H);

        for uv in &uvs {
            assert!(uv.u0 >= 0.0 && uv.u0 < uv.u1 && uv.u1 <= 1.0);
            assert!(uv.v0 >= 0.0 && uv.v0 < uv.v1 && uv.v1 <= 1.0);
        }

        // Verify two different slogans produce distinct rendered pixel data (not identical tiles).
        let (pair_img, pair_uvs) = build_room_banner_atlas(&[
            "THE WORK IS IMPORTANT",
            "THE BEATINGS WILL CONTINUE UNTIL MORALE IMPROVES",
        ]);
        assert_eq!(pair_uvs.len(), 2);
        let top_row: Vec<u8> = pair_img
            .pixels()
            .take((BANNER_TEX_W * BANNER_TEX_H) as usize)
            .flat_map(|p| p.0)
            .collect();
        let bot_row: Vec<u8> = pair_img
            .pixels()
            .skip((BANNER_TEX_W * BANNER_TEX_H) as usize)
            .take((BANNER_TEX_W * BANNER_TEX_H) as usize)
            .flat_map(|p| p.0)
            .collect();
        assert_ne!(top_row, bot_row, "distinct slogans must render distinct banners");
    }
}
