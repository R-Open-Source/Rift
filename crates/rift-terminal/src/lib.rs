//! Platform-agnostic terminal emulator engine for `rift`.
//!
//! This crate intentionally excludes OS-specific PTY spawning (`portable-pty`) so it can be
//! reused across desktop (macOS/Linux/Windows) and future mobile (iOS/Android) clients,
//! and provides a clean [`TerminalEmulator`] trait boundary to support future engines such as
//! `libghostty-vt` alongside the default pure-Rust `vt100` backend.

use std::num::NonZeroU16;
use std::sync::Arc;

use rift_core::{
    LocalTerminalConfig, TerminalBackendKind, TerminalCell, TerminalColor, TerminalSize,
    TerminalSnapshot, resolve_default_shell,
};

mod mouse;
pub use mouse::{MouseAction, MouseButton, MouseModifiers, MouseProtocol};

/// Default scrollback history capacity (lines) for embedded terminal emulators.
pub const DEFAULT_SCROLLBACK_CAPACITY: usize = 2_000;

/// Callback invoked whenever new terminal output is processed so the UI can schedule a redraw.
pub type WakeCallback = Arc<dyn Fn() + Send + Sync>;

/// Abstract embedded terminal emulator engine.
///
/// Today backed by [`Vt100Emulator`] (`vt100`); designed so alternative VT engines (such as
/// `libghostty-vt` or `alacritty_terminal`) can be plugged in behind the exact same interface.
pub trait TerminalEmulator: Send {
    fn backend_kind(&self) -> TerminalBackendKind;
    fn feed(&mut self, bytes: &[u8]);
    /// Drains replies to terminal queries (for example cursor-position reports).
    fn take_responses(&mut self) -> Vec<u8>;
    fn resize(&mut self, size: TerminalSize);
    fn clear(&mut self);
    /// Moves the viewport through history. Positive deltas move toward older output.
    fn scroll(&mut self, delta: i32);
    fn scroll_to_bottom(&mut self);
    fn size(&self) -> TerminalSize;
    fn mouse_protocol(&self) -> Option<MouseProtocol> {
        None
    }
    fn snapshot(&self, alive: bool, exit_status: Option<String>) -> TerminalSnapshot;
    /// Copy a half-open range of columns between two absolute buffer rows.
    fn selection_text(&self, start: (usize, usize), end: (usize, usize)) -> Option<String>;
    fn live_frame(&mut self) -> rift_core::TerminalFrame;
    fn tail(&mut self, rows: Option<usize>) -> String;
}

/// Pure-Rust VT100/xterm terminal emulator backed by `vt100`.
pub struct Vt100Emulator {
    parser: vt100::Parser<TerminalResponses>,
    size: TerminalSize,
}

#[derive(Default)]
struct TerminalResponses {
    pending: Vec<u8>,
    directory: Option<String>,
}

impl TerminalResponses {
    fn push(&mut self, reply: &[u8]) {
        // A process may emit arbitrarily many queries in one output chunk.
        if self.pending.len() + reply.len() <= 4096 {
            self.pending.extend_from_slice(reply);
        }
    }
}

impl vt100::Callbacks for TerminalResponses {
    fn unhandled_osc(&mut self, screen: &mut vt100::Screen, params: &[&[u8]]) {
        if params.first().copied() != Some(b"7") || screen.alternate_screen() {
            return;
        }
        // Treat OSC as an untrusted suggestion for the confirmation field.
        // Never connect to the reported host or forward its path to a shell.
        self.directory = None;
        if let [_, uri] = params
            && uri.len() <= 4096
            && let Some(rest) = uri.strip_prefix(b"file://")
            && let Some(start) = rest.iter().position(|&b| b == b'/')
            && let Ok(path) = percent_encoding::percent_decode(&rest[start..]).decode_utf8()
            && !path.chars().any(char::is_control)
        {
            self.directory = Some(path.into_owned());
        }
    }

