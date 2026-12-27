use mid_term::{Palette, Rgb, TerminalEmulator};

#[test]
fn sgr_16_256_and_truecolor_and_attributes() {
    let mut emu = TerminalEmulator::new(80, 10);
    let palette = *emu.palette();

    // Standard 16-color + bright + reset + bold/dim/italic/underline/inverse
    emu.feed_bytes(b"\x1b[31;42mA\x1b[91;104mB\x1b[0mC\x1b[1;2;3;4;7mD\x1b[22;23;24;27mE");

    let row0 = &emu.visible_rows()[0];
    assert_eq!(row0[0].ch, 'A');
    assert_eq!(row0[0].fg, palette.ansi[1]);
    assert_eq!(row0[0].bg, palette.ansi[2]);

    assert_eq!(row0[1].ch, 'B');
    assert_eq!(row0[1].fg, palette.ansi[9]);
    assert_eq!(row0[1].bg, palette.ansi[12]);

    assert_eq!(row0[2].ch, 'C');
    assert_eq!(row0[2].fg, palette.default_fg);
    assert_eq!(row0[2].bg, palette.default_bg);

    assert_eq!(row0[3].ch, 'D');
    assert!(row0[3].bold && row0[3].dim && row0[3].italic && row0[3].underline && row0[3].inverse);
    let (eff_fg, eff_bg) = row0[3].effective_colors();
    assert_eq!(eff_bg, palette.default_fg);
    assert_eq!(eff_fg, palette.default_bg.dimmed());

    assert_eq!(row0[4].ch, 'E');
    assert!(!row0[4].bold && !row0[4].dim && !row0[4].italic && !row0[4].underline && !row0[4].inverse);

    // 256-color (cube + grayscale) & 24-bit truecolor (semicolon & colon subparam forms)
    emu.feed_bytes(
        b"\r\n\x1b[38;5;196;48;5;236mX\x1b[38;2;80;240;140;48;2;10;20;30mY\x1b[38:2::12:34:56;4:3mZ\x1b[0m",
    );
    let row1 = &emu.visible_rows()[1];
    assert_eq!(row1[0].ch, 'X');
    assert_eq!(row1[0].fg, palette.resolve_256(196)); // bright cube red (255, 0, 0)
    assert_eq!(row1[0].fg, Rgb::new(255, 0, 0));
    assert_eq!(row1[0].bg, Rgb::new(48, 48, 48)); // grayscale 236 = 8 + 4*10

    assert_eq!(row1[1].ch, 'Y');
    assert_eq!(row1[1].fg, Rgb::new(80, 240, 140));
    assert_eq!(row1[1].bg, Rgb::new(10, 20, 30));

    assert_eq!(row1[2].ch, 'Z');
    assert_eq!(row1[2].fg, Rgb::new(12, 34, 56));
    assert!(row1[2].underline);
}

#[test]
fn cursor_positioning_movement_and_visibility() {
    let mut emu = TerminalEmulator::new(40, 10);

    // CUP (row 3, col 5 -> 0-based row 2, col 4)
    emu.feed_bytes(b"\x1b[3;5HHI");
    assert_eq!(emu.cursor(), (6, 2, true));

    // CUU, CUB, CUD, CUF, CHA, HVP
    emu.feed_bytes(b"\x1b[2A\x1b[2D*"); // row 0, col 4
    emu.feed_bytes(b"\x1b[4;10f!"); // row 3, col 9
    emu.feed_bytes(b"\x1b[1G>"); // row 3, col 0
    emu.feed_bytes(b"\x1b[?25l"); // hide cursor

    let rows = emu.visible_rows();
    assert_eq!(rows[2][4].ch, 'H');
    assert_eq!(rows[2][5].ch, 'I');
    assert_eq!(rows[0][4].ch, '*');
    assert_eq!(rows[3][9].ch, '!');
    assert_eq!(rows[3][0].ch, '>');
    assert_eq!(emu.cursor(), (1, 3, false));

    // Show cursor again + BS + TAB
    emu.feed_bytes(b"\x1b[?25h\r\nAB\x08C\tT");
    assert_eq!(emu.visible_rows()[4][0].ch, 'A');
    assert_eq!(emu.visible_rows()[4][1].ch, 'C');
    assert_eq!(emu.visible_rows()[4][8].ch, 'T');
    assert_eq!(emu.cursor(), (9, 4, true));
}

#[test]
fn erase_clear_and_insert_delete() {
    let mut emu = TerminalEmulator::new(20, 5);
    emu.feed_bytes(b"0123456789\r\nABCDEFGHIJ\r\nklmnopqrst");

    // EL 0 (cursor to EOL) on row 0 from col 4
    emu.feed_bytes(b"\x1b[1;5H\x1b[K");
    assert_eq!(emu.plain_text().lines().next().unwrap(), "0123");

    // ECH 3 chars at row 1, col 2 ('C','D','E' -> spaces)
    emu.feed_bytes(b"\x1b[2;3H\x1b[3X");
    assert_eq!(emu.plain_text().lines().nth(1).unwrap(), "AB   FGHIJ");

    // ICH & DCH on row 2
    emu.feed_bytes(b"\x1b[3;2H\x1b[2@");
    assert_eq!(emu.plain_text().lines().nth(2).unwrap(), "k  lmnopqrst");
    emu.feed_bytes(b"\x1b[3;2H\x1b[2P");
    assert_eq!(emu.plain_text().lines().nth(2).unwrap(), "klmnopqrst");

    // ED 2 clears entire screen
    emu.feed_bytes(b"\x1b[2J\x1b[HREADY");
    assert_eq!(emu.plain_text(), "READY");
}

