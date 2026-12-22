//! The header and virtual rows use the same widths. While dragging, preview
//! from the original geometry and commit only once, on mouse release.
use super::*;
use rtermx_core::FileColumnWidths;

const FIELDS: [(SortBy, &str); 4] = [
    (SortBy::Name, "名称"),
    (SortBy::Modified, "修改日期"),
    (SortBy::Size, "大小"),
    (SortBy::Kind, "类型"),
];
const MIN: [f32; 4] = [104., 84., 60., 54.];

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Columns {
    widths: [f32; 4],
    pub(super) trailing: f32,
    pub(super) row_height: f32,
}

impl Columns {
    fn new(width: f32, terminal: bool, saved: FileColumnWidths, trailing: f32) -> Self {
        let mut widths = [0.; 4];
        if !terminal && width >= 368. {
            widths[1] = saved
                .modified
                .map_or(if width < 530. { 100. } else { 141. }, f32::from)
                .max(MIN[1]);
        }
        if width >= 284. {
            widths[2] = saved.size.map_or(80., f32::from).max(MIN[2]);
        }
        if !terminal && width >= 497. {
            widths[3] = saved
                .kind
                .map_or((width * 0.14).clamp(68., 118.).round(), f32::from)
                .max(MIN[3]);
        }
        // A smaller window must not permanently overwrite the user's widths.
        let width = width - trailing;
        let total = widths.iter().sum::<f32>();
        let budget = (width - MIN[0]).max(0.);
        if total > budget {
            let available = (1..4).map(|i| (widths[i] - MIN[i]).max(0.)).sum::<f32>();
            let ratio = (1. - (total - budget) / available).max(0.);
            for i in 1..4 {
                if widths[i] > MIN[i] {
                    widths[i] = MIN[i] + ((widths[i] - MIN[i]) * ratio).floor();
                }
            }
        }
        widths[0] = width - widths.iter().sum::<f32>();
        Self {
            widths,
            trailing,
            row_height: if terminal { 29. } else { 37. },
        }
    }

    pub(super) fn details(self) -> [f32; 3] {
        let [_, date, size, kind] = self.widths;
        [date, size, kind]
    }

    fn save_visible(self, saved: &mut FileColumnWidths) {
        let fields = [&mut saved.modified, &mut saved.size, &mut saved.kind];
        for (w, field) in self.details().into_iter().zip(fields) {
            if w > 0. {
                *field = Some(w.round() as u16);
            }
        }
    }

    fn resized(mut self, right: usize, dx: f32) -> Self {
        // Take space from the immediate neighbour first, then the next
        // visible column if necessary. The pane itself stays in place.
        let Some(left) = (0..right).rev().find(|&i| self.widths[i] > 0.) else {
            return self;
        };
        let grow = if dx >= 0. { left } else { right };
        let mut remaining = dx.abs().round();
        let mut borrow = |i: usize| {
            let take = remaining.min((self.widths[i] - MIN[i]).max(0.).floor());
            self.widths[i] -= take;
            self.widths[grow] += take;
            remaining -= take;
        };
        if dx >= 0. {
            for i in right..4 {
                borrow(i);
            }
        } else {
            for i in (0..right).rev() {
                borrow(i);
            }
        }
        self
    }
}

#[derive(Clone, Copy)]
pub(super) struct ColumnDrag {
    side: Side,
    terminal: bool,
    right: usize,
    origin: Pixels,
    start: Columns,
    current: Columns,
}

impl RtermxApp {
    pub(in crate::app) fn cancel_file_resize(&mut self) -> bool {
        let active = self.file_ui.resizing
            || self.file_ui.thumb_drag.is_some()
            || self.file_ui.column_drag.is_some();
        self.file_ui.resizing = false;
        self.file_ui.thumb_drag = None;
        self.file_ui.column_drag = None;
        active
    }

    pub(super) fn move_column_drag(
        &mut self,
        event: &gpui::MouseMoveEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(drag) = self.file_ui.column_drag.as_mut() else {
            return false;
        };
        if !event.dragging() {
            self.cancel_file_resize();
            cx.notify();
        } else {
            let next = drag
                .start
                .resized(drag.right, f32::from(event.position.x - drag.origin));
            if next != drag.current {
                drag.current = next;
                cx.notify();
            }
        }
        true
    }

    pub(super) fn column_guide(&self, side: Side) -> Option<f32> {
        let drag = self.file_ui.column_drag.filter(|drag| drag.side == side)?;
        Some(drag.current.trailing + drag.current.widths[drag.right..].iter().sum::<f32>())
    }

    fn column_settings(&mut self, side: Side, terminal: bool) -> &mut FileColumnWidths {
        let settings = self.settings.settings_mut();
        if terminal {
            &mut settings.terminal_file_columns
        } else {
            &mut settings.file_columns[side]
        }
    }

    pub(super) fn finish_file_resize(&mut self, x: Pixels, cx: &mut Context<Self>) {
        self.file_ui.resizing = false;
        self.file_ui.thumb_drag = None;
        let Some(drag) = self.file_ui.column_drag.take() else {
            return;
        };
        let resized = drag.start.resized(drag.right, f32::from(x - drag.origin));
        if resized != drag.start {
            let saved = self.column_settings(drag.side, drag.terminal);
            // A narrow window may temporarily constrain even an untouched
            // neighbour. Commit the entire visible result so it cannot jump
            // when the preview ends. Retain preferences for hidden columns.
            resized.save_visible(saved);
            self.persist_settings();
        }
        cx.notify();
    }

