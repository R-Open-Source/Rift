//! A clear, theme-neutral surface. The edge is painted independently of
//! the fill so the centre can remain transparent, even when illuminated.
use super::*;
use gpui::{
    AppContext, Bounds, BoxShadow, MouseMoveEvent, PathBuilder, Rgba, canvas, linear_color_stop,
    linear_gradient, rgb,
};
use std::{f32::consts::PI, time::Instant};

// Shared by the tools, the transfer button and the first frame of its reveal.
pub(in crate::app) const TOOL_RIGHT: f32 = 14.;
pub(in crate::app) const TOOL_SIZE: f32 = 29.;
pub(in crate::app) const TOOL_BOTTOM: f32 = 14.;
const TOOL_GAP: f32 = 9.;
pub(in crate::app) const TOOL_CLEARANCE: f32 = TOOL_RIGHT + TOOL_SIZE + 8.;
const STACK_HEIGHT: f32 = 3. * TOOL_SIZE + 2. * TOOL_GAP;

#[derive(Default, Copy, Clone)]
pub(super) struct Highlight {
    changed: Option<Instant>,
    from: f32,
    inside: bool,
}

impl Highlight {
    pub(super) fn set(&mut self, inside: bool, now: Instant) {
        if self.inside != inside {
            self.from = self.level(now, false);
            self.changed = Some(now);
            self.inside = inside;
        }
    }

    pub(super) fn animating(self, now: Instant) -> bool {
        self.level(now, false) != f32::from(self.inside)
    }

    pub(super) fn level(self, now: Instant, reduced: bool) -> f32 {
        let goal = if self.inside { 1. } else { 0. };
        let Some(changed) = self.changed.filter(|_| !reduced) else {
            return goal;
        };
        let duration = if self.inside { 0.13 } else { 0.21 };
        let t = (now.saturating_duration_since(changed).as_secs_f32() / duration).min(1.);
        if t >= 1. {
            goal
        } else {
            self.from + (goal - self.from) * t * t * (3. - 2. * t)
        }
    }
}

fn shade(dark: bool) -> Rgba {
    if dark { rgb(0xffffff) } else { rgb(0x000000) }
}

/// The same curved edge, soft inner light and drop shadow for round and
/// elongated surfaces. Floating text needs a little more contrast over rows.
pub(in crate::app) fn surface<T: Styled + ParentElement>(
    element: T,
    p: ThemePalette,
    floating: bool,
    light: f32,
) -> T {
    let dark = p.bg_window.r < 0.5;
    let ink = shade(dark);
    let white = rgb(0xffffff);
    let black = rgb(0);
    let fill = |strength: f32| {
        if floating {
            p.bg_window.opacity(0.81).blend(ink.opacity(strength))
        } else {
            ink.opacity(strength)
        }
    };
    element
        .relative()
        .rounded_full()
        .border_1()
        .border_color(ink.opacity(0.095 + 0.16 * light))
        .bg(linear_gradient(
            162.,
            linear_color_stop(fill(0.054 + light * 0.105), 0.02),
            linear_color_stop(fill(0.008 + light * 0.035), 0.75),
        ))
        .shadow(vec![
            BoxShadow::new(
                px(0.),
                px(2. + light),
                black.opacity(0.105 + light * 0.07).into(),
            )
            .blur_radius(px(6. + 3. * light)),
            BoxShadow::new(
                px(0.),
                px(1.),
                white
                    .opacity(if dark { 0.052 + light * 0.15 } else { 0.74 })
                    .into(),
            )
            .blur_radius(px(2.5))
            .inset(),
            BoxShadow::new(px(0.), px(-1.), ink.opacity(0.046 + light * 0.08).into())
                .blur_radius(px(3.))
                .inset(),
        ])
        .child(sheen(light, dark))
}

