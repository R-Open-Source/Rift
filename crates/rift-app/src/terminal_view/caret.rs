//! Mouse edits for a running shell. Only send navigation and erase keys a user could
//! press. The editor in the PTY owns the command, including any hidden text.
use super::{GridPoint, TerminalViewState, cursor_key};
use gpui::{Pixels, Point};
use rift_core::TerminalSnapshot;
use std::rc::Rc;

pub(crate) struct CaretMove {
    tab_id: u64,
    screen: Rc<TerminalSnapshot>,
    delta: isize,
}

impl CaretMove {
    pub(crate) fn keys(self, tab_id: u64, live: &TerminalSnapshot) -> Option<Vec<u8>> {
        // Output, resize or a tab switch between press and release invalidates the click.
        if self.tab_id != tab_id || self.screen.as_ref() != live || self.delta == 0 {
            return None;
        }
        Some(move_keys(self.delta, live.application_cursor))
    }
}

impl TerminalViewState {
    pub(crate) fn caret_move(&self, pos: Point<Pixels>) -> Option<CaretMove> {
        let bounds = self.bounds?;
        let screen = self.snapshot.as_ref()?;
        if !bounds.contains(&pos)
            || self.offset_rows != 0.
            || f32::from(pos.y - bounds.top()) >= f32::from(screen.rows) * self.line_height
        {
            return None;
        }
        let (row, mut col) = self.position(pos)?;
        let x = f32::from(pos.x - bounds.left()) / self.cell_width;
        // A wide glyph has two insertion edges, never one in its middle.
        if screen
            .cells
            .get(row)?
            .get(col)
            .is_some_and(|c| c.continuation)
        {
            col = if x < col as f32 { col - 1 } else { col + 1 };
        }
        Some(CaretMove {
            tab_id: self.tab_id,
            screen: screen.clone(),
            delta: ShellInput::new(screen, self.last_input_row, false)?.movement((row, col))?,
        })
    }

    pub(crate) fn command_selected(&self, tab_id: u64) -> bool {
        self.snapshot
            .as_deref()
            .is_some_and(|screen| self.selection_edit(tab_id, screen).is_some())
    }

    /// Both delete and replacement must use the same live prompt boundaries.
    fn selection_edit(&self, tab_id: u64, live: &TerminalSnapshot) -> Option<(isize, usize)> {
        if self.tab_id != tab_id
            || self.selecting
            || self.selection_from_listing
            || !self.additional.is_empty()
        {
            return None;
        }
        let (start, end) = self.ordered_selection()?;
        let edge = |(row, col): GridPoint, right: bool| {
            let row = row.checked_sub(live.first_row)?;
            let cells = live.cells.get(row)?;
            let col = if cells.get(col).is_some_and(|c| c.continuation) {
                // Include the whole character, just like copying the selection.
                if right { col + 1 } else { col.checked_sub(1)? }
            } else {
                col
            };
            Some((row, col))
        };
        let input = ShellInput::new(live, self.last_input_row, true)?;
        let displayed = self.snapshot.as_deref()?;
        if !std::ptr::eq(displayed, live)
            && !input.same_command(&ShellInput::new(displayed, self.last_input_row, true)?)
        {
            return None;
        }
        let start = input.offset(edge(start, false)?)?;
        let end = input.offset(edge(end, true)?)?;
        let erase = end.checked_sub(start)?;
        let travel = end as isize - input.cursor_offset()? as isize;
        if erase == 0 || erase + travel.unsigned_abs() > MAX_KEYS {
            return None;
        }
        Some((travel, erase))
    }

    pub(crate) fn selection_edit_keys(
        &self,
        tab_id: u64,
        live: &TerminalSnapshot,
        insert: &[u8],
    ) -> Option<Vec<u8>> {
        let (travel, erase) = self.selection_edit(tab_id, live)?;
        // Enqueue the edit in one write. If the queue is full or the remote
        // terminal is read-only, no delete prefix is sent on its own.
        let mut keys = move_keys(travel, live.application_cursor);
        keys.resize(keys.len() + erase, 0x7f);
        keys.extend_from_slice(insert);
        Some(keys)
    }
}

const MAX_KEYS: usize = 4096;

