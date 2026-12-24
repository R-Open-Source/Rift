//! Click-to-edit for a running shell. Only send the cursor keys a user could
//! press. The editor in the PTY owns the command, including any hidden text.
use super::{GridPoint, TerminalViewState, cursor_key};
use gpui::{Pixels, Point};
use rtermx_core::TerminalSnapshot;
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
        let direction = if self.delta < 0 { b'D' } else { b'C' };
        Some(cursor_key(direction, live.application_cursor).repeat(self.delta.unsigned_abs()))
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
            delta: movement(screen, (row, col))?,
        })
    }
}

fn movement(screen: &TerminalSnapshot, target: GridPoint) -> Option<isize> {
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
    let (start, end) = (cursor.min(target), cursor.max(target));
    // Never cross a hard newline, including the one before the live prompt.
    if !(start.0..end.0).all(|i| screen.wrapped_rows.get(i) == Some(&true)) {
        return None;
    }
    let mut first = start.0;
    while first > 0 && screen.wrapped_rows.get(first - 1) == Some(&true) {
        first -= 1;
    }
    let line = screen.lines.get(first)?;
    if let Some(prefix) = crate::terminal_listing::input_start(line) {
        if start.0 == first {
            let byte: usize = screen
                .cells
                .get(first)?
                .get(..start.1)?
                .iter()
                .filter(|c| !c.continuation)
                .map(|c| c.text.len().max(1))
                .sum();
            if byte < prefix {
                return None;
            }
        }
    } else if !screen.bracketed_paste {
        // Some line editors enable bracketed paste but draw a custom prompt.
        return None;
    }

    let mut count = 0;
    for row in start.0..=end.0 {
        let cells = screen.cells.get(row)?;
        let left = if row == start.0 { start.1 } else { 0 };
        let right = if row == end.0 { end.1 } else { cells.len() };
        // Typed spaces have contents. End before unwritten padding (including
        // a right-aligned prompt) and skip wide glyphs' continuation cells.
        count += cells
            .get(left..right)?
            .iter()
            .take_while(|c| !c.text.is_empty() || c.continuation)
            .filter(|c| !c.continuation)
            .count();
        // Bound the number of key presses a single click can inject.
        if count > 4096 {
            return None;
        }
    }
    Some(if target < cursor {
        -(count as isize)
    } else {
        count as isize
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Bounds, point, px, size};
    use rtermx_core::TerminalSize;
    use rtermx_terminal::{TerminalEmulator, Vt100Emulator};

    fn snapshot(text: &str) -> TerminalSnapshot {
        let mut terminal = Vt100Emulator::new(TerminalSize { cols: 20, rows: 5 });
        terminal.feed(text.as_bytes());
        terminal.snapshot(true, None)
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
