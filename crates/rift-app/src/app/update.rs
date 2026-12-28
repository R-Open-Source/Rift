//! A single updater shared by the settings view and the floating gear.
//! Opening or closing a tab does not start, cancel or install an update.
use super::*;
use rift_desktop::update::{Check, InstalledUpdate, Launch, Progress, Update, Updater, VERSION};
use std::time::Instant;

enum State {
    Idle,
    Checking,
    Current(&'static str),
    Available(Update),
    Downloading(Update, Arc<Progress>),
    Installed(Arc<InstalledUpdate>, String),
    Applying(&'static str),
    Failed(String),
}

pub(super) struct Updates {
    client: Updater,
    state: State,
    last_check: Option<Instant>,
    running_build: Option<String>,
    // Development bundles can expose a staged package alongside GitHub results.
    local: Option<Update>,
}

fn build_time(stamp: u64) -> Option<String> {
    let date = chrono::DateTime::from_timestamp_micros(i64::try_from(stamp).ok()?)?;
    Some(
        date.with_timezone(&chrono::Local)
            .format("%m/%d %H:%M:%S")
            .to_string(),
    )
}

impl Updates {
    pub(super) fn new() -> Self {
        Self {
            client: Updater::current(),
            state: State::Idle,
            last_check: None,
            running_build: None,
            local: None,
        }
    }

    pub(super) fn badge(&self) -> bool {
        matches!(self.state, State::Available(_) | State::Installed(..))
            || (self.local.is_some() && self.can_check())
    }

    fn can_check(&self) -> bool {
        matches!(
            self.state,
            State::Idle | State::Current(_) | State::Failed(_) | State::Available(_)
        )
    }
}

impl Drop for Updates {
    fn drop(&mut self) {
        if let State::Downloading(_, progress) = &self.state {
            progress.cancel();
        }
    }
}

impl RiftApp {
    pub(super) fn schedule_update_checks(&mut self, cx: &mut Context<Self>) {
        let client = self.updates.client.clone();
        cx.spawn(async move |this, cx| {
            // The running version is useful even when automatic checks are off.
            // Read it once, without contacting the update service.
            if let Some(build) = cx
                .background_executor()
                .spawn(async move { client.running_local_build().and_then(build_time) })
                .await
            {
                let _ = this.update(cx, |app, cx| {
                    app.updates.running_build = Some(build);
                    cx.notify();
                });
            }
            let mut delay = Duration::from_secs(5);
            loop {
                cx.background_executor().timer(delay).await;
                let Ok(check) = this.update(cx, |app, cx| {
                    let updates = &app.updates;
                    if !app.settings.settings().auto_check_updates || !updates.can_check() {
                        return None;
                    }
                    if updates
                        .last_check
                        .is_none_or(|t| t.elapsed() >= Duration::from_secs(12 * 3600))
                    {
                        app.check_updates(true, cx);
                        return None;
                    }
                    Some(updates.client.clone())
                }) else {
                    break;
                };
                delay = Duration::from_secs(if cfg!(target_os = "macos") { 15 } else { 3600 });
                // A local developer package may have appeared since the last
                // network check. Never make a GitHub request on this timer.
                if let Some(client) = check
                    && let Ok(local) = cx
                        .background_executor()
                        .spawn(async move { client.check_local() })
                        .await
                {
                    let _ = this.update(cx, |app, cx| {
                        if app.settings.settings().auto_check_updates
                            && app.updates.can_check()
                            && app.updates.local.as_ref().and_then(Update::local_build)
                                != local.as_ref().and_then(Update::local_build)
                        {
                            app.updates.local = local;
                            cx.notify();
                        }
                    });
                }
            }
        })
        .detach();
    }

    fn check_updates(&mut self, automatic: bool, cx: &mut Context<Self>) {
        if !self.updates.can_check() {
            return;
        }
        self.updates.last_check = Some(Instant::now());
        let client = self.updates.client.clone();
        let previous = std::mem::replace(&mut self.updates.state, State::Checking);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let (local, result) = cx
                .background_executor()
                .spawn(async move {
                    let local = client.check_local();
                    let github = if automatic {
                        client.check_stable()
                    } else {
                        client.check()
                    };
                    (local, github)
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                if automatic && !app.settings.settings().auto_check_updates {
                    app.updates.state = previous;
                    cx.notify();
                    return;
                }
                if let Ok(update) = local {
                    app.updates.local = update;
                }
                app.updates.state = match result {
                    Ok(Check::Available(update)) => State::Available(update),
                    _ if automatic => previous,
                    Ok(Check::Current) => State::Current("GitHub · 已是最新版本"),
                    Ok(Check::NoRelease) => State::Current("GitHub · 暂无发布版本"),
                    Err(err) => State::Failed(err),
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn install_update(&mut self, local_package: bool, cx: &mut Context<Self>) {
        let update = match &self.updates.state {
            State::Available(update) if !local_package => update.clone(),
            _ if local_package && self.updates.can_check() => {
                let Some(local) = self.updates.local.clone() else {
                    return;
                };
                local
            }
            _ => return,
        };
        let client = self.updates.client.clone();
        let progress = Arc::new(Progress::default());
        self.updates.state = State::Downloading(update.clone(), progress.clone());
        cx.notify();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
                if !this
                    .update(cx, |app, cx| {
                        let active = matches!(app.updates.state, State::Downloading(..));
                        if active {
                            cx.notify();
                        }
                        active
                    })
                    .unwrap_or(false)
                {
                    break;
                }
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let job = update.clone();
            let monitor = progress.clone();
            let result = cx
                .background_executor()
                .spawn(async move { client.install(&job, &monitor) })
                .await;
            let _ = this.update(cx, |app, cx| {
                app.updates.state = match result {
                    Ok(installed) => State::Installed(Arc::new(installed), String::new()),
                    Err(_) if progress.cancelled() && update.is_local() => State::Idle,
                    Err(_) if progress.cancelled() => State::Available(update),
                    Err(error) => State::Failed(error),
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn blocks_restart(&self) -> bool {
        self.show_new_profile_modal
            || self.fonts.busy
            || self.management.blocks_restart()
            || self.file_ui.blocks_restart() || self.tabs.iter().any(|tab| {
            tab.loading.is_some()
                || matches!(&tab.kind, TabKind::LocalTerminal {session, ..} if session.is_alive())
                || tab.files().is_some_and(|files| {
                    files.transferring() || files.panes.iter().any(|pane| pane.loading.is_some())
                })
        })
    }

    fn finish_update(&mut self, restart: bool, cx: &mut Context<Self>) {
        let State::Installed(installed, _) = &self.updates.state else {
            return;
        };
        if restart && self.blocks_restart() {
            return;
        }
        let installed = installed.clone();
        self.updates.state = State::Applying(if restart {
            "正在启动新版…"
        } else {
            "正在恢复原版本…"
        });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let task = installed.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    if restart {
                        task.relaunch()
                    } else {
                        task.rollback().map(|_| Launch::Restored)
                    }
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                app.updates.state = match result {
                    Ok(Launch::Ready) if !app.blocks_restart() => {
                        cx.quit();
                        return;
                    }
                    Ok(Launch::Ready) => State::Current("新版已打开，当前会话已保留"),
                    Ok(Launch::Restored) if restart => {
                        State::Failed("新版启动失败，已恢复原版本".into())
                    }
                    Ok(Launch::Restored) => State::Current("已撤销更新"),
                    Err(e) => State::Installed(installed, e),
                };
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn settings_header(&self, p: ThemePalette, cx: &mut Context<Self>) -> gpui::Div {
        let auto = self.settings.settings().auto_check_updates;
        let mut buttons = div().flex().items_center().flex_wrap().gap(px(9.)).child(
            div()
                .id("update-auto")
                .debug_selector(|| "update-auto".into())
                .h(px(32.))
                .px(px(5.))
                .flex()
                .items_center()
                .gap(px(7.))
                .button_motion()
                .rounded(px(7.))
                .hover(move |s| s.bg(p.bg_surface_alt))
                .text_size(px(12.))
                .text_color(p.text_secondary)
                .child("自动检查")
                .child(workspace::motion::switch(self.ui.motion.frame.automatic, p))
                .on_click(cx.listener(move |app, _, _, cx| {
                    app.settings.settings_mut().auto_check_updates = !auto;
                    app.persist_settings();
                    cx.notify();
                })),
        );
        let mut color = p.text_secondary;
        let mut fraction = None;
        let message = match &self.updates.state {
            State::Available(update) => {
                buttons = buttons.child(icon_button(
                    "update-refresh",
                    Icon::Restart,
                    "重新检查 GitHub 更新",
                    p,
                    cx.listener(|app, _, _, cx| app.check_updates(false, cx)),
                ));
                let label = if update.is_prerelease() {
                    "安装预发布版"
                } else {
                    "下载并更新"
                };
                buttons = buttons.child(action_button(
                    "update-install",
                    label,
                    true,
                    p,
                    cx.listener(|app, _, _, cx| app.install_update(false, cx)),
                ));
                color = p.accent;
                format!(
                    "GitHub · {} v{}  ·  {}",
                    if update.is_prerelease() {
                        "预发布版"
                    } else {
                        "正式版"
                    },
                    update.version(),
                    format_bytes(update.size())
                )
            }
            State::Downloading(update, progress) => {
                let received = progress.received();
                let part = received as f32 / update.size() as f32;
                fraction = Some(part);
                if progress.cancelled() {
                    "正在取消…".to_owned()
                } else if received >= update.size() {
                    "正在校验并替换…".to_owned()
                } else {
                    buttons = buttons.child(action_button(
                        "update-cancel",
                        "取消",
                        false,
                        p,
                        cx.listener(|app, _, _, cx| {
                            if let State::Downloading(_, progress) = &app.updates.state {
                                progress.cancel();
                                cx.notify();
                            }
                        }),
                    ));
                    format!(
                        "正在{}  {:.0}%  ·  {} / {}",
                        if update.is_local() {
                            "读取"
                        } else {
                            "下载"
                        },
                        part * 100.,
                        format_bytes(received),
                        format_bytes(update.size())
                    )
                }
            }
            State::Installed(_, error) => {
                buttons = buttons.child(action_button(
                    "update-undo",
                    "撤销更新",
                    false,
                    p,
                    cx.listener(|app, _, _, cx| app.finish_update(false, cx)),
                ));
                let busy = self.blocks_restart();
                if !busy {
                    buttons = buttons.child(action_button(
                        "update-restart",
                        "立即重启",
                        true,
                        p,
                        cx.listener(|app, _, _, cx| app.finish_update(true, cx)),
                    ));
                }
                if !error.is_empty() {
                    color = p.danger;
                    error.clone()
                } else {
                    color = p.success;
                    if busy {
                        "已更新，当前会话保留，下次启动生效"
                    } else {
                        "已更新，重启后生效"
                    }
                    .to_owned()
                }
            }
            State::Applying(label) => label.to_string(),
            State::Checking => {
                buttons = buttons.child(
                    div()
                        .h(px(33.))
                        .px(px(13.))
                        .flex()
                        .items_center()
                        .text_size(px(12.))
                        .text_color(p.text_muted)
                        .child("正在检查 GitHub…"),
                );
                String::new()
            }
            State::Failed(err) => {
                color = p.danger;
                err.clone()
            }
            State::Current(label) => label.to_string(),
            State::Idle => String::new(),
        };
        let show_check =
            self.updates.can_check() && !matches!(self.updates.state, State::Available(_));
        if show_check {
            buttons = buttons.child(action_button(
                "update-check",
                "检查更新",
                false,
                p,
                cx.listener(|app, _, _, cx| app.check_updates(false, cx)),
            ));
        }
        div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap(px(7.))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(10.))
                            .child(
                                div()
                                    .text_size(px(21.))
                                    .line_height(px(30.))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child("终端设置"),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(p.text_muted)
                                    .child(format!("v{VERSION}")),
                            )
                            .when_some(self.updates.running_build.as_ref(), |s, date| {
                                s.child(
                                    div()
                                        .debug_selector(|| "running-local-build".into())
                                        .text_size(px(12.))
                                        .text_color(p.text_muted)
                                        .child(format!("本地版 · {date}")),
                                )
                            }),
                    )
                    .child(buttons),
            )
            .when(!message.is_empty(), |s| {
                s.child(
                    div()
                        .debug_selector(|| "update-status".into())
                        .text_size(px(12.))
                        .text_color(color)
                        .child(message),
                )
            })
            .when_some(
                self.updates.local.as_ref().filter(|_| show_check),
                |s, update| {
                    let date = update
                        .local_build()
                        .and_then(build_time)
                        .unwrap_or_default();
                    s.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .text_size(px(12.))
                            .text_color(p.text_secondary)
                            .child(format!(
                                "本地版 v{}  ·  {date}  ·  {}",
                                update.version(),
                                format_bytes(update.size())
                            ))
                            .child(action_button(
                                "update-local-install",
                                "更新本地版",
                                false,
                                p,
                                cx.listener(|app, _, _, cx| app.install_update(true, cx)),
                            )),
                    )
                },
            )
            .when_some(fraction, |s, part| {
                s.child(
                    div().h(px(3.)).rounded_full().bg(p.bg_surface_alt).child(
                        div()
                            .h_full()
                            .w(gpui::relative(part))
                            .rounded_full()
                            .bg(p.accent),
                    ),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn update_preferences_persist_and_live_terminals_block_restart(cx: &mut gpui::TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("settings.toml");
        let (view, cx) = cx.add_window_view(|_, cx| {
            let mut app = RiftApp::with_dependencies(
                ProfileStore::new_in_memory(),
                SettingsStore::load_or_default(&path).unwrap(),
                Arc::new(SystemTerminalLauncher),
                cx,
            );
            app.open_terminals_manager_tab();
            app
        });
        cx.simulate_resize(gpui::size(px(500.), px(540.)));
        cx.run_until_parked();
        assert!(cx.debug_bounds("update-check").unwrap().right() <= px(500.));
        assert!(cx.debug_bounds("running-local-build").is_none());
        assert!(cx.debug_bounds("update-badge").is_none());
        view.update(cx, |app, cx| {
            app.updates.running_build = build_time(1_798_105_394_852_179);
            cx.notify();
        });
        cx.run_until_parked();
        let build = cx.debug_bounds("running-local-build").unwrap();
        let check = cx.debug_bounds("update-check").unwrap();
        assert!(check.right() <= px(500.) && build.right() <= px(500.));
        assert!(build.right() <= check.left() || build.bottom() <= check.top());
        let switch = cx.debug_bounds("update-auto").unwrap().center();
        cx.simulate_click(switch, gpui::Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("running-local-build").is_some());
        assert!(
            !SettingsStore::load_or_default(&path)
                .unwrap()
                .settings()
                .auto_check_updates
        );
        view.update(cx, |app, _| {
            assert!(!app.blocks_restart());
            app.open_embedded_local_terminal(
                "test".into(),
                LocalTerminalConfig {
                    shell: Some(if cfg!(windows) { "cmd.exe" } else { "/bin/sh" }.into()),
                    ..Default::default()
                },
            );
            app.open_terminals_manager_tab();
            assert!(app.blocks_restart());
            assert!(matches!(app.updates.state, State::Idle));
        });
    }
}
