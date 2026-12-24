//! Visual transitions use GPUI's frame clock. Terminal cells, scrollback and
//! IME anchors always belong to the current emulator snapshot.
use std::{rc::Rc, time::Instant};

use gpui::{Bounds, Pixels, Rgba, Window, fill, point, px, size};
use rtermx_core::{TerminalCell, TerminalSnapshot};

const SCROLL_MS: f32 = 90.;
const TRAIL_MS: f32 = 135.;
const CURSOR_BLINK_MS: u128 = 1_060;
const CURSOR_ON_MS: u128 = 530;
const MAX_SCROLL_ROWS: f32 = 3.;

fn remaining(now: Instant, start: Instant, ms: f32) -> f32 {
    (1. - now.saturating_duration_since(start).as_secs_f32() * 1000. / ms).clamp(0., 1.)
}

// Only keep the few rows scrolling out of the viewport. While a trackpad
// gesture is in flight a second tick can reuse those rows in either direction.
type EdgeRows = Rc<Vec<(i32, Vec<TerminalCell>)>>;

struct Scroll {
    start: Instant,
    from: f32,
    edge: EdgeRows,
}

impl Scroll {
    fn offset(&self, now: Instant) -> f32 {
        self.from * remaining(now, self.start, SCROLL_MS).powi(3)
    }

    fn retarget(previous: Option<&Self>, old: &TerminalSnapshot, delta: i32, now: Instant) -> Self {
        let shift = previous.map_or(0., |s| s.offset(now));
        let from = (shift - delta as f32).clamp(-MAX_SCROLL_ROWS, MAX_SCROLL_ROWS);
        let bottom = i32::from(old.rows);
        let count = from.abs().ceil() as i32;
        let range = if from > 0. {
            -count..0
        } else {
            bottom..bottom + count
        };
        let edge = range
            .filter_map(|row| {
                let old_row = row - delta;
                let cells = old.cells.get(old_row as usize).or_else(|| {
                    previous?
                        .edge
                        .iter()
                        .find(|(idx, _)| *idx == old_row)
                        .map(|(_, cells)| cells)
                })?;
                Some((row, cells.clone()))
            })
            .collect();
        Self {
            start: now,
            from,
            edge: Rc::new(edge),
        }
    }
}

struct Trail {
    start: Instant,
    // Horizontal distance in cells. A newline starts a fresh landing pulse
    // instead of drawing a diagonal through the command that just ran.
    dx: f32,
}

#[derive(Default)]
pub(super) struct Motion {
    pub(super) wheel: bool,
    scroll: Option<Scroll>,
    trail: Option<Trail>,
    cursor_blink_start: Option<Instant>,
}

pub(crate) struct Frame {
    pub(crate) offset_rows: f32,
    pub(super) edge: EdgeRows,
    tail: f32,
    strength: f32,
    pub(super) cursor_visible: bool,
    pub(super) cursor_blinking: bool,
}

impl Default for Frame {
    fn default() -> Self {
        Self {
            offset_rows: 0.,
            edge: Rc::new(Vec::new()),
            tail: 0.,
            strength: 0.,
            cursor_visible: true,
            cursor_blinking: false,
        }
    }
}