fn move_keys(delta: isize, application_cursor: bool) -> Vec<u8> {
    let direction = if delta < 0 { b'D' } else { b'C' };
    cursor_key(direction, application_cursor).repeat(delta.unsigned_abs())
}

/// Map display cells to editor positions within a single live prompt.
struct ShellInput<'a> {
    screen: &'a TerminalSnapshot,
    start: GridPoint,
    cursor: GridPoint,
    last_row: usize,
}

impl<'a> ShellInput<'a> {
    fn new(screen: &'a TerminalSnapshot, last_input_row: usize, deleting: bool) -> Option<Self> {
        if !screen.alive
            || !screen.cursor_visible
            || screen.scrollback_offset != 0
            || screen.alternate_screen
            || screen.mouse_tracking
        {
            return None;
        }
        let cursor = (
            usize::from(screen.cursor_row),
            usize::from(screen.cursor_col),
        );
        let mut first = cursor.0;
        while first > 0 && screen.wrapped_rows.get(first - 1) == Some(&true) {
            first -= 1;
        }
        // ZLE enables bracketed paste immediately after the prompt. Readline
        // may enable it before drawing the prompt. A fresh prompt (including
        // PS2) resets this boundary, unlike a newline *inside* a pasted buffer.
        let marker = screen
            .bracketed_paste_start
            .filter(|_| screen.bracketed_paste)
            .and_then(|(row, col)| Some((row.checked_sub(screen.first_row)?, usize::from(col))))
            .filter(|&pos| pos <= cursor);
        let mut last_row = cursor.0;
        let start = if let Some((row, col)) = marker
            && let Some(start) = marked_input_column(screen, row, col)
        {
            last_row = last_row.max(last_input_row.saturating_sub(screen.first_row));
            (row, start)
        } else if let Some(col) = prompt_column(screen, first) {
            (first, col)
        } else if screen.bracketed_paste && !deleting {
            // A custom unrecognized prompt still supports single-line clicks.
            (first, 0)
        } else {
            return None;
        };
        while screen.wrapped_rows.get(last_row) == Some(&true) {
            last_row += 1;
        }
        Some(Self {
            screen,
            start,
            cursor,
            last_row,
        })
    }

    // Compare just the live command, not unrelated redraws elsewhere in
    // the terminal. A different prompt, reflow or changed suffix is stale.
    fn same_command(&self, other: &Self) -> bool {
        let (a, b) = (self.screen, other.screen);
        self.start == other.start
            && self.last_row == other.last_row
            && self.cursor == other.cursor
            && a.first_row == b.first_row
            && a.cols == b.cols
            && a.bracketed_paste == b.bracketed_paste
            && a.bracketed_paste_start == b.bracketed_paste_start
            && (self.start.0..=self.last_row).all(|row| {
                a.wrapped_rows.get(row) == b.wrapped_rows.get(row)
                    && a.cells
                        .get(row)
                        .zip(b.cells.get(row))
                        .is_some_and(|(x, y)| super::same_text(x, y))
            })
    }

    fn movement(&self, target: GridPoint) -> Option<isize> {
        let delta = self.offset(target)? as isize - self.cursor_offset()? as isize;
        (delta.unsigned_abs() <= MAX_KEYS).then_some(delta)
    }

    fn cursor_offset(&self) -> Option<usize> {
        self.offset(self.cursor)
    }