    fn unhandled_csi(
        &mut self,
        screen: &mut vt100::Screen,
        intermediate: Option<u8>,
        second_intermediate: Option<u8>,
        params: &[&[u16]],
        command: char,
    ) {
        if second_intermediate.is_some() || params.len() > 1 {
            return;
        }
        let parameter = params.first().and_then(|p| p.first()).copied().unwrap_or(0);
        match (intermediate, parameter, command) {
            (None, 5, 'n') => self.push(b"\x1b[0n"),
            (None | Some(b'?'), 6, 'n') => {
                let (row, col) = screen.cursor_position();
                let prefix = if intermediate.is_some() { "?" } else { "" };
                self.push(format!("\x1b[{prefix}{};{}R", row + 1, col + 1).as_bytes());
            }
            (None, 0, 'c') => self.push(b"\x1b[?1;2c"),
            (Some(b'>'), 0, 'c') => self.push(b"\x1b[>0;1;0c"),
            _ => {}
        }
    }
}

impl Vt100Emulator {
    pub fn new(initial_size: TerminalSize) -> Self {
        Self::with_scrollback(initial_size, DEFAULT_SCROLLBACK_CAPACITY)
    }

    pub fn with_scrollback(initial_size: TerminalSize, scrollback: usize) -> Self {
        let size = TerminalSize::clamped(initial_size.cols, initial_size.rows);
        let rows_nz = NonZeroU16::new(size.rows).unwrap_or(vt100::Parser::DEFAULT_ROWS);
        let cols_nz = NonZeroU16::new(size.cols).unwrap_or(vt100::Parser::DEFAULT_COLS);
        Self {
            parser: vt100::Parser::new_with_callbacks(
                rows_nz,
                cols_nz,
                scrollback,
                TerminalResponses::default(),
            ),
            size,
        }
    }
}

impl TerminalEmulator for Vt100Emulator {
    fn mouse_protocol(&self) -> Option<MouseProtocol> {
        MouseProtocol::from_screen(self.parser.screen())
    }

    fn backend_kind(&self) -> TerminalBackendKind {
        TerminalBackendKind::Vt100
    }

    fn feed(&mut self, bytes: &[u8]) {
        if !bytes.is_empty() {
            self.parser.process(bytes);
        }
    }