impl Motion {
    pub(super) fn frame(
        &mut self,
        old: Option<&TerminalSnapshot>,
        screen: &TerminalSnapshot,
        now: Instant,
        enabled: bool,
        focused: bool,
    ) -> Frame {
        let Some(old) = old.filter(|prev| {
            enabled
                && screen.alive
                && prev.alive
                && !screen.alternate_screen
                && !prev.alternate_screen
                && (prev.rows, prev.cols) == (screen.rows, screen.cols)
        }) else {
            *self = Self::default();
            self.cursor_blink_start = Some(now);
            return Frame {
                cursor_blinking: focused && enabled && screen.cursor_visible,
                ..Frame::default()
            };
        };
        if self.cursor_blink_start.is_none()
            || old.cursor_visible != screen.cursor_visible
            || (old.cursor_row, old.cursor_col) != (screen.cursor_row, screen.cursor_col)
            || old.scrollback_offset != screen.scrollback_offset
        {
            self.cursor_blink_start = Some(now);
        }
        let wheel = std::mem::take(&mut self.wheel);
        if screen.scrollback_offset != old.scrollback_offset {
            let delta = screen.scrollback_offset as i32 - old.scrollback_offset as i32;
            self.scroll = (wheel && delta.unsigned_abs() < u32::from(screen.rows))
                .then(|| Scroll::retarget(self.scroll.as_ref(), old, delta, now));
        }
        let mut frame = Frame::default();
        frame.cursor_blinking = focused && enabled && screen.cursor_visible;
        frame.cursor_visible = !frame.cursor_blinking
            || self.cursor_blink_start.is_none_or(|start| {
                now.saturating_duration_since(start).as_millis() % CURSOR_BLINK_MS < CURSOR_ON_MS
            });
        if let Some(scroll) = &self.scroll {
            let shift = scroll.offset(now);
            if shift.abs() > 0.01 {
                frame.offset_rows = shift;
                frame.edge = scroll.edge.clone();
            } else {
                self.scroll = None;
            }
        }
        if !focused
            || !screen.cursor_visible
            || !old.cursor_visible
            || self.scroll.is_some()
            || old.scrollback_offset != screen.scrollback_offset
        {
            self.trail = None;
        } else if (old.cursor_row, old.cursor_col) != (screen.cursor_row, screen.cursor_col) {
            let dx = if old.cursor_row == screen.cursor_row {
                let residual = self
                    .trail
                    .as_ref()
                    .map_or(0., |t| t.dx * remaining(now, t.start, TRAIL_MS).powi(2));
                (f32::from(old.cursor_col) - f32::from(screen.cursor_col) + residual).clamp(-9., 9.)
            } else {
                0.
            };
            self.trail = Some(Trail { start: now, dx });
        }
        if let Some(trail) = &self.trail {
            let strength = remaining(now, trail.start, TRAIL_MS);
            if strength > 0. {
                frame.strength = strength;
                frame.tail = trail.dx * strength.powi(2);
            } else {
                self.trail = None;
            }
        }
        frame
    }
}

impl Frame {
    pub(super) fn active(&self) -> bool {
        self.strength > 0. || self.offset_rows != 0.
    }

    pub(super) fn needs_cursor_frame(&self) -> bool {
        self.cursor_blinking
    }

    /// Movement is measured in columns even when the caret is a thin bar.
    pub(super) fn paint_trail(
        &self,
        cursor: Bounds<Pixels>,
        cell_width: f32,
        accent: Rgba,
        window: &mut Window,
    ) {
        if self.strength <= 0. {
            return;
        }
        let h = f32::from(cursor.size.height);
        let distance = self.tail.abs() * cell_width;
        let steps = (distance / 2.).ceil() as usize;
        for i in 0..steps {
            let t = i as f32 / steps as f32;
            let width = distance / steps as f32;
            let x = if self.tail < 0. {
                cursor.left() - px(width * (i + 1) as f32)
            } else {
                cursor.right() + px(width * i as f32)
            };
            let inset = h * 0.3 * t;
            let bounds = Bounds::new(
                point(x, cursor.top() + px(inset)),
                size(px(width), px(h - inset * 2.)),
            );
            window.paint_quad(fill(
                bounds,
                accent.opacity(self.strength * 0.46 * (1. - t)),
            ));
        }
        let pulse = (1. - self.strength) * 4.;
        window.paint_quad(
            fill(
                cursor.dilate(px(1. + pulse)),
                accent.opacity(0.18 * self.strength),
            )
            .corner_radii(px(2. + pulse)),
        );
    }
}

#[cfg(test)]
mod tests {
    use rtermx_core::TerminalSize;
    use rtermx_terminal::{TerminalEmulator, Vt100Emulator};
    use std::time::Duration;

    use super::*;

    fn terminal() -> Vt100Emulator {
        Vt100Emulator::new(TerminalSize { cols: 30, rows: 5 })
    }

    #[test]
    fn cursor_lands_immediately_retargets_and_stops_requesting_frames() {
        let mut term = terminal();
        let mut motion = Motion::default();
        let start = Instant::now();
        let initial = term.snapshot(true, None);
        assert!(!motion.frame(None, &initial, start, true, true).active());
        term.feed("abcd中".as_bytes());
        let typed = term.snapshot(true, None);
        let first = motion.frame(Some(&initial), &typed, start, true, true);
        assert_eq!(typed.cursor_col, 6);
        assert_eq!(first.tail, -6.);
        let midway = start + Duration::from_millis(60);
        let fading = motion.frame(Some(&typed), &typed, midway, true, true);
        assert!(fading.tail > -6. && fading.tail < 0.);
        term.feed(b"\x1b[5D");
        let left = term.snapshot(true, None);
        assert!(motion.frame(Some(&typed), &left, midway, true, true).tail > 0.);
        term.feed(b"\r\n");
        let newline = term.snapshot(true, None);
        let pulse = motion.frame(Some(&left), &newline, midway, true, true);
        assert_eq!(pulse.tail, 0.);
        assert!(pulse.active());
        let done = motion.frame(
            Some(&newline),
            &newline,
            midway + Duration::from_millis(155),
            true,
            true,
        );
        assert!(!done.active());
        assert!(motion.trail.is_none());
    }