    fn offset(&self, point: GridPoint) -> Option<usize> {
        if point < self.start || point.0 > self.last_row {
            return None;
        }
        let mut count = 0;
        for row in self.start.0..=point.0 {
            let cells = self.screen.cells.get(row)?;
            let left = if row == self.start.0 { self.start.1 } else { 0 };
            let right = if row == point.0 { point.1 } else { cells.len() };
            let wrapped = *self.screen.wrapped_rows.get(row)?;
            // Shells can skip spaces with cursor motion. Gaps before the
            // caret still count, but unwritten padding before a right prompt
            // or at a wide-glyph wrap is not part of the command.
            let row_cells = cells.get(left..)?;
            let caret = if row == self.cursor.0 {
                self.cursor.1
            } else {
                0
            };
            let mut len = if row < self.cursor.0 {
                row_cells
                    .iter()
                    .rposition(|c| !c.text.is_empty() || c.continuation)
                    .map_or(0, |i| i + 1)
            } else {
                row_cells
                    .iter()
                    .enumerate()
                    .position(|(i, c)| left + i >= caret && c.text.is_empty() && !c.continuation)
                    .unwrap_or(row_cells.len())
            };
            // Ignore spaces ZLE uses to clear deleted text beyond the caret.
            while !wrapped
                && len > 0
                && left + len > caret
                && row_cells[len - 1].text == " "
                && !row_cells[len - 1].inverse
            {
                len -= 1;
            }
            count += row_cells
                .get(..right.checked_sub(left)?.min(len))?
                .iter()
                .filter(|c| !c.continuation)
                .count();
            if row < point.0 && !wrapped {
                count += 1;
            }
        }
        Some(count)
    }
}

fn marked_input_column(screen: &TerminalSnapshot, row: usize, col: usize) -> Option<usize> {
    // ZLE marks the start of editing after the prompt. Use that column even
    // with an unfamiliar prompt glyph. A marker before PS1 (Readline), blank
    // padding or a colon-terminated question still needs a known shell prompt.
    let prefix = screen.cells.get(row)?.get(..col)?;
    if let Some(last) = prefix
        .iter()
        .rev()
        .find(|cell| !cell.text.trim().is_empty())
        && !last.text.ends_with([':', '：'])
    {
        return Some(col);
    }
    prompt_column(screen, row).map(|start| start.max(col))
}

