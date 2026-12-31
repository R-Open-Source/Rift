//! Cell-based terminal painting. Geometry comes from the laid-out viewport and actual font metrics.
mod caret;
pub(crate) use caret::CaretMove;
mod decoration;
mod motion;
pub(crate) use decoration::Surface;
use std::{cell::RefCell, rc::Rc, time::Instant};

use crate::theme::ThemePalette;
use gpui::{
    AnyElement, App, Bounds, ContentMask, IntoElement, Pixels, Point, Rgba, Styled, TextAlign,
    TextRun, UnderlineStyle, canvas, fill, font, point, px, rgb, size,
};
use rift_core::{TerminalCell, TerminalColor, TerminalCursorStyle, TerminalSize, TerminalSnapshot};

type GridPoint = (usize, usize);
type TextRange = (GridPoint, GridPoint);

// Recoloring a command must not cancel a drag or change where input lands.
fn same_text(a: &[TerminalCell], b: &[TerminalCell]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(a, b)| {
            a.text == b.text && a.width == b.width && a.continuation == b.continuation
        })
}

#[derive(Default)]
pub(crate) struct TerminalViewState {
    symbol_fonts: Vec<gpui::Font>,
    tab_id: u64,
    bounds: Option<Bounds<Pixels>>,
    cell_width: f32,
    line_height: f32,
    snapshot: Option<Rc<TerminalSnapshot>>,
    motion: motion::Motion,
    offset_rows: f32,
    selection: Option<TextRange>,
    additional: Vec<TextRange>,
    selecting: bool,
    selection_from_listing: bool,
    last_input_row: usize,
    selection_pointer: Option<Point<Pixels>>,
    scroll_remainder: f32,
    zoom_remainder: f32,
}

impl TerminalViewState {
    pub(crate) fn with_fonts(available: &[String]) -> Self {
        let mut state = Self::default();
        state.update_fonts(available);
        state
    }

    pub(crate) fn update_fonts(&mut self, available: &[String]) {
        let mut names = available
            .iter()
            .filter(|name| is_symbol_font(name))
            .collect::<Vec<_>>();
        names.sort();
        names.dedup();
        names.sort_by_key(|name| {
            (
                !prompt_fallback(name),
                !name.to_ascii_lowercase().ends_with("mono"),
            )
        });
        self.symbol_fonts = names.into_iter().map(|name| font(name.clone())).collect();
    }

    pub(crate) fn sibling(&self) -> Self {
        Self {
            symbol_fonts: self.symbol_fonts.clone(),
            ..Self::default()
        }
    }

    pub(crate) fn belongs_to(&self, id: u64) -> bool {
        self.tab_id == id && self.snapshot.is_some()
    }

    pub(crate) fn cell_height(&self) -> f32 {
        self.line_height.max(1.)
    }

    // Mouse reporting addresses the cell under the pointer, whereas a text
    // selection rounds to the nearest insertion boundary.
    pub(crate) fn mouse_cell(
        &self,
        id: u64,
        pos: Point<Pixels>,
        clamp: bool,
    ) -> Option<(u16, u16)> {
        let bounds = self.bounds?;
        let s = self.snapshot.as_ref()?;
        if self.tab_id != id
            || !s.alive
            || s.scrollback_offset != 0
            || s.cols == 0
            || s.rows == 0
            || self.line_height <= 0.
            || self.cell_width <= 0.
        {
            return None;
        }
        let x = (f32::from(pos.x - bounds.left()) / self.cell_width).floor();
        let y = (f32::from(pos.y - bounds.top()) / self.line_height - self.offset_rows).floor();
        let w = f32::from(s.cols);
        let h = f32::from(s.rows);
        if !clamp && (x < 0. || y < 0. || x >= w || y >= h || !bounds.contains(&pos)) {
            return None;
        }
        Some((x.clamp(0., w - 1.) as u16, y.clamp(0., h - 1.) as u16))
    }

    fn position(&self, pos: Point<Pixels>) -> Option<(usize, usize)> {
        let bounds = self.bounds?;
        let screen = self.snapshot.as_ref()?;
        let row = ((f32::from(pos.y - bounds.top()) / self.line_height - self.offset_rows)
            .floor()
            .max(0.0) as usize)
            .min(screen.rows.saturating_sub(1) as usize);
        let col = ((f32::from(pos.x - bounds.left()) / self.cell_width)
            .round()
            .max(0.0) as usize)
            .min(screen.cols as usize);
        Some((row, col))
    }

    pub(crate) fn frame(
        &mut self,
        tab_id: u64,
        screen: &TerminalSnapshot,
        now: Instant,
        enabled: bool,
        focused: bool,
    ) -> motion::Frame {
        let old = self.snapshot.as_deref().filter(|_| self.tab_id == tab_id);
        // The pointer must refer to the row under it throughout a sweep.
        self.motion
            .frame(old, screen, now, enabled && !self.selecting, focused)
    }

    pub(crate) fn reset_motion(&mut self) {
        self.motion = motion::Motion::default();
        self.scroll_remainder = 0.;
        self.zoom_remainder = 0.;
        self.offset_rows = 0.;
    }

    pub(crate) fn update_snapshot(
        &mut self,
        tab_id: u64,
        snapshot: impl Into<Rc<TerminalSnapshot>>,
    ) {
        let snapshot = snapshot.into();
        if self.tab_id != tab_id
            || self.snapshot.as_ref().is_some_and(|old| {
                self.selection.is_some() && self.selection_invalidated(old, &snapshot)
            })
        {
            self.clear_selection();
        }
        // The cursor can return to an earlier line of a multiline paste.
        // Remember only the extent reached in this prompt, never the input.
        let cursor = snapshot.first_row + usize::from(snapshot.cursor_row);
        if self.tab_id != tab_id
            || snapshot.bracketed_paste_start.is_none()
            || self
                .snapshot
                .as_ref()
                .is_none_or(|old| old.bracketed_paste_start != snapshot.bracketed_paste_start)
        {
            self.last_input_row = cursor;
        } else if snapshot.scrollback_offset == 0 {
            self.last_input_row = self.last_input_row.max(cursor);
            while self.last_input_row > cursor
                && snapshot
                    .lines
                    .get(self.last_input_row - snapshot.first_row)
                    .is_none_or(|s| s.trim_end().is_empty())
            {
                self.last_input_row -= 1;
            }
        }
        self.tab_id = tab_id;
        self.snapshot = Some(snapshot);
        if let Some(pointer) = self.selection_pointer {
            self.extend_selection(pointer);
        }
    }