    #[test]
    fn motion_resets_on_switch_resize_ime_hidden_cursor_and_alternate_screen() {
        let mut term = terminal();
        let now = Instant::now();
        let mut motion = Motion::default();
        let old = term.snapshot(true, None);
        term.feed(b"text");
        let typed = term.snapshot(true, None);
        for (previous, enabled, focused) in [
            (None, true, true),
            (Some(&old), false, true),
            (Some(&old), true, false),
        ] {
            assert!(motion.frame(Some(&old), &typed, now, true, true).active());
            assert!(
                !motion
                    .frame(previous, &typed, now, enabled, focused)
                    .active()
            );
        }
        term.feed(b"\x1b[?25lhidden");
        assert!(
            !motion
                .frame(Some(&old), &term.snapshot(true, None), now, true, true)
                .active()
        );
        term.feed(b"\x1b[?25h\x1b[?1049htext");
        let alt = term.snapshot(true, None);
        assert!(alt.alternate_screen);
        assert!(!motion.frame(Some(&old), &alt, now, true, true).active());
        term.feed(b"\x1b[?1049l");
        term.resize(TerminalSize { cols: 31, rows: 6 });
        assert!(
            !motion
                .frame(Some(&old), &term.snapshot(true, None), now, true, true)
                .active()
        );
    }

    #[test]
    fn history_scroll_tracks_both_edges_and_reverses_without_blank_frames() {
        let mut term = terminal();
        for n in 0..15 {
            term.feed(format!("line-{n}\r\n").as_bytes());
        }
        let mut motion = Motion::default();
        let start = Instant::now();
        let old = term.snapshot(true, None);
        term.scroll(2);
        let first = term.snapshot(true, None);
        motion.wheel = true;
        let frame = motion.frame(Some(&old), &first, start, true, true);
        assert_eq!(frame.offset_rows, -2.);
        assert_eq!(
            *frame.edge,
            vec![(5, old.cells[3].clone()), (6, old.cells[4].clone())]
        );
        let second_tick = start + Duration::from_millis(17);
        term.scroll(1);
        let second = term.snapshot(true, None);
        motion.wheel = true;
        let again = motion.frame(Some(&first), &second, second_tick, true, true);
        assert!(again.offset_rows < -1. && again.offset_rows >= -3.);
        assert_eq!(again.edge.len(), (-again.offset_rows).ceil() as usize);
        assert_eq!(again.edge[1].1, old.cells[3]);
        term.scroll(-2);
        motion.wheel = true;
        let third = term.snapshot(true, None);
        let reverse = motion.frame(
            Some(&second),
            &third,
            start + Duration::from_millis(61),
            true,
            true,
        );
        assert!(reverse.offset_rows > 0.);
        assert_eq!(reverse.edge.last().unwrap().1, second.cells[1]);
        assert!(
            !motion
                .frame(
                    Some(&third),
                    &third,
                    start + Duration::from_millis(162),
                    true,
                    true
                )
                .active()
        );
        // Returning to the live prompt on keyboard input must never animate.
        term.scroll_to_bottom();
        let live = term.snapshot(true, None);
        assert!(
            !motion
                .frame(
                    Some(&third),
                    &live,
                    start + Duration::from_millis(163),
                    true,
                    true
                )
                .active()
        );
    }

    #[test]
    fn cursor_blinks_and_restarts_bright_after_movement() {
        let mut term = terminal();
        let mut motion = Motion::default();
        let start = Instant::now();
        let initial = term.snapshot(true, None);
        let first = motion.frame(None, &initial, start, true, true);
        assert!(first.cursor_visible);
        assert!(first.needs_cursor_frame());

        let dark = motion.frame(
            Some(&initial),
            &initial,
            start + Duration::from_millis(700),
            true,
            true,
        );
        assert!(!dark.cursor_visible);

        term.feed(b"x");
        let moved = term.snapshot(true, None);
        let bright = motion.frame(
            Some(&initial),
            &moved,
            start + Duration::from_millis(710),
            true,
            true,
        );
        assert!(bright.cursor_visible);
    }
}
