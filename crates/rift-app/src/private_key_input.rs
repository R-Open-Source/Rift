//! Multiline key editors. No private bytes reach GPUI's layout cache.
//! Wrapped public keys and certificates retain original UTF-8 byte offsets.
use super::*;

pub(super) struct KeyView {
    target: FocusedTarget,
    pub(super) bounds: Bounds<Pixels>,
    rows: Vec<KeyRow>,
}

struct KeyRow {
    start: usize,
    line: ShapedLine,
    bounds: Bounds<Pixels>,
    scroll: Pixels,
}

impl KeyRow {
    fn index(&self, x: Pixels) -> usize {
        self.start
            + self
                .line
                .closest_index_for_x(x - self.bounds.left() + self.scroll)
    }

    fn x(&self, offset: usize) -> Pixels {
        self.bounds.left() - self.scroll
            + self
                .line
                .x_for_index(offset.saturating_sub(self.start).min(self.line.text.len()))
    }

    pub(super) fn range(&self, bytes: Range<usize>) -> Bounds<Pixels> {
        Bounds::from_corners(
            point(self.x(bytes.start), self.bounds.top()),
            point(self.x(bytes.end), self.bounds.bottom()),
        )
    }
}

fn line_at(text: &str, cursor: usize) -> Range<usize> {
    let from = text[..cursor].rfind('\n').map_or(0, |i| i + 1);
    let to = text[cursor..].find('\n').map_or(text.len(), |i| cursor + i);
    from..to
}

impl TextEditor {
    pub(super) fn key_view(&self, target: FocusedTarget) -> Option<&KeyView> {
        self.key_views.iter().find(|v| v.target == target)
    }

    pub(super) fn key_index_at(&self, position: Point<Pixels>) -> usize {
        let Some(view) = self.key_view(self.target) else {
            return self.content.len();
        };
        let row = view
            .rows
            .iter()
            .find(|row| position.y < row.bounds.bottom())
            .or_else(|| view.rows.last());
        row.map_or(self.content.len(), |row| {
            clamp_boundary(&self.content, row.index(position.x))
        })
    }

    pub(super) fn key_bounds(&self, bytes: Range<usize>) -> Option<Bounds<Pixels>> {
        self.key_view(self.target)?
            .rows
            .iter()
            .rev()
            .find(|row| row.start <= bytes.start)
            .map(|row| row.range(bytes))
    }

    pub(super) fn move_key_line(&mut self, key: &str, extend: bool) {
        let cursor = self.cursor();
        let line = line_at(&self.content, cursor);
        let target = match key {
            "up" if line.start > 0 => {
                let prev = line_at(&self.content, line.start - 1);
                (prev.start + cursor - line.start).min(prev.end)
            }
            "down" if line.end < self.content.len() => {
                let next = line_at(&self.content, line.end + 1);
                (next.start + cursor - line.start).min(next.end)
            }
            "up" | "home" => line.start,
            _ => line.end,
        };
        self.move_to(target, extend);
    }
}

impl RiftApp {
    pub(in crate::app) fn key_input_area(
        &self,
        target: FocusedTarget,
        value: &str,
        placeholder: &str,
        palette: ThemePalette,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let entity = cx.entity();
        let private = target == FocusedTarget::PrivateKeyText;
        let visible = if private { 4 } else { 3 };
        let focused = self.focused_target == target;
        let empty = value.is_empty();
        let caret = if focused {
            clamp_boundary(value, self.text_editor.cursor())
        } else {
            0
        };
        // Use soft breaks for long base64 runs. Never modify the stored key.
        let chunk = if private { 64 } else { 44 };
        let mut at = 0;
        let mut rows = std::collections::VecDeque::with_capacity(visible);
        let mut has_caret = false;
        while at <= value.len() {
            let end = clamp_boundary(value, (at + chunk).min(value.len()));
            let newline = value[at..end].find('\n').map(|pos| at + pos);
            let to = newline.unwrap_or(end);
            let soft = newline.is_none() && to < value.len() && value.as_bytes()[to] != b'\n';
            let active = focused && at <= caret && (caret < to || (!soft && caret == to));
            has_caret |= active;
            if rows.len() == visible {
                rows.pop_front();
            }
            rows.push_back((at..to, active));
            if rows.len() == visible && (!focused || has_caret) {
                break;
            }
            at = to + usize::from(!soft);
        }
        let rows = rows
            .into_iter()
            .map(|(range, active)| {
                let text: SharedString = if empty {
                    placeholder.to_owned().into()
                } else if private {
                    "*".repeat(range.len()).into()
                } else {
                    value[range.clone()].to_string().into()
                };
                (range.start, text, active)
            })
            .collect::<Vec<_>>();
        canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
                let app = entity.read(cx);
                let selection = app.text_editor.selection.clone();
                let focus = app.focus_handle.clone();
                if focused {
                    window.handle_input(
                        &focus,
                        ElementInputHandler::new(bounds, entity.clone()),
                        cx,
                    );
                }
                let height = bounds.size.height / visible as f32;
                let style = window.text_style();
                let mut layout = Vec::with_capacity(rows.len());
                window.with_content_mask(Some(ContentMask { bounds }), |window| {
                    for (i, (start, text, active)) in rows.into_iter().enumerate() {
                        let run = TextRun {
                            len: text.len(),
                            font: style.font(),
                            color: if empty {
                                palette.text_muted.into()
                            } else {
                                palette.text_primary.into()
                            },
                            underline: None,
                            background_color: None,
                            strikethrough: None,
                        };
                        let line = window.text_system().shape_line(
                            text,
                            style.font_size.to_pixels(window.rem_size()),
                            &[run],
                            None,
                        );
                        let scroll = if active {
                            (line.x_for_index(caret - start) + px(2.) - bounds.size.width)
                                .max(px(0.))
                        } else {
                            px(0.)
                        };
                        let origin = point(bounds.left(), bounds.top() + height * i as f32);
                        let row = KeyRow {
                            start,
                            line,
                            scroll,
                            bounds: Bounds::new(origin, size(bounds.size.width, height)),
                        };
                        if focused && !selection.is_empty() {
                            window.paint_quad(fill(
                                row.range(selection.clone()),
                                palette.accent_soft,
                            ));
                        }
                        let _ = row.line.paint(
                            point(origin.x - scroll, origin.y),
                            height,
                            gpui::TextAlign::Left,
                            None,
                            window,
                            cx,
                        );
                        if active && selection.is_empty() && focus.is_focused(window) {
                            window.paint_quad(fill(
                                Bounds::new(point(row.x(caret), origin.y), size(px(1.5), height)),
                                palette.accent,
                            ));
                        }
                        layout.push(row);
                    }
                });
                entity.update(cx, |app, _| {
                    let fields = &mut app.text_editor.key_views;
                    let view = KeyView {
                        target,
                        bounds,
                        rows: layout,
                    };
                    if let Some(prev) = fields.iter_mut().find(|v| v.target == target) {
                        *prev = view;
                    } else {
                        fields.push(view);
                    }
                });
            },
        )
        .w_full()
        .h(px(19. * visible as f32))
        .into_any_element()
    }
}