    fn selection_invalidated(&self, old: &TerminalSnapshot, new: &TerminalSnapshot) -> bool {
        if old.cols != new.cols
            || old.alternate_screen != new.alternate_screen
            || new.first_row + new.scrollback_offset < old.first_row + old.scrollback_offset
        {
            return true;
        }
        // Compare only the selected cells that are present in both frames.
        // New output below a selection and a moving viewport are harmless.
        let top = old.first_row.max(new.first_row);
        let bottom = (old.first_row + old.cells.len()).min(new.first_row + new.cells.len());
        self.additional
            .iter()
            .copied()
            .chain(self.selection)
            .any(|(a, b)| {
                let (start, end) = (a.min(b), a.max(b));
                if start.0 < new.oldest_row
                    || end.0 >= new.first_row + new.scrollback_offset + new.cells.len()
                {
                    return true;
                }
                (top.max(start.0)..bottom.min(end.0 + 1)).any(|row| {
                    let from = if row == start.0 { start.1 } else { 0 };
                    let to = if row == end.0 {
                        end.1
                    } else {
                        usize::from(new.cols)
                    };
                    let prev = row - old.first_row;
                    let next = row - new.first_row;
                    !old.cells[prev]
                        .get(from..to)
                        .zip(new.cells[next].get(from..to))
                        .is_some_and(|(a, b)| same_text(a, b))
                        || (row < end.0 && old.wrapped_rows.get(prev) != new.wrapped_rows.get(next))
                })
            })
    }

    pub(crate) fn cancel_scroll(&mut self) {
        if self.offset_rows != 0. || self.motion.wheel {
            self.reset_motion();
        }
    }

    pub(crate) fn zoom_steps(&mut self, delta: gpui::ScrollDelta) -> i32 {
        self.scroll_remainder = 0.;
        // OS wheel preferences can report multiple text lines for a single tick.
        let ticks = match delta {
            gpui::ScrollDelta::Lines(lines) => lines.y.clamp(-1., 1.),
            gpui::ScrollDelta::Pixels(pixels) => f32::from(pixels.y) / 40.,
        };
        if self.zoom_remainder * ticks < 0. {
            self.zoom_remainder = 0.;
        }
        let total = self.zoom_remainder + ticks;
        self.zoom_remainder = total.fract();
        (total.trunc() as i32).clamp(-3, 3)
    }

    pub(crate) fn scroll_lines(&mut self, delta: gpui::ScrollDelta) -> i32 {
        self.zoom_remainder = 0.;
        // A line event already has exact cell units. Converting it to pixels
        // and back can lose an entire reverse wheel tick to rounding.
        let delta = match delta {
            gpui::ScrollDelta::Lines(lines) => lines.y,
            gpui::ScrollDelta::Pixels(pixels) => f32::from(pixels.y) / self.line_height.max(1.),
        };
        if self.scroll_remainder * delta < 0. {
            self.scroll_remainder = 0.;
        }
        let accumulated = self.scroll_remainder + delta;
        let lines = accumulated.trunc() as i32;
        self.scroll_remainder = accumulated - lines as f32;
        self.motion.wheel |= lines != 0;
        lines
    }

    pub(crate) fn select_listing_items(&mut self, items: &[crate::terminal_listing::ListingItem]) {
        self.clear_selection();
        let top = self.snapshot.as_ref().map_or(0, |s| s.first_row);
        for item in items {
            if let (Some((first, start)), Some((last, end))) =
                (item.spans.first(), item.spans.last())
            {
                self.additional
                    .push(((top + *first, start.start), (top + *last, end.end)));
            }
        }
        self.selection = self.additional.pop();
        self.selection_from_listing = true;
    }

    pub(crate) fn selected_path(
        &self,
        id: u64,
        screen: &TerminalSnapshot,
    ) -> Option<crate::terminal_listing::ListingItem> {
        let ((row, start), (end_row, end)) = self.ordered_selection()?;
        let row = row.checked_sub(screen.first_row)?;
        let end_row = end_row.checked_sub(screen.first_row)?;
        if self.selecting
            || !self.additional.is_empty()
            || id != self.tab_id
            || screen.alternate_screen
            || !screen.alive
            || end_row >= screen.cells.len()
            || end_row - row > 32
            || !(row..end_row).all(|r| screen.wrapped_rows.get(r) == Some(&true))
            || self.snapshot.as_ref()?.lines.get(row..=end_row) != screen.lines.get(row..=end_row)
        {
            return None;
        }
        let spans = (row..=end_row)
            .filter_map(|r| {
                let from = if r == row { start } else { 0 };
                let to = if r == end_row {
                    end
                } else {
                    usize::from(screen.cols)
                };
                (from < to).then_some((r, from..to))
            })
            .collect();
        let text = self.selected_text()?;
        let mut item = crate::terminal_listing::ListingItem::selected(&text, spans)?;
        item.offset = screen.scrollback_offset;
        item.display = text;
        Some(item)
    }

    /// Re-anchor a selected filename after history scrolling, but never place
    /// an old hit target over new output just because the row number matches.
    pub(crate) fn visible_item(
        item: &crate::terminal_listing::ListingItem,
        screen: &TerminalSnapshot,
    ) -> Option<crate::terminal_listing::ListingItem> {
        let delta = screen.scrollback_offset as isize - item.offset as isize;
        let first = item.spans.first()?;
        let last = item.spans.last()?;
        let start = first.0.checked_add_signed(delta)?;
        let end = last.0.checked_add_signed(delta)?;
        if end >= screen.cells.len()
            || last.1.end > screen.cols as usize
            || screen.alternate_screen
            || !screen.alive
            || !(start..end).all(|r| screen.wrapped_rows.get(r) == Some(&true))
            || Self::range_text(screen, (start, first.1.start), (end, last.1.end))? != item.display
        {
            return None;
        }
        let mut visible = item.clone();
        visible.offset = screen.scrollback_offset;
        for (row, _) in &mut visible.spans {
            *row = row.checked_add_signed(delta)?;
        }
        Some(visible)
    }

    /// The text selection is half-open in grid columns. Turn it into
    /// per-row spans before matching a columnar ls or a wrapped filename.
    pub(crate) fn selection_spans(&self) -> Vec<(usize, std::ops::Range<usize>)> {
        let Some(screen) = self.snapshot.as_deref() else {
            return Vec::new();
        };
        let mut spans = Vec::new();
        for ((r0, c0), (r1, c1)) in self.visible_ranges() {
            for r in r0..=r1 {
                let start = if r == r0 { c0 } else { 0 };
                let end = if r == r1 {
                    c1
                } else {
                    usize::from(screen.cols)
                };
                if start < end {
                    spans.push((r, start..end));
                }
            }
        }
        spans
    }

