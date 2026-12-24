use super::*;
use crate::app::{files::view::id, workspace::glass};
use gpui::{Animation, AnimationExt, Rgba};

struct Status {
    label: String,
    detail: String,
    progress: Progress,
    color: Rgba,
    icon: Icon,
}

impl TransferJob {
    fn status(&self, p: ThemePalette) -> Status {
        let progress = *self.progress.lock().unwrap_or_else(|err| err.into_inner());
        let bytes = format_bytes(progress.bytes);
        let speed = if progress.bytes_per_second > 0 {
            format!(" · {}/s", format_bytes(progress.bytes_per_second))
        } else {
            String::new()
        };
        let cancelled = self.cancel.load(Ordering::Acquire);
        let (label, detail, color, icon) = match &self.result {
            Some(Ok(done)) if done.last_route == Some(Route::Rename) => (
                "移动完成".into(),
                if done.files == 0 {
                    "1 个文件夹".into()
                } else {
                    format_bytes(done.bytes)
                },
                p.success,
                Icon::Check,
            ),
            Some(Ok(done)) => {
                let route = if self.moving {
                    "移动".to_owned()
                } else if done.direct > 0 && done.relayed > 0 {
                    format!("直传 {} · 中转 {}", done.direct, done.relayed)
                } else {
                    done.last_route.map_or("复制", Route::label).to_owned()
                };
                let count = if done.files == 0 {
                    "空目录".to_owned()
                } else {
                    format!("{} 个文件", done.files)
                };
                (
                    format!("{route}完成"),
                    format!("{count} · {}{speed}", format_bytes(done.bytes)),
                    p.success,
                    Icon::Check,
                )
            }
            Some(Err(error)) if cancelled && error.contains("传输已取消") => (
                "已取消".into(),
                format!("已传输 {bytes}{speed}"),
                p.warning,
                Icon::Stop,
            ),
            Some(Err(error)) if error.starts_with("目标已存在，未覆盖 ") => (
                "未覆盖".into(),
                "目标位置已有同名项目".into(),
                p.warning,
                Icon::Stop,
            ),
            Some(Err(error)) => ("失败".into(), error.clone(), p.danger, Icon::Stop),
            None if cancelled => ("正在取消".into(), bytes, p.warning, Icon::Stop),
            None => {
                let label = if self.moving {
                    "移动中"
                } else {
                    progress.route.label()
                };
                let detail = if progress.route == Route::Negotiating {
                    if progress.bytes > 0 {
                        format!("{bytes} · 协商中")
                    } else {
                        "正在准备…".to_owned()
                    }
                } else if progress.total == 0 {
                    format!("已传输 {bytes}{speed}")
                } else {
                    let percent =
                        (progress.bytes as f64 / progress.total as f64 * 100.).min(100.) as u32;
                    format!(
                        "{percent}% · {bytes} / {}{speed}",
                        format_bytes(progress.total)
                    )
                };
                (label.into(), detail, p.accent, Icon::Transfer)
            }
        };
        Status {
            label,
            detail,
            color,
            icon,
            progress,
        }
    }
}

fn progress_bar(progress: Progress, p: ThemePalette, animate: bool) -> gpui::Div {
    let unknown = progress.total == 0;
    let fraction = if unknown {
        0.25
    } else {
        (progress.bytes as f32 / progress.total as f32).clamp(0., 1.)
    };
    let fill = div()
        .relative()
        .h_full()
        .rounded_full()
        .bg(p.accent)
        .w(relative(fraction));
    let fill = if unknown && animate {
        fill.with_animation(
            "transfer-sweep",
            Animation::new(Duration::from_millis(1250))
                .repeat()
                .with_max_fps(30.),
            |s, t| s.left(relative(-0.25 + 1.25 * t)),
        )
        .into_any_element()
    } else {
        fill.into_any_element()
    };
    div()
        .w_full()
        .h(px(3.))
        .flex_shrink_0()
        .rounded_full()
        .overflow_hidden()
        .bg(p.text_muted.opacity(0.18))
        .child(fill)
}

