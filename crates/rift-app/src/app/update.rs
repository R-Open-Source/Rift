//! A single updater shared by the settings view and the floating gear.
//! Opening or closing a tab does not start, cancel or install an update.
use super::*;
use rift_core::UpdateChannel;
use rift_desktop::update::{Check, InstalledUpdate, Launch, Progress, Update, Updater, VERSION};
use std::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Finish {
    Undo,
    Restart,
}

struct Pending {
    version: String,
    finish: Box<dyn Fn(Finish) -> Result<Launch, String> + Send + Sync>,
}

impl Pending {
    fn new(version: String, installed: InstalledUpdate) -> Self {
        Self {
            version,
            finish: Box::new(move |action| match action {
                Finish::Restart => installed.relaunch(),
                Finish::Undo => installed.rollback().map(|_| Launch::Restored),
            }),
        }
    }
}

struct RestartActivity {
    // Include the terminal generation so a newly reconnected tab isn't
    // closed under consent given for its previous session.
    terminals: Vec<(u64, u64, String, bool)>,
    forwards: Vec<u64>,
}

impl RestartActivity {
    fn warning(&self) -> Option<String> {
        let mut actions = Vec::new();
        if !self.terminals.is_empty() {
            let mut names = self
                .terminals
                .iter()
                .take(2)
                .map(|(_, _, title, _)| {
                    title
                        .chars()
                        .filter(|c| !c.is_control())
                        .take(38)
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("、");
            if self.terminals.len() > 2 {
                names.push_str(" 等");
            }
            actions.push(format!(
                "关闭 {} 个终端会话（{names}）",
                self.terminals.len()
            ));
            if self.terminals.iter().any(|t| t.3) {
                actions.push("停止会话共享".to_owned());
            }
        }
        if !self.forwards.is_empty() {
            actions.push(format!("停止 {} 条端口转发", self.forwards.len()));
        }
        (!actions.is_empty())
            .then(|| format!("重启会{}。正在运行的命令可能中断。", actions.join("，并")))
    }
}

enum State {
    Idle,
    Checking,
    Current(&'static str),
    Available(Update),
    Downloading(Update, Arc<Progress>),
    Installed(Arc<Pending>, String),
    Applying(&'static str),
    Failed(String),
}

pub(super) struct Updates {
    client: Updater,
    state: State,
    last_check: Option<Instant>,
    check_serial: u64,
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
            check_serial: 0,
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
            if !cfg!(feature = "online") {
                return;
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

    fn set_update_channel(&mut self, channel: UpdateChannel, cx: &mut Context<Self>) {
        if channel == self.settings.settings().update_channel {
            return;
        }
        self.settings.settings_mut().update_channel = channel;
        // Never roll back or cancel an installation when choosing a channel
        // for future checks. Only a cached offer or a stale request expires.
        self.updates.last_check = None;
        self.updates.check_serial += 1;
        if self.updates.can_check() || matches!(self.updates.state, State::Checking) {
            self.updates.state = State::Idle;
            if cfg!(feature = "online") && self.settings.settings().auto_check_updates {
                self.check_updates(false, cx);
            }
        }
    }

    fn check_updates(&mut self, automatic: bool, cx: &mut Context<Self>) {
        if !self.updates.can_check() {
            return;
        }
        self.updates.last_check = Some(Instant::now());
        self.updates.check_serial += 1;
        let serial = self.updates.check_serial;
        let channel = self.settings.settings().update_channel;
        let client = self.updates.client.clone();
        let previous = std::mem::replace(&mut self.updates.state, State::Checking);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let (local, result) = cx
                .background_executor()
                .spawn(async move {
                    let local = client.check_local();
                    let github = client.check_channel(channel);
                    (local, github)
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                if serial != app.updates.check_serial {
                    return;
                }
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
                    Ok(Check::NoRelease) => State::Current(match channel {
                        UpdateChannel::Stable => "GitHub · 暂无正式版",
                        UpdateChannel::Preview => "GitHub · 暂无发布版本",
                    }),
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
                    Ok(installed) => State::Installed(
                        Arc::new(Pending::new(update.version(), installed)),
                        String::new(),
                    ),
                    Err(_)
                        if progress.cancelled()
                            && (update.is_local()
                                || (update.is_prerelease()
                                    && app.settings.settings().update_channel
                                        == UpdateChannel::Stable)) =>
                    {
                        State::Idle
                    }
                    Err(_) if progress.cancelled() => State::Available(update),
                    Err(error) => State::Failed(error),
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// A running terminal can be closed with consent. Work that may leave a
    /// remote file partially written must finish before the app can restart.
    fn restart_activity(&self) -> Result<RestartActivity, &'static str> {
        if self.file_ui.blocks_restart()
            || self.tabs.iter().any(|tab| {
                tab.files().is_some_and(|files| {
                    files.transferring() || files.panes.iter().any(|pane| pane.loading.is_some())
                })
            })
        {
            return Err("请先完成文件操作或结束远程编辑，再重启更新");
        }
        #[cfg(feature = "online")]
        if self.reign.busy() {
            return Err("账号或同步操作还未结束，请稍后重启");
        }
        if self.show_new_profile_modal || self.management.blocks_restart() {
            return Err("请先完成连接或端口转发的编辑和配置，再重启更新");
        }
        if self.fonts.busy
            || self.devices.blocks_restart()
            || self.tabs.iter().any(|t| t.loading.is_some())
        {
            return Err("正在处理任务，请完成后再重启更新");
        }
        let terminals = self
            .tabs
            .iter()
            .filter_map(|tab| match &tab.kind {
                TabKind::LocalTerminal { session, .. } if session.is_alive() => Some((
                    tab.id,
                    tab.operation_id,
                    tab.display_title(),
                    tab.share().is_some(),
                )),
                _ => None,
            })
            .collect();
        Ok(RestartActivity {
            terminals,
            forwards: self.management.active_rule_ids(),
        })
    }

    fn may_exit(&self, confirmed: &RestartActivity) -> bool {
        self.restart_activity().is_ok_and(|now| {
            now.terminals
                .iter()
                .all(|s| confirmed.terminals.contains(s))
                && now
                    .forwards
                    .iter()
                    .all(|id| confirmed.forwards.contains(id))
        })
    }

    fn request_restart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let State::Installed(installed, error) = &mut self.updates.state else {
            return;
        };
        error.clear();
        let installed = installed.clone();
        let activity = match self.restart_activity() {
            Ok(activity) => activity,
            Err(reason) => {
                self.updates.state = State::Installed(installed, reason.into());
                cx.notify();
                return;
            }
        };
        let Some(detail) = activity.warning() else {
            self.finish_update(Some(activity), cx);
            return;
        };
        let answer = window.prompt(
            gpui::PromptLevel::Warning,
            &format!("重启 Rift 并更新到 v{}？", installed.version),
            Some(&detail),
            &[
                gpui::PromptButton::cancel("取消"),
                gpui::PromptButton::new("重启更新"),
            ],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await != Ok(1) {
                return;
            }
            let _ = this.update(cx, |app, cx| {
                if !matches!(&app.updates.state, State::Installed(pending, _) if Arc::ptr_eq(&installed, pending)) {
                    return;
                }
                if app.may_exit(&activity) {
                    app.finish_update(Some(activity), cx);
                } else {
                    app.updates.state = State::Installed(installed, "会话或任务已变化，请重新确认重启".into());
                    cx.notify();
                }
            });
        }).detach();
    }

    fn finish_update(&mut self, restart: Option<RestartActivity>, cx: &mut Context<Self>) {
        let State::Installed(installed, _) = &self.updates.state else {
            return;
        };
        let installed = installed.clone();
        let action = if restart.is_some() {
            Finish::Restart
        } else {
            Finish::Undo
        };
        self.updates.state = State::Applying(if restart.is_some() {
            "正在启动新版…"
        } else {
            "正在恢复原版本…"
        });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let task = installed.clone();
            let result = cx
                .background_executor()
                .spawn(async move { (task.finish)(action) })
                .await;
            let _ = this.update(cx, |app, cx| {
                app.updates.state = match result {
                    Ok(Launch::Ready)
                        if restart
                            .as_ref()
                            .is_some_and(|activity| app.may_exit(activity)) =>
                    {
                        cx.quit();
                        return;
                    }
                    Ok(Launch::Ready) => State::Current("新版已打开，当前会话已保留"),
                    Ok(Launch::Restored) if restart.is_some() => {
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
        let channel = self.setting_choices(
            &[
                ("update-stable", "正式版", UpdateChannel::Stable, None),
                ("update-preview", "预发布版", UpdateChannel::Preview, None),
            ],
            self.settings.settings().update_channel,
            &self.ui.motion.update_channel,
            |app, channel, _, cx| app.set_update_channel(channel, cx),
            p,
            cx,
        );
        let mut buttons = div()
            .flex()
            .items_center()
            .flex_wrap()
            .gap(px(9.))
            .text_size(px(12.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .flex_shrink_0()
                    .text_color(p.text_secondary)
                    .child("更新通道")
                    .child(channel),
            )
            .when(cfg!(feature = "online"), |s| {
                s.child(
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
                            if !auto && app.updates.last_check.is_none() {
                                app.check_updates(true, cx);
                            }
                            cx.notify();
                        })),
                )
            });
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
            State::Installed(installed, error) => {
                buttons = buttons.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .flex_shrink_0()
                        .child(action_button(
                            "update-undo",
                            "撤销更新",
                            false,
                            p,
                            cx.listener(|app, _, _, cx| app.finish_update(None, cx)),
                        ))
                        .child(action_button(
                            "update-restart",
                            "重启更新",
                            true,
                            p,
                            cx.listener(|app, _, window, cx| app.request_restart(window, cx)),
                        )),
                );
                if !error.is_empty() {
                    color = p.danger;
                    error.clone()
                } else {
                    color = p.success;
                    format!("v{} 已就绪，重启后生效", installed.version)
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
                buttons = buttons.child(action_button(
                    "update-manual",
                    "手动下载",
                    false,
                    p,
                    cx.listener(|_, _, _, cx| {
                        cx.open_url("https://github.com/R-Open-Source/Rift/releases")
                    }),
                ));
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
                            .child(div().text_size(px(12.)).text_color(p.text_muted).child(
                                format!(
                                    "v{VERSION} · {}",
                                    if cfg!(feature = "online") {
                                        "Online"
                                    } else {
                                        "Offline"
                                    }
                                ),
                            ))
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
    fn update_preferences_persist_and_live_terminals_require_confirmation(
        cx: &mut gpui::TestAppContext,
    ) {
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
        if cfg!(feature = "online") {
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
        } else {
            assert!(cx.debug_bounds("update-auto").is_none());
        }
        let click = |cx: &mut gpui::VisualTestContext, id: &'static str| {
            let button = cx.debug_bounds(id).unwrap();
            cx.simulate_click(button.center(), gpui::Modifiers::none());
            cx.run_until_parked();
        };
        click(cx, "update-stable");
        assert_eq!(
            SettingsStore::load_or_default(&path)
                .unwrap()
                .settings()
                .update_channel,
            UpdateChannel::Stable
        );
        click(cx, "update-preview");
        assert_eq!(
            SettingsStore::load_or_default(&path)
                .unwrap()
                .settings()
                .update_channel,
            UpdateChannel::Preview
        );
        view.update(cx, |app, _| {
            assert!(app.restart_activity().unwrap().warning().is_none());
            app.open_embedded_local_terminal(
                "test".into(),
                LocalTerminalConfig {
                    shell: Some(if cfg!(windows) { "cmd.exe" } else { "/bin/sh" }.into()),
                    ..Default::default()
                },
            );
            app.open_terminals_manager_tab();
            assert!(
                app.restart_activity()
                    .unwrap()
                    .warning()
                    .unwrap()
                    .contains("test")
            );
            assert!(matches!(app.updates.state, State::Idle));
        });
        let actions = Arc::new(Mutex::new(Vec::new()));
        let log = actions.clone();
        view.update(cx, |app, cx| {
            app.updates.state = State::Installed(
                Arc::new(Pending {
                    version: "1.2.3".into(),
                    finish: Box::new(move |action| {
                        log.lock().unwrap().push(action);
                        Ok(Launch::Restored)
                    }),
                }),
                String::new(),
            );
            cx.notify();
        });
        for width in [500., 680., 1260.] {
            cx.simulate_resize(gpui::size(px(width), px(620.)));
            cx.run_until_parked();
            let restart = cx.debug_bounds("update-restart").unwrap();
            let undo = cx.debug_bounds("update-undo").unwrap();
            assert!(
                undo.left() >= px(0.)
                    && undo.right() <= restart.left()
                    && restart.right() <= px(width),
                "{width}: {undo:?} {restart:?}"
            );
        }
        click(cx, "update-restart");
        let (msg, detail) = cx.pending_prompt().unwrap();
        assert!(msg.contains("1.2.3") && detail.contains("test"));
        cx.simulate_prompt_answer("取消");
        cx.run_until_parked();
        assert!(actions.lock().unwrap().is_empty());
        click(cx, "update-restart");
        view.update(cx, |app, _| app.fonts.busy = true);
        cx.simulate_prompt_answer("重启更新");
        cx.run_until_parked();
        assert!(actions.lock().unwrap().is_empty());
        click(cx, "update-restart");
        assert!(!cx.has_pending_prompt());
        assert!(actions.lock().unwrap().is_empty());
        view.update(cx, |app, _| app.fonts.busy = false);
        click(cx, "update-restart");
        cx.simulate_prompt_answer("重启更新");
        cx.run_until_parked();
        assert_eq!(*actions.lock().unwrap(), [Finish::Restart]);
    }

    #[gpui::test]
    fn idle_update_restarts_immediately_and_can_retry_after_an_error(
        cx: &mut gpui::TestAppContext,
    ) {
        let actions = Arc::new(Mutex::new(Vec::new()));
        let log = actions.clone();
        let (_view, cx) = cx.add_window_view(|_, cx| {
            let mut app = RiftApp::new(ProfileStore::new_in_memory(), cx);
            app.open_terminals_manager_tab();
            app.updates.state = State::Installed(
                Arc::new(Pending {
                    version: "1.2.3".into(),
                    finish: Box::new(move |action| {
                        log.lock().unwrap().push(action);
                        if action == Finish::Undo {
                            Ok(Launch::Restored)
                        } else {
                            Err("启动失败".into())
                        }
                    }),
                }),
                String::new(),
            );
            app
        });
        cx.simulate_resize(gpui::size(px(880.), px(620.)));
        cx.run_until_parked();
        for id in ["update-restart", "update-undo"] {
            let button = cx.debug_bounds(id).unwrap();
            cx.simulate_click(button.center(), gpui::Modifiers::none());
            cx.run_until_parked();
            assert!(!cx.has_pending_prompt());
        }
        assert_eq!(*actions.lock().unwrap(), [Finish::Restart, Finish::Undo]);
    }
}
