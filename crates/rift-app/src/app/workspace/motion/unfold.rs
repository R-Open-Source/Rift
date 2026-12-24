//! One expanding sheet, painted over the whole native window. The destination
//! is laid out at its final size from the first frame. This avoids rendering a
//! second copy of a live session or continuously changing the terminal grid.
use super::*;
use gpui::{PathBuilder, linear_color_stop, linear_gradient, rgb};

#[derive(Clone, Copy)]
pub(super) struct Unfold {
    pub(super) origin: Point<Pixels>,
    pub(super) start: Instant,
    pub(super) settings: bool,
}

impl Unfold {
    pub(super) fn amount(self, now: Instant) -> f32 {
        let duration = if self.settings { 0.34 } else { 0.27 };
        let t = (now.saturating_duration_since(self.start).as_secs_f32() / duration).min(1.);
        1. - (1. - t).powi(3) * (1. + 2. * t)
    }
}

fn surface(window: gpui::Size<Pixels>, origin: Point<Pixels>, t: f32) -> Bounds<Pixels> {
    let diameter = px(glass::TOOL_SIZE);
    let half = diameter * 0.5;
    let start = point(
        (origin.x - half).clamp(px(0.), (window.width - diameter).max(px(0.))),
        (origin.y - half).clamp(px(0.), (window.height - diameter).max(px(0.))),
    );
    Bounds::new(
        start * (1. - t),
        size(
            diameter + (window.width - diameter) * t,
            diameter + (window.height - diameter) * t,
        ),
    )
}

// A counter-wound rounded cutout lets the destination appear inside the
// moving glass edge. It never participates in hit testing or focus.
fn veil(port: Bounds<Pixels>, rect: Bounds<Pixels>, radius: Pixels) -> PathBuilder {
    let mut path = PathBuilder::fill();
    path.add_polygon(
        &[
            port.origin,
            port.top_right(),
            port.bottom_right(),
            port.bottom_left(),
        ],
        true,
    );
    let (l, r, top, b) = (rect.left(), rect.right(), rect.top(), rect.bottom());
    let a = radius
        .min(rect.size.width * 0.5)
        .min(rect.size.height * 0.5);
    let k = a * 0.5522848;
    path.move_to(point(l + a, top));
    path.cubic_bezier_to(
        point(l, top + a),
        point(l + a - k, top),
        point(l, top + a - k),
    );
    path.line_to(point(l, b - a));
    path.cubic_bezier_to(point(l + a, b), point(l, b - a + k), point(l + a - k, b));
    path.line_to(point(r - a, b));
    path.cubic_bezier_to(point(r, b - a), point(r - a + k, b), point(r, b - a + k));
    path.line_to(point(r, top + a));
    path.cubic_bezier_to(
        point(r - a, top),
        point(r, top + a - k),
        point(r - a + k, top),
    );
    path.close();
    path
}

impl Motion {
    pub(in crate::app::workspace) fn begin_at(&mut self, origin: Point<Pixels>) {
        self.next_origin = Some(origin);
    }

    pub(in crate::app::workspace) fn window_effect(
        &self,
        viewport: gpui::Size<Pixels>,
        p: ThemePalette,
    ) -> Option<AnyElement> {
        let reveal = self.unfold?;
        let t = self.frame.unfold;
        if t >= 1. {
            return None;
        }
        let rect = surface(viewport, reveal.origin, t);
        let radius = px((1. - t) * (14.5 + 100. * t));
        let ink = if p.bg_window.r < 0.5 {
            rgb(0xffffff)
        } else {
            rgb(0x000000)
        };
        let edge = (1. - t) * (0.56 + 1.7 * t);
        let layer = div()
            .absolute()
            .inset_0()
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        if let Ok(mask) = veil(bounds, rect, radius).build() {
                            window.paint_path(mask, p.bg_window.opacity(0.48 * (1. - t.powi(2))));
                        }
                    },
                )
                .absolute()
                .inset_0(),
            )
            .child(
                div()
                    .debug_selector(|| "workspace-unfold".into())
                    .absolute()
                    .left(rect.left())
                    .top(rect.top())
                    .w(rect.size.width)
                    .h(rect.size.height)
                    .rounded(radius)
                    .border_1()
                    .border_color(ink.opacity(0.24 * edge))
                    .bg(linear_gradient(
                        155.,
                        linear_color_stop(ink.opacity(0.105 * edge), 0.),
                        linear_color_stop(ink.opacity(0.008 * edge), 0.72),
                    )),
            );
        Some(layer.into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn each_sheet_reaches_all_four_edges_without_overshoot() {
        let viewport = size(px(1260.), px(780.));
        let origin = point(px(935.), px(710.));
        let from = surface(viewport, origin, 0.);
        assert_eq!(from.center(), origin);
        let middle = surface(viewport, origin, 0.55);
        assert!(middle.contains(&from.origin) && middle.contains(&from.bottom_right()));
        assert_eq!(
            surface(viewport, origin, 1.),
            Bounds::new(point(px(0.), px(0.)), viewport)
        );
    }
}