    fn take_responses(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.parser.callbacks_mut().pending)
    }

    fn resize(&mut self, size: TerminalSize) {
        let clamped = TerminalSize::clamped(size.cols, size.rows);
        if clamped == self.size {
            return;
        }
        self.size = clamped;
        if let (Some(rows), Some(cols)) =
            (NonZeroU16::new(clamped.rows), NonZeroU16::new(clamped.cols))
        {
            self.parser.set_size(rows, cols);
        }
    }

    fn clear(&mut self) {
        self.parser.process(b"\x1b[2J\x1b[3J\x1b[H");
        self.parser.screen_mut().clear_scrollback();
    }

    fn size(&self) -> TerminalSize {
        self.size
    }

    fn scroll(&mut self, delta: i32) {
        let screen = self.parser.screen_mut();
        let current = screen.scrollback();
        let next = if delta >= 0 {
            current.saturating_add(delta as usize)
        } else {
            current.saturating_sub(delta.unsigned_abs() as usize)
        };
        screen.set_scrollback(next);
    }

    fn scroll_to_bottom(&mut self) {
        self.parser.screen_mut().set_scrollback(0);
    }

    fn live_frame(&mut self) -> rift_core::TerminalFrame {
        let screen = self.parser.screen_mut();
        let offset = screen.scrollback();
        screen.set_scrollback(0);
        let frame = rift_core::TerminalFrame {
            sequence: 0,
            size: self.size,
            alternate_screen: screen.alternate_screen(),
            vt: screen.state_formatted(),
        };
        screen.set_scrollback(offset);
        frame
    }

    fn tail(&mut self, rows: Option<usize>) -> String {
        let screen = self.parser.screen_mut();
        let saved = screen.scrollback();
        let height = usize::from(self.size.rows);
        let history = if screen.alternate_screen() {
            0
        } else {
            screen.scrollback_len()
        };
        let count = rows.unwrap_or(height).min(height + history);
        let mut collected = Vec::with_capacity(count);
        let mut offset = 0;
        let mut num = height;
        while collected.len() < count {
            screen.set_scrollback(offset);
            let page: Vec<_> = screen.rows(0, self.size.cols).take(num).collect();
            for (row, text) in page.into_iter().enumerate().rev() {
                if collected.is_empty() && text.trim_end().is_empty() {
                    continue;
                }
                collected.push((text, screen.row_wrapped(row as u16)));
                if collected.len() == count {
                    break;
                }
            }
            num = (history - offset).min(height);
            if num == 0 {
                break;
            }
            offset += num;
        }
        screen.set_scrollback(saved);
        let mut result = String::new();
        for (i, (text, wrap)) in collected.into_iter().enumerate().rev() {
            if wrap {
                result.push_str(&text);
            } else {
                result.push_str(text.trim_end());
                if i > 0 {
                    result.push('\n');
                }
            }
        }
        result
    }

    fn selection_text(&self, start: (usize, usize), end: (usize, usize)) -> Option<String> {
        if start >= end {
            return None;
        }
        let screen = self.parser.screen();
        let mut result = String::new();
        for row in start.0..=end.0 {
            let (cells, wrap) = screen.buffer_row(row)?;
            let from = if row == start.0 { start.1 } else { 0 };
            let to = if row == end.0 {
                end.1
            } else {
                self.size.cols as usize
            };
            let mut printed = result.len();
            for (col, cell) in cells.iter().take(to).enumerate() {
                if cell.is_wide_continuation() || col + 1 + usize::from(cell.is_wide()) <= from {
                    continue;
                }
                if cell.has_contents() {
                    result.push_str(cell.contents());
                    printed = result.len();
                } else {
                    result.push(' ');
                }
            }
            if wrap && row < end.0 {
                result.truncate(printed);
            } else {
                let n = result.trim_end_matches([' ', '\t']).len();
                result.truncate(n);
                if row < end.0 {
                    result.push('\n');
                }
            }
        }
        Some(result)
    }

    fn snapshot(&self, alive: bool, exit_status: Option<String>) -> TerminalSnapshot {
        let screen = self.parser.screen();
        let (rows_nz, cols_nz) = screen.size();
        let rows = rows_nz.get();
        let cols = cols_nz.get();
        let lines: Vec<String> = screen.rows(0, cols).collect();
        let cells = (0..rows)
            .map(|row| {
                (0..cols)
                    .filter_map(|col| screen.cell(row, col))
                    .map(|cell| TerminalCell {
                        text: cell.contents().to_string(),
                        width: if cell.is_wide_continuation() {
                            0
                        } else if cell.is_wide() {
                            2
                        } else {
                            1
                        },
                        continuation: cell.is_wide_continuation(),
                        foreground: terminal_color(cell.fgcolor()),
                        background: terminal_color(cell.bgcolor()),
                        bold: cell.bold(),
                        dim: cell.dim(),
                        italic: cell.italic(),
                        underline: cell.underline(),
                        inverse: cell.inverse(),
                    })
                    .collect()
            })
            .collect();
        let (cursor_row, cursor_col) = screen.cursor_position();
        TerminalSnapshot {
            cols,
            rows,
            lines,
            cells,
            cursor_row,
            cursor_col,
            cursor_visible: !screen.hide_cursor() && screen.scrollback() == 0,
            application_cursor: screen.application_cursor(),
            bracketed_paste: screen.bracketed_paste(),
            bracketed_paste_start: screen.bracketed_paste_start(),
            mouse_tracking: screen.mouse_protocol_mode() != vt100::MouseProtocolMode::None,
            scrollback_offset: screen.scrollback(),
            first_row: screen.live_row_start().saturating_sub(screen.scrollback()),
            oldest_row: screen
                .live_row_start()
                .saturating_sub(screen.scrollback_len()),
            reported_directory: self.parser.callbacks().directory.clone(),
            alternate_screen: screen.alternate_screen(),
            wrapped_rows: (0..rows).map(|row| screen.row_wrapped(row)).collect(),
            alive,
            exit_status,
        }
    }
}

fn terminal_color(color: vt100::Color) -> TerminalColor {
    match color {
        vt100::Color::Default => TerminalColor::Default,
        vt100::Color::Idx(index) => TerminalColor::Indexed(index),
        vt100::Color::Rgb(red, green, blue) => TerminalColor::Rgb(red, green, blue),
    }
}

/// Resolves the executable shell path for a [`LocalTerminalConfig`].
pub fn resolve_shell(config: &LocalTerminalConfig) -> String {
    resolve_default_shell(config)
}