// Two tapered specular reflections follow the bend of the lens. The
// opposite edge has a wider, softer reflection. No texture or bitmap.
fn reflection(
    window: &mut Window,
    bounds: Bounds<Pixels>,
    axis: f32,
    half_angle: f32,
    width: f32,
    color: Rgba,
) {
    let center = bounds.center();
    let radius = f32::from(bounds.size.width.min(bounds.size.height)) * 0.5 - 0.22;
    if radius <= 1. {
        return;
    }
    // Unroll each flat segment into its two adjoining semicircles. The
    // highlight follows the perimeter, including the change in curvature.
    let half_run = (f32::from(bounds.size.width - bounds.size.height) * 0.5).max(0.);
    let mut path = PathBuilder::fill();
    const N: i32 = 18;
    for i in 0..=2 * N {
        let t = (i.min(2 * N - i) as f32 / N as f32) * 2. - 1.;
        let r = radius
            - if i > N {
                width * (1. - t * t).powi(2)
            } else {
                0.
            };
        let (x, y) = if half_run < 0.5 {
            let (sy, sx) = (axis + t * half_angle).sin_cos();
            (sx * r, sy * r)
        } else {
            let sign = if axis < 0. { 1. } else { -1. };
            let d = (t * half_angle + 0.35) * (radius + (half_run * 0.36).min(24.));
            if d < 0. {
                let (s, c) = (d / radius).max(-PI * 0.77).sin_cos();
                ((-half_run + r * s) * sign, -r * c * sign)
            } else if d > 2. * half_run {
                let (s, c) = ((d - 2. * half_run) / radius).min(PI * 0.77).sin_cos();
                ((half_run + r * s) * sign, -r * c * sign)
            } else {
                ((d - half_run) * sign, -r * sign)
            }
        };
        let v = center + point(px(x), px(y));
        if i == 0 {
            path.move_to(v);
        } else {
            path.line_to(v);
        }
    }
    path.close();
    if let Ok(shape) = path.build() {
        window.paint_path(shape, color);
    }
}

fn sheen(light: f32, dark: bool) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, w, cx| {
            let delta = w.mouse_position() - bounds.center();
            let x = (f32::from(delta.x) / 17.).clamp(-1., 1.);
            let y = (f32::from(delta.y) / 17.).clamp(-1., 1.);
            let direction = -1.98
                + if cx.reduce_motion() {
                    0.
                } else {
                    light * (x * 1.1 - y * 0.3)
                };
            let edge = rgb(0xffffff);
            let light = if dark { light } else { 0.48 + 0.52 * light };
            reflection(
                w,
                bounds,
                direction,
                1.16,
                0.9 + light * 0.58,
                edge.opacity(0.23 + light * 0.61),
            );
            reflection(
                w,
                bounds,
                direction + PI,
                0.96,
                1.14 + light * 0.74,
                edge.opacity(0.14 + light * 0.34),
            );
            reflection(
                w,
                bounds,
                direction - 0.27,
                0.77,
                3.3 + light * 1.6,
                edge.opacity(0.028 + light * 0.068),
            );
        },
    )
    .absolute()
    .inset_0()
}

// GPUI normally anchors a tooltip immediately below the pointer. Keep its
// visible part to the left when GPUI flips the tip at the right window edge.
struct ToolName(SharedString, ThemePalette);