    pub(crate) fn has_text_selection(&self) -> bool {
        !self.selecting && (self.ordered_selection().is_some() || !self.additional.is_empty())
    }

    pub(crate) fn dragging_selection(&self) -> bool {
        self.selecting && self.selection_pointer.is_some() && self.ordered_selection().is_some()
    }

    pub(crate) fn is_selecting(&self) -> bool {
        self.selecting
    }

    pub(crate) fn start_selection(&mut self, pos: Point<Pixels>, additive: bool) {
        if !additive {
            self.additional.clear();
        } else if let Some(range) = self.ordered_selection() {
            self.additional.push(range);
        }
        self.selection_from_listing = false;
        self.selection = self.buffer_position(pos).map(|p| (p, p));
        self.selecting = self.selection.is_some();
        self.selection_pointer = None;
    }

    /// Double-click selects a shell token, triple-click the logical line.
    /// Use the actual cell (not the nearest insertion edge) and include
    /// continuations of wide glyphs and soft-wrapped lines.
    pub(crate) fn expand_click(&mut self, pos: Point<Pixels>, line: bool) {
        let Some((row, _)) = self.position(pos) else {
            return;
        };
        let Some(screen) = &self.snapshot else { return };
        let Some(bounds) = self.bounds else { return };
        let col = (f32::from(pos.x - bounds.left()) / self.cell_width).floor() as usize;
        let mut first = row;
        let mut last = row;
        while first > 0 && screen.wrapped_rows.get(first - 1) == Some(&true) {
            first -= 1;
        }
        while last + 1 < screen.cells.len() && screen.wrapped_rows.get(last) == Some(&true) {
            last += 1;
        }
        let width = usize::from(screen.cols);
        let start = first * width;
        let end = (last + 1) * width;
        if width == 0 || row >= screen.cells.len() || col >= width {
            return;
        }
        let token = |i: usize| {
            screen.cells[i / width].get(i % width).is_some_and(|cell| {
                cell.continuation
                    || (!cell.text.is_empty()
                        && !cell.text.contains(char::is_whitespace)
                        && !cell
                            .text
                            .contains(['"', '\'', '(', ')', '<', '>', '{', '}', '|', ',', ';']))
            })
        };
        let (mut left, mut right) = (start, end);
        if !line {
            left = row * width + col;
            if !token(left) {
                return;
            }
            right = left + 1;
            while left > start && token(left - 1) {
                left -= 1;
            }
            while right < end && token(right) {
                right += 1;
            }
        }
        self.selection = Some((
            (screen.first_row + left / width, left % width),
            (
                screen.first_row + (right - 1) / width,
                (right - 1) % width + 1,
            ),
        ));
    }

    fn buffer_position(&self, pos: Point<Pixels>) -> Option<GridPoint> {
        let (row, col) = self.position(pos)?;
        Some((self.snapshot.as_ref()?.first_row + row, col))
    }

    /// Distance from the edge controls speed, with a small slow zone inside
    /// the viewport. Never scroll the alternate screen of a full-screen app.
    pub(crate) fn selection_scroll_step(&self) -> i32 {
        let (Some(pos), Some(bounds), Some(screen)) =
            (self.selection_pointer, self.bounds, &self.snapshot)
        else {
            return 0;
        };
        if !self.selecting || screen.alternate_screen {
            return 0;
        }
        let height = self.line_height.max(1.);
        let y = f32::from(pos.y - bounds.top());
        let end = f32::from(screen.rows) * height;
        let edge = (height * 0.7).min(14.);
        let speed = |over: f32| (1 + (over / height) as i32).min(8);
        if y < edge && screen.first_row > screen.oldest_row {
            speed(edge - y)
        } else if y > end - edge && screen.scrollback_offset > 0 {
            -speed(y - end + edge)
        } else {
            0
        }
    }

    pub(crate) fn extend_selection(&mut self, pos: Point<Pixels>) -> bool {
        if !self.selecting {
            return false;
        }
        self.selection_pointer = Some(pos);
        if let Some(p) = self.buffer_position(pos)
            && let Some((_, end)) = self.selection.as_mut()
        {
            *end = p;
            return true;
        }
        false
    }

    pub(crate) fn end_selection(&mut self) -> bool {
        self.selection_pointer = None;
        std::mem::take(&mut self.selecting) && self.ordered_selection().is_some()
    }
    pub(crate) fn clear_selection(&mut self) {
        self.selection = None;
        self.selection_from_listing = false;
        self.additional.clear();
        self.selecting = false;
        self.selection_pointer = None;
    }

    fn ordered_selection(&self) -> Option<TextRange> {
        self.selection
            .filter(|(a, b)| a != b)
            .map(|(a, b)| if a <= b { (a, b) } else { (b, a) })
    }

    // Keep ranges sorted and disjoint so copying overlapping selections never
    // duplicates text. The painter can advance linearly across all ranges.
    fn ranges(&self) -> Vec<TextRange> {
        let mut ranges = self.additional.clone();
        ranges.extend(self.ordered_selection());
        ranges.sort_unstable();
        let mut merged: Vec<TextRange> = Vec::with_capacity(ranges.len());
        for (start, end) in ranges {
            if let Some(last) = merged.last_mut()
                && start < last.1
            {
                last.1 = last.1.max(end);
            } else {
                merged.push((start, end));
            }
        }
        merged
    }

    // Only the painter and filename hit-testing need viewport coordinates.
    fn visible_ranges(&self) -> Vec<TextRange> {
        let Some(screen) = self.snapshot.as_ref() else {
            return Vec::new();
        };
        let top = screen.first_row;
        let bottom = top + screen.cells.len();
        self.ranges()
            .into_iter()
            .filter_map(|(start, end)| {
                if start.0 >= bottom || end.0 < top || bottom == top {
                    return None;
                }
                let start = start.max((top, 0));
                let end = end.min((bottom - 1, usize::from(screen.cols)));
                Some(((start.0 - top, start.1), (end.0 - top, end.1)))
            })
            .collect()
    }

    pub(crate) fn clipboard_text(&self, session: &crate::EmbeddedSession) -> Option<String> {
        self.selected_with(|start, end| session.selection_text(start, end))
    }

    fn selected_text(&self) -> Option<String> {
        self.selected_with(|_, _| None)
    }

