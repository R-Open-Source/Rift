//! A paint-only response on the button itself. Never transform a parent
//! containing labels or change the button's layout while the mouse is down.
use super::*;
use gpui::{MouseButton, Rgba, Stateful, linear_color_stop, linear_gradient, rgb};

#[derive(Clone, Copy, Default)]
struct Feedback {
    hover: glass::Highlight,
    held: bool,
    changed: Option<Instant>,
}

impl Feedback {
    fn pressure(self, now: Instant) -> f32 {
        let Some(start) = self.changed else { return 0. };
        if self.held {
            0.28 + 0.72 * progress(start, now, 0.075)
        } else {
            // Even a down/up between two refreshes gets a visible release.
            1. - progress(start, now, 0.21)
        }
    }
    fn set(&mut self, held: bool, now: Instant) {
        if held != self.held {
            self.changed = Some(now);
            self.held = held;
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Surface {
    Button,
    Glass,
    Subtle,
}

pub(in crate::app) trait ButtonMotion: Sized {
    fn subtle_button(self) -> Self;
    fn button_motion(self) -> Self;
    fn glass_press(self) -> Self;
}

impl ButtonMotion for Stateful<gpui::Div> {
    fn button_motion(self) -> Self {
        feedback(self, Surface::Button)
    }
    fn subtle_button(self) -> Self {
        feedback(self, Surface::Subtle)
    }
    fn glass_press(self) -> Self {
        // Glass already has pointer-tracked reflections.
        feedback(self, Surface::Glass)
    }
}

fn feedback(button: Stateful<gpui::Div>, surface: Surface) -> Stateful<gpui::Div> {
    let round = surface == Surface::Glass;
    let state = Rc::new(Cell::new(Feedback::default()));
    let hover = state.clone();
    let press = state.clone();
    let release = state.clone();
    let save = state.clone();
    button
        .cursor_pointer()
        .when(!round, |s| {
            s.on_hover(move |inside, window, cx| {
                if cx.reduce_motion() {
                    return;
                }
                let mut current = hover.get();
                let now = cx.background_executor().now();
                current.hover.set(*inside, now);
                if !inside {
                    current.set(false, now);
                }
                hover.set(current);
                window.refresh();
            })
        })
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            if cx.reduce_motion() {
                return;
            }
            let mut current = press.get();
            current.set(true, cx.background_executor().now());
            press.set(current);
            window.refresh();
        })
        .on_mouse_up(MouseButton::Left, move |_, window, cx| {
            let mut current = release.get();
            if current.held {
                current.set(false, cx.background_executor().now());
                release.set(current);
                window.refresh();
            }
        })
        .on_mouse_up_out(MouseButton::Left, move |_, window, cx| {
            let mut current = state.get();
            if current.held {
                current.set(false, cx.background_executor().now());
                state.set(current);
                window.refresh();
            }
        })
        .child(
            canvas(
                move |_, window, cx| {
                    if cx.reduce_motion() || cx.has_active_drag() {
                        return None;
                    }
                    // GPUI scopes the state to the control's own element ID and
                    // discards it when that control leaves the tree.
                    window.with_global_id("button-ink".into(), |id, window| {
                        window.with_element_state(id, |old: Option<Rc<Cell<Feedback>>>, _| {
                            if let Some(last) = old {
                                save.set(last.get());
                            }
                            (Some(save.get()), save)
                        })
                    })
                },
                move |bounds, frame, window, cx| {
                    let Some(frame) = frame else {
                        return;
                    };
                    let now = cx.background_executor().now();
                    let hover = frame.hover.level(now, false);
                    // Nested controls have a fixed, borderless hover target.
                    // Cancelling a press must not start a full-strength flash.
                    let press = if surface == Surface::Subtle && !frame.held {
                        0.
                    } else {
                        frame.pressure(now)
                    };
                    if frame.hover.animating(now) || press != f32::from(frame.held) {
                        window.request_animation_frame();
                    }
                    if (hover == 0. && press == 0.) || bounds.is_empty() {
                        return;
                    }
                    let ink: Rgba = rgb(if window.text_style().color.l > 0.5 {
                        0xffffff
                    } else {
                        0x000000
                    });
                    if surface == Surface::Subtle {
                        window.paint_quad(
                            fill(bounds, ink.opacity(0.09 * hover + 0.065 * press))
                                .corner_radii(px(5.)),
                        );
                        return;
                    }
                    let inset = px(0.5 + press * 1.25);
                    if bounds.size.width <= inset * 2. || bounds.size.height <= inset * 2. {
                        return;
                    }
                    let lens = Bounds::new(
                        bounds.origin + point(inset, inset),
                        size(
                            bounds.size.width - 2. * inset,
                            bounds.size.height - 2. * inset,
                        ),
                    );
                    let radius = if round {
                        lens.size.height * 0.5
                    } else {
                        px(6. + press * 3.)
                    };
                    let glow = 0.068 * hover + 0.145 * press;
                    window.paint_quad(
                        fill(
                            lens,
                            linear_gradient(
                                157.,
                                linear_color_stop(ink.opacity(glow), 0.),
                                linear_color_stop(ink.opacity(glow * 0.32), 1.),
                            ),
                        )
                        .corner_radii(radius)
                        .border_widths(px(0.7))
                        .border_color(ink.opacity(0.06 * hover + 0.15 * press)),
                    );
                },
            )
            .absolute()
            .inset_0(),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn press_and_fast_release_settle_without_a_stuck_highlight() {
        let start = Instant::now();
        let mut button = Feedback::default();
        button.set(true, start);
        assert!((0.1..0.8).contains(&button.pressure(start)));
        assert_eq!(button.pressure(start + Duration::from_millis(90)), 1.);
        button.set(false, start);
        assert_eq!(button.pressure(start), 1.);
        assert!((0.0..1.).contains(&button.pressure(start + Duration::from_millis(80))));
        assert_eq!(button.pressure(start + Duration::from_millis(250)), 0.);
    }
}