impl Render for ToolName {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let near_edge = window.viewport_size().width - window.mouse_position().x < px(120.);
        div()
            .when(near_edge, |s| s.pr(px(38.)))
            .when(!near_edge, |s| s.pl(px(38.)))
            .child(surface(
                div()
                    .h(px(26.))
                    .px(px(10.))
                    .flex()
                    .items_center()
                    .text_size(px(12.))
                    .text_color(self.1.text_primary)
                    .child(self.0.clone()),
                self.1,
                true,
                0.18,
            ))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tool {
    Forward,
    Theme,
    Settings,
    Add,
}

impl RiftApp {
    pub(super) fn glass_tools(
        &self,
        width: f32,
        p: ThemePalette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let frame = self.ui.motion.frame;
        let (panel, clearance) = match self.active_tab().map(|tab| &tab.kind) {
            Some(TabKind::LocalTerminal { files, .. }) => {
                let visible = files.as_ref().filter(|b| b.visible);
                let panel = visible.map_or(0., |_| self.terminal_panel_width(width));
                // The transfer pill spans both panes. Leave it clickable when
                // the terminal edge lies in the middle of the window.
                let transfer = if visible.is_some_and(|b| b.transfer.is_some()) {
                    48.
                } else {
                    0.
                };
                (panel, TERMINAL_FOOTER + transfer)
            }
            Some(TabKind::TerminalsManager) => (0., STATUS_HEIGHT),
            Some(TabKind::FileBrowser { .. } | TabKind::RemoteProfile { .. }) => (
                0.,
                (TOOL_SIZE + TOOL_GAP)
                    * (f32::from(self.can_add_position()) + frame.extra_position),
            ),
            _ => (0., 0.),
        };
        let right = TOOL_RIGHT + panel;
        let bottom = TOOL_BOTTOM + clearance;
        if matches!(
            self.active_tab().map(|t| &t.kind),
            Some(TabKind::LocalTerminal { .. })
        ) {
            let size = window.viewport_size();
            let rect = Bounds::new(
                point(
                    size.width - px(right + TOOL_SIZE),
                    size.height - px(bottom + STACK_HEIGHT),
                ),
                gpui::size(px(TOOL_SIZE), px(STACK_HEIGHT)),
            );
            // Never reflow the PTY as output changes. When the last few
            // columns are occupied, use only the existing 16px right inset.
            if self.ui.tool_peek.is_none()
                && (self
                    .terminal_view_state
                    .borrow()
                    .occupied(rect, self.terminal_preedit())
                    || self.panes.occupied(rect))
            {
                let hover_zone = Bounds::new(
                    rect.origin - point(px(3.), px(4.)),
                    gpui::size(px(TOOL_RIGHT + TOOL_SIZE + 3.), px(STACK_HEIGHT + 8.)),
                );
                return div()
                    .absolute()
                    .right(px(panel + 3.))
                    .bottom(px(bottom))
                    .child(
                        div()
                            .id("terminal-tools-edge")
                            .debug_selector(|| "terminal-tools-edge".into())
                            .w(px(12.))
                            .h(px(STACK_HEIGHT))
                            .flex()
                            .items_center()
                            .justify_center()
                            .on_hover(cx.listener(move |app, inside: &bool, _, cx| {
                                if *inside {
                                    app.ui.tool_peek = Some(hover_zone);
                                    cx.notify();
                                }
                            }))
                            .child(div().w(px(4.)).h(px(38.)).rounded_full().bg(
                                if self.updates.badge() {
                                    p.accent
                                } else {
                                    p.text_secondary.opacity(0.38)
                                },
                            )),
                    );
            }
        }

        let mut tools = div()
            .debug_selector(|| "glass-tools".into())
            .absolute()
            .right(px(right))
            .bottom(px(bottom))
            .flex()
            .flex_col()
            .gap(px(TOOL_GAP));
        for tool in [Tool::Forward, Tool::Theme, Tool::Settings] {
            tools = tools.child(self.glass_button(tool, p, window, cx));
        }
        tools
    }

    pub(in crate::app) fn add_position_button(
        &self,
        p: ThemePalette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        div()
            .absolute()
            .right(px(TOOL_RIGHT))
            .bottom(px(TOOL_BOTTOM))
            .child(self.glass_button(Tool::Add, p, window, cx))
    }