    fn selected_with(
        &self,
        history: impl Fn(GridPoint, GridPoint) -> Option<String>,
    ) -> Option<String> {
        let ranges = self.ranges();
        if ranges.is_empty() {
            return None;
        }
        let screen = self.snapshot.as_ref()?;
        let mut parts = Vec::with_capacity(ranges.len());
        for (start, end) in ranges {
            let top = screen.first_row;
            parts.push(if start.0 >= top && end.0 < top + screen.cells.len() {
                Self::range_text(screen, (start.0 - top, start.1), (end.0 - top, end.1))?
            } else {
                history(start, end)?
            });
        }
        Some(parts.join("\n"))
    }

    fn range_text(screen: &TerminalSnapshot, start: GridPoint, end: GridPoint) -> Option<String> {
        let mut lines: Vec<String> = Vec::new();
        for row in start.0..=end.0 {
            let from = if row == start.0 { start.1 } else { 0 };
            let to = if row == end.0 {
                end.1
            } else {
                screen.cols as usize
            };
            let cells = screen.cells.get(row)?;
            let wraps = row < end.0 && screen.wrapped_rows.get(row) == Some(&true);
            let mut text = String::new();
            let mut printed = 0;
            for (col, cell) in cells.iter().enumerate().take(to) {
                if cell.continuation || col + usize::from(cell.width.max(1)) <= from {
                    continue;
                }
                if cell.text.is_empty() {
                    text.push(' ');
                } else {
                    text.push_str(&cell.text);
                    printed = text.len();
                }
            }
            // A printed space can be part of a wrapped filename. Only drop
            // empty padding before a wide glyph, never the space itself.
            let text = if wraps {
                &text[..printed]
            } else {
                text.trim_end()
            };
            if row > start.0 && screen.wrapped_rows.get(row - 1) == Some(&true) {
                if let Some(line) = lines.last_mut() {
                    line.push_str(text);
                }
            } else {
                lines.push(text.to_owned());
            }
        }
        Some(lines.join("\n"))
    }

    /// Inspect only the cells under the floating controls. Scrolling or
    /// writing a long line must not change the PTY width or wrap its output.
    pub(crate) fn occupied(&self, area: Bounds<Pixels>, preedit: &str) -> bool {
        let (Some(grid), Some(screen)) = (self.bounds, self.snapshot.as_ref()) else {
            return false;
        };
        let overlap = grid.intersect(&area);
        if overlap.is_empty() || self.cell_width <= 0. || self.line_height <= 0. {
            return false;
        }
        let x = |v: Pixels| f32::from(v - grid.left()) / self.cell_width;
        let y = |v: Pixels| f32::from(v - grid.top()) / self.line_height - self.offset_rows;
        let cols = x(overlap.left()).floor() as usize..x(overlap.right()).ceil() as usize;
        let rows = y(overlap.top()).floor() as usize
            ..(y(overlap.bottom()).ceil() as usize).min(screen.cells.len());
        if rows.contains(&usize::from(screen.cursor_row)) {
            let cursor = usize::from(screen.cursor_col);
            if screen.cursor_visible && screen.alive && cols.contains(&cursor) {
                return true;
            }
            if !preedit.is_empty()
                && cursor < cols.end
                && cursor + unicode_width::UnicodeWidthStr::width(preedit) > cols.start
            {
                return true;
            }
        }
        for row in rows {
            if self
                .additional
                .iter()
                .copied()
                .chain(self.ordered_selection())
                .any(|(start, end)| {
                    end > (screen.first_row + row, cols.start)
                        && start < (screen.first_row + row, cols.end)
                })
            {
                return true;
            }
            for cell in screen.cells[row].iter().take(cols.end).skip(cols.start) {
                if cell.continuation
                    || !cell.text.trim().is_empty()
                    || cell.inverse
                    || cell.underline
                    || cell.background != TerminalColor::Default
                {
                    return true;
                }
            }
        }
        false
    }

    pub(crate) fn cursor_bounds(&self) -> Option<Bounds<Pixels>> {
        let bounds = self.bounds?;
        let screen = self.snapshot.as_ref()?;
        Some(Bounds::new(
            point(
                bounds.left() + px(f32::from(screen.cursor_col) * self.cell_width),
                bounds.top() + px(f32::from(screen.cursor_row) * self.line_height),
            ),
            size(px(self.cell_width), px(self.line_height)),
        ))
    }
}

pub(crate) const SYMBOLS: &str = "JetBrainsMono Nerd Font Mono";

// DirectWrite can expose the legacy family (name ID 1) instead of
// the longer typographic family (name ID 16).
fn prompt_fallback(name: &str) -> bool {
    name.eq_ignore_ascii_case(SYMBOLS) || name.eq_ignore_ascii_case("JetBrainsMono NFM")
}

// GetGlyphIndices can succeed with glyph 0 (.notdef) on Windows. Checking
// advance alone therefore treats an empty box as a usable prompt symbol.
// Trust the actual shaped run, preserving a user's patched face when it covers
// the cell. Never change the primary font metrics or the PTY text.
fn shape_cell(
    system: &gpui::WindowTextSystem,
    text: gpui::SharedString,
    size: Pixels,
    mut run: TextRun,
    symbols: &[gpui::Font],
) -> gpui::ShapedLine {
    let primary = system.shape_line(text.clone(), size, std::slice::from_ref(&run), None);
    if !text.chars().next().is_some_and(private_use) {
        return primary;
    }
    let covers = |shaped: &gpui::ShapedLine, face: &gpui::Font| {
        let id = system.resolve_font(face);
        shaped
            .runs
            .iter()
            .any(|r| r.font_id == id && r.glyphs.iter().any(|g| g.id.0 != 0))
    };
    if covers(&primary, &run.font) {
        return primary;
    }
    for face in symbols {
        run.font = face.clone();
        let shaped = system.shape_line(text.clone(), size, std::slice::from_ref(&run), None);
        if covers(&shaped, face) {
            return shaped;
        }
    }
    primary
}

pub(crate) fn is_symbol_font(family: &str) -> bool {
    let name = family.to_ascii_lowercase().replace(' ', "");
    prompt_fallback(family) || name.contains("nerdfont") || name.contains("powerline")
}

fn private_use(ch: char) -> bool {
    matches!(ch, '\u{e000}'..='\u{f8ff}' | '\u{f0000}'..='\u{ffffd}' | '\u{100000}'..='\u{10fffd}')
}

