//! Width changes on the primary screen. Move existing cells, including
//! colors and combining marks, without interpreting any terminal input.
use super::{Grid, Pos, Size};
use crate::{Cell, row::Row};
use alloc::{collections::VecDeque, vec::Vec};

/// Row numbers include scrollback until we split the new viewport off.
struct Anchor {
    source: (usize, usize),
    target: (usize, usize),
}

impl Anchor {
    fn new(history: usize, pos: Pos) -> Self {
        let source = (history + usize::from(pos.row), usize::from(pos.col));
        Self {
            source,
            target: source,
        }
    }

    fn position(&self, top: usize, size: Size) -> Pos {
        let row = self.target.0.saturating_sub(top);
        Pos {
            row: u16::try_from(row).unwrap_or(u16::MAX).min(size.rows() - 1),
            // The cursor may be one past the last cell (pending wrap).
            col: u16::try_from(self.target.1)
                .unwrap_or(u16::MAX)
                .min(size.cols()),
        }
    }
}

impl Grid {
    pub(super) fn reflow(
        &mut self,
        size: Size,
        mut on_row: impl FnMut(&Row),
    ) {
        let Some(history) = self.scrollback.as_mut() else {
            return;
        };
        let old_len = history.rows.len();
        // An editing mode can span several hard lines. Its absolute start
        // must move with the cells, including when older history rewraps.
        let base = history.unbounded_len.saturating_sub(old_len);
        let mut paste = self.bracketed_paste_start.and_then(|(row, col)| {
            let source = (row.checked_sub(base)?, usize::from(col));
            Some(Anchor {
                source,
                target: source,
            })
        });
        let mut cursor = Anchor::new(old_len, self.pos);
        let mut saved = Anchor::new(old_len, self.saved_pos);
        let mut viewport =
            Anchor::new(old_len - history.offset, Pos::default());
        let width = usize::from(size.cols());
        let height = usize::from(size.rows());

        // Empty space below the cursor can absorb extra wrapped rows. Hard
        // blank lines before the cursor and content below it are significant.
        while self.rows.len() > usize::from(self.pos.row) + 1
            && self.rows.last().is_some_and(|r| {
                r.cells.iter().all(|cell| *cell == Cell::DEFAULT)
            })
        {
            self.rows.pop();
        }
        let input = core::mem::take(&mut history.rows)
            .into_iter()
            .chain(core::mem::take(&mut self.rows));
        let mut output = VecDeque::with_capacity(old_len + height);
        let mut pending = Vec::new();
        for (row, mut source) in input.enumerate() {
            // Only discard unprinted padding. In particular a literal space
            // at a wrap boundary may be in the middle of a filename.
            while source.cells.last() == Some(&Cell::DEFAULT) {
                source.cells.pop();
            }
            let mut cells = source.cells.into_iter();
            let mut start = 0;
            loop {
                let mut n = cells.len().min(width - pending.len());
                // A wide base and its continuation always move together.
                if n > 0
                    && n < cells.len()
                    && cells.as_slice()[n - 1].is_wide()
                {
                    n -= 1;
                }
                let last = n == cells.len();
                for mark in [&mut cursor, &mut saved, &mut viewport]
                    .into_iter()
                    .chain(paste.as_mut())
                {
                    let (r, col) = mark.source;
                    if r == row && col >= start && (last || col < start + n) {
                        let x = pending.len() + col - start;
                        // A cursor in unused padding does not wrap by itself.
                        let limit =
                            if col > start + n { width - 1 } else { width };
                        mark.target = (output.len(), x.min(limit));
                    }
                }
                if pending.is_empty() && start == 0 && last && !source.wrapped
                {
                    // Most rows fit as-is. Reuse their allocation.
                    output.push_back(Row {
                        cells: cells.collect(),
                        wrapped: false,
                    });
                    break;
                }
                pending.extend(cells.by_ref().take(n));
                if !last || !source.wrapped {
                    output.push_back(Row {
                        cells: core::mem::take(&mut pending),
                        wrapped: !last,
                    });
                }
                if last {
                    break;
                }
                start += n;
            }
        }
        if !pending.is_empty() {
            output.push_back(Row {
                cells: pending,
                wrapped: false,
            });
        }

        // Favor the newest rows without ever moving the cursor into history.
        let top = output.len().saturating_sub(height).min(cursor.target.0);
        self.rows = output.drain(top..).take(height).collect();
        self.rows.resize_with(height, || Row::new(size.cols()));
        for row in &mut self.rows {
            row.grow(size.cols(), Cell::new());
        }
        if let Some(last) = self.rows.last_mut() {
            last.wrap(false);
        }
        let excess = top.saturating_sub(history.capacity);
        for row in output.drain(..excess) {
            on_row(&row);
        }
        history.unbounded_len = history
            .unbounded_len
            .saturating_sub(old_len)
            .saturating_add(top);
        if history.offset != 0 {
            history.offset =
                top.saturating_sub(viewport.target.0).min(output.len());
        }
        history.rows = output;
        Self::grow_visible_scrollback(history, size);
        self.bracketed_paste_start = paste.and_then(|mark| {
            let (row, col) = mark.target;
            (excess..top + height)
                .contains(&row)
                .then_some((base + row, u16::try_from(col).ok()?))
        });
        self.pos = cursor.position(top, size);
        self.saved_pos = saved.position(top, size);
        self.scroll_top = 0;
        self.scroll_bottom = size.rows() - 1;
        self.size = size;
    }
}
