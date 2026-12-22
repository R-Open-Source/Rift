//! Short, interruptible transitions. Only the destination view is live. In
//! particular, motion never needs an old terminal snapshot or an extra PTY.
use super::*;
use gpui::{Animation, AnimationExt, Bounds, Rgba, canvas, fill, size};
use std::{cell::Cell, rc::Rc, time::Instant};

mod button;
mod unfold;
pub(in crate::app) use button::ButtonMotion;

const SLIDE: f32 = 0.19;
const SELECT: f32 = 0.21;

/// Finite ease-out, with a fixed endpoint even when frames are dropped.
fn progress(start: Instant, now: Instant, duration: f32) -> f32 {
    let t = (now.saturating_duration_since(start).as_secs_f32() / duration).min(1.);
    1. - (1. - t).powi(3) * (1. + 0.6 * t)
}

#[derive(Clone, Copy)]
struct Flight<T> {
    from: T,
    start: Instant,
}

#[derive(Default)]
struct Track {
    flight: Option<Flight<f32>>,
    target: Option<bool>,
}

impl Track {
    fn at(&self, now: Instant) -> f32 {
        let end = if self.target == Some(true) { 1. } else { 0. };
        self.flight.map_or(end, |f| {
            f.from + (end - f.from) * progress(f.start, now, SLIDE)
        })
    }

    fn set(&mut self, target: bool, now: Instant, snap: bool) -> f32 {
        if self.target != Some(target) {
            let from = self.at(now);
            self.flight = self.target.map(|_| Flight { from, start: now });
            self.target = Some(target);
        }
        if snap
            || self
                .flight
                .is_some_and(|f| progress(f.start, now, SLIDE) == 1.)
        {
            self.flight = None;
        }
        self.at(now)
    }
}

#[derive(Default)]
struct Entrance {
    start: Option<Instant>,
    direction: f32,
}

