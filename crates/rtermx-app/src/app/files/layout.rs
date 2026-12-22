//! The file destination keeps its identity while the other side is added,
//! closed or resized. Hidden positions have no directory to read.
use super::view::id;
use super::*;
use crate::app::workspace::glass::{TOOL_BOTTOM, TOOL_RIGHT, TOOL_SIZE};
use std::time::Instant;

#[derive(Clone, Copy)]
pub(super) struct Reveal {
    pub(super) tab: u64,
    pub(super) side: Side,
    start: Instant,
}

impl Reveal {
    fn progress(self, now: Instant, reduced: bool) -> f32 {
        if reduced {
            return 1.;
        }
        let t = (now.saturating_duration_since(self.start).as_secs_f32() / 0.34).min(1.);
        1. - (1. - t).powi(3) * (1. + 2. * t)
    }
}

impl RtermxApp {
    fn file_positions(&self) -> [bool; 2] {
        let Some(tab) = self.active_tab().filter(|t| t.is_transfer()) else {
            return [false, false];
        };
        let files = tab.files().expect("file workspace");
        [LEFT, RIGHT].map(|side| {
            let pane = &files.panes[side];
            !pane.choose_server
                || pane.loading.is_some()
                || pane.last_error.is_some()
                || (side == RIGHT && matches!(tab.kind, TabKind::RemoteProfile { .. }))
                || self
                    .file_ui
                    .reveal
                    .is_some_and(|r| r.tab == tab.id && r.side == side)
        })
    }

    pub(super) fn single_file_side(&self) -> Option<Side> {
        match self.file_positions() {
            [true, true] => None,
            [false, true] => Some(RIGHT),
            _ => Some(LEFT),
        }
    }

    pub(in crate::app) fn can_add_position(&self) -> bool {
        matches!(self.file_positions(), [true, false] | [false, true])
    }

    pub(in crate::app) fn add_position(&mut self, cx: &mut Context<Self>) {
        if !self.can_add_position() {
            return;
        }
        let side = 1 - self.single_file_side().unwrap();
        let tab = self.active_tab_mut().unwrap();
        tab.files_mut().unwrap().active = side;
        self.file_ui.reveal = Some(Reveal {
            tab: tab.id,
            side,
            start: cx.background_executor().now(),
        });
        self.restore_workspace_focus();
        cx.notify();
    }

    pub(super) fn close_file_side(&mut self, side: Side, cx: &mut Context<Self>) {
        let Some(index) = self
            .transfer_index()
            .filter(|i| self.active_tab == Some(*i))
        else {
            return;
        };
        let tab = &self.tabs[index];
        if tab.files().is_some_and(FileBrowser::transferring) {
            return;
        }
        self.reset_file_side(tab.id, side);
        self.file_ui.reveal = None;
        let tab = &mut self.tabs[index];
        if side == RIGHT {
            tab.dismiss_storage_request();
        }
        let browser = tab.files_mut().unwrap();
        let old = std::mem::replace(&mut browser.panes[side], FilePane::empty());
        browser.panes[side].generation = old.generation + 1;
        browser.transfer = None;
        browser.active = 1 - side;
        let other = browser.current();
        let loading = other.loading.clone();
        if other.choose_server
            && loading.is_none()
            && other.last_error.is_none()
            && !matches!(tab.kind, TabKind::RemoteProfile { .. })
        {
            tab.files_mut().unwrap().active = LEFT;
        }
        tab.loading = loading;
        if matches!(tab.kind, TabKind::FileBrowser { .. }) {
            tab.source_profile = tab.single_storage_profile().cloned();
            tab.title = tab
                .source_profile
                .as_ref()
                .map_or_else(|| "文件传输".into(), |p| p.name.clone());
        }
        cx.background_executor()
            .spawn(async move { drop(old) })
            .detach();
        self.select_tab(index);
        cx.notify();
    }

    pub(in crate::app) fn render_files(
        &self,
        browser: &FileBrowser,
        width: f32,
        height: f32,
        window: &Window,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut layout = div()
            .size_full()
            .relative()
            .overflow_hidden()
            .flex()
            .flex_row();
        let mut divider = 0.;
        let render =
            |side, w, cx: &mut Context<Self>| self.render_file_pane(browser, side, w, false, p, cx);
        let left =
            (browser.split * width).clamp(width.min(410.) / 2., width - width.min(410.) / 2.);
        if let Some(side) = self.single_file_side() {
            layout = layout.child(render(side, width, cx));
            if self.can_add_position() && !cx.has_active_drag() && !self.file_ui.sweeping() {
                layout = layout.child(self.add_position_button(p, window, cx));
            }
        } else if let Some(reveal) = self
            .file_ui
            .reveal
            .filter(|r| self.active_tab().is_some_and(|tab| tab.id == r.tab))
            && let t = reveal.progress(cx.background_executor().now(), !self.motion_enabled(cx))
            && t < 1.
        {
            window.request_animation_frame();
            let side = reveal.side;
            let target_w = if side == LEFT { left } else { width - left };
            let target_right = if side == LEFT { width - left } else { 0. };
            let w = TOOL_SIZE + (target_w - TOOL_SIZE) * t;
            let h = TOOL_SIZE + (height - TOOL_SIZE) * t;
            // Grow out of the circular button. The existing list only yields
            // space as the new surface settles. Its scroll handle stays live.
            let shift = t * t * (3. - 2. * t);
            let old_width = width - target_w * shift;
            let x = if side == LEFT { width - old_width } else { 0. };
            let alpha = ((t - 0.30) / 0.60).clamp(0., 1.);
            let r = TOOL_SIZE * 0.5 * (1. - t) + 42. * t * (1. - t);
            layout = layout
                .bg(self.pane_tint(p.bg_window))
                .child(
                    div()
                        .absolute()
                        .left(px(x))
                        .w(px(old_width))
                        .h_full()
                        .child(render(1 - side, old_width, cx)),
                )
                .child(
                    id("files-reveal")
                        .absolute()
                        .right(px(TOOL_RIGHT * (1. - t) + target_right * t))
                        .bottom(px(TOOL_BOTTOM * (1. - t)))
                        .w(px(w))
                        .h(px(h))
                        .overflow_hidden()
                        .rounded(px(r))
                        .border_1()
                        .border_color(p.text_primary.opacity(0.22 * (1. - t)))
                        .bg(gpui::linear_gradient(
                            157.,
                            gpui::linear_color_stop(
                                p.bg_elevated.blend(p.text_primary.opacity(0.10 * (1. - t))),
                                0.,
                            ),
                            gpui::linear_color_stop(p.bg_window, 1.),
                        ))
                        .shadow_lg()
                        .occlude()
                        .child(
                            div()
                                .absolute()
                                .inset_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .opacity(1. - alpha)
                                .child(Icon::Plus.draw(16., p.text_secondary)),
                        )
                        .child(
                            div()
                                .absolute()
                                .top_0()
                                .left_0()
                                .w(px(target_w))
                                .h(px(height))
                                .opacity(alpha)
                                .child(render(side, target_w, cx)),
                        ),
                );
        } else {
            divider = left;
            for (side, w) in [(LEFT, left), (RIGHT, width - left)] {
                layout = layout.child(
                    div()
                        .w(px(w))
                        .h_full()
                        .flex_shrink_0()
                        .child(render(side, w, cx)),
                );
            }
        }
        let workspace = self.split_surface(layout, width, divider, false, p, cx);
        self.with_transfer_bar(workspace, browser, p, cx)
    }
}