const ANSI_COLORS: [u32; 16] = [
    0x202631, 0xf07178, 0x9fca80, 0xe5c07b, 0x82aaff, 0xc792ea, 0x7fdbca, 0xd9e2ef, 0x6b778d,
    0xff8a93, 0xb3e39a, 0xffdb95, 0xa2c3ff, 0xe0b3ff, 0xa2f4e4, 0xffffff,
];

// Only the configurable 16 ANSI slots follow the appearance. The xterm cube,
// grayscale ramp and explicit RGB values belong to the application in the PTY.
const LIGHT_ANSI: [u32; 16] = [
    0x1c1e29, 0xb53144, 0x187343, 0x89540d, 0x365cb4, 0x8342a9, 0x006c7a, 0x676c7b, 0x626775,
    0xce3653, 0x238353, 0x9e6413, 0x415fd5, 0x9345b3, 0x007e8d, 0xffffff,
];

pub(crate) fn terminal_color(color: TerminalColor, default: Rgba) -> Rgba {
    match color {
        TerminalColor::Default => default,
        TerminalColor::Rgb(r, g, b) => rgb(((r as u32) << 16) | ((g as u32) << 8) | b as u32),
        TerminalColor::Indexed(index) if index < 16 => rgb(ANSI_COLORS[index as usize]),
        TerminalColor::Indexed(index) if index < 232 => {
            let n = index - 16;
            let component = |v: u8| if v == 0 { 0 } else { 55 + 40 * v as u32 };
            rgb((component(n / 36) << 16) | (component((n / 6) % 6) << 8) | component(n % 6))
        }
        TerminalColor::Indexed(index) => {
            let v = 8 + 10 * (index - 232) as u32;
            rgb((v << 16) | (v << 8) | v)
        }
    }
}

pub(crate) fn grid_size(
    width: f32,
    height: f32,
    cell_width: f32,
    line_height: f32,
) -> TerminalSize {
    TerminalSize::clamped(
        (width / cell_width.max(1.0)).floor() as u16,
        (height / line_height.max(1.0)).floor() as u16,
    )
}

pub(crate) fn cell_metrics(
    system: &gpui::TextSystem,
    font: &gpui::Font,
    font_size: Pixels,
) -> (f32, f32) {
    let font_id = system.resolve_font(font);
    let cell_width = system
        .advance(font_id, font_size, 'M')
        .map(|advance| f32::from(advance.width))
        .unwrap_or(f32::from(font_size) * 0.6)
        .max(1.0);
    let font_height = system.ascent(font_id, font_size) + system.descent(font_id, font_size);
    let line_height = f32::from(font_height)
        .max(f32::from(font_size) * 1.35)
        .ceil();
    (cell_width, line_height)
}