fn prompt_column(screen: &TerminalSnapshot, row: usize) -> Option<usize> {
    let prefix = crate::terminal_listing::input_start(screen.lines.get(row)?)?;
    let mut bytes = 0;
    for (col, cell) in screen.cells.get(row)?.iter().enumerate() {
        if !cell.continuation {
            bytes += cell.text.len().max(1);
            if bytes >= prefix {
                return Some(col + usize::from(cell.width.max(1)));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Bounds, point, px, size};
    use rift_core::TerminalSize;
    use rift_terminal::{TerminalEmulator, Vt100Emulator};

    fn movement(screen: &TerminalSnapshot, target: GridPoint) -> Option<isize> {
        ShellInput::new(screen, 0, false)?.movement(target)
    }

    fn snapshot(text: &str) -> TerminalSnapshot {
        let mut terminal = Vt100Emulator::new(TerminalSize { cols: 20, rows: 5 });
        terminal.feed(text.as_bytes());
        terminal.snapshot(true, None)
    }

    fn erase(screen: &TerminalSnapshot, start: GridPoint, end: GridPoint) -> Option<Vec<u8>> {
        let mut view = TerminalViewState::default();
        view.update_snapshot(9, screen.clone());
        view.selection = Some((start, end));
        view.selection_edit_keys(9, screen, &[])
    }

    #[test]
    fn erase_uses_editor_steps_for_wide_combining_wrapped_and_reversed_ranges() {
        let s = snapshot("$ 01234567890123456文x");
        assert_eq!(erase(&s, (1, 1), (0, 18)).unwrap(), b"\x1b[D\x7f\x7f");
        assert_eq!(erase(&s, (1, 1), (1, 2)).unwrap(), b"\x1b[D\x7f");
        let s = snapshot("$ e\u{301}x");
        assert_eq!(erase(&s, (0, 2), (0, 3)).unwrap(), b"\x1b[D\x7f");
        let s = snapshot("\x1b[?1h$ abcdef\x1b[4D");
        assert_eq!(
            erase(&s, (0, 3), (0, 6)).unwrap(),
            b"\x1bOC\x1bOC\x7f\x7f\x7f"
        );
        let s = snapshot("$  a  ");
        assert_eq!(erase(&s, (0, 2), (0, 18)).unwrap(), [0x7f; 4]);
        let s = snapshot("$ abc\x1b[16G12:34\x1b[4G");
        assert!(erase(&s, (0, 15), (0, 20)).is_none());
    }

    #[test]
    fn erase_counts_only_newlines_in_the_current_editing_session() {
        let s = snapshot("❯ \x1b[?2004hA B\r\n\r\n中D!\x1b[1D");
        assert_eq!(
            erase(&s, (0, 3), (2, 1)).unwrap(),
            b"\x1b[D\x7f\x7f\x7f\x7f\x7f"
        );
        let s = snapshot("$ \x1b[?2004hfirst\x1b[?2004l\r\ncont> \x1b[?2004hsecond");
        assert!(erase(&s, (0, 2), (1, 7)).is_none());
        assert!(erase(&s, (1, 4), (1, 7)).is_none());
        assert_eq!(erase(&s, (1, 6), (1, 12)).unwrap(), [0x7f; 6]);
        let s = snapshot("$ first\r\nsecond");
        assert!(erase(&s, (0, 2), (1, 3)).is_none());
        let s = snapshot("\x1b[?2004h$ first\r\nsecond");
        assert!(erase(&s, (0, 0), (1, 3)).is_none());
        assert_eq!(erase(&s, (0, 7), (1, 6)).unwrap(), [0x7f; 7]);
    }

    #[test]
    fn erase_never_targets_history_programs_stale_frames_or_file_picks() {
        for text in [
            "$ old\r\n$ current",
            "Password: ",
            "\x1b[?2004hunknown",
            "\x1b[?1049h$ text",
            "\x1b[?25l$ text",
            "\x1b[?1002h$ text",
        ] {
            assert!(erase(&snapshot(text), (0, 2), (0, 4)).is_none(), "{text:?}");
        }
        let mut s = snapshot("$ abc");
        s.scrollback_offset = 1;
        assert!(erase(&s, (0, 2), (0, 4)).is_none());
        s.scrollback_offset = 0;
        s.alive = false;
        assert!(erase(&s, (0, 2), (0, 4)).is_none());
        s.alive = true;
        s.first_row = 50;
        assert!(erase(&s, (49, 2), (50, 4)).is_none());
        assert_eq!(erase(&s, (50, 2), (50, 5)).unwrap(), [0x7f; 3]);
        let mut view = TerminalViewState::default();
        view.update_snapshot(3, s.clone());
        view.selection = Some(((50, 2), (50, 4)));
        assert!(view.selection_edit_keys(4, &s, &[]).is_none());
        assert!(
            view.selection_edit_keys(3, &snapshot("$ xyz"), &[])
                .is_none()
        );
        view.selecting = true;
        assert!(view.selection_edit_keys(3, &s, &[]).is_none());
        view.selecting = false;
        view.selection_from_listing = true;
        assert!(view.selection_edit_keys(3, &s, &[]).is_none());
    }

    #[test]
    fn selection_replaces_middle_of_cd_on_custom_prompts_and_cursor_skipped_spaces() {
        for prefix in [
            "\u{f432} \x1b[?2004h",
            "➜ \x1b[?2004h",
            "◈ \x1b[?2004h",
            "\x1b[?2004h\u{f432} ",
            "\u{f432} ",
        ] {
            for separator in [" ", "\x1b[C"] {
                let s = snapshot(&format!("{prefix}\x1b[32mcd\x1b[0m{separator}abc123xyz"));
                let mut view = TerminalViewState::default();
                view.update_snapshot(2, s.clone());
                view.selection = Some(((0, 8), (0, 11)));
                assert_eq!(
                    view.selection_edit_keys(2, &s, b"NEW").as_deref(),
                    Some(b"\x1b[D\x1b[D\x1b[D\x7f\x7f\x7fNEW".as_slice()),
                    "{prefix:?} {separator:?}"
                );
                assert_eq!(view.selection_edit(2, &s), Some((-3, 3)));
                assert_eq!(movement(&s, (0, 8)), Some(-6));
            }
        }
    }

    #[test]
    fn redraw_keeps_the_same_command_but_not_replaced_text_or_a_different_prompt() {
        let initial = snapshot("clock 12:34\r\n◈ \x1b[?2004hcd a123z");
        let mut view = TerminalViewState::default();
        view.update_snapshot(3, initial.clone());
        view.selection = Some(((1, 6), (1, 9)));
        let recolored = snapshot("clock 12:35\r\n◈ \x1b[?2004hcd \x1b[32ma123z\x1b[m");
        let expected = Some(b"\x1b[D\x7f\x7f\x7fX".as_slice());
        assert_eq!(
            view.selection_edit_keys(3, &recolored, b"X").as_deref(),
            expected
        );
        view.update_snapshot(3, recolored);
        assert_eq!(
            view.selection_edit_keys(3, &initial, b"X").as_deref(),
            expected
        );
        for changed in [
            "clock 12:35\r\n◈ \x1b[?2004hcd a456z",
            "clock 12:35\r\n◈ \x1b[?2004hcd a123q",
            "clock 12:35\r\n◈ cd a123z",
            "clock 12:35\r\n◈ \x1b[?2004hcd a123z\x1b[?1000h",
        ] {
            assert!(
                view.selection_edit_keys(3, &snapshot(changed), b"X")
                    .is_none()
            );
        }
    }

    #[test]
    fn paste_mode_does_not_turn_non_command_output_into_input() {
        for text in [
            "Password: \x1b[?2004hsecret",
            "   \x1b[?2004h1234567890",
            "\x1b[?2004htext with spaces",
        ] {
            assert!(
                erase(&snapshot(text), (0, 10), (0, 12)).is_none(),
                "{text:?}"
            );
        }
    }

    #[test]
    fn physical_columns_map_to_editor_steps_and_existing_spaces() {
        let s = snapshot("❯  a中e\u{301} > out  ");
        assert_eq!(movement(&s, (0, 0)), None);
        assert_eq!(movement(&s, (0, 2)), Some(-12));
        assert_eq!(movement(&s, (0, 4)), Some(-10));
        let s = snapshot("$ ab中cd\x1b[4D");
        assert_eq!(movement(&s, (0, 20)), Some(3));
        assert_eq!(movement(&s, (0, 4)), Some(0));
        let s = snapshot("$ abc\x1b[16G12:34\x1b[4G");
        assert_eq!(movement(&s, (0, 20)), Some(2));
        // At the wrap boundary the last column is empty padding, not a space.
        let s = snapshot("$ 01234567890123456文x");
        assert_eq!(movement(&s, (0, 18)), Some(-3));
    }

    #[test]
    fn clicks_ignore_history_and_programs_that_own_input() {
        let s = snapshot("$ pwd\r\n/tmp\r\nlocal% abc");
        assert_eq!(movement(&s, (0, 2)), None);
        assert_eq!(movement(&s, (1, 2)), None);
        assert_eq!(movement(&s, (2, 7)), Some(-3));
        for output in [
            "Password: ",
            "\x1b[?1049h$ text",
            "\x1b[?25l$ text",
            "\x1b[?1002h$ text",
            "file.zip",
        ] {
            assert_eq!(movement(&snapshot(output), (0, 2)), None, "{output:?}");
        }
        let mut s = snapshot("\x1b[?2004hcustom: abc");
        assert_eq!(movement(&s, (0, 8)), Some(-3));
        s.scrollback_offset = 1;
        assert_eq!(movement(&s, (0, 8)), None);
        s.scrollback_offset = 0;
        s.alive = false;
        assert_eq!(movement(&s, (0, 8)), None);
    }

    #[test]
    fn click_uses_wide_glyph_midpoint_and_checks_the_live_session_on_release() {
        let mut view = TerminalViewState {
            bounds: Some(Bounds::new(
                point(px(10.), px(10.)),
                size(px(160.), px(90.)),
            )),
            cell_width: 8.,
            line_height: 18.,
            ..Default::default()
        };
        view.update_snapshot(3, snapshot("\x1b[?1h$ 中文x"));
        let click = |col: f32| view.caret_move(point(px(10. + col * 8.), px(20.))).unwrap();
        let screen = view.snapshot.as_ref().unwrap();
        assert_eq!(click(2.8).keys(3, screen).unwrap(), b"\x1bOD".repeat(3));
        assert_eq!(click(3.2).keys(3, screen).unwrap(), b"\x1bOD".repeat(2));
        assert!(click(3.).keys(7, screen).is_none());
        assert!(click(3.).keys(3, &snapshot("$ new")).is_none());
        assert!(click(7.).keys(3, screen).is_none());
    }
}