impl RtermxApp {
    fn remove_transfer_records(&mut self, id: Option<u64>) {
        let keep = |job: &TransferJob| job.result.is_none() || id.is_some_and(|i| job.id != i);
        self.file_ui.history.retain(keep);
        self.file_ui.detached.retain(|_, job| keep(job));
        for browser in self.tabs.iter_mut().filter_map(WorkspaceTab::files_mut) {
            if browser.transfer.as_ref().is_some_and(|job| !keep(job)) {
                browser.transfer = None;
            }
        }
    }

    pub(in crate::app) fn has_running_transfer(&self) -> bool {
        self.running_transfers().next().is_some()
    }

    pub(in crate::app) fn transfer_list_button(
        &self,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let count = self.running_transfers().count();
        id("transfer-list-button")
            .h(px(29.))
            .min_w(px(29.))
            .px(px(6.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .gap(px(5.))
            .rounded(px(7.))
            .button_motion()
            .hover(move |s| s.bg(p.bg_elevated))
            .tooltip(hint("传输列表", p))
            .child(Icon::History.draw(
                17.,
                if count == 0 {
                    p.text_secondary
                } else {
                    p.accent
                },
            ))
            .when(count > 0, |s| {
                s.text_size(px(11.))
                    .text_color(p.accent)
                    .child(count.to_string())
            })
            .on_click(cx.listener(|app, event: &ClickEvent, _, cx| {
                app.show_transfer_list(event.position().x + px(14.));
                cx.notify();
            }))
            .into_any_element()
    }

    pub(in crate::app) fn transfer_list(
        &self,
        height: Pixels,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let history = &self.file_ui.history;
        let active = self.running_transfers().count();
        let head = div()
            .h(px(42.))
            .px(px(11.))
            .flex()
            .items_center()
            .gap(px(8.))
            .flex_shrink_0()
            .child(Icon::History.draw(16., p.text_secondary))
            .child(div().font_weight(FontWeight::SEMIBOLD).child("传输列表"))
            .when(active > 0, |s| {
                s.child(
                    div()
                        .text_color(p.accent)
                        .text_size(px(11.))
                        .child(format!("{active} 个进行中")),
                )
            })
            .child(div().flex_1())
            .when(!history.is_empty(), |s| {
                s.child(
                    id("transfer-history-clear")
                        .button_motion()
                        .px(px(7.))
                        .h(px(25.))
                        .rounded(px(6.))
                        .flex()
                        .items_center()
                        .text_size(px(12.))
                        .text_color(p.text_secondary)
                        .hover(move |s| s.bg(p.bg_elevated))
                        .child("清空记录")
                        .on_click(cx.listener(|app, _, _, cx| {
                            app.remove_transfer_records(None);
                            cx.notify();
                        })),
                )
            })
            .child(
                icon_button(
                    "transfer-list-close",
                    Icon::Close,
                    "关闭传输列表",
                    p,
                    cx.listener(|app, _, _, cx| {
                        app.restore_workspace_focus();
                        cx.notify();
                    }),
                )
                .size(px(23.)),
            );
        let mut list = id("transfer-list-scroll")
            .flex()
            .flex_col()
            .gap(px(5.))
            .pb(px(8.))
            .px(px(8.))
            .max_h(height - px(46.))
            .min_h(px(0.))
            .overflow_y_scroll()
            .on_scroll(cx.listener(|_, _, _, cx| cx.stop_propagation()));
        if active == 0 && history.is_empty() {
            list = list.child(
                id("transfer-list-empty")
                    .h(px(74.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(p.text_muted)
                    .child("暂无传输记录"),
            );
        }
        for job in self.running_transfers().chain(history.iter()) {
            let status = job.status(p);
            let key = job.id;
            let running = job.result.is_none();
            let token = job.cancel.clone();
            let progress = status.progress;
            let time = job
                .finished
                .map(|t| t.format("%H:%M:%S").to_string())
                .unwrap_or_else(|| {
                    if progress.items > 1 {
                        format!("{}/{} 项", progress.item, progress.items)
                    } else {
                        String::new()
                    }
                });
            let mut row = id(format!("transfer-job-{key}"))
                .flex()
                .flex_col()
                .flex_shrink_0()
                .p(px(10.))
                .rounded(px(8.))
                .gap(px(4.))
                .bg(p.text_primary.opacity(0.04))
                .text_size(px(12.))
                .text_color(p.text_secondary)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(7.))
                        .child(status.icon.draw(15., status.color))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .text_color(p.text_primary)
                                .truncate()
                                .text_ellipsis_middle()
                                .child(job.name.clone()),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(p.text_muted)
                                .child(time),
                        )
                        .child(
                            icon_button(
                                format!("transfer-action-{key}"),
                                if running { Icon::Stop } else { Icon::Close },
                                if running {
                                    "取消传输"
                                } else {
                                    "移除此记录"
                                },
                                p,
                                cx.listener(move |app, _, _, cx| {
                                    if running {
                                        token.store(true, Ordering::Release);
                                    } else {
                                        app.remove_transfer_records(Some(key));
                                    }
                                    cx.notify();
                                }),
                            )
                            .size(px(20.)),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(7.))
                        .text_size(px(11.))
                        .text_color(p.text_muted)
                        .child(
                            div()
                                .min_w(px(0.))
                                .truncate()
                                .text_ellipsis_middle()
                                .child(job.source.clone()),
                        )
                        .child(Icon::ArrowRight.draw(13., p.text_muted))
                        .child(
                            div()
                                .min_w(px(0.))
                                .truncate()
                                .text_ellipsis_middle()
                                .child(job.destination.clone()),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(9.))
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_color(status.color)
                                .child(status.label),
                        )
                        .child(
                            id(format!("transfer-detail-{key}-list"))
                                .min_w(px(0.))
                                .flex_1()
                                .truncate()
                                .tooltip(hint(status.detail.clone(), p))
                                .child(status.detail),
                        ),
                );
            if running {
                row = row.child(progress_bar(progress, p, self.motion_enabled(cx)));
            }
            list = list.child(row);
        }
        id("transfer-list")
            .flex()
            .flex_col()
            .min_h(px(0.))
            .child(head)
            .child(list)
            .into_any_element()
    }

