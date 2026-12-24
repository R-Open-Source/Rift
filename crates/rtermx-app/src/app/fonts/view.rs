use super::*;
use gpui::{ExternalPaths, MouseDownEvent, uniform_list};

impl RtermxApp {
    pub(in crate::app) fn preview_family(&self) -> &str {
        if self.focused_target == FocusedTarget::FontSearch
            && let Some(name) = self.fonts.candidate()
        {
            return name;
        }
        &self.resolved_terminal_font
    }

    pub(in crate::app) fn render_font_picker(
        &self,
        preview: impl IntoElement,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let open = self.focused_target == FocusedTarget::FontSearch;
        let busy = self.fonts.busy;
        let menu = div()
            .id("terminal-font-picker")
            .debug_selector(|| "terminal-font-picker".into())
            .flex()
            .items_center()
            .gap(px(9.))
            .h(px(32.))
            .px(px(11.))
            .min_w(px(0.))
            .max_w(px(300.))
            .rounded(px(7.))
            .bg(p.bg_surface_alt)
            .text_color(if open { p.accent } else { p.text_primary })
            .hover(move |s| s.bg(p.bg_elevated))
            .button_motion()
            .child(
                div()
                    .min_w(px(0.))
                    .truncate()
                    .child(self.resolved_terminal_font.clone()),
            )
            .child(if open { Icon::Up } else { Icon::Down }.draw(14., p.text_secondary))
            .on_click(cx.listener(|app, _, window, cx| {
                if app.focused_target == FocusedTarget::FontSearch {
                    app.focused_target = FocusedTarget::None;
                    cx.notify();
                } else {
                    app.open_font_picker(window, cx);
                }
            }));
        let import = div()
            .id("font-import")
            .debug_selector(|| "font-import".into())
            .h(px(32.))
            .px(px(10.))
            .rounded(px(7.))
            .border_1()
            .border_color(p.border)
            .text_size(px(12.))
            .text_color(p.text_secondary)
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(5.))
            .child(Icon::Plus.draw(14., p.text_secondary))
            .child(if busy { "载入中…" } else { "导入字体" })
            .when(!busy, |s| {
                s.button_motion()
                    .hover(move |s| s.bg(p.bg_surface_alt))
                    .on_click(cx.listener(|app, _, _, cx| app.choose_font_files(cx)))
            });
        div()
            .id("terminal-font-library")
            .debug_selector(|| "terminal-font-library".into())
            .mt(px(8.))
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap(px(8.))
            .rounded(px(9.))
            .drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(p.accent_soft))
            .on_drop(cx.listener(|app, paths: &ExternalPaths, _, cx| {
                app.font_job(Job::Import(paths.paths().to_vec()), cx);
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(14.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child("终端字体"),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .justify_end()
                            .child(menu),
                    )
                    .child(import),
            )
            .when_some(self.fonts.error.as_ref(), |s, error| {
                s.child(
                    div()
                        .text_size(px(12.))
                        .text_color(p.danger)
                        .child(error.clone()),
                )
            })
            .when(open, |s| {
                s.on_mouse_down_out(cx.listener(|app, _: &MouseDownEvent, _, cx| {
                    if app.focused_target == FocusedTarget::FontSearch {
                        app.focused_target = FocusedTarget::None;
                        cx.notify();
                    }
                }))
                .child(self.font_options(p, cx))
            })
            .child(preview)
    }

    fn font_options(&self, p: ThemePalette, cx: &mut Context<Self>) -> gpui::Div {
        let entries = self.fonts.matching();
        let count = entries.len();
        let mut search = div()
            .flex()
            .items_center()
            .gap(px(5.))
            .h(px(39.))
            .px(px(7.))
            .child(Icon::Search.draw(15., p.text_secondary))
            .child(self.render_row_input_box(
                "font-search",
                FocusedTarget::FontSearch,
                &self.fonts.query,
                &format!("搜索字体 · {count}"),
                p,
                cx,
            ));
        for (scope, id, label) in [
            (Filter::All, "fonts-all", "全部"),
            (Filter::Recommended, "fonts-recommended", "推荐"),
            (Filter::Custom, "fonts-custom", "已导入"),
        ] {
            let active = self.fonts.scope == scope;
            search = search.child(
                div()
                    .id(id)
                    .debug_selector(move || id.into())
                    .button_motion()
                    .flex_shrink_0()
                    .rounded(px(6.))
                    .px(px(9.))
                    .h(px(25.))
                    .flex()
                    .items_center()
                    .text_size(px(12.))
                    .text_color(if active { p.accent } else { p.text_secondary })
                    .when(active, |s| s.bg(p.accent_soft))
                    .when(!active, |s| s.hover(move |s| s.bg(p.bg_surface_alt)))
                    .child(label)
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.fonts.scope = scope;
                        app.fonts.reset_search();
                        cx.notify();
                    })),
            );
        }
        let base = div()
            .rounded(px(9.))
            .bg(p.bg_surface)
            .border_1()
            .border_color(p.border_focus)
            .p(px(4.))
            .flex()
            .flex_col()
            .flex_shrink_0()
            .on_scroll(cx.listener(|_, _, _, cx| cx.stop_propagation()))
            .child(search);
        if count == 0 {
            return base.child(
                div()
                    .h(px(64.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(p.text_muted)
                    .text_size(px(12.))
                    .child(
                        if self.fonts.scope == Filter::Custom && self.fonts.query.is_empty() {
                            "拖入 TTF 或 OTF 字体文件"
                        } else {
                            "未找到匹配的字体"
                        },
                    ),
            );
        }
        base.child(
            uniform_list(
                "terminal-font-list",
                count,
                cx.processor(move |app, range: std::ops::Range<usize>, _, cx| {
                    range
                        .filter_map(|i| {
                            let f = app.fonts.families.get(*entries.get(i)?)?;
                            let selected = f.name == app.resolved_terminal_font;
                            let highlighted = app.fonts.cursor == i;
                            let name = f.name.clone();
                            let selector = format!("font-{}", f.name);
                            let row = div()
                                .id(SharedString::from(selector.clone()))
                                .debug_selector(move || selector)
                                .flex_1()
                                .min_w(px(0.))
                                .flex()
                                .items_center()
                                .gap(px(9.))
                                .px(px(8.))
                                .h(px(33.))
                                .button_motion()
                                .child(
                                    div().w(px(16.)).flex_shrink_0().when(selected, |s| {
                                        s.child(Icon::Check.draw(14., p.accent))
                                    }),
                                )
                                .child(div().min_w(px(0.)).flex_1().truncate().child(name.clone()))
                                .when(f.custom || f.bundled, |s| {
                                    s.child(
                                        div()
                                            .flex_shrink_0()
                                            .text_size(px(11.))
                                            .text_color(p.text_muted)
                                            .child(if f.custom { "已导入" } else { "内置" }),
                                    )
                                })
                                .child(
                                    div()
                                        .w(px(112.))
                                        .truncate()
                                        .text_color(p.text_secondary)
                                        .font_family(name.clone())
                                        .child("Aa 0O 1l {} 中"),
                                )
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    app.apply_terminal_font(name.clone());
                                    cx.notify();
                                }));
                            let family = f.name.clone();
                            Some(
                                div()
                                    .h(px(34.))
                                    .w_full()
                                    .flex()
                                    .items_center()
                                    .rounded(px(6.))
                                    .when(highlighted, |s| s.bg(p.accent_soft))
                                    .when(!highlighted, |s| {
                                        s.hover(move |s| s.bg(p.bg_surface_alt))
                                    })
                                    .child(row)
                                    .when(!f.custom || app.fonts.busy, |s| {
                                        s.child(div().w(px(28.)).flex_shrink_0())
                                    })
                                    .when(f.custom && !app.fonts.busy, |s| {
                                        s.child(icon_button(
                                            format!("remove-font-{i}"),
                                            Icon::Trash,
                                            "从 rTermX 移除字体副本",
                                            p,
                                            cx.listener(move |app, _, _, cx| {
                                                app.font_job(Job::Remove(family.clone()), cx)
                                            }),
                                        ))
                                    })
                                    .into_any_element(),
                            )
                        })
                        .collect::<Vec<_>>()
                }),
            )
            .h(px(34. * count.min(4) as f32))
            .w_full()
            .track_scroll(&self.fonts.scroll),
        )
    }
}