#[test]
fn scroll_region_and_insert_delete_lines() {
    let mut emu = TerminalEmulator::new(20, 5);
    emu.feed_bytes(b"HEADER\r\nL1\r\nL2\r\nL3\r\nFOOTER");

    // Pin row 1 (HEADER) and row 5 (FOOTER), scroll rows 2..=4
    emu.feed_bytes(b"\x1b[2;4r");
    // Move to bottom of scroll region (row 4) and emit newline -> L1 scrolls out, L4 appears
    emu.feed_bytes(b"\x1b[4;1H\r\nL4");
    assert_eq!(emu.plain_text(), "HEADER\nL2\nL3\nL4\nFOOTER");

    // Insert a line at row 2 inside scroll region (pushes L4 off bottom of region, FOOTER untouched)
    emu.feed_bytes(b"\x1b[2;1H\x1b[1LNEW");
    assert_eq!(emu.plain_text(), "HEADER\nNEW\nL2\nL3\nFOOTER");

    // Delete a line at row 2
    emu.feed_bytes(b"\x1b[2;1H\x1b[1M");
    assert_eq!(emu.plain_text(), "HEADER\nL2\nL3\n\nFOOTER");
}

#[test]
fn alt_screen_preserves_primary_and_scrollback() {
    let mut emu = TerminalEmulator::new(30, 4);
    emu.feed_bytes(b"LINE1\r\nLINE2\r\nLINE3\r\nLINE4\r\nLINE5");
    assert_eq!(emu.scrollback().len(), 1);
    assert_eq!(emu.plain_text(), "LINE2\nLINE3\nLINE4\nLINE5");
    assert!(!emu.is_alt_screen());

    // Enter alt screen (?1049h), draw TUI, scroll inside alt screen -> must NOT pollute primary
    emu.feed_bytes(b"\x1b[?1049h\x1b[HALT_TOP\r\nALT_2\r\nALT_3\r\nALT_4\r\nALT_5");
    assert!(emu.is_alt_screen());
    assert_eq!(emu.plain_text(), "ALT_2\nALT_3\nALT_4\nALT_5");
    assert_eq!(emu.scrollback().len(), 0);

    // Leave alt screen (?1049l) -> primary screen & cursor restored
    emu.feed_bytes(b"\x1b[?1049l");
    assert!(!emu.is_alt_screen());
    assert_eq!(emu.plain_text(), "LINE2\nLINE3\nLINE4\nLINE5");
    assert_eq!(emu.scrollback().len(), 1);

    // Viewport scrolled up 1 line shows LINE1 at top
    let vp = emu.viewport_rows(1);
    let top_line: String = vp[0].iter().take(5).map(|c| c.ch).collect();
    assert_eq!(top_line, "LINE1");
}

#[test]
fn utf8_box_drawing_bullets_and_chunked_streaming() {
    let mut emu = TerminalEmulator::new(40, 6);
    let text = "┌──────────┐\r\n│ • STATUS │ ⠋\r\n└──────────┘";

    // Feed 1 byte at a time to stress streaming UTF-8 decoder across chunk boundaries
    for &b in text.as_bytes() {
        emu.feed_bytes(&[b]);
    }

    assert_eq!(
        emu.plain_text(),
        "┌──────────┐\n│ • STATUS │ ⠋\n└──────────┘"
    );
}

#[test]
fn osc_stripping_and_herdr_first_paint_zero_leak() {
    let mut emu = TerminalEmulator::new(100, 24);

    // Realistic herdr-core (Ghostty VT) first-paint stream + OSC 0 title + OSC 7501 status + OSC 8 hyperlink
    let stream = concat!(
        "\x18\x1b[!p\x1b[?2026l\x1b[?1004h\x1b[=0;1u\x1b[?1049l\x1b[H\x1b[2J",
        "\x1b[3g\x1b[9G\x1bH\x1b[17G\x1bH\x1b[H\x1b[0m",
        "\x1b]2;Agent-07\x07",
        "\x1b]7501;state=working;msg=compiling\x1b\\",
        "\x1b]8;;https://example.com\x1b\\\x1b[38;2;80;240;140mCLEAN_OK\x1b[0m\x1b]8;;\x1b\\",
        "\x1bP+q544e\x1b\\", // DCS XTGETTCAP
        "\x1b_Ga=q,i=1;\x1b\\" // APC Kitty graphics query
    );
    emu.feed_bytes(stream.as_bytes());

    assert_eq!(emu.title(), "Agent-07");
    assert_eq!(emu.plain_text(), "CLEAN_OK");

    let row0 = &emu.visible_rows()[0];
    assert_eq!(row0[0].ch, 'C');
    assert_eq!(row0[0].fg, Rgb::new(80, 240, 140));
    assert_eq!(row0[7].ch, 'K');
    assert_eq!(row0[7].fg, Rgb::new(80, 240, 140));
}

#[test]
fn palette_ghostty_default_and_dec_line_drawing() {
    let mut emu = TerminalEmulator::with_options(20, 4, 100, Palette::ghostty_default());
    assert_eq!(emu.palette().default_bg, Rgb::new(40, 44, 52));

    // DEC Special Graphics charset (ESC ( 0 ... ESC ( B)
    emu.feed_bytes(b"\x1b(0lqqk\r\nx  x\r\nmqqj\x1b(B");
    assert_eq!(emu.plain_text(), "┌──┐\n│  │\n└──┘");
}