impl Entrance {
    fn sample(&mut self, now: Instant, change: f32, duration: f32, snap: bool) -> f32 {
        if change != 0. {
            self.start = Some(now);
            self.direction = change;
        }
        if snap {
            self.start = None;
        }
        let Some(start) = self.start else { return 0. };
        let amount = 1. - progress(start, now, duration);
        if amount <= 0. {
            self.start = None;
        }
        self.direction * amount
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Destination {
    id: Option<u64>,
    order: usize,
    credentials: bool,
    sidebar: bool,
    panel: bool,
    list: bool,
    command: bool,
    protocol: Option<ProtocolKind>,
    size: gpui::Size<Pixels>,
}

#[derive(Clone, Copy, Default)]
pub(in crate::app) struct Frame {
    pub(in crate::app) page: f32,
    unfold: f32,
    pub(in crate::app) sidebar: f32,
    pub(in crate::app) panel: f32,
    pub(in crate::app) command: f32,
    pub(in crate::app) automatic: f32,
    pub(in crate::app) animations: f32,
    pub(super) extra_position: f32,
    pub(in crate::app) results: f32,
    pub(in crate::app) fields: f32,
    pub(in crate::app) directory: [f32; 2],
}

impl Frame {
    fn moving(self) -> bool {
        [
            self.page,
            self.sidebar,
            self.panel,
            self.command,
            self.extra_position,
            self.results,
            self.fields,
            self.directory[0],
            self.directory[1],
        ]
        .iter()
        .any(|x| *x != 0.)
    }
}

/// Both settings switches use the same travel and interpolate from the
/// current thumb position if the user switches back mid-animation.
pub(in crate::app) fn switch(level: f32, p: ThemePalette) -> gpui::Div {
    let track = p.bg_elevated.blend(p.accent.opacity(level));
    let knob = p.text_secondary.blend(p.text_on_accent.opacity(level));
    div()
        .w(px(32.))
        .h(px(19.))
        .rounded_full()
        .bg(track)
        .relative()
        .flex_shrink_0()
        .child(
            div()
                .absolute()
                .top(px(3.))
                .left(px(3. + 13. * level))
                .size(px(13.))
                .rounded_full()
                .bg(knob),
        )
}

#[derive(Default)]
struct Directory {
    path: Option<String>,
    change: Entrance,
}

impl Directory {
    fn update(&mut self, pane: Option<&FilePane>, now: Instant, snap: bool) -> f32 {
        let path = pane
            .filter(|p| !p.choose_server)
            .map(|p| p.current_path.as_str());
        let mut direction = 0.;
        if self.path.as_deref() != path {
            if let Some(next) = path {
                direction = if self
                    .path
                    .as_deref()
                    .is_some_and(|old| old.starts_with(next))
                {
                    -1.
                } else {
                    1.
                };
            }
            self.path = path.map(str::to_owned);
        }
        self.change
            .sample(now, direction, 0.155, snap || path.is_none())
    }
}

#[derive(Default)]
pub(in crate::app) struct Motion {
    previous: Option<Destination>,
    page: Entrance,
    next_origin: Option<Point<Pixels>>,
    unfold: Option<unfold::Unfold>,
    theme: Track,
    automatic: Track,
    animations: Track,
    sidebar: Track,
    panel: Track,
    command: Track,
    extra_position: Track,
    list: Track,
    fields: Entrance,
    directory: [Directory; 2],
    pub(in crate::app) frame: Frame,
    pub(in crate::app) navigation: Indicator,
    pub(in crate::app) layout: Indicator,
    pub(in crate::app) section: Indicator,
    pub(in crate::app) protocol: Indicator,
    pub(in crate::app) material: Indicator,
}

impl Motion {
    pub(super) fn theme_settled(&self) -> bool {
        self.theme.flight.is_none()
    }
}

impl RtermxApp {
    // GPUI exposes reduce_motion as an app preference. Read AppKit on launch
    // and when returning from System Settings, never in the drawing loop.
    pub(in crate::app) fn sync_motion_preference(&self, cx: &mut App) {
        #[cfg(target_os = "macos")]
        let reduced =
            objc2_app_kit::NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion();
        #[cfg(not(target_os = "macos"))]
        let reduced = false;
        cx.set_reduce_motion(reduced || !self.settings.settings().terminal_animations);
    }

    pub(in crate::app) fn motion_enabled(&self, cx: &App) -> bool {
        self.settings.settings().terminal_animations && !cx.reduce_motion()
    }

    /// Keep layout and action ownership with the live control throughout.
    /// The animation's element id lasts for exactly one appearance.
    pub(in crate::app) fn present<T: Styled + IntoElement + 'static>(
        &self,
        element: T,
        key: impl Into<gpui::ElementId>,
        dy: f32,
        cx: &App,
    ) -> AnyElement {
        if !self.motion_enabled(cx) {
            return element.into_any_element();
        }
        element
            .with_animation(
                key,
                Animation::new(Duration::from_millis(155)).with_easing(|v| 1. - (1. - v).powi(3)),
                move |s, t| {
                    s.relative()
                        .top(px((dy * (1. - t)).round()))
                        .opacity(0.52 + 0.48 * t)
                },
            )
            .into_any_element()
    }

    pub(super) fn update_motion(&mut self, window: &Window, cx: &Context<Self>) -> ThemePalette {
        let active = self.active_tab();
        let now = cx.background_executor().now();
        let current = Destination {
            id: active.map(|t| t.id),
            credentials: self.showing_credentials(),
            order: if active.is_some_and(WorkspaceTab::is_transfer) {
                1
            } else {
                self.active_tab.map_or(0, |index| index + 2)
            },
            sidebar: !self.sidebar_collapsed(),
            panel: active.is_some_and(
                |t| matches!(&t.kind, TabKind::LocalTerminal { files: Some(b), .. } if b.visible),
            ),
            list: self.settings.settings().connection_list_view,
            command: self.focused_target == FocusedTarget::TerminalCommand,
            protocol: self.show_new_profile_modal.then_some(self.draft.protocol),
            size: window.viewport_size(),
        };
        let prev = self.ui.motion.previous.unwrap_or(current);
        let changed = prev.id != current.id || prev.credentials != current.credentials;
        let settings = matches!(active.map(|t| &t.kind), Some(TabKind::TerminalsManager));
        let tool = settings || matches!(active.map(|t| &t.kind), Some(TabKind::PortForwards));
        let snap = !self.motion_enabled(cx)
            || prev.size != current.size
            || cx.has_active_drag()
            || self.file_ui.sweeping();
        let files = self.active_tab.and_then(|i| self.tabs[i].files());
        let extra_position = self.can_add_position();
        let light = !self.is_dark_mode();
        let auto = self.settings.settings().auto_check_updates;
        let animations = self.settings.settings().terminal_animations;
        let motion = &mut self.ui.motion;
        let origin = motion.next_origin.take();
        if changed {
            motion.unfold = tool.then(|| unfold::Unfold {
                origin: origin.unwrap_or_else(|| {
                    point(
                        current.size.width - px(28.5),
                        current.size.height - px(if settings { 28.5 } else { 104.5 }),
                    )
                }),
                start: now,
                settings,
            });
        }
        let unfold = motion.unfold.map_or(1., |effect| effect.amount(now));
        if snap || unfold >= 1. {
            motion.unfold = None;
        }
        let luminance = motion.theme.set(light, now, snap);
        let skip_folder =
            snap || changed || motion.previous.is_none() || current.panel != prev.panel;
        motion.previous = Some(current);
        let direction = if !changed {
            0.
        } else if prev.credentials && current.id.is_none() {
            -1.
        } else if current.order >= prev.order {
            1.
        } else {
            -1.
        };
        let delta = |track: &mut Track, value: bool, snap| {
            track.set(value, now, snap) - if value { 1. } else { 0. }
        };
        motion.frame = Frame {
            unfold,
            automatic: motion.automatic.set(auto, now, snap || changed),
            animations: motion.animations.set(animations, now, snap || changed),
            // The sheet reveals the whole window. Don't slide the live
            // controls a second time underneath it.
            page: motion
                .page
                .sample(now, direction, 0.175, snap || motion.unfold.is_some()),
            sidebar: delta(&mut motion.sidebar, current.sidebar, snap),
            panel: delta(&mut motion.panel, current.panel, snap || changed),
            command: delta(&mut motion.command, current.command, snap || changed),
            extra_position: delta(
                &mut motion.extra_position,
                extra_position,
                snap || changed || extra_position,
            ),
            results: delta(&mut motion.list, current.list, snap || changed),
            fields: motion.fields.sample(
                now,
                if prev.protocol != current.protocol {
                    1.
                } else {
                    0.
                },
                0.15,
                snap || prev.protocol.is_none() || current.protocol.is_none(),
            ),
            directory: [LEFT, RIGHT].map(|side| {
                motion.directory[side].update(files.map(|b| &b.panes[side]), now, skip_folder)
            }),
        };
        if motion.frame.moving()
            || motion.theme.flight.is_some()
            || motion.unfold.is_some()
            || motion.automatic.flight.is_some()
            || motion.animations.flight.is_some()
        {
            window.request_animation_frame();
        }
        ThemePalette::transition(luminance)
    }
}

// Measure the active control in prepaint, then draw a single shared pill
// below all labels. Layout, scrolling, keyboard focus and hitboxes are native.
#[derive(Clone, Copy)]
struct Position {
    key: u64,
    bounds: Bounds<Pixels>,
}

#[derive(Clone, Copy, Default)]
struct Slide {
    target: Option<Position>,
    flight: Option<Flight<Bounds<Pixels>>>,
}

impl Slide {
    fn sample(self, now: Instant) -> Option<(Bounds<Pixels>, f32)> {
        let to = self.target?.bounds;
        let Some(Flight { from, start }) = self.flight else {
            return Some((to, 1.));
        };
        let t = progress(start, now, SELECT);
        let mix = |a: Pixels, b: Pixels| a + (b - a) * t;
        let mut rect = Bounds::new(
            point(mix(from.left(), to.left()), mix(from.top(), to.top())),
            size(
                mix(from.size.width, to.size.width),
                mix(from.size.height, to.size.height),
            ),
        );
        // A small stretch along the direction of travel gives the leading
        // edge a head start. Both edges settle at the actual measured bounds.
        let wave = 4. * t * (1. - t);
        let delta = to.center() - from.center();
        let stretch = |v: Pixels| v.abs().min(px(110.)) * (0.07 * wave);
        let x = stretch(delta.x);
        let y = stretch(delta.y).min(px(3.));
        rect.origin -= point(x, y);
        rect.size.width += 2. * x;
        rect.size.height += 2. * y;
        Some((rect, t))
    }

