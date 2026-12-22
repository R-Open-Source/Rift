//! Keep the displayed grid, plain capture and attachment behavior in sync.
use rtermx_core::{TerminalSize, TerminalSnapshot};
use rtermx_terminal::{TerminalEmulator, Vt100Emulator};

fn size(cols: u16, rows: u16) -> TerminalSize {
    TerminalSize { cols, rows }
}

fn snapshot(t: &Vt100Emulator) -> TerminalSnapshot {
    t.snapshot(true, None)
}

#[test]
fn resized_output_matches_fresh_output_at_each_width() {
    let data = concat!(
        "\x1b[?2004h\x1b[?1h❯ ls -lh\r\n",
        "drwxr-xr-x  2 demo staff 64 Dec 16 14:10 ",
        "\x1b[1;36m中文 项目归档_20261218_123456\x1b[m\r\n",
        "\r\n\x1b[38;2;10;120;5m123456789中文e\u{301} 文档.pdf\x1b[m\r\n",
        "123456789\r\n下行是单独的一行\r\n❯ "
    );
    let mut term = Vt100Emulator::new(size(126, 30));
    for bytes in data.as_bytes().chunks(7) {
        term.feed(bytes);
    }
    for cols in (10..=128).chain((10..=128).rev()) {
        term.resize(size(cols, 30));
        let mut fresh = Vt100Emulator::new(size(cols, 30));
        fresh.feed(data.as_bytes());
        let (got, expected) = (snapshot(&term), snapshot(&fresh));
        assert_eq!(got.lines, expected.lines, "{cols} columns");
        assert_eq!(got.wrapped_rows, expected.wrapped_rows, "{cols} columns");
        assert_eq!(
            (got.cursor_row, got.cursor_col),
            (expected.cursor_row, expected.cursor_col)
        );
        assert_eq!(got.cells, expected.cells, "{cols} columns");
        assert!(got.application_cursor && got.bracketed_paste);
    }
}

#[test]
fn soft_wrap_with_a_spare_cell_differs_from_a_hard_newline() {
    let mut term = Vt100Emulator::new(size(10, 6));
    term.feed("123456789中文\r\n123456789\r\n中文".as_bytes());
    let screen = snapshot(&term);
    assert_eq!(screen.lines[0], screen.lines[2]);
    assert_eq!(screen.lines[1], screen.lines[3]);
    assert!(screen.wrapped_rows[0]);
    assert!(!screen.wrapped_rows[2]);
    assert_eq!(term.tail(None), "123456789中文\n123456789\n中文");
    term.resize(size(30, 6));
    assert_eq!(
        snapshot(&term).lines[..3],
        ["123456789中文", "123456789", "中文"]
    );
}

#[test]
fn resize_in_history_keeps_the_viewport_and_preserves_scrollback() {
    let mut term = Vt100Emulator::new(size(88, 6));
    let text = (0..35)
        .map(|i| format!("item-{i:02}--长文件名 e\u{301} part {i}-最终版.zip"))
        .collect::<Vec<_>>();
    term.feed(text.join("\r\n").as_bytes());
    term.scroll(18);
    let first = snapshot(&term).lines[0].clone();
    for (cols, rows) in [(10, 6), (17, 8), (45, 8), (90, 6)] {
        term.resize(size(cols, rows));
        let screen = snapshot(&term);
        assert!(screen.scrollback_offset > 0);
        assert!(
            screen.lines[0].starts_with(&first[..7]),
            "{cols}: {:?}",
            screen.lines
        );
        assert_eq!(term.tail(Some(2000)), text.join("\n"));
        assert_eq!(snapshot(&term), screen);
    }
    term.scroll_to_bottom();
    assert_eq!(snapshot(&term).lines[5], text[34]);
    term.clear();
    term.resize(size(10, 7));
    assert_eq!(term.tail(Some(2000)), "");
}

#[test]
fn pending_utf8_escape_sequences_and_cursor_edits_survive_resizing() {
    let mut term = Vt100Emulator::new(size(40, 8));
    term.feed(b"123456789\xe4");
    term.resize(size(10, 8));
    term.feed(b"\xb8\xad\x1b[3");
    term.resize(size(20, 8));
    term.feed(b"1mABCDEFGHI\x1b[m");
    term.resize(size(10, 8));
    term.feed(b"Z");
    assert_eq!(term.tail(None), "123456789中ABCDEFGHIZ");
    term.feed(b"\x1b[2D\x1b7");
    term.resize(size(25, 8));
    term.feed(b"\x1b[H\x1b8!");
    assert_eq!(term.tail(None), "123456789中ABCDEFGH!Z");
    term.feed(b"\x1b[6n");
    assert_eq!(term.take_responses(), b"\x1b[1;21R");
}

#[test]
fn alternate_screen_stays_fixed_and_restores_reflowed_main_grid() {
    let mut term = Vt100Emulator::new(size(40, 6));
    term.feed("目录_2026-12-18_001\r\n$ ".as_bytes());
    term.feed(b"\x1b[?1049h\x1b[H0123456789longer\x1b[2;1Hnext");
    term.resize(size(10, 6));
    let alternate = snapshot(&term);
    assert!(alternate.alternate_screen);
    assert_eq!(alternate.lines[..2], ["0123456789", "next"]);
    term.feed(b"\x1b[?1049ltyped");
    assert_eq!(term.tail(None), "目录_2026-12-18_001\n$ typed");
    assert_eq!(snapshot(&term).cursor_col, 7);
}

#[test]
fn repeated_reflow_honors_history_limit_and_color_in_live_frames() {
    let mut term = Vt100Emulator::with_scrollback(size(50, 5), 2);
    for _ in 0..25 {
        term.feed(b"long-line-long-line-long-line\r\n");
    }
    term.feed("\x1b[32m123456789中文.zip\x1b[0m".as_bytes());
    term.resize(size(10, 4));
    term.scroll(i32::MAX);
    assert_eq!(snapshot(&term).scrollback_offset, 2);
    let frame = term.live_frame();
    assert_eq!(snapshot(&term).scrollback_offset, 2);
    let mut mirror = Vt100Emulator::new(frame.size);
    mirror.feed(frame.vt.as_bytes());
    term.scroll_to_bottom();
    assert_eq!(snapshot(&mirror).cells, snapshot(&term).cells);
    assert!(term.tail(None).ends_with("123456789中文.zip"));
}
