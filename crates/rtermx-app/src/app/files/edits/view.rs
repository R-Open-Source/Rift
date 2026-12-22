use super::*;
use crate::app::files::view::id;
use gpui::Rgba;

impl Phase {
    fn indicator(&self, p: ThemePalette) -> (&'static str, &'static str, Rgba) {
        match self {
            Phase::Watching => ("watching", "自动回传", p.success),
            Phase::Synced(_) => ("synced", "已同步", p.success),
            Phase::Uploading => ("uploading", "回传中", p.accent),
            Phase::Settling => ("pending", "待回传", p.accent),
            Phase::Failed(_) => ("failed", "回传失败", p.danger),
            Phase::Conflict(_) => ("conflict", "版本冲突", p.danger),
            Phase::Offline(_) => ("offline", "同步暂停", p.warning),
            Phase::Connecting => ("connecting", "恢复中", p.accent),
        }
    }
}

impl RtermxApp {
    pub(in crate::app) fn remote_edit_status(
        &self,
        p: ThemePalette,
    ) -> Option<(&'static str, &'static str, Rgba, usize)> {
        let rows = &self.file_ui.edits.rows;
        let phase = rows
            .values()
            .map(|e| &e.phase)
            .max_by_key(|phase| match phase {
                Phase::Conflict(_) => 5,
                Phase::Failed(_) => 4,
                Phase::Offline(_) => 3,
                Phase::Uploading | Phase::Settling | Phase::Connecting => 2,
                Phase::Synced(_) => 1,
                Phase::Watching => 0,
            })?;
        let (key, label, color) = phase.indicator(p);
        Some((key, label, color, rows.len()))
    }