pub(crate) fn cursor_width(style: TerminalCursorStyle, cell_width: f32) -> f32 {
    match style {
        TerminalCursorStyle::Block => cell_width,
        TerminalCursorStyle::Bar => (cell_width * 0.2).round().clamp(1.5, 3.),
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn terminal_canvas(
    snapshot: Rc<TerminalSnapshot>,
    frame: motion::Frame,
    family: String,
    font_size: f32,
    cursor_style: TerminalCursorStyle,
    focused: bool,
    preedit: String,
    surface: Surface,
    state: Rc<RefCell<TerminalViewState>>,
    resize: impl FnOnce(TerminalSize, &mut App) + 'static,
) -> AnyElement {
    let offset_rows = frame.offset_rows;
    let palette = surface.colors;
    canvas(
        move |bounds, window, cx| {
            let font = font(family);
            let font_size = px(font_size.clamp(8.0, 36.0));
            let (cell_width, line_height) = cell_metrics(window.text_system(), &font, font_size);
            let target_size = grid_size(
                f32::from(bounds.size.width),
                f32::from(bounds.size.height),
                cell_width,
                line_height,
            );
            if target_size.cols != snapshot.cols || target_size.rows != snapshot.rows {
                cx.defer(move |cx| resize(target_size, cx));
            }
            {
                let mut view = state.borrow_mut();
                view.bounds = Some(bounds);
                view.cell_width = cell_width;
                view.line_height = line_height;
                view.offset_rows = offset_rows;
            }
            (snapshot, font, font_size, cell_width, line_height, state)
        },
        move |bounds, (snapshot, font, font_size, cell_width, line_height, state), window, cx| {
            let resolve = |color, default| match color {
                TerminalColor::Indexed(index) if index < 16 && palette.bg_terminal.r > 0.5 => {
                    rgb(LIGHT_ANSI[index as usize])
                }
                _ => terminal_color(color, default),
            };
            let selections = state.borrow().visible_ranges();
            let mut selection = selections.iter().peekable();
            if frame.active() {
                window.request_animation_frame();
            }
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                let visible = focused && snapshot.alive && snapshot.cursor_visible;
                let cursor = state
                    .borrow()
                    .cursor_bounds()
                    .filter(|_| visible && frame.cursor_visible)
                    .map(|mut rect| {
                        rect.origin.y += px(offset_rows * line_height);
                        if cursor_style == TerminalCursorStyle::Bar {
                            let height = (line_height * 0.72).max(8.);
                            rect.origin.y += px((line_height - height) * 0.5);
                            rect.size.height = px(height);
                        }
                        rect.size.width = px(cursor_width(cursor_style, cell_width));
                        // A delayed wrap leaves the VT insertion point just beyond the last cell.
                        rect.origin.x = rect.origin.x.min(bounds.right() - rect.size.width);
                        rect
                    });
                if frame.needs_cursor_frame() {
                    window.request_animation_frame();
                }
                if let Some(cursor) = cursor {
                    frame.paint_trail(cursor, cell_width, palette.accent, window);
                }
                let block_col =
                    usize::from(snapshot.cursor_col.min(snapshot.cols.saturating_sub(1)));
                let current = snapshot
                    .cells
                    .iter()
                    .enumerate()
                    .map(|(i, cells)| (i as i32, cells));
                let edge = frame.edge.iter().map(|(i, cells)| (*i, cells));
                // Offscreen edge rows are paint-only. Selection, IME and
                // clickable file names always reference the live viewport.
                for (row_number, row) in current.chain(edge) {
                    let row_y = (row_number as f32 + offset_rows) * line_height;
                    if row_y >= f32::from(bounds.size.height) || row_y + line_height <= 0. {
                        continue;
                    }
                    let row_idx = row_number as usize;
                    let live_row = row_idx < snapshot.cells.len();
                    for (col_idx, cell) in row.iter().enumerate() {
                        if cell.continuation {
                            continue;
                        }
                        if col_idx as f32 * cell_width >= f32::from(bounds.size.width) {
                            break;
                        }
                        let mut foreground = resolve(cell.foreground, palette.text_terminal);
                        let mut background = if !cell.inverse && surface.is_base(cell.background) {
                            palette.bg_terminal
                        } else {
                            resolve(cell.background, palette.bg_terminal)
                        };
                        if cell.inverse {
                            std::mem::swap(&mut foreground, &mut background);
                        }
                        if cell.dim {
                            foreground.r = (foreground.r + background.r) * 0.5;
                            foreground.g = (foreground.g + background.g) * 0.5;
                            foreground.b = (foreground.b + background.b) * 0.5;
                        }
                        while live_row
                            && selection
                                .peek()
                                .is_some_and(|(_, end)| *end <= (row_idx, col_idx))
                        {
                            selection.next();
                        }
                        let selected = live_row
                            && selection.peek().is_some_and(|(start, _)| {
                                (row_idx, col_idx + cell.width.max(1) as usize) > *start
                            });
                        if selected {
                            foreground = palette.text_primary;
                            background = palette.accent_soft;
                        }
                        let is_cursor = visible
                            && cursor_style == TerminalCursorStyle::Block
                            && row_idx == snapshot.cursor_row as usize
                            && col_idx <= block_col
                            && block_col < col_idx + cell.width.max(1) as usize;
                        if is_cursor {
                            background = palette.accent;
                            foreground = palette.bg_terminal;
                        }
                        let origin = point(
                            bounds.left() + px(col_idx as f32 * cell_width),
                            bounds.top() + px(row_y),
                        );
                        let cell_bounds = Bounds::new(
                            origin,
                            size(px(cell_width * cell.width.max(1) as f32), px(line_height)),
                        );
                        if background != palette.bg_terminal {
                            window.paint_quad(fill(cell_bounds, background));
                        }
                        if cell.text.trim().is_empty() && !cell.underline {
                            continue;
                        }
                        if !cell.underline
                            && decoration::paint_separator(
                                &cell.text,
                                cell_bounds,
                                foreground,
                                window,
                            )
                        {
                            continue;
                        }
                        let mut cell_font = font.clone();
                        if cell.bold {
                            cell_font = cell_font.bold();
                        }
                        if cell.italic {
                            cell_font = cell_font.italic();
                        }
                        let text = if cell.text.is_empty() {
                            " ".to_string()
                        } else {
                            cell.text.clone()
                        };
                        let run = TextRun {
                            len: text.len(),
                            font: cell_font,
                            color: foreground.into(),
                            background_color: None,
                            underline: cell.underline.then_some(UnderlineStyle {
                                thickness: px(1.0),
                                color: Some(foreground.into()),
                                wavy: false,
                            }),
                            strikethrough: None,
                        };
                        let shaped = shape_cell(
                            window.text_system(),
                            text.into(),
                            font_size,
                            run,
                            &state.borrow().symbol_fonts,
                        );
                        let _ = shaped.paint(
                            origin,
                            px(line_height),
                            TextAlign::Left,
                            None,
                            window,
                            cx,
                        );
                    }
                }
                // Keep the glyph and its ANSI background intact under a narrow caret.
                if cursor_style == TerminalCursorStyle::Bar
                    && let Some(bar) = cursor
                {
                    window.paint_quad(fill(bar, palette.accent));
                }
                if focused
                    && !preedit.is_empty()
                    && let Some(anchor) = state.borrow().cursor_bounds()
                {
                    let run = TextRun {
                        len: preedit.len(),
                        font,
                        color: palette.text_terminal.into(),
                        background_color: None,
                        underline: Some(UnderlineStyle {
                            thickness: px(1.0),
                            color: None,
                            wavy: false,
                        }),
                        strikethrough: None,
                    };
                    let line =
                        window
                            .text_system()
                            .shape_line(preedit.into(), font_size, &[run], None);
                    window.paint_quad(fill(
                        Bounds::new(anchor.origin, size(line.width, px(line_height))),
                        palette.bg_terminal,
                    ));
                    let _ = line.paint(
                        anchor.origin,
                        px(line_height),
                        TextAlign::Left,
                        None,
                        window,
                        cx,
                    );
                }
            });
        },
    )
    .size_full()
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn floating_controls_avoid_visible_terminal_content_only_under_the_stack() {
        use rift_terminal::{TerminalEmulator, Vt100Emulator};
        let mut emulator = Vt100Emulator::new(TerminalSize { cols: 20, rows: 6 });
        let mut view = TerminalViewState {
            bounds: Some(Bounds::new(
                point(px(16.), px(12.)),
                size(px(160.), px(120.)),
            )),
            cell_width: 8.,
            line_height: 20.,
            ..Default::default()
        };
        let edge = Bounds::new(point(px(168.), px(112.)), size(px(29.), px(143.)));
        let mut feed = |view: &mut TerminalViewState, text: &str| {
            emulator.feed(text.as_bytes());
            view.update_snapshot(1, emulator.snapshot(true, None));
        };
        feed(&mut view, "\x1b[6;1H$ ");
        assert!(!view.occupied(edge, "输入中文"));
        feed(&mut view, "\x1b[6;18H");
        assert!(!view.occupied(edge, ""));
        assert!(view.occupied(edge, "中文"));
        feed(&mut view, "\x1b[6;20H");
        assert!(view.occupied(edge, ""));
        feed(&mut view, "\x1b[?25l");
        assert!(!view.occupied(edge, ""));
        feed(&mut view, "\x1b[6;19H中");
        assert!(view.occupied(edge, ""), "wide continuation cell");
        feed(&mut view, "\x1b[2J\x1b[6;20H\x1b[7m \x1b[0m");
        assert!(view.occupied(edge, ""), "inverted blank");
        feed(&mut view, "\x1b[2J\x1b[5;20H!");
        assert!(
            !view.occupied(edge, ""),
            "the row above is clear of the controls"
        );
        view.offset_rows = 0.25;
        assert!(view.occupied(edge, ""), "partially scrolled row");
        view.offset_rows = 0.;
        view.selection = Some(((5, 18), (5, 20)));
        assert!(view.occupied(edge, ""), "selected trailing blanks");
    }

    #[test]
    fn terminal_selection_copies_wide_glyphs_once_and_keeps_line_boundaries() {
        use rift_terminal::{TerminalEmulator, Vt100Emulator};
        let mut emulator = Vt100Emulator::new(TerminalSize { cols: 20, rows: 4 });
        emulator.feed("A中文\r\nabc".as_bytes());
        let mut state = TerminalViewState {
            snapshot: Some(emulator.snapshot(true, None).into()),
            selection: Some(((0, 1), (1, 3))),
            ..Default::default()
        };
        assert_eq!(state.selected_text().as_deref(), Some("中文\nabc"));
        state.selection = Some(((1, 3), (0, 1)));
        assert_eq!(state.selected_text().as_deref(), Some("中文\nabc"));
        state.selection = Some(((0, 2), (0, 3)));
        assert_eq!(state.selected_text().as_deref(), Some("中"));
        state.selection = Some(((0, 1), (0, 1)));
        assert_eq!(state.selected_text(), None);
    }
    #[test]
    fn additive_text_selection_copies_disjoint_ranges_once_in_screen_order() {
        use rift_terminal::{TerminalEmulator, Vt100Emulator};
        let mut terminal = Vt100Emulator::new(TerminalSize { cols: 20, rows: 4 });
        terminal.feed("abc  中文\r\nlast".as_bytes());
        let mut state = TerminalViewState {
            bounds: Some(Bounds::new(point(px(4.), px(10.)), size(px(160.), px(80.)))),
            cell_width: 8.,
            line_height: 20.,
            offset_rows: 0.5,
            ..Default::default()
        };
        state.update_snapshot(1, terminal.snapshot(true, None));
        for (row, col, to, add) in [
            (1, 0, 4, false),
            (0, 5, 9, true),
            (0, 1, 3, true),
            (0, 0, 2, true),
        ] {
            let at = |column| {
                point(
                    px(4. + column as f32 * 8.),
                    px(10. + (row as f32 + 1.2) * 20.),
                )
            };
            state.start_selection(at(col), add);
            state.extend_selection(at(to));
            state.end_selection();
        }
        assert_eq!(state.selected_text().unwrap(), "abc\n中文\nlast");
        assert!(
            state
                .selected_path(1, &terminal.snapshot(true, None))
                .is_none()
        );
        state.clear_selection();
        assert!(state.selected_text().is_none());
    }

    #[test]
    fn copied_paths_keep_real_spaces_but_not_padding_at_soft_wraps() {
        use rift_terminal::{TerminalEmulator, Vt100Emulator};
        for (name, cols) in [("项目 backup 中文.zip", 12), ("项目 backup中文.zip", 12)] {
            let mut term = Vt100Emulator::new(TerminalSize { cols, rows: 5 });
            term.feed(name.as_bytes());
            let screen = term.snapshot(true, None);
            assert!(screen.wrapped_rows[0]);
            let end = (
                usize::from(screen.cursor_row),
                usize::from(screen.cursor_col),
            );
            assert_eq!(
                TerminalViewState::range_text(&screen, (0, 0), end).as_deref(),
                Some(name)
            );
        }
    }

    #[test]
    fn a_manually_selected_path_can_wrap_but_must_be_one_logical_line() {
        use rift_terminal::{TerminalEmulator, Vt100Emulator};
        let mut emulator = Vt100Emulator::new(TerminalSize { cols: 16, rows: 5 });
        emulator.feed(b"project/src/file.txt\r\nanother.txt");
        let mut state = TerminalViewState::default();
        let screen = emulator.snapshot(true, None);
        state.update_snapshot(8, screen.clone());
        state.selection = Some(((0, 0), (1, 4)));
        let item = state.selected_path(8, &screen).unwrap();
        assert_eq!(item.name, "file.txt");
        assert_eq!(
            item.source_directory(Some("/srv")).as_deref(),
            Some("/srv/project/src")
        );
        assert!(state.selected_path(9, &screen).is_none());
        state.selection = Some(((0, 0), (2, 11)));
        assert!(state.selected_path(8, &screen).is_none());
    }

    #[test]
    fn live_output_cannot_leave_selection_over_different_text() {
        use rift_terminal::{TerminalEmulator, Vt100Emulator};
        let mut emulator = Vt100Emulator::new(TerminalSize { cols: 20, rows: 4 });
        emulator.feed(b"old output");
        let mut state = TerminalViewState::default();
        state.update_snapshot(1, emulator.snapshot(true, None));
        state.selection = Some(((0, 0), (0, 3)));
        state.update_snapshot(1, emulator.snapshot(true, None));
        assert_eq!(state.selected_text().as_deref(), Some("old"));
        emulator.feed(b"\rnew output");
        state.update_snapshot(1, emulator.snapshot(true, None));
        assert_eq!(state.selected_text(), None);
    }
    #[test]
    fn ansi_cube_and_grayscale_colors_are_exact() {
        assert_eq!(terminal_color(TerminalColor::Indexed(16), rgb(0)), rgb(0));
        assert_eq!(
            terminal_color(TerminalColor::Indexed(21), rgb(0)),
            rgb(0x0000ff)
        );
        assert_eq!(
            terminal_color(TerminalColor::Indexed(196), rgb(0)),
            rgb(0xff0000)
        );
        assert_eq!(
            terminal_color(TerminalColor::Indexed(231), rgb(0)),
            rgb(0xffffff)
        );
        assert_eq!(
            terminal_color(TerminalColor::Indexed(232), rgb(0)),
            rgb(0x080808)
        );
        assert_eq!(
            terminal_color(TerminalColor::Indexed(255), rgb(0)),
            rgb(0xeeeeee)
        );
    }
    #[test]
    fn grid_uses_available_viewport_and_exact_cell_advance() {
        assert_eq!(
            grid_size(819.0, 401.0, 8.0, 18.0),
            TerminalSize {
                cols: 102,
                rows: 22
            }
        );
        assert_eq!(
            grid_size(319.0, 200.0, 8.0, 18.0),
            TerminalSize { cols: 39, rows: 11 }
        );
    }
}