    fn update(
        &mut self,
        next: Option<Position>,
        now: Instant,
        snap: bool,
    ) -> Option<(Bounds<Pixels>, f32)> {
        match (self.target, next) {
            (Some(old), Some(new)) if !snap && old.key != new.key => {
                let (from, _) = self.sample(now)?;
                self.flight = Some(Flight { from, start: now });
            }
            (Some(old), Some(new)) if !snap && old.bounds == new.bounds => (),
            _ => self.flight = None,
        }
        self.target = next;
        let sample = self.sample(now)?;
        if sample.1 >= 1. {
            self.flight = None;
        }
        Some(sample)
    }
}

#[derive(Default)]
pub(in crate::app) struct Indicator {
    selected: Rc<Cell<Option<Position>>>,
    slide: Rc<Cell<Slide>>,
}

impl Indicator {
    pub(in crate::app) fn marker(&self, key: u64) -> impl IntoElement + use<> {
        let selected = self.selected.clone();
        canvas(
            move |bounds, window, _| {
                let bounds = bounds.intersect(&window.content_mask().bounds);
                if !bounds.is_empty() {
                    selected.set(Some(Position { key, bounds }));
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0()
    }

    pub(in crate::app) fn underlay(
        &self,
        color: Rgba,
        radius: f32,
        enabled: bool,
    ) -> impl IntoElement + use<> {
        let selected = self.selected.clone();
        let slide = self.slide.clone();
        self.selected.set(None);
        canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
                let now = cx.background_executor().now();
                let mut state = slide.get();
                // Work in the container's coordinates. A modal can recenter
                // while switching protocols and the indicator follows it.
                let target = selected.get().map(|mut position| {
                    position.bounds.origin -= bounds.origin;
                    position
                });
                let sample = state.update(target, now, !enabled);
                slide.set(state);
                let Some((mut rect, t)) = sample else { return };
                rect.origin += bounds.origin;
                if t < 1. {
                    window.request_animation_frame();
                }
                let rect = rect.intersect(&bounds);
                if rect.is_empty() {
                    return;
                }
                let shine = 4. * t * (1. - t);
                let fill_color = color.blend(gpui::rgb(0xffffff).opacity(0.055 * shine));
                window.paint_quad(fill(rect, fill_color).corner_radii(px(radius + 2. * shine)));
            },
        )
        .absolute()
        .inset_0()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interrupted_motion_resumes_at_the_displayed_position_and_stops() {
        let start = Instant::now();
        let mut track = Track::default();
        assert_eq!(track.set(false, start, false), 0.);
        assert_eq!(track.set(true, start, false), 0.);
        let next = start + Duration::from_millis(57);
        let displayed = track.set(true, next, false);
        assert!((0.1..0.9).contains(&displayed));
        assert_eq!(track.set(false, next, false), displayed);
        assert_eq!(
            track.set(false, next + Duration::from_millis(300), false),
            0.
        );
        assert!(track.flight.is_none());
        assert_eq!(track.set(true, next + Duration::from_millis(310), true), 1.);
        assert!(track.flight.is_none());
    }

    #[test]
    fn active_pill_tracks_real_widths_and_reverses_without_teleporting() {
        let mut slide = Slide::default();
        let tab = |key, left, width| Position {
            key,
            bounds: Bounds::new(point(px(left), px(6.)), size(px(width), px(31.))),
        };
        let a = tab(0, 8., 70.);
        let b = tab(1, 82., 115.);
        let c = tab(2, 201., 89.);
        let start = Instant::now();
        assert_eq!(slide.update(Some(a), start, false), Some((a.bounds, 1.)));
        assert_eq!(slide.update(Some(c), start, false), Some((a.bounds, 0.)));
        let t = start + Duration::from_millis(65);
        let (mid, _) = slide.update(Some(c), t, false).unwrap();
        assert!(a.bounds.left() < mid.left() && mid.left() < c.bounds.left());
        assert_eq!(slide.update(Some(b), t, false).unwrap().0, mid);
        let end = t + Duration::from_millis(260);
        assert_eq!(slide.update(Some(b), end, false), Some((b.bounds, 1.)));
        assert!(slide.flight.is_none());
        let moved = tab(1, 35., 103.);
        assert_eq!(
            slide.update(Some(moved), end, false),
            Some((moved.bounds, 1.))
        );
        assert_eq!(slide.update(Some(c), end, true), Some((c.bounds, 1.)));
        assert!(slide.update(None, end, false).is_none());
    }

    #[gpui::test]
    fn switching_and_reduced_motion_keep_live_targets_and_skip_idle_work(
        cx: &mut gpui::TestAppContext,
    ) {
        let (view, cx) =
            cx.add_window_view(|_, cx| RtermxApp::new(ProfileStore::new_in_memory(), cx));
        cx.simulate_resize(size(px(1080.), px(650.)));
        let draw = |cx: &mut gpui::VisualTestContext| {
            cx.run_until_parked();
            cx.update(|w, cx| {
                let _ = w.draw(cx);
            });
        };
        draw(cx);
        let switch = |cx: &mut gpui::VisualTestContext, to: &'static str| {
            let center = cx.debug_bounds(to).unwrap().center();
            cx.simulate_click(center, gpui::Modifiers::none());
            draw(cx);
        };
        let moving = |cx: &mut gpui::VisualTestContext| {
            view.read_with(cx, |app, _| {
                let motion = &app.ui.motion;
                motion.frame.moving()
                    || motion.navigation.slide.get().flight.is_some()
                    || !motion.theme_settled()
            })
        };
        assert!(!moving(cx));
        switch(cx, "show-transfers");
        assert!(moving(cx));
        assert!(cx.debug_bounds("files-local-0").is_some());
        switch(cx, "show-connections");
        assert!(cx.debug_bounds("connection-search").is_some());
        cx.executor().advance_clock(Duration::from_millis(300));
        draw(cx);
        assert!(!moving(cx));
        switch(cx, "btn-theme");
        assert!(moving(cx));
        cx.update(|_, cx| cx.set_reduce_motion(true));
        draw(cx);
        assert!(!moving(cx));
        switch(cx, "show-transfers");
        assert!(!moving(cx));
        view.update(cx, |app, cx| {
            app.open_local_files_tab_async(LocalFs::new(env!("CARGO_MANIFEST_DIR")), cx)
        });
        draw(cx);
        switch(cx, "files-add-position");
        assert!(cx.debug_bounds("files-reveal").is_none());
        assert!(cx.debug_bounds("files-divider").is_some());
        assert!(!moving(cx));
        cx.update(|_, cx| cx.set_reduce_motion(false));
        switch(cx, "btn-terminals");
        switch(cx, "terminal-animations");
        switch(cx, "show-connections");
        assert!(!moving(cx));
        assert!(!view.read_with(cx, |app, _| app.settings().settings().terminal_animations));
    }
}