#[cfg(test)]
mod tests {
    #[test]
    fn osc_7_is_a_bounded_path_hint_across_pty_chunks() {
        let mut emu = Vt100Emulator::new(TerminalSize::DEFAULT);
        emu.feed(b"\x1b]7;file://host/srv/%E4%B8");
        emu.feed(b"%AD%20a\x1b\\");
        assert_eq!(
            emu.snapshot(true, None).reported_directory.as_deref(),
            Some("/srv/中 a")
        );
        emu.feed(b"\x1b]7;file:///srv/%0afoo\x07");
        assert!(emu.snapshot(true, None).reported_directory.is_none());
        emu.feed(b"\x1b]7;https://example.invalid/other\x07");
        assert!(emu.snapshot(true, None).reported_directory.is_none());
    }

    use super::*;

    #[test]
    fn vt100_emulator_processes_ansi_resize_and_clear() {
        let mut emu = Vt100Emulator::new(TerminalSize { cols: 80, rows: 24 });
        assert_eq!(emu.backend_kind(), TerminalBackendKind::Vt100);

        emu.feed(b"\x1b[32mhello rift\x1b[0m\r\nline two");
        let snap = emu.snapshot(true, None);
        assert_eq!(snap.cols, 80);
        assert_eq!(snap.rows, 24);
        assert!(snap.lines[0].contains("hello rift"));
        assert!(snap.lines[1].contains("line two"));
        assert_eq!(snap.cursor_row, 1);
        assert_eq!(snap.cursor_col, 8);
        assert!(snap.alive);

        emu.resize(TerminalSize {
            cols: 120,
            rows: 40,
        });
        let resized = emu.snapshot(true, None);
        assert_eq!(resized.cols, 120);
        assert_eq!(resized.rows, 40);

        emu.clear();
        let cleared = emu.snapshot(false, Some("exited(0)".into()));
        assert!(cleared.lines.iter().all(|l| l.trim().is_empty()));
        assert!(!cleared.alive);
        assert_eq!(cleared.exit_status.as_deref(), Some("exited(0)"));
    }

    #[test]
    fn vt100_clamps_extreme_sizes() {
        let mut emu = Vt100Emulator::new(TerminalSize { cols: 1, rows: 1 });
        assert_eq!(emu.size(), TerminalSize { cols: 10, rows: 4 });
        emu.resize(TerminalSize {
            cols: 9999,
            rows: 9999,
        });
        assert_eq!(
            emu.size(),
            TerminalSize {
                cols: 500,
                rows: 200
            }
        );
    }

    #[test]
    fn snapshot_retains_ansi_colors_attributes_and_blank_backgrounds() {
        let mut emu = Vt100Emulator::new(TerminalSize { cols: 10, rows: 4 });
        emu.feed(b"\x1b[1;3;4;7;38;5;196;48;2;12;34;56mX \x1b[0mY\x1b[2mD");
        let snap = emu.snapshot(true, None);
        assert_eq!(snap.cells.len(), 4);
        assert!(snap.cells.iter().all(|row| row.len() == 10));
        let cell = &snap.cells[0][0];
        assert_eq!(cell.text, "X");
        assert_eq!(cell.foreground, TerminalColor::Indexed(196));
        assert_eq!(cell.background, TerminalColor::Rgb(12, 34, 56));
        assert!(cell.bold && cell.italic && cell.underline && cell.inverse);
        assert_eq!(snap.cells[0][1].background, cell.background);
        let reset = &snap.cells[0][2];
        assert_eq!(reset.text, "Y");
        assert_eq!(reset.foreground, TerminalColor::Default);
        assert_eq!(reset.background, TerminalColor::Default);
        assert!(!reset.bold && !reset.dim && !reset.italic && !reset.underline && !reset.inverse);
        assert!(snap.cells[0][3].dim);
    }

    #[test]
    fn snapshot_preserves_wide_and_combining_cells_without_shifting_columns() {
        let mut emu = Vt100Emulator::new(TerminalSize { cols: 10, rows: 4 });
        // Split UTF-8 across feed calls, as PTY reads can split any code point.
        let bytes = "中e\u{301}文!".as_bytes();
        emu.feed(&bytes[..1]);
        emu.feed(&bytes[1..]);
        let snap = emu.snapshot(true, None);
        assert_eq!(snap.cells[0][0].text, "中");
        assert_eq!(snap.cells[0][0].width, 2);
        assert!(snap.cells[0][1].continuation);
        assert_eq!(snap.cells[0][1].width, 0);
        assert_eq!(snap.cells[0][2].text, "e\u{301}");
        assert_eq!(snap.cells[0][2].width, 1);
        assert_eq!(snap.cells[0][3].text, "文");
        assert!(snap.cells[0][4].continuation);
        assert_eq!(snap.cells[0][5].text, "!");
        assert_eq!(snap.cursor_col, 6);
    }