fn cursor_key(final_byte: u8, application_cursor: bool) -> [u8; 3] {
    [
        0x1b,
        if application_cursor { b'O' } else { b'[' },
        final_byte,
    ]
}

/// xterm keyboard encoding, including application cursor and modifier parameters.
pub(crate) fn key_bytes(event: &gpui::KeyDownEvent, application_cursor: bool) -> Option<Vec<u8>> {
    let key = event.keystroke.key.as_str();
    let mods = event.keystroke.modifiers;
    if mods.platform {
        return None;
    }
    let modifier = 1 + u8::from(mods.shift) + 2 * u8::from(mods.alt) + 4 * u8::from(mods.control);
    let cursor_final = match key {
        "up" => Some('A'),
        "down" => Some('B'),
        "right" => Some('C'),
        "left" => Some('D'),
        "home" => Some('H'),
        "end" => Some('F'),
        _ => None,
    };
    if let Some(final_byte) = cursor_final {
        return Some(if modifier > 1 {
            format!("\x1b[1;{modifier}{final_byte}").into_bytes()
        } else {
            cursor_key(final_byte as u8, application_cursor).to_vec()
        });
    }
    let function_final = match key {
        "f1" => Some('P'),
        "f2" => Some('Q'),
        "f3" => Some('R'),
        "f4" => Some('S'),
        _ => None,
    };
    if let Some(final_byte) = function_final {
        return Some(
            if modifier > 1 {
                format!("\x1b[1;{modifier}{final_byte}")
            } else {
                format!("\x1bO{final_byte}")
            }
            .into_bytes(),
        );
    }
    let tilde = match key {
        "insert" => Some(2),
        "delete" => Some(3),
        "pageup" => Some(5),
        "pagedown" => Some(6),
        "f5" => Some(15),
        "f6" => Some(17),
        "f7" => Some(18),
        "f8" => Some(19),
        "f9" => Some(20),
        "f10" => Some(21),
        "f11" => Some(23),
        "f12" => Some(24),
        _ => None,
    };
    if let Some(code) = tilde {
        return Some(
            if modifier > 1 {
                format!("\x1b[{code};{modifier}~")
            } else {
                format!("\x1b[{code}~")
            }
            .into_bytes(),
        );
    }
    if key == "tab" && mods.shift {
        return Some(b"\x1b[Z".to_vec());
    }
    let control = if mods.control {
        match key {
            "space" | "@" | "2" => Some(0),
            "[" | "3" => Some(0x1b),
            "\\" | "4" => Some(0x1c),
            "]" | "5" => Some(0x1d),
            "^" | "6" => Some(0x1e),
            "_" | "-" | "7" => Some(0x1f),
            "?" | "8" => Some(0x7f),
            value if value.len() == 1 && value.as_bytes()[0].is_ascii_alphabetic() => {
                Some(value.as_bytes()[0].to_ascii_lowercase() - b'a' + 1)
            }
            _ => None,
        }
    } else {
        None
    };
    let mut bytes = if let Some(byte) = control {
        vec![byte]
    } else {
        match key {
            "enter" => vec![b'\r'],
            "space" if !mods.control => vec![b' '],
            "backspace" => vec![0x7f],
            "tab" => vec![b'\t'],
            "escape" => vec![0x1b],
            _ if mods.control => return None,
            _ => event
                .keystroke
                .key_char
                .as_deref()
                .map(str::as_bytes)
                .map(Vec::from)
                .or_else(|| {
                    (key.len() == 1).then(|| {
                        if mods.shift {
                            key.to_uppercase().into_bytes()
                        } else {
                            key.as_bytes().to_vec()
                        }
                    })
                })?,
        }
    };
    if mods.alt {
        bytes.insert(0, 0x1b);
    }
    Some(bytes)
}

