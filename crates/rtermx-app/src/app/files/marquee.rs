//! Vertical sweeps and rubber-band selection share a press with GPUI's
//! horizontal file drag. Decide before a transfer drag is armed.
use super::*;
use crate::file_browser::Selection;
use gpui::{Bounds, DispatchPhase, MouseMoveEvent, MouseUpEvent, ScrollHandle, point, size};

pub(super) struct Marquee {
    pub(super) tab: u64,
    pub(super) side: Side,
    generation: u64,
    scroll: ScrollHandle,
    row_height: Pixels,
    parent: isize,
    origin: Point<Pixels>,
    start_y: Pixels,
    cursor: Point<Pixels>,
    pressed_row: bool,
    modifiers: gpui::Modifiers,
    range: Option<Range>,
    canceled: bool,
}

struct Range {
    original: Selection,
    visible: Vec<usize>,
    last: Option<isize>,
}

impl Marquee {
    pub(super) fn selecting(&self) -> bool {
        self.range.is_some()
    }

    fn row(&self, y: Pixels) -> isize {
        (y / self.row_height).floor() as isize - self.parent
    }

    fn scroll_step(&self) -> Pixels {
        let bounds = self.scroll.bounds();
        let y = self.cursor.y;
        let edge = px(22.);
        if y < bounds.top() + edge {
            (bounds.top() + edge - y).min(px(36.))
        } else if y > bounds.bottom() - edge {
            (bounds.bottom() - edge - y).max(px(-36.))
        } else {
            px(0.)
        }
    }

    fn update(&mut self, pane: &mut FilePane) {
        let start = self.row(self.start_y);
        let end = self.row(self.cursor.y - self.scroll.bounds().top() - self.scroll.offset().y);
        let range = self.range.get_or_insert_with(|| Range {
            original: pane.selection.clone(),
            visible: pane.visible_indices(),
            last: None,
        });
        if range.last != Some(end) {
            pane.sweep(
                &range.original,
                &range.visible,
                start,
                end,
                self.modifiers.platform || self.modifiers.control,
                self.modifiers.shift,
            );
            range.last = Some(end);
        }
    }
}

impl RtermxApp {
    pub(super) fn prepare_marquee(
        &mut self,
        side: Side,
        row_height: f32,
        count: usize,
        e: &MouseDownEvent,
    ) {
        self.cancel_marquee(false);
        if e.click_count != 1 || count == 0 || self.file_ui.thumb_drag.is_some() {
            return;
        }
        let Some(tab) = self.active_tab() else { return };
        let Some(pane) = self.file_pane(side).filter(|p| p.loading.is_none()) else {
            return;
        };
        let Some(scroll) = self.file_ui.scroll.get(&(tab.id, side)) else {
            return;
        };
        let scroll = scroll.0.borrow().base_handle.clone();
        let start_y = e.position.y - scroll.bounds().top() - scroll.offset().y;
        let parent = isize::from(pane.parent().is_some());
        let row = (start_y / px(row_height)).floor() as isize - parent;
        self.file_ui.marquee = Some(Marquee {
            tab: tab.id,
            side,
            generation: pane.generation,
            scroll,
            row_height: px(row_height),
            parent,
            start_y,
            origin: e.position,
            cursor: e.position,
            pressed_row: (0..count as isize).contains(&row),
            modifiers: e.modifiers,
            range: None,
            canceled: false,
        });
    }

    pub(in crate::app) fn cancel_marquee(&mut self, until_release: bool) -> bool {
        self.file_ui.marquee_scroll = None;
        let Some(mut drag) = self.file_ui.marquee.take() else {
            return false;
        };
        if let Some(range) = drag.range.take()
            && let Some(browser) = self
                .tabs
                .iter_mut()
                .find(|t| t.id == drag.tab)
                .and_then(WorkspaceTab::files_mut)
            && browser.panes[drag.side].generation == drag.generation
        {
            browser.panes[drag.side].restore_selection(range.original);
        }
        if until_release {
            drag.canceled = true;
            self.file_ui.marquee = Some(drag);
        }
        true
    }

