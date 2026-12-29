//! Mark only actual caption regions as non-client. GPUI maps these to
//! HTCAPTION, HTMINBUTTON, HTMAXBUTTON and HTCLOSE on Windows, including
//! double-click, native resizing, the snap menu, and press-cancel semantics.
use super::*;
use gpui::{WindowControlArea, rgb, svg};

pub(super) const WIDTH: f32 = 138.;

macro_rules! line {
    ($path:literal) => { concat!(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" stroke="black" stroke-width="1" fill="none"><path d=""#, $path,r#""/></svg>"#) };
}

pub(super) fn controls(p: ThemePalette, maximized: bool) -> impl IntoElement {
    let maximize = if maximized {
        line!("M5.5 5.5v-2h7v7h-2m-7-5h7v7h-7z")
    } else {
        line!("M3.5 3.5h9v9h-9z")
    };
    let buttons = [
        (
            "window-minimize",
            WindowControlArea::Min,
            line!("M3 8.5h10"),
        ),
        ("window-maximize", WindowControlArea::Max, maximize),
        (
            "window-close",
            WindowControlArea::Close,
            line!("M3.25 3.25l9.5 9.5m0-9.5-9.5 9.5"),
        ),
    ];
    div()
        .id("window-controls")
        .debug_selector(|| "window-controls".into())
        .flex()
        .items_center()
        .h_full()
        .w(px(WIDTH))
        .flex_shrink_0()
        .children(buttons.into_iter().map(move |(id, area, path)| {
            let close = area == WindowControlArea::Close;
            div()
                .id(id)
                .group(id)
                .debug_selector(move || id.into())
                .w(px(WIDTH / 3.))
                .h_full()
                .flex()
                .flex_shrink_0()
                .items_center()
                .justify_center()
                .window_control_area(area)
                .hover(move |s| {
                    if close {
                        s.bg(rgb(0xc42b1c))
                    } else {
                        s.bg(p.text_primary.opacity(0.08))
                    }
                })
                .child(
                    svg()
                        .data(path.as_bytes())
                        .size(px(16.))
                        .flex_shrink_0()
                        .text_color(p.text_secondary)
                        .group_hover(id, move |s| {
                            if close {
                                s.text_color(rgb(0xffffff))
                            } else {
                                s.text_color(p.text_primary)
                            }
                        }),
                )
        }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[gpui::test]
    fn windows_uses_one_caption_without_covering_sessions_or_navigation(
        cx: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = cx.add_window_view(|w, cx| {
            let mut app = RiftApp::new(ProfileStore::with_starter_profiles(), cx);
            app.ui.windows_caption = true;
            app.ui.unified_titlebar = false;
            w.focus(&app.focus_handle, cx);
            app
        });
        for count in [0, 1, 14] {
            view.update(cx, |app, cx| {
                while app.tabs.len() < count {
                    let id = app.alloc_tab_id();
                    app.tabs.push(WorkspaceTab::new_session(id, None));
                }
                cx.notify();
            });
            for width in [500., 640., 800., 1200., 1470.] {
                cx.simulate_resize(gpui::size(px(width), px(610.)));
                cx.run_until_parked();
                let bar = cx.debug_bounds("workspace-titlebar").unwrap();
                let zoom = cx.debug_bounds("window-maximize").unwrap();
                let minimize = cx.debug_bounds("window-minimize").unwrap();
                let close = cx.debug_bounds("window-close").unwrap();
                let drag = cx.debug_bounds("titlebar-drag-area").unwrap();
                let plus = cx.debug_bounds("btn-new-session").unwrap();
                let nav = cx.debug_bounds("show-connections").unwrap();
                assert!(nav.left() < px(18.) && nav.center().y == zoom.center().y);
                assert!(bar.top() == px(0.) && bar.size.height == px(BAR));
                assert!(
                    plus.right() <= drag.left()
                        && drag.size.width >= px(18.)
                        && drag.right() <= minimize.left()
                );
                assert_eq!(close.right(), bar.right());
                assert_eq!(minimize.right(), zoom.left());
                assert_eq!(zoom.right(), close.left());
                assert_eq!(close.size.height, bar.size.height);
                if count > 0 {
                    let sessions = cx.debug_bounds("workspace-tabs").unwrap();
                    assert!(sessions.right() <= plus.left() && sessions.size.width >= px(64.));
                }
            }
        }
    }
}