    fn glass_button(
        &self,
        tool: Tool,
        p: ThemePalette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let dark = self.is_dark_mode();
        let (id, icon, name) = match tool {
            Tool::Forward => ("btn-port-forwards", Icon::Forward, "端口转发"),
            Tool::Theme if dark => ("btn-theme", Icon::Sun, "切换到浅色外观"),
            Tool::Theme => ("btn-theme", Icon::Moon, "切换到深色外观"),
            Tool::Settings => ("btn-terminals", Icon::Settings, "终端设置"),
            Tool::Add => ("files-add-position", Icon::Plus, "添加位置"),
        };
        let i = tool as usize;
        let running = self.management.active_count();
        let forward = tool == Tool::Forward;
        let selected = self.active_tab().is_some_and(|tab| {
            matches!(
                (tool, &tab.kind),
                (Tool::Forward, TabKind::PortForwards)
                    | (Tool::Settings, TabKind::TerminalsManager)
            )
        });
        let update = tool == Tool::Settings && self.updates.badge();
        let tip = if update {
            "终端设置 · 软件更新".to_owned()
        } else if forward && running > 0 {
            format!("端口转发 · {running} 条运行中")
        } else {
            name.to_owned()
        };
        let state = self.ui.highlights[i];
        let hover = state.level(cx.background_executor().now(), !self.motion_enabled(cx));
        if hover != if state.inside { 1. } else { 0. } {
            window.request_animation_frame();
        }
        let light = if selected { 0.42 + 0.58 * hover } else { hover };
        let button = div()
            .id(id)
            .debug_selector(move || id.to_owned())
            .size(px(TOOL_SIZE))
            .flex_shrink_0()
            .relative()
            .flex()
            .items_center()
            .justify_center()
            .glass_press()
            .occlude()
            .active(move |s| s.bg(shade(dark).opacity(0.16)))
            .tooltip_show_delay(Duration::from_millis(900))
            .tooltip(move |_, cx| cx.new(|_| ToolName(tip.clone().into(), p)).into())
            .on_mouse_move(cx.listener(move |_, e: &MouseMoveEvent, _, cx| {
                if !cx.reduce_motion() && !e.dragging() {
                    cx.notify();
                }
            }))
            .on_hover(cx.listener(move |app, inside: &bool, _, cx| {
                app.ui.highlights[i].set(*inside, cx.background_executor().now());
                cx.notify();
            }))
            .on_click(cx.listener(move |app, event: &ClickEvent, window, cx| {
                window.focus(&app.focus_handle, cx);
                if matches!(tool, Tool::Settings | Tool::Forward) {
                    app.ui.motion.begin_at(event.position());
                }
                match tool {
                    Tool::Forward => app.open_port_forwards(cx),
                    Tool::Theme => {
                        app.toggle_theme();
                        cx.notify();
                    }
                    Tool::Settings => {
                        app.open_terminals_manager_tab();
                        cx.notify();
                    }
                    Tool::Add => {
                        app.ui.highlights[i] = Highlight::default();
                        app.add_position(cx);
                    }
                }
            }));
        let icon_size = if tool == Tool::Settings { 16. } else { 15. };
        surface(button, p, false, light)
            .child(icon.draw(icon_size, shade(dark).opacity(0.48 + light * 0.49)))
            .when(update, |s| {
                s.child(
                    div()
                        .debug_selector(|| "update-badge".into())
                        .absolute()
                        .top_0()
                        .right_0()
                        .size(px(7.))
                        .rounded_full()
                        .bg(p.accent)
                        .border_1()
                        .border_color(p.bg_window),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlight_reverses_smoothly_and_stops_at_both_ends() {
        let start = Instant::now();
        let mut h = Highlight::default();
        h.set(true, start);
        let now = start + Duration::from_millis(60);
        let halfway = h.level(now, false);
        assert!((0.25..0.65).contains(&halfway));
        assert_eq!(h.level(now, true), 1.);
        h.set(false, now);
        assert_eq!(h.level(now, false), halfway);
        assert_eq!(h.level(now, true), 0.);
        assert_eq!(h.level(now + Duration::from_secs(1), false), 0.);
    }
}