    pub(in crate::app::files) fn render_transfer(
        &self,
        job: &TransferJob,
        detached: Option<u64>,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let status = job.status(p);
        let running = job.result.is_none();
        let key = job.id;
        let token = job.cancel.clone();
        let selector =
            |base: &str| detached.map_or_else(|| base.to_owned(), |n| format!("{base}-{n}"));
        let progress = status.progress;
        let title = if running && progress.items > 1 {
            format!("{}/{} · {}", progress.item, progress.items, job.name)
        } else {
            job.name.clone()
        };
        let mut bar = glass::surface(
            id(selector("files-transfer-status"))
                .occlude()
                .flex_shrink_0()
                .w_full()
                .max_w(px(560.))
                .min_w(px(0.))
                .flex()
                .flex_col()
                .overflow_hidden(),
            p,
            true,
            0.28,
        );
        if running {
            bar = bar.child(
                div()
                    .absolute()
                    .left(px(22.))
                    .right(px(22.))
                    .bottom(px(2.))
                    .child(progress_bar(progress, p, self.motion_enabled(cx))),
            );
        }
        bar.child(
            div()
                .h(px(38.))
                .flex()
                .items_center()
                .px(px(12.))
                .gap(px(9.))
                .text_size(px(12.))
                .child(
                    id(selector("transfer-show"))
                        .min_w(px(0.))
                        .flex_1()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .cursor_pointer()
                        .child(status.icon.draw(16., status.color))
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_color(status.color)
                                .child(status.label),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .truncate()
                                .text_ellipsis_middle()
                                .child(title),
                        )
                        .child(
                            id(selector("transfer-detail"))
                                .max_w(relative(0.62))
                                .truncate()
                                .tooltip(hint(status.detail.clone(), p))
                                .text_color(p.text_secondary)
                                .child(status.detail),
                        )
                        .on_click(cx.listener(|app, _, window, cx| {
                            app.show_transfer_list(window.viewport_size().width - px(10.));
                            cx.notify();
                        })),
                )
                .child(icon_button(
                    selector("transfer-dismiss"),
                    if running { Icon::Stop } else { Icon::Close },
                    if running {
                        "取消传输"
                    } else {
                        "关闭提示"
                    },
                    p,
                    cx.listener(move |app, _, _, cx| {
                        if running {
                            token.store(true, Ordering::Release);
                        } else if let Some(tab) = detached {
                            app.file_ui.detached.remove(&tab);
                        } else if let Some(b) =
                            app.active_tab_mut().and_then(WorkspaceTab::files_mut)
                            && b.transfer.as_ref().is_some_and(|j| j.id == key)
                        {
                            b.transfer = None;
                        }
                        cx.notify();
                    }),
                )),
        )
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Modifiers, TestAppContext, VisualTestContext, point, size};

    #[gpui::test]
    fn bounded_history_scroll_clear_and_cancel_keep_the_running_job_separate(
        cx: &mut TestAppContext,
    ) {
        let (view, cx) =
            cx.add_window_view(|_, cx| RtermxApp::new(ProfileStore::new_in_memory(), cx));
        cx.simulate_resize(size(px(500.), px(360.)));
        let cancel = Arc::new(AtomicBool::new(false));
        let job = TransferJob {
            id: 42,
            source: "本地  Downloads".into(),
            destination: "归档  /test".into(),
            name: "测试文件.zip".into(),
            moving: false,
            started: Instant::now(),
            finished: None,
            progress: Arc::new(Mutex::new(Progress {
                route: Route::Upload,
                bytes: 4096,
                total: 10240,
                item: 1,
                items: 3,
                bytes_per_second: 2048,
            })),
            cancel: cancel.clone(),
            result: None,
        };
        view.update(cx, |app, cx| {
            let status = job.status(ThemePalette::dark());
            assert!(status.detail.contains("40%") && status.detail.contains("2.0 KB/s"));
            app.enter_transfers();
            app.active_tab_mut().unwrap().files_mut().unwrap().transfer = Some(job.clone());
            for i in 1..=40 {
                let mut done = job.clone();
                done.id = i;
                done.finished = Some(Local::now());
                done.result = Some(Ok(transfer::Summary::default()));
                app.file_ui.record(done);
            }
            assert_eq!(app.file_ui.history.len(), 32);
            assert_eq!(app.file_ui.history.back().unwrap().id, 9);
            cx.notify();
        });
        cx.run_until_parked();
        let click = |cx: &mut VisualTestContext, key| {
            let pos = cx.debug_bounds(key).unwrap().center();
            cx.simulate_click(pos, Modifiers::none());
            cx.run_until_parked();
        };
        click(cx, "transfer-list-button");
        let list = cx.debug_bounds("transfer-list-scroll").unwrap();
        assert!(list.left() >= px(0.) && list.right() <= px(500.) && list.bottom() <= px(360.));
        assert!(cx.debug_bounds("files-transfer-status").is_none());
        let first = cx.debug_bounds("transfer-job-42").unwrap();
        assert!(first.top() < cx.debug_bounds("transfer-job-40").unwrap().top());
        cx.simulate_event(gpui::ScrollEvent {
            position: list.center(),
            delta: gpui::ScrollDelta::Lines(point(0., -4.)),
            ..Default::default()
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("transfer-job-42").unwrap().top() < first.top());
        click(cx, "transfer-history-clear");
        assert!(cx.debug_bounds("transfer-job-40").is_none());
        assert!(!cancel.load(Ordering::Acquire));
        click(cx, "transfer-action-42");
        assert!(cancel.load(Ordering::Acquire));
        click(cx, "transfer-list-close");
        assert!(cx.debug_bounds("files-transfer-status").is_some());
    }
}