    pub(super) fn file_columns(&self, side: Side, width: f32, terminal: bool) -> Columns {
        if let Some(drag) = self.file_ui.column_drag
            && drag.side == side
            && drag.terminal == terminal
        {
            return drag.current;
        }
        let prefs = self.settings.settings();
        let saved = if terminal {
            prefs.terminal_file_columns
        } else {
            prefs.file_columns[side]
        };
        Columns::new(width, terminal, saved, self.file_tools_inset(side))
    }

    pub(super) fn file_header(
        &self,
        side: Side,
        cols: Columns,
        terminal: bool,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let pane = self.file_pane(side).unwrap();
        let mut header = div()
            .relative()
            .flex()
            .items_center()
            .h(px(if terminal { 25. } else { 32. }))
            .pr(px(cols.trailing))
            .flex_shrink_0()
            .border_b_1()
            .border_color(p.text_muted.opacity(if terminal { 0.06 } else { 0.14 }))
            .text_color(if terminal {
                p.text_muted
            } else {
                p.text_secondary
            })
            .text_size(px(11.))
            .font_weight(FontWeight::SEMIBOLD);
        for (index, (field, label)) in FIELDS.into_iter().enumerate() {
            let w = cols.widths[index];
            if w <= 0. {
                continue;
            }
            header = header.child(
                view::id(format!("files-sort-{side}-{field:?}"))
                    .when(index == 0, |s| s.flex_1().min_w(px(0.)))
                    .when(index != 0, |s| s.w(px(w)).flex_shrink_0())
                    .h_full()
                    .px(px(if w < 90. { 7. } else { 11. }))
                    .when(index == 0, |s| s.pl(px(11.)))
                    .flex()
                    .items_center()
                    .gap(px(2.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .button_motion()
                    .hover(move |s| s.bg(p.bg_surface_alt))
                    .on_click(cx.listener(move |app, _, _, cx| {
                        if let Some(pane) = app.file_pane_mut(side) {
                            pane.order_by(field);
                        }
                        cx.notify();
                    }))
                    .child(label)
                    .when(pane.sort == field, |s| {
                        s.child(div().flex_1()).child(
                            if pane.descending {
                                Icon::Down
                            } else {
                                Icon::Up
                            }
                            .draw(12., p.text_muted),
                        )
                    }),
            );
        }
        // A separate hit box sits above both sort buttons. Its centre is the
        // exact seam between cells, including when a column is hidden.
        let mut edge = cols.trailing;
        for right in (1..4).rev() {
            if cols.widths[right] == 0. {
                continue;
            }
            edge += cols.widths[right];
            let field = FIELDS[right].0;
            let active = self
                .file_ui
                .column_drag
                .is_some_and(|d| d.side == side && d.right == right);
            header = header.child(
                view::id(format!("files-resize-{side}-{field:?}"))
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right(px(edge - 5.))
                    .w(px(10.))
                    .occlude()
                    .cursor_col_resize()
                    .flex()
                    .justify_center()
                    .items_center()
                    .hover(move |s| s.bg(p.accent.opacity(0.18)))
                    .child(
                        div()
                            .h(px(if active { 30. } else { 12. }))
                            .w(px(if active { 2. } else { 1. }))
                            .bg(if active {
                                p.accent
                            } else {
                                p.text_muted.opacity(0.22)
                            }),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |app, e: &MouseDownEvent, _, cx| {
                            app.cancel_file_resize();
                            if e.click_count >= 2 {
                                *app.column_settings(side, terminal) = FileColumnWidths::default();
                                app.persist_settings();
                            } else {
                                app.file_ui.column_drag = Some(ColumnDrag {
                                    side,
                                    terminal,
                                    right,
                                    origin: e.position.x,
                                    start: cols,
                                    current: cols,
                                });
                            }
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    ),
            );
        }
        header
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extreme_widths_never_push_cells_out_or_jump_on_release() {
        for w in [
            168., 205.5, 283., 284., 368., 496.5, 497., 530., 604., 900., 1750.,
        ] {
            for (terminal, trailing) in [(false, 0.), (false, 45.), (true, 0.)] {
                let saved = FileColumnWidths {
                    modified: Some(420),
                    size: Some(360),
                    kind: Some(275),
                };
                let cols = Columns::new(w, terminal, saved, trailing);
                for edge in 1..4 {
                    if cols.widths[edge] == 0. {
                        continue;
                    }
                    for dx in [-3000., -36., 15., 3000.] {
                        let preview = cols.resized(edge, dx);
                        assert_eq!(preview.widths.iter().sum::<f32>() + trailing, w);
                        let mut updated = saved;
                        preview.save_visible(&mut updated);
                        assert_eq!(Columns::new(w, terminal, updated, trailing), preview);
                        for (i, min) in MIN.iter().enumerate() {
                            if cols.widths[i] == 0. {
                                assert_eq!(preview.widths[i], 0.);
                            } else {
                                assert!(preview.widths[i] >= *min);
                            }
                        }
                        if terminal {
                            assert_eq!(updated.modified, saved.modified);
                            assert_eq!(updated.kind, saved.kind);
                        }
                    }
                }
            }
        }
    }
}