#[cfg(test)]
mod key_tests {
    use super::*;
    fn encoded(key: &'static str, application: bool) -> Vec<u8> {
        key_bytes(
            &gpui::KeyDownEvent {
                keystroke: gpui::Keystroke::parse(key).unwrap(),
                is_held: false,
                prefer_character_input: false,
            },
            application,
        )
        .unwrap()
    }
    #[test]
    fn application_cursor_and_modified_navigation() {
        assert_eq!(encoded("up", false), b"\x1b[A");
        assert_eq!(encoded("up", true), b"\x1bOA");
        assert_eq!(encoded("ctrl-left", true), b"\x1b[1;5D");
        assert_eq!(encoded("shift-home", false), b"\x1b[1;2H");
    }
    #[test]
    fn function_keys_shift_tab_and_control_space() {
        assert_eq!(encoded("f1", false), b"\x1bOP");
        assert_eq!(encoded("f12", false), b"\x1b[24~");
        assert_eq!(encoded("shift-tab", false), b"\x1b[Z");
        assert_eq!(encoded("ctrl-space", false), [0]);
        assert_eq!(encoded("ctrl-c", false), [3]);
    }
}

#[cfg(test)]
mod symbol_tests {
    use super::*;
    #[test]
    fn prompt_symbols_do_not_depend_on_system_nerd_fonts() {
        let data = include_bytes!(
            "../../../vendor/fonts/JetBrainsMonoNerdFontMono/JetBrainsMonoNerdFontMono-Regular.ttf"
        );
        let ttf = ttf_parser::Face::parse(data, 0).unwrap();
        let fonts = TerminalViewState::with_fonts(&["Consolas".to_string(), SYMBOLS.into()]);
        assert_eq!(fonts.symbol_fonts.len(), 1);
        for c in [
            '\u{f17a}',
            '\u{f07b}',
            '\u{f303}',
            '\u{e0b0}',
            '\u{e0a0}',
            '\u{f024b}',
        ] {
            assert!(
                private_use(c) && ttf.glyph_index(c).is_some_and(|g| g.0 != 0),
                "{c:?}"
            );
        }
        assert!(ttf.glyph_index('m').is_some_and(|g| g.0 != 0));
        assert!(is_symbol_font("JetBrainsMono NFM"));
        assert!(!private_use('中'));
    }

    #[cfg(windows)]
    #[test]
    fn windows_prompt_symbols_use_nonzero_directwrite_glyphs() {
        let platform = gpui_platform::current_platform(false);
        let ts = std::sync::Arc::new(gpui::TextSystem::new(platform.text_system()));
        let names = crate::app::register_prompt_test_fonts(&ts);
        let fallback = names
            .iter()
            .find(|name| prompt_fallback(name))
            .expect("missing bundled prompt font");
        let state = TerminalViewState::with_fonts(&names);
        let system = gpui::WindowTextSystem::new(ts);
        for ch in ['\u{f17a}', '\u{f07b}', '\u{f024b}'] {
            let text = ch.to_string();
            let run = TextRun {
                len: text.len(),
                font: font("Consolas").bold(),
                color: rgb(0xffffff).into(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let glyph = shape_cell(&system, text.into(), px(13.), run, &state.symbol_fonts);
            assert!(glyph.runs.iter().any(|r| r.font_id
                == system.resolve_font(&font(fallback.clone()))
                && r.glyphs.iter().any(|g| g.id.0 != 0)));
        }
    }
}