    fn move_marquee(&mut self, e: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(mut drag) = self.file_ui.marquee.take() else {
            return;
        };
        if !e.dragging() || cx.has_active_drag() {
            self.file_ui.marquee_scroll = None;
            cx.notify();
            return;
        }
        let delta = e.position - drag.origin;
        let dx = delta.x.abs();
        let dy = delta.y.abs();
        if drag.canceled || (drag.range.is_none() && dx.max(dy) < px(5.)) {
            self.file_ui.marquee = Some(drag);
            cx.stop_propagation();
            return;
        }
        let bounds = drag.scroll.bounds();
        if drag.range.is_none()
            && drag.pressed_row
            && ((dx > dy * 1.6 && dy < drag.row_height * 0.6)
                || e.position.x < bounds.left()
                || e.position.x >= bounds.right())
        {
            // Leave this event to the source row's normal on_drag handler.
            return;
        }
        cx.stop_propagation();
        if !self.active_tab().is_some_and(|t| t.id == drag.tab) {
            return;
        }
        let Some(browser) = self.active_tab_mut().and_then(WorkspaceTab::files_mut) else {
            return;
        };
        if browser.panes[drag.side].generation != drag.generation {
            return;
        }
        browser.active = drag.side;
        drag.cursor = e.position;
        drag.update(browser.current_mut());
        self.focused_target = FocusedTarget::None;
        let scroll = drag.scroll_step() != px(0.) && drag.scroll.max_offset().y > px(0.);
        self.file_ui.marquee = Some(drag);
        if scroll && self.file_ui.marquee_scroll.is_none() {
            self.file_ui.marquee_scroll = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(28))
                        .await;
                    if !this
                        .update(cx, |app, cx| app.scroll_marquee(None, cx))
                        .unwrap_or(false)
                    {
                        break;
                    }
                }
            }));
        } else if !scroll {
            self.file_ui.marquee_scroll = None;
        }
        cx.notify();
    }

    fn scroll_marquee(
        &mut self,
        wheel: Option<&gpui::ScrollEvent>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(drag) = self.file_ui.marquee.as_mut() else {
            return false;
        };
        if drag.canceled || cx.has_active_drag() {
            return false;
        }
        let Some(browser) = self
            .active_tab
            .and_then(|i| self.tabs.get_mut(i))
            .filter(|t| t.id == drag.tab)
            .and_then(WorkspaceTab::files_mut)
        else {
            return false;
        };
        let pane = &mut browser.panes[drag.side];
        if pane.generation != drag.generation {
            return false;
        }
        let delta = if let Some(wheel) = wheel {
            let delta = wheel.delta.pixel_delta(drag.row_height).y;
            if !drag.scroll.bounds().contains(&wheel.position) || delta == px(0.) {
                return false;
            }
            drag.cursor = wheel.position;
            cx.stop_propagation();
            delta
        } else {
            drag.scroll_step()
        };
        let offset = drag.scroll.offset();
        let y = (offset.y + delta).clamp(-drag.scroll.max_offset().y, px(0.));
        if y != offset.y {
            browser.active = drag.side;
            drag.scroll.set_offset(point(offset.x, y));
            drag.update(pane);
            cx.notify();
        }
        true
    }

    pub(super) fn marquee_rect(&self, side: Side) -> Option<Bounds<Pixels>> {
        let drag = self
            .file_ui
            .marquee
            .as_ref()
            .filter(|d| d.side == side && d.range.is_some())?;
        let bounds = drag.scroll.bounds();
        let x = |value: Pixels| (value - bounds.left()).clamp(px(0.), bounds.size.width);
        let x1 = x(drag.origin.x);
        let x2 = x(drag.cursor.x);
        let y1 = (drag.start_y + drag.scroll.offset().y).clamp(px(0.), bounds.size.height);
        let y2 = (drag.cursor.y - bounds.top()).clamp(px(0.), bounds.size.height);
        Some(Bounds::new(
            point(x1.min(x2), y1.min(y2)),
            size((x1 - x2).abs().max(px(2.)), (y1 - y2).abs().max(px(2.))),
        ))
    }

    // Register last, after the list, so all pending GPUI clicks are cleared
    // during capture before we consume a completed sweep during bubbling.
    pub(super) fn marquee_events(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let moving = cx.listener(|app, e: &MouseMoveEvent, _, cx| app.move_marquee(e, cx));
        let wheel = cx.listener(|app, e: &gpui::ScrollEvent, _, cx| {
            app.scroll_marquee(Some(e), cx);
        });
        let finish = cx.listener(|app, e: &MouseUpEvent, _, cx| {
            if e.button == MouseButton::Left
                && let Some(drag) = app.file_ui.marquee.take()
            {
                app.file_ui.marquee_scroll = None;
                if drag.range.is_some() || drag.canceled {
                    cx.stop_propagation();
                    cx.notify();
                }
            }
        });
        let pending = self.file_ui.marquee.is_some();
        gpui::canvas(
            |_, _, _| (),
            move |_, _, window, _| {
                window.on_mouse_event(move |e: &gpui::ScrollEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture {
                        wheel(e, window, cx);
                    }
                });
                window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture && (e.dragging() || pending) {
                        moving(e, window, cx);
                    }
                });
                window.on_mouse_event(move |e: &MouseUpEvent, phase, window, cx| {
                    if phase == DispatchPhase::Bubble {
                        finish(e, window, cx);
                    }
                });
            },
        )
        .absolute()
        .inset_0()
    }
}