    #[test]
    fn bracketed_paste_boundary_follows_scroll_and_reflow_and_expires_on_reset() {
        let mut emu = Vt100Emulator::new(TerminalSize { cols: 20, rows: 4 });
        emu.feed(b"old\r\nold\r\nold\r\n$ \x1b[?20");
        emu.feed(b"04hfirst\r\nsecond");
        let live = emu.snapshot(true, None);
        assert_eq!(live.first_row, 1);
        assert_eq!(live.bracketed_paste_start, Some((3, 2)));
        emu.scroll(1);
        assert_eq!(emu.snapshot(true, None).bracketed_paste_start, Some((3, 2)));
        emu.scroll_to_bottom();
        emu.feed(b"\x1b[?2004l");
        assert_eq!(emu.snapshot(true, None).bracketed_paste_start, None);
        emu.feed(b"\r\n> \x1b[?2004h");
        assert_eq!(emu.snapshot(true, None).bracketed_paste_start, Some((5, 2)));
        emu.resize(TerminalSize { cols: 30, rows: 4 });
        assert_eq!(emu.snapshot(true, None).bracketed_paste_start, Some((5, 2)));
        emu.feed(b"\x1b[?1049h\x1b[?1049l");
        assert_eq!(emu.snapshot(true, None).bracketed_paste_start, None);
        emu.feed(b"\x1b[?2004h");
        emu.clear();
        assert_eq!(emu.snapshot(true, None).bracketed_paste_start, None);

        emu.feed(b"older long output\r\n$ \x1b[?2004hfirst\r\nsecond");
        emu.resize(TerminalSize { cols: 10, rows: 4 });
        assert_eq!(emu.snapshot(true, None).bracketed_paste_start, Some((2, 2)));
        emu.resize(TerminalSize { cols: 30, rows: 4 });
        assert_eq!(emu.snapshot(true, None).bracketed_paste_start, Some((1, 2)));
    }

    #[test]
    fn snapshot_tracks_cursor_visibility_and_input_modes() {
        let mut emu = Vt100Emulator::new(TerminalSize::DEFAULT);
        let initial = emu.snapshot(true, None);
        assert!(initial.cursor_visible);
        assert!(!initial.application_cursor && !initial.bracketed_paste);
        emu.feed(b"\x1b[?25l\x1b[?1h\x1b[?2004h");
        let active = emu.snapshot(true, None);
        assert!(!active.cursor_visible);
        assert!(active.application_cursor && active.bracketed_paste);
        emu.feed(b"\x1b[?25h\x1b[?1l\x1b[?2004l");
        assert_eq!(emu.snapshot(true, None), initial);
    }

    #[test]
    fn history_selection_preserves_soft_wraps_and_fixed_row_numbers() {
        let mut emu = Vt100Emulator::with_scrollback(TerminalSize { cols: 10, rows: 4 }, 8);
        emu.feed("中1234567 好\r\ne\u{301}小\r\n\r\nfinal\r\nlast".as_bytes());
        let before = emu.snapshot(true, None);
        assert!(before.first_row > 0);
        let text = "中1234567 好\ne\u{301}小\n\nfin";
        assert_eq!(emu.selection_text((0, 1), (4, 3)).as_deref(), Some(text));
        assert_eq!(emu.snapshot(true, None), before);
        emu.scroll(1);
        emu.feed(b"\r\nanother");
        assert_eq!(emu.snapshot(true, None).first_row, before.first_row - 1);
        assert_eq!(emu.selection_text((0, 1), (4, 3)).as_deref(), Some(text));
        for _ in 0..12 {
            emu.feed(b"\r\nrepeated");
        }
        assert!(emu.selection_text((0, 1), (4, 3)).is_none());
        let history = emu.snapshot(true, None);
        assert!(history.oldest_row > 0);
        assert_eq!(history.first_row, history.oldest_row);
    }