    pub(in crate::app) fn edit_list(&self, p: ThemePalette, cx: &mut Context<Self>) -> AnyElement {
        let mut rows = id("remote-edit-list")
            .flex()
            .flex_col()
            .gap(px(6.))
            .p(px(6.))
            .child(
                div()
                    .h(px(34.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .px(px(8.))
                    .gap(px(8.))
                    .child(Icon::Edit.draw(16., p.accent))
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("远程编辑"))
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_color(p.text_muted)
                            .text_size(px(11.5))
                            .child("本地保存后自动回传"),
                    ),
            );
        for (&n, edit) in self.file_ui.edits.rows.iter().rev() {
            let (key, label, color) = edit.phase.indicator(p);
            let host = edit
                .profile
                .as_ref()
                .map(|pr| pr.name.as_str())
                .unwrap_or("SSH");
            let name = edit.remote.rsplit('/').next().unwrap_or(&edit.remote);
            let location = format!("{}  ·  {}", host, edit.remote);
            let button = |action: &str, caption: &'static str, fg: Rgba| {
                id(format!("edit-{action}-{n}"))
                    .flex_shrink_0()
                    .button_motion()
                    .py(px(3.))
                    .px(px(7.))
                    .rounded(px(5.))
                    .text_size(px(12.))
                    .text_color(fg)
                    .hover(move |s| s.bg(p.bg_elevated))
                    .child(caption)
            };
            let mut row = id(format!("remote-edit-{n}"))
                .flex()
                .flex_col()
                .flex_shrink_0()
                .bg(p.bg_surface_alt)
                .rounded(px(7.))
                .gap(px(4.))
                .p(px(10.))
                .child(
                    div()
                        .flex()
                        .gap(px(7.))
                        .items_center()
                        .child(Icon::File.draw(16., p.accent))
                        .child(
                            id(format!("edit-name-{n}"))
                                .min_w(px(0.))
                                .flex_1()
                                .truncate()
                                .text_ellipsis_middle()
                                .tooltip(hint(name.to_owned(), p))
                                .font_weight(FontWeight::MEDIUM)
                                .child(name.to_owned()),
                        )
                        .child(
                            id(format!("edit-{key}-{n}"))
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .gap(px(5.))
                                .text_size(px(11.5))
                                .text_color(color)
                                .child(dot(color))
                                .child(label),
                        ),
                )
                .child(
                    id(format!("edit-location-{n}"))
                        .text_size(px(11.5))
                        .text_color(p.text_secondary)
                        .truncate()
                        .text_ellipsis_middle()
                        .tooltip(hint(location.clone(), p))
                        .child(location),
                );
            let confirming = self.file_ui.edits.confirming == Some(n);
            let detail = match &edit.phase {
                Phase::Synced(time) => Some(format!("最近回传  {time}")),
                Phase::Conflict(_) if confirming => {
                    Some("确定用本地内容覆盖刚才检测到的远端版本？".into())
                }
                Phase::Conflict(_) => Some("远端文件已被修改，已保留两个版本并暂停回传。".into()),
                Phase::Failed(error) | Phase::Offline(error) => Some(error.clone()),
                _ => None,
            };
            if let Some(detail) = detail {
                row = row.child(
                    div()
                        .text_color(if matches!(edit.phase, Phase::Synced(_)) {
                            p.text_muted
                        } else {
                            color
                        })
                        .text_size(px(11.5))
                        .line_height(px(17.))
                        .child(detail),
                );
            }
            let mut controls = div().flex().items_center().gap(px(3.)).mt(px(3.));
            if let Phase::Conflict(revision) = edit.phase
                && confirming
            {
                controls = controls
                    .child(div().flex_1())
                    .child(
                        button("cancel", "取消", p.text_secondary).on_click(cx.listener(
                            |app, _, _, cx| {
                                app.clear_edit_confirm();
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        button("confirm", "确认覆盖", p.danger).on_click(cx.listener(
                            move |app, _, _, cx| {
                                app.clear_edit_confirm();
                                if let Some(row) = app.file_ui.edits.rows.get_mut(&n)
                                    && row.phase == Phase::Conflict(revision)
                                {
                                    row.replace = Some(revision);
                                    row.failures = 0;
                                    row.set_phase(Phase::Settling, cx);
                                }
                            },
                        )),
                    );
            } else {
                let local = edit.local.clone();
                let folder = edit.local.parent().unwrap().to_owned();
                controls = controls
                    .child(button("open", "继续编辑", p.accent).on_click(cx.listener(
                        move |app, _, _, cx| {
                            app.restore_workspace_focus();
                            cx.open_with_system(&local);
                            cx.notify();
                        },
                    )))
                    .child(
                        button("folder", "本地位置", p.text_secondary)
                            .tooltip(hint(edit.local.display().to_string(), p))
                            .on_click(cx.listener(move |_, _, _, cx| cx.open_with_system(&folder))),
                    )
                    .child(div().flex_1());
                match &edit.phase {
                    Phase::Offline(_) | Phase::Failed(_) => {
                        let label = if matches!(edit.phase, Phase::Offline(_)) {
                            "恢复回传"
                        } else {
                            "重试"
                        };
                        controls = controls.child(
                            button("retry", label, p.accent)
                                .on_click(cx.listener(move |app, _, _, cx| app.retry_edit(n, cx))),
                        );
                    }
                    Phase::Conflict(_) => {
                        controls =
                            controls.child(button("overwrite", "用本地覆盖", p.warning).on_click(
                                cx.listener(move |app, _, _, cx| {
                                    app.file_ui.edits.confirming = Some(n);
                                    cx.notify();
                                }),
                            ));
                    }
                    _ => (),
                }
                if !matches!(edit.phase, Phase::Uploading | Phase::Connecting) {
                    controls = controls.child(
                        button("stop", "停止", p.text_secondary)
                            .tooltip(hint("停止自动回传，保留本地副本", p))
                            .on_click(cx.listener(move |app, _, _, cx| app.stop_edit(n, cx))),
                    );
                }
            }
            rows = rows.child(row.child(controls));
        }
        rows.into_any_element()
    }
}