    #[test]
    fn scrollback_is_navigable_bounded_and_clearable() {
        let mut emu = Vt100Emulator::with_scrollback(TerminalSize { cols: 10, rows: 4 }, 3);
        for line in 0..10 {
            emu.feed(format!("line-{line}\r\n").as_bytes());
        }
        let live = emu.snapshot(true, None);
        assert_eq!(live.lines[0], "line-7");
        emu.scroll(i32::MAX);
        let history = emu.snapshot(true, None);
        assert_eq!(history.scrollback_offset, 3);
        assert_eq!(history.lines[0], "line-4");
        assert!(!history.cursor_visible);
        assert_eq!(history.cells[0][5].text, "4");
        emu.scroll(-1);
        assert_eq!(emu.snapshot(true, None).lines[0], "line-5");
        emu.scroll(i32::MIN);
        assert_eq!(emu.snapshot(true, None), live);
        emu.scroll(2);
        emu.scroll_to_bottom();
        assert_eq!(emu.snapshot(true, None), live);
        emu.clear();
        emu.scroll(10);
        let cleared = emu.snapshot(true, None);
        assert_eq!(cleared.scrollback_offset, 0);
        assert!(cleared.lines.iter().all(String::is_empty));
    }

    #[test]
    fn alternate_screen_does_not_expose_main_screen_history() {
        let mut emu = Vt100Emulator::new(TerminalSize { cols: 10, rows: 4 });
        for _ in 0..8 {
            emu.feed(b"history\r\n");
        }
        emu.feed(b"\x1b[?1049hFULLSCREEN");
        emu.scroll(20);
        let alternate = emu.snapshot(true, None);
        assert_eq!(alternate.scrollback_offset, 0);
        assert_eq!(alternate.lines[0], "FULLSCREEN");
        emu.feed(b"\x1b[?1049l");
        emu.scroll(20);
        assert!(emu.snapshot(true, None).scrollback_offset > 0);
    }

    #[test]
    fn terminal_queries_return_responses_across_split_reads() {
        let mut emu = Vt100Emulator::new(TerminalSize::DEFAULT);
        emu.feed(b"\x1b[2;3H\x1b[");
        assert!(emu.take_responses().is_empty());
        emu.feed(b"6n\x1b[5n\x1b[c\x1b[>0c");
        assert_eq!(
            emu.take_responses(),
            b"\x1b[2;3R\x1b[0n\x1b[?1;2c\x1b[>0;1;0c"
        );
        assert!(emu.take_responses().is_empty());
        emu.feed(b"\x1b[999n\x1b[42c");
        assert!(emu.take_responses().is_empty());
    }
}

#[cfg(test)]
mod capture_tests {
    use super::*;
    #[test]
    fn tail_and_attach_ignore_scrolled_view_without_moving_it() {
        let mut t = Vt100Emulator::new(TerminalSize { cols: 10, rows: 4 });
        t.feed("一\r\n二\r\n三\r\n四\r\n五\r\n六\r\n七\r\n八\r\n九\r\n十".as_bytes());
        t.scroll(4);
        let before = t.snapshot(true, None);
        assert_eq!(t.tail(Some(2)), "九\n十");
        assert_eq!(t.tail(Some(5)), "六\n七\n八\n九\n十");
        assert_eq!(t.tail(Some(90)), "一\n二\n三\n四\n五\n六\n七\n八\n九\n十");
        let frame = t.live_frame();
        assert!(frame.vt.contains("十"));
        assert_eq!(before, t.snapshot(true, None));
        t.feed(b"\x1b[?1049h\x1b[Halternate");
        assert_eq!(t.tail(Some(90)), "alternate");
        assert!(t.live_frame().alternate_screen);
    }
    #[test]
    fn soft_wraps_wide_glyphs_and_combining_text_survive_plain_capture() {
        let mut t = Vt100Emulator::new(TerminalSize { cols: 10, rows: 4 });
        t.feed("1234567890中文e\u{301}\r\nnext".as_bytes());
        assert_eq!(t.tail(None), "1234567890中文e\u{301}\nnext");
        assert_eq!(t.tail(Some(1)), "next");
        assert_eq!(t.tail(Some(0)), "");
    }
}
