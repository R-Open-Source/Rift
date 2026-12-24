use super::columns::Columns;
use super::*;
use crate::app::workspace::glass;
use chrono::{DateTime, Local};
use gpui::{Animation, AnimationExt, Rgba, uniform_list};

pub(super) fn id(s: impl Into<String>) -> gpui::Stateful<gpui::Div> {
    let s = s.into();
    div()
        .id(SharedString::from(s.clone()))
        .debug_selector(move || s)
}

pub(super) fn pane_label(p: &FilePane) -> String {
    if p.choose_server {
        return "选择位置".into();
    }
    let ssh_label = |user: &str, host: &str, port| {
        if port == 22 {
            format!("{user}@{host}")
        } else {
            format!("{user}@{host}:{port}")
        }
    };
    match p.profile.as_ref().map(|profile| &profile.config) {
        Some(ConnectionConfig::Ssh(c)) => ssh_label(&c.username, &c.host, c.port),
        Some(ConnectionConfig::Sftp(c)) => ssh_label(&c.username, &c.host, c.port),
        Some(ConnectionConfig::Smb(c)) => format!("{}/{}", c.host, c.share),
        Some(ConnectionConfig::S3(c)) => c.bucket.clone(),
        _ => "本地".into(),
    }
}

pub(super) fn profile_icon(kind: ProtocolKind, p: ThemePalette) -> gpui::Div {
    let (bg, fg) = p.protocol_badge(kind);
    let icon = match kind {
        ProtocolKind::LocalTerminal => Icon::Home,
        ProtocolKind::Sftp => Icon::Server,
        _ => Icon::protocol(kind),
    };
    div()
        .size(px(22.))
        .flex_shrink_0()
        .rounded(px(6.))
        .bg(bg)
        .flex()
        .items_center()
        .justify_center()
        .child(icon.draw(15., fg))
}

fn mode_string(e: &FileEntry) -> String {
    if let Some(mode) = e.mode {
        let mut result = String::from(if e.kind.is_container() {
            "d"
        } else if e.kind == FileKind::Symlink {
            "l"
        } else {
            "-"
        });
        for (i, c) in "rwxrwxrwx".chars().enumerate() {
            result.push(if mode & (1 << (8 - i)) != 0 { c } else { '-' });
        }
        result
    } else if e.readonly {
        "只读".into()
    } else {
        String::new()
    }
}

fn date_string(e: &FileEntry, short: bool) -> String {
    e.modified_epoch_secs
        .and_then(|s| DateTime::from_timestamp(s.try_into().ok()?, 0))
        .map(|d| {
            d.with_timezone(&Local)
                .format(if short {
                    "%m/%d %H:%M"
                } else {
                    "%Y/%m/%d %H:%M"
                })
                .to_string()
        })
        .unwrap_or_else(|| "—".into())
}

fn file_icon(e: &FileEntry, p: ThemePalette) -> (Icon, Rgba) {
    if e.kind.is_container() {
        return (Icon::FolderSolid, p.accent);
    }
    match kind_label(e).as_str() {
        "zip" | "7z" | "dmg" | "gz" | "tar" | "rar" => (Icon::FileSolid, p.warning),
        "toml" | "json" | "js" | "ts" | "sh" | "rs" | "py" | "go" => (Icon::File, p.accent),
        "xlsx" | "csv" | "xls" => (Icon::FileSolid, p.success),
        "png" | "jpg" | "webp" | "jpeg" | "psd" | "svg" => (Icon::FileSolid, p.accent),
        "pdf" => (Icon::FileSolid, p.danger),
        _ => (Icon::FileSolid, p.text_muted),
    }
}

impl RtermxApp {
    pub(in crate::app) fn prepare_file_scrolls(&mut self) {
        if let Some(id) = self
            .active_tab()
            .filter(|t| t.files().is_some())
            .map(|t| t.id)
        {
            for side in [LEFT, RIGHT] {
                self.file_ui.scroll.entry((id, side)).or_default();
            }
        }
    }

    pub(in crate::app) fn terminal_panel_width(&self, width: f32) -> f32 {
        if width < 418. {
            (width * 0.5).min(208.)
        } else {
            self.file_ui
                .panel_width
                .unwrap_or(298.)
                .clamp(208., width - 210.)
        }
    }

    /// Files share the terminal's title bar. The folder stays in the same
    /// place whether the companion pane is shown, loading or closed.
    pub(in crate::app) fn terminal_file_controls(
        &self,
        tab: &WorkspaceTab,
        viewport: f32,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let panel = tab.files().filter(|b| b.visible);
        let open = panel.is_some();
        let toggle = icon_button(
            "toggle-files-panel",
            Icon::RightPanel,
            if open {
                "收起会话文件"
            } else {
                "显示会话文件"
            },
            p,
            cx.listener(|app, _, _, cx| app.toggle_files_panel(cx)),
        )
        .rounded_full();
        let Some(panel) = panel else {
            return toggle.into_any_element();
        };
        let pane = &panel.panes[RIGHT];
        let mut controls = id("session-file-controls")
            .flex()
            .items_center()
            .flex_shrink_0()
            .gap(px(2.))
            .p(px(2.));
        if !pane.choose_server {
            let link = pane_label(pane);
            let info = pane
                .loading
                .clone()
                .unwrap_or_else(|| format!("{} 项", pane.entries.len()));
            // Only spell out a second host when it is different from this session.
            let other = match &pane.profile {
                Some(profile) => {
                    tab.source_profile
                        .as_ref()
                        .is_none_or(|src| src.id != profile.id)
                        || (tab.protocol() == ProtocolKind::Ssh
                            && pane.ssh_socket.as_deref() != tab.ssh_socket())
                }
                None => tab.protocol() == ProtocolKind::Ssh,
            };
            let icon = match pane.fs.protocol() {
                ProtocolKind::LocalTerminal => Icon::Home,
                ProtocolKind::Sftp => Icon::Server,
                kind => Icon::protocol(kind),
            };
            let source = id("files-location-1")
                .h(px(28.))
                .px(px(6.))
                .flex()
                .items_center()
                .rounded_full()
                .gap(px(3.))
                .button_motion()
                .hover(move |s| s.bg(p.bg_elevated))
                .tooltip(hint(format!("{link}  ·  {info}  ·  切换位置"), p))
                .child(icon.draw(15., if other { p.accent } else { p.text_secondary }))
                .when(other && viewport >= 720., |s| {
                    s.child(
                        div()
                            .max_w(px(120.))
                            .truncate()
                            .text_ellipsis_middle()
                            .text_size(px(12.))
                            .text_color(p.text_primary)
                            .child(link),
                    )
                })
                .child(Icon::Down.draw(11., p.text_muted))
                .on_click(cx.listener(|app, e: &ClickEvent, _, cx| {
                    app.file_ui.popup = Some(Popup::Locations(RIGHT, e.position()));
                    app.focused_target = FocusedTarget::None;
                    cx.notify();
                }));
            controls = controls
                .child(source)
                .child(
                    icon_button(
                        "files-filter-1",
                        Icon::Search,
                        "筛选当前目录",
                        p,
                        cx.listener(|app, _, _, cx| app.toggle_filter(RIGHT, cx)),
                    )
                    .rounded_full()
                    .when(pane.filtering, |s| s.bg(p.accent_soft)),
                )
                .child(
                    icon_button(
                        "expand-files-panel",
                        Icon::Expand,
                        "在文件传输中打开",
                        p,
                        cx.listener(|app, _, _, cx| app.expand_files(cx)),
                    )
                    .rounded_full(),
                );
        }
        glass::surface(controls.child(toggle.bg(p.accent_soft)), p, false, 0.).into_any_element()
    }

    pub(in crate::app) fn render_terminal_workspace(
        &self,
        tab: &WorkspaceTab,
        width: f32,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(browser) = tab.files() else {
            return self.render_terminal_tab(tab, width, p, cx);
        };
        let shift = self.ui.motion.frame.panel;
        let side = self.terminal_panel_width(width);
        if !browser.visible {
            let terminal = self.render_terminal_tab(tab, width, p, cx);
            let workspace = if shift > 0. {
                // The file channel remains available in the background. Only
                // a paint layer retreats; no hidden rows can intercept a click.
                div()
                    .size_full()
                    .relative()
                    .flex()
                    .flex_col()
                    .child(terminal)
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .right_0()
                            .w(px(shift * side))
                            .bg(p.bg_surface.opacity(shift * 0.72)),
                    )
                    .into_any_element()
            } else {
                terminal
            };
            return self.with_transfer_bar(workspace, browser, p, cx);
        }
        let terminal = self.render_terminal_tab(tab, width - side, p, cx);
        let panel = self.render_file_pane(browser, RIGHT, side, true, p, cx);
        let layout = div()
            .size_full()
            .flex()
            .flex_row()
            .relative()
            .overflow_hidden()
            .child(
                id("terminal-file-drop")
                    .flex_1()
                    .h_full()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .on_drop(cx.listener(|app, drag: &DragFile, _, cx| app.insert_path(drag, cx)))
                    .child(terminal),
            )
            .child(
                div()
                    .w(px(side))
                    .h_full()
                    .flex_shrink_0()
                    .overflow_hidden()
                    .when(shift != 0., |s| s.bg(self.pane_tint(p.bg_terminal)))
                    .child(
                        div()
                            .size_full()
                            .relative()
                            .left(px((-shift * side.min(330.) * 0.32).round()))
                            .opacity(1. - 0.80 * shift.abs())
                            .child(panel),
                    ),
            );
        let workspace = self.split_surface(layout, width, width - side, true, p, cx);
        self.with_transfer_bar(workspace, browser, p, cx)
    }

    pub(super) fn with_transfer_bar(
        &self,
        workspace: AnyElement,
        browser: &FileBrowser,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let terminal = self
            .active_tab()
            .is_some_and(|t| matches!(t.kind, TabKind::LocalTerminal { .. }));
        let show_history = self.active_tab().is_some_and(WorkspaceTab::is_transfer)
            && !self.file_ui.history.is_empty();
        if browser.transfer.is_none()
            && (terminal || (self.file_ui.detached.is_empty() && !show_history))
        {
            return workspace;
        }
        let floor = if terminal { 43. } else { 14. };
        let mut bars = id("file-transfers")
            .absolute()
            .left(px(12.))
            .right(px(glass::TOOL_CLEARANCE))
            .bottom(px(floor))
            .flex()
            .flex_col()
            .items_center()
            .gap(px(6.));
        if let Some(job) = &browser.transfer {
            bars = bars.child(self.render_transfer(job, None, p, cx));
        }
        if !terminal && !self.file_ui.detached.is_empty() {
            bars = bars.max_h(relative(0.45)).overflow_y_scroll();
            for (&tab, job) in &self.file_ui.detached {
                bars = bars.child(self.render_transfer(job, Some(tab), p, cx));
            }
        }
        if self.active_tab().is_some_and(WorkspaceTab::is_transfer) {
            for (index, job) in self.file_ui.history.iter().enumerate().rev() {
                bars = bars.child(self.render_transfer(job, Some(10_000 + index as u64), p, cx));
            }
        }
        div()
            .size_full()
            .relative()
            .child(workspace)
            .child(bars)
            .into_any_element()
    }

    pub(super) fn split_surface(
        &self,
        layout: gpui::Div,
        width: f32,
        left: f32,
        terminal: bool,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let line = p.text_muted.opacity(if terminal { 0.09 } else { 0.16 });
        let handle = id("files-divider")
            .absolute()
            .top_0()
            .bottom_0()
            .left(px(left - 3.))
            .w(px(7.))
            .cursor_col_resize()
            .flex()
            .justify_center()
            .items_center()
            .hover(move |s| s.bg(p.accent.opacity(0.16)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |app, e: &MouseDownEvent, _, cx| {
                    if e.click_count >= 2 {
                        if terminal {
                            app.file_ui.panel_width = None;
                        } else if let Some(b) =
                            app.active_tab_mut().and_then(WorkspaceTab::files_mut)
                        {
                            b.split = 0.5;
                        }
                    } else {
                        app.file_ui.resizing = true;
                    }
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .child(div().h_full().w(px(1.)).bg(gpui::linear_gradient(
                180.,
                gpui::linear_color_stop(line, 0.86),
                gpui::linear_color_stop(line.opacity(0.), 1.),
            )))
            .when(terminal, |s| {
                s.child(
                    div()
                        .absolute()
                        .w(px(3.))
                        .h(px(32.))
                        .rounded_full()
                        .bg(p.text_secondary.opacity(0.18)),
                )
            });
        layout
            .when(left > 0. && left < width, |s| s.child(handle))
            .child(self.marquee_events(cx))
            .when(self.file_ui.column_drag.is_some(), |s| {
                s.child(
                    div()
                        .absolute()
                        .inset_0()
                        .cursor_col_resize()
                        .occlude()
                        .on_mouse_move(cx.listener(|app, event: &gpui::MouseMoveEvent, _, cx| {
                            app.move_column_drag(event, cx);
                        })),
                )
            })
            .on_mouse_move(
                cx.listener(move |app, e: &gpui::MouseMoveEvent, window, cx| {
                    if app.move_column_drag(e, cx) {
                        return;
                    }
                    if let Some((side, grab)) = app.file_ui.thumb_drag {
                        if e.dragging() {
                            app.scroll_file_thumb(side, e.position.y, grab);
                            cx.notify();
                        } else {
                            app.file_ui.thumb_drag = None;
                        }
                        return;
                    }
                    if !app.file_ui.resizing {
                        return;
                    }
                    if !e.dragging() {
                        app.file_ui.resizing = false;
                        return;
                    }
                    let right: f32 = (window.viewport_size().width - e.position.x).into();
                    if terminal {
                        app.file_ui.panel_width = Some(right);
                    } else if let Some(b) = app.active_tab_mut().and_then(WorkspaceTab::files_mut) {
                        b.split = ((width - right) / width).clamp(0.15, 0.85);
                    }
                    cx.notify();
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|app, event: &gpui::MouseUpEvent, _, cx| {
                    app.finish_file_resize(event.position.x, cx);
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|app, event: &gpui::MouseUpEvent, _, cx| {
                    app.finish_file_resize(event.position.x, cx);
                }),
            )
            .into_any_element()
    }

    // A direct connection owns the same position throughout sign-in and retry.
    fn render_pending_storage(
        &self,
        tab: &WorkspaceTab,
        width: f32,
        palette: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let TabKind::RemoteProfile {
            profile,
            probe_report,
            last_error,
            ..
        } = &tab.kind
        else {
            unreachable!()
        };
        let waiting = self.file_ui.auth.contains_key(&tab.id);
        let loading = tab.loading.as_deref();
        let state = if let Some(message) = loading {
            message
        } else if waiting {
            "等待认证"
        } else if last_error.is_some() {
            "连接失败"
        } else {
            "未连接"
        };
        let color = if last_error.is_some() {
            palette.danger
        } else if loading.is_some() || waiting {
            palette.accent
        } else {
            palette.text_muted
        };
        let label = match &profile.config {
            ConnectionConfig::S3(config) => config.bucket.clone(),
            ConnectionConfig::Smb(config) => format!("{}/{}", config.host, config.share),
            ConnectionConfig::Sftp(config) => format!("{}@{}", config.username, config.host),
            _ => profile.name.clone(),
        };
        let small = width < 350.;
        let mut header = id("files-location-1")
            .flex()
            .items_center()
            .flex_shrink_0()
            .gap(px(7.))
            .h(px(43.))
            .px(px(12.))
            .child(profile_icon(profile.kind(), palette))
            .child(
                div()
                    .min_w(px(0.))
                    .flex_1()
                    .truncate()
                    .font_weight(FontWeight::MEDIUM)
                    .child(label),
            )
            .child(
                id("status-bar-summary")
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .text_color(color)
                    .text_size(px(11.))
                    .child(dot(color))
                    .when(!small, |s| s.child(state.to_owned())),
            );
        if self
            .store
            .get(&profile.id)
            .is_some_and(|saved| saved.config == profile.config)
            && loading.is_none()
        {
            let key = profile.id.clone();
            header = header.child(icon_button(
                "remote-edit",
                Icon::Edit,
                "编辑连接",
                palette,
                cx.listener(move |app, _, _, cx| {
                    app.open_edit_profile(&key);
                    cx.notify();
                }),
            ));
        }
        if loading.is_none() {
            header = header.child(icon_button(
                "remote-probe",
                Icon::Flash,
                "检测连通性",
                palette,
                cx.listener(|app, _, _, cx| app.run_active_probe_async(cx)),
            ));
        }
        header = header.child(icon_button(
            "remote-choose-location",
            Icon::Close,
            "关闭此位置",
            palette,
            cx.listener(|app, _, _, cx| app.close_file_side(RIGHT, cx)),
        ));
        let mut body = id("remote-profile-scroll")
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(12.))
            .p(px(if small { 10. } else { 18. }));
        let endpoint = profile.endpoint_summary();
        if !waiting && loading.is_none() {
            let mut info = div()
                .flex()
                .flex_col()
                .flex_shrink_0()
                .gap(px(4.))
                .text_color(palette.text_secondary)
                .child(
                    id("remote-address")
                        .truncate()
                        .tooltip(hint(endpoint.clone(), palette))
                        .child(endpoint),
                );
            if let ConnectionConfig::S3(cfg) = &profile.config {
                let mode = if cfg
                    .endpoint
                    .as_deref()
                    .is_some_and(rtermx_core::S3Config::endpoint_requires_path_style)
                {
                    "自动路径样式"
                } else if cfg.uses_path_style() {
                    "路径样式"
                } else {
                    "虚拟主机样式"
                };
                info = info.child(
                    div()
                        .text_size(px(11.))
                        .text_color(palette.text_muted)
                        .child(format!("{}  ·  {mode}", cfg.region)),
                );
            }
            body = body.child(info);
        } else if small {
            body = body.child(
                div()
                    .text_color(palette.text_secondary)
                    .child(state.to_owned()),
            );
        }
        if let Some(report) = probe_report {
            let (bg, fg) = if report.reachable {
                (palette.success_soft, palette.success)
            } else {
                (palette.danger_soft, palette.danger)
            };
            body = body.child(alert_box(report.detail.clone(), bg, fg));
        }
        if let Some(err) = last_error {
            body = body.child(alert_box(err.clone(), palette.danger_soft, palette.danger));
        }
        if !waiting && loading.is_none() {
            body = body.child(div().flex().flex_shrink_0().child(action_button(
                "remote-retry-connect",
                if last_error.is_some() {
                    "重新连接"
                } else {
                    "连接"
                },
                true,
                palette,
                cx.listener(|app, _, _, cx| app.retry_active_remote_profile_async(cx)),
            )));
        }
        id("files-pane-1")
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(self.pane_tint(palette.bg_window))
            .text_size(px(12.))
            .line_height(px(17.))
            .child(header)
            .child(self.present(body, "storage-pending-in", 6., cx))
            .into_any_element()
    }

    // A terminal's companion panel has no overlay. In file transfer, only
    // the last visible pane needs room for the buttons on its right.
    pub(super) fn file_tools_inset(&self, side: Side) -> f32 {
        if self.active_tab().is_some_and(WorkspaceTab::is_transfer)
            && (side == RIGHT || self.single_file_side() == Some(side))
        {
            glass::TOOL_CLEARANCE - 6.
        } else {
            0.
        }
    }

    fn file_toolbar(
        &self,
        browser: &FileBrowser,
        side: Side,
        width: f32,
        count: usize,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let terminal = self.active_tab().is_some_and(|t| !t.is_transfer());
        let pane = &browser.panes[side];
        let narrow = width < 208.;
        let summary = if let Some(loading) = &pane.loading {
            loading.clone()
        } else if !pane.filter.is_empty() {
            format!("{count} / {} 项", pane.entries.len())
        } else {
            format!("{count} 项")
        };
        let badge = glass::surface(
            div()
                .debug_selector(move || format!("files-summary-{side}"))
                .h(px(21.))
                .min_w(px(0.))
                .flex()
                .items_center()
                .px(px(7.))
                .text_size(px(11.))
                .text_color(p.text_secondary)
                .child(div().min_w(px(0.)).truncate().child(summary)),
            p,
            false,
            0.,
        );
        let label = pane_label(pane);
        let link = pane
            .profile
            .as_ref()
            .map(|pr| pr.endpoint_summary())
            .unwrap_or_else(|| label.clone());
        let choose = id(format!("files-location-{side}"))
            .flex()
            .items_center()
            .gap(px(if narrow { 3. } else { 7. }))
            .h(px(30.))
            .min_w(px(if narrow { 26. } else { 0. }))
            .px(px(if narrow { 1. } else { 4. }))
            .rounded(px(5.))
            .hover(move |s| s.bg(p.bg_surface_alt))
            .button_motion()
            .tooltip(hint(link, p))
            .on_click(cx.listener(move |app, e: &ClickEvent, _, cx| {
                app.file_ui.popup = Some(Popup::Locations(side, e.position()));
                app.focused_target = FocusedTarget::None;
                cx.notify();
            }))
            .child(profile_icon(
                if pane.choose_server {
                    ProtocolKind::Sftp
                } else {
                    pane.fs.protocol()
                },
                p,
            ))
            .child(
                div()
                    .min_w(px(0.))
                    .truncate()
                    .font_weight(FontWeight::MEDIUM)
                    .child(label),
            )
            .when(!narrow, |s| s.child(Icon::Down.draw(13., p.text_muted)));
        let mut bar = div()
            .w_full()
            .h(px(if terminal { 35. } else { 43. }))
            .px(px(if narrow { 4. } else { 8. }))
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(4.));
        if pane.filtering {
            bar = bar.child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .bg(p.bg_input)
                    .px(px(7.))
                    .py(px(3.))
                    .rounded_full()
                    .child(Icon::Search.draw(15., p.text_muted))
                    .child(self.render_row_input_box(
                        if side == LEFT {
                            "files-search-0"
                        } else {
                            "files-search-1"
                        },
                        FocusedTarget::FileFilter(side),
                        &pane.filter,
                        "筛选当前目录",
                        p,
                        cx,
                    ))
                    .child(badge)
                    .child(
                        icon_button(
                            format!("files-filter-close-{side}"),
                            Icon::Close,
                            "关闭筛选",
                            p,
                            cx.listener(move |app, _, _, cx| app.toggle_filter(side, cx)),
                        )
                        .size(px(20.)),
                    ),
            );
        } else {
            bar = bar
                .when(!pane.choose_server, |s| s.child(choose).child(badge))
                .child(div().flex_1().min_w(px(0.)));
            if !pane.choose_server {
                bar = bar.child(
                    icon_button(
                        format!("files-filter-{side}"),
                        Icon::Search,
                        "筛选当前目录",
                        p,
                        cx.listener(move |app, _, _, cx| app.toggle_filter(side, cx)),
                    )
                    .rounded_full(),
                );
            }
        }
        if terminal {
            return bar;
        }
        if !pane.choose_server {
            bar = bar.child(
                icon_button(
                    format!("files-actions-{side}"),
                    Icon::More,
                    "文件操作",
                    p,
                    cx.listener(move |app, e: &ClickEvent, _, cx| {
                        if let Some(b) = app.active_tab_mut().and_then(WorkspaceTab::files_mut) {
                            b.active = side;
                        }
                        app.file_ui.popup = Some(Popup::Actions(side, e.position()));
                        app.focused_target = FocusedTarget::None;
                        cx.notify();
                    }),
                )
                .rounded_full(),
            );
        }
        if !browser.transferring() && (!pane.choose_server || self.single_file_side().is_none()) {
            bar = bar.child(
                icon_button(
                    format!("files-close-{side}"),
                    Icon::Close,
                    "关闭此位置",
                    p,
                    cx.listener(move |app, _, _, cx| app.close_file_side(side, cx)),
                )
                .rounded_full()
                .size(px(23.)),
            );
        }
        bar
    }

    pub(super) fn render_file_pane(
        &self,
        browser: &FileBrowser,
        side: Side,
        width: f32,
        terminal: bool,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if side == RIGHT
            && let Some(tab) = self
                .active_tab()
                .filter(|t| matches!(t.kind, TabKind::RemoteProfile { .. }))
        {
            return self.render_pending_storage(tab, width, p, cx);
        }
        let pane = &browser.panes[side];
        let active = browser.active == side;
        let cols = self.file_columns(side, width, terminal);
        let indices = pane.visible_indices();
        let count = indices.len();
        let filtering = pane.filtering && self.focused_target != FocusedTarget::FilePath(side);
        let mut body = id(format!("files-pane-{side}"))
            .relative()
            .size_full()
            .bg(self.pane_tint(if terminal { p.bg_terminal } else { p.bg_window }))
            .flex()
            .flex_col()
            .overflow_hidden()
            .text_size(px(12.))
            .line_height(px(17.))
            .when(!terminal || filtering, |s| {
                s.child(self.file_toolbar(browser, side, width, count, p, cx))
            });
        if let Some(err) = &pane.last_error {
            body = body.child(
                div()
                    .bg(p.danger_soft)
                    .px(px(9.))
                    .h(px(30.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .child(
                        id(format!("pane-error-{side}"))
                            .text_color(p.danger)
                            .flex_1()
                            .min_w(px(0.))
                            .truncate()
                            .tooltip(hint(err.clone(), p))
                            .child(err.clone()),
                    )
                    .child(
                        icon_button(
                            format!("dismiss-file-error-{side}"),
                            Icon::Close,
                            "关闭提示",
                            p,
                            cx.listener(move |app, _, _, cx| {
                                if let Some(p) = app.file_pane_mut(side) {
                                    p.last_error = None;
                                }
                                cx.notify();
                            }),
                        )
                        .size(px(18.)),
                    ),
            );
        }
        if pane.choose_server {
            return body
                .child(self.render_locations(side, None, width, p, cx))
                .into_any_element();
        }
        if !terminal || !filtering {
            body = body.child(self.render_breadcrumbs(side, width, terminal, p, cx));
        }
        let header = self.file_header(side, cols, terminal, p, cx);
        let parent = pane.parent();
        let offset = usize::from(parent.is_some());
        let total = count + offset;
        let tab_id = self.active_tab().unwrap().id;
        let scroll = self.file_ui.scroll[&(tab_id, side)].clone();
        let selected = pane.selected_count();
        // The automatic arrival highlight is feedback, not a request to
        // copy the same items back. Only show the user's current selection.
        let show_selection = active
            && selected > 0
            && pane.received.is_none()
            && !browser.transferring()
            && !self.file_ui.sweeping()
            && !cx.has_active_drag();
        let bottom = if browser.transfer.is_some() { 62. } else { 14. };
        let motion = self.ui.motion.frame;
        let enter = if terminal { 0. } else { motion.page };
        let folder = motion.directory[side];
        let list = uniform_list(
            SharedString::from(format!("files-list-{tab_id}-{side}")),
            total,
            cx.processor(move |app, range: std::ops::Range<usize>, _, cx| {
                let mut rows = Vec::with_capacity(range.len());
                for index in range {
                    let Some(pane) = app.file_pane(side) else {
                        continue;
                    };
                    if index < offset {
                        let path = parent.clone().unwrap();
                        rows.push(
                            id(format!("files-parent-{side}"))
                                .flex()
                                .items_center()
                                .h(px(cols.row_height))
                                .pl(px(11.))
                                .pr(px(11.))
                                .gap(px(7.))
                                .button_motion()
                                .hover(move |s| s.bg(p.bg_surface_alt))
                                .child(Icon::FolderSolid.draw(18., p.accent))
                                .child("..")
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    app.navigate(side, path.clone(), Navigation::Visit, cx)
                                }))
                                .into_any_element(),
                        );
                    } else if let Some(&n) = indices.get(index - offset)
                        && let Some(entry) = pane.entries.get(n)
                    {
                        rows.push(app.render_file_row(side, entry, cols, active, p, cx));
                    }
                }
                rows
            }),
        )
        .track_scroll(&scroll)
        .size_full()
        .when(show_selection || browser.transfer.is_some(), |list| {
            list.pb(px(bottom + 36.))
        });
        let mut table = id(format!("files-drop-{side}"))
            .relative()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |app, e: &MouseDownEvent, _, _| {
                    app.prepare_marquee(side, cols.row_height, count, e);
                }),
            )
            .flex_1()
            .min_h(px(0.))
            .w_full()
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |app, e: &MouseDownEvent, _, cx| {
                    if let Some(pane) = app.file_pane_mut(side) {
                        pane.clear_selection();
                    }
                    app.file_ui.popup = Some(Popup::Actions(side, e.position));
                    app.focused_target = FocusedTarget::None;
                    cx.notify();
                }),
            )
            .on_click(cx.listener(move |app, _, _, cx| {
                if let Some(browser) = app.active_tab_mut().and_then(WorkspaceTab::files_mut) {
                    browser.active = side;
                    browser.current_mut().clear_selection();
                    app.focused_target = FocusedTarget::None;
                    cx.notify();
                }
            }))
            .drag_over::<DragFile>(move |s, f, _, _| {
                if f.side != side {
                    s.bg(p.accent.opacity(0.13))
                } else {
                    s
                }
            })
            .on_drop(cx.listener(move |app, f: &DragFile, _, cx| app.drop_file(f, side, None, cx)))
            .drag_over::<TerminalPick>(move |s, _, _, _| s.bg(p.accent.opacity(0.13)))
            .on_drop(cx.listener(move |app, f: &TerminalPick, _, cx| {
                app.send_to(f, SendTarget::Pane(f.tab, side, None), cx)
            }));
        if total > 0 {
            table = table
                .overflow_hidden()
                .child(
                    div()
                        .size_full()
                        .opacity(1. - 0.42 * folder.abs().max(enter.abs()))
                        .child(list),
                )
                .child(self.file_scrollbar(side, scroll, p, cx));
        }
        if count == 0 {
            let msg = if let Some(loading) = &pane.loading {
                loading.as_str()
            } else if !pane.filter.trim().is_empty() {
                "没有匹配的文件"
            } else {
                "空目录"
            };
            table = table.child(
                div()
                    .absolute()
                    .top(relative(0.44))
                    .w_full()
                    .text_center()
                    .text_color(p.text_muted)
                    .child(msg.to_owned()),
            );
        }
        if let Some(rect) = self.marquee_rect(side) {
            table = table.child(
                id(format!("files-marquee-{side}"))
                    .absolute()
                    .left(rect.left())
                    .top(rect.top())
                    .w(rect.size.width)
                    .h(rect.size.height)
                    .bg(p.accent.opacity(0.12))
                    .border_1()
                    .border_color(p.accent.opacity(0.8))
                    .rounded(px(2.)),
            );
        }
        if let Some(edge) = self.column_guide(side) {
            table = table.child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right(px(edge - 0.5))
                    .w(px(1.))
                    .bg(p.accent.opacity(0.45)),
            );
        }
        body = body.child(header).child(table);
        if show_selection {
            let copy = !terminal && !browser.panes[1 - side].choose_server;
            let details = if let Some(entry) = pane.selected_entry() {
                if entry.kind.is_container() {
                    "1 个目录".to_owned()
                } else {
                    format_bytes(entry.size)
                }
            } else {
                format!("已选 {selected} 项")
            };
            let inset = if cols.trailing > 0. && width < 310. {
                glass::TOOL_CLEARANCE
            } else {
                9.
            };
            let mut pill = glass::surface(
                id(format!("files-selection-{side}"))
                    .relative()
                    .occlude()
                    .flex()
                    .h(px(34.))
                    .items_center()
                    .max_w(relative(1.0))
                    .pl(px(12.))
                    .pr(px(if copy { 3. } else { 12. }))
                    .gap(px(9.))
                    .text_size(px(12.))
                    .text_color(p.text_secondary),
                p,
                true,
                0.18,
            )
            .child(div().min_w(px(0.)).truncate().child(details));
            if copy {
                let label = if side == LEFT {
                    "复制到右侧"
                } else {
                    "复制到左侧"
                };
                let arrow = if side == LEFT {
                    Icon::Swap
                } else {
                    Icon::ArrowLeft
                };
                let enough = width - inset >= 191.;
                pill = pill.child(
                    id(format!("files-transfer-{side}"))
                        .h(px(26.))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .px(px(9.))
                        .gap(px(5.))
                        .button_motion()
                        .text_color(p.text_primary)
                        .rounded_full()
                        .bg(p.text_primary.opacity(0.08))
                        .hover(move |s| s.bg(p.text_primary.opacity(0.17)))
                        .tooltip(hint(label, p))
                        .when(side == RIGHT, |s| s.child(arrow.draw(15., p.text_primary)))
                        .when(enough, |s| s.child(label))
                        .when(side == LEFT, |s| s.child(arrow.draw(15., p.text_primary)))
                        .on_click(cx.listener(move |app, _, _, cx| app.copy_selected(side, cx))),
                );
            }
            body = body.child(
                div()
                    .absolute()
                    .left(px(9.))
                    .right(px(inset))
                    .bottom(px(bottom))
                    .flex()
                    .justify_center()
                    .child(self.present(pill, ("selection-in", side), 8., cx)),
            );
        }
        body.into_any_element()
    }

    fn render_breadcrumbs(
        &self,
        side: Side,
        width: f32,
        terminal: bool,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pane = self.file_pane(side).unwrap();
        let mut nav = div()
            .debug_selector(move || format!("files-navigation-{side}"))
            .h(px(35.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(2.))
            .px(px(7.));
        let mut reserved = 40.;
        for (icon, tag, label, path, action) in [
            (
                Icon::Back,
                "back",
                "后退",
                pane.history.last().cloned(),
                Navigation::Back,
            ),
            (
                Icon::Chevron,
                "forward",
                "前进",
                pane.forward.last().cloned(),
                Navigation::Forward,
            ),
        ] {
            let enabled = path.is_some();
            if terminal && !enabled {
                continue;
            }
            reserved += 24.;
            nav = nav.child(
                icon_button(
                    format!("files-{tag}-{side}"),
                    icon,
                    label,
                    p,
                    cx.listener(move |app, _, _, cx| {
                        if let Some(path) = &path {
                            app.navigate(side, path.clone(), action, cx);
                        }
                    }),
                )
                .size(px(22.))
                .when(!enabled, |s| s.opacity(0.35).cursor_default()),
            );
        }
        if side == RIGHT
            && pane.fs.protocol() == ProtocolKind::LocalTerminal
            && self
                .active_tab()
                .is_some_and(|tab| matches!(tab.kind, TabKind::LocalTerminal { ssh: None, .. }))
        {
            reserved += 24.;
            let follow = self
                .active_tab()
                .and_then(WorkspaceTab::files)
                .is_some_and(|b| b.follow);
            nav = nav.child(
                icon_button(
                    "files-follow",
                    Icon::Pin,
                    if follow {
                        "正在跟随终端目录，点击暂停"
                    } else {
                        "跟随终端目录"
                    },
                    p,
                    cx.listener(|app, _, _, cx| {
                        if let Some(browser) =
                            app.active_tab_mut().and_then(WorkspaceTab::files_mut)
                        {
                            browser.follow = !browser.follow;
                        }
                        cx.notify();
                    }),
                )
                .size(px(22.))
                .rounded_full()
                .when(follow, |s| s.bg(p.text_primary.opacity(0.1))),
            );
        }
        if self.focused_target == FocusedTarget::FilePath(side) {
            return nav
                .child(
                    id(format!("files-address-{side}"))
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .h(px(27.))
                        .rounded(px(5.))
                        .pl(px(7.))
                        .pr(px(2.))
                        .bg(p.bg_input)
                        .border_1()
                        .border_color(p.border_focus)
                        .on_mouse_down_out(cx.listener(move |app, _: &MouseDownEvent, _, cx| {
                            app.finish_path(side, false, cx)
                        }))
                        .child(Icon::Folder.draw(14., p.accent))
                        .child(self.render_row_input_box(
                            "files-path-input",
                            FocusedTarget::FilePath(side),
                            &self.file_ui.input,
                            "目录路径",
                            p,
                            cx,
                        ))
                        .child(
                            icon_button(
                                "files-path-go",
                                Icon::Return,
                                "前往",
                                p,
                                cx.listener(move |app, _, _, cx| app.finish_path(side, true, cx)),
                            )
                            .size(px(21.)),
                        ),
                )
                .into_any_element();
        }
        let mut crumbs = vec![];
        let mut current = Some(pane.current_path.clone());
        let mut space = width - if terminal { reserved } else { 100. };
        while let Some(path) = current {
            let label = path
                .trim_end_matches(['/', '\\'])
                .rsplit(['/', '\\'])
                .next()
                .filter(|x| !x.is_empty())
                .unwrap_or("/")
                .to_string();
            let need = (label.chars().map(|c| c.width().unwrap_or(1)).sum::<usize>() as f32 * 7.
                + 40.)
                .min(190.);
            if !crumbs.is_empty() && (need > space || label == "/") {
                break;
            }
            space -= need;
            current = pane.parent_of(&path);
            crumbs.push((label, path));
            if crumbs.len() >= 8 {
                break;
            }
        }
        let mut content = id(format!("files-path-{side}"))
            .flex_1()
            .min_w(px(0.))
            .h_full()
            .flex()
            .items_center()
            .overflow_hidden()
            .cursor_text()
            .on_click(cx.listener(move |app, _, _, cx| app.edit_path(side, cx)));
        let count = crumbs.len();
        for (n, (label, path)) in crumbs.into_iter().rev().enumerate() {
            if n > 0 {
                content = content.child(Icon::Chevron.draw(13., p.text_muted));
            }
            content = content.child(
                id(format!("files-crumb-{side}-{n}"))
                    .min_w(px(0.))
                    .max_w(px(188.))
                    .px(px(5.))
                    .h(px(24.))
                    .rounded(px(4.))
                    .button_motion()
                    .hover(move |s| s.bg(p.bg_surface_alt))
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .on_click(cx.listener(move |app, _, _, cx| {
                        cx.stop_propagation();
                        if n + 1 == count {
                            app.edit_path(side, cx);
                        } else {
                            app.navigate(side, path.clone(), Navigation::Visit, cx);
                        }
                    }))
                    .when(!terminal || n == 0, |s| {
                        s.child(Icon::FolderSolid.draw(15., p.accent))
                    })
                    .child(
                        div()
                            .min_w(px(0.))
                            .truncate()
                            .text_ellipsis_middle()
                            .child(label),
                    ),
            );
        }
        nav.child(content)
            .child(
                icon_button(
                    format!("files-refresh-{side}"),
                    Icon::Restart,
                    "刷新",
                    p,
                    cx.listener(move |app, _, _, cx| {
                        if let Some(tab) = app.active_tab() {
                            app.refresh(tab.id, side, cx);
                        }
                    }),
                )
                .size(px(22.)),
            )
            .into_any_element()
    }

    fn render_file_row(
        &self,
        side: Side,
        entry: &FileEntry,
        cols: Columns,
        active: bool,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pane = self.file_pane(side).unwrap();
        let selected = pane.is_selected(&entry.path);
        let fg = p.text_primary;
        let muted = if selected && active {
            p.text_secondary
        } else {
            p.text_muted
        };
        let (glyph, color) = file_icon(entry, p);
        let text = if cols.row_height < 35. {
            String::new()
        } else {
            mode_string(entry)
        };
        let drag = DragFile {
            tab_id: self.active_tab().unwrap().id,
            side,
            generation: pane.generation,
            entries: if selected && pane.selected_count() > 1 {
                pane.selected_entries()
            } else {
                Arc::from([entry.clone()])
            },
        };
        let on_click = entry.clone();
        let on_menu = entry.clone();
        let path = entry.path.clone();
        let cell_name = entry.name.clone();
        // The row and its column edges never move during a transition.
        let animation = self.ui.motion.frame;
        let dx = ((animation.page + animation.directory[side] + animation.sidebar) * 7.)
            .clamp(-7., 7.)
            .round();
        let mut row = id(format!("file-{side}-{}", entry.name))
            .w_full()
            .h(px(cols.row_height))
            .flex()
            .items_center()
            .text_size(px(11.))
            .text_color(muted)
            .when(selected, |s| {
                s.bg(if active {
                    p.accent_soft
                } else {
                    p.bg_surface_alt
                })
            })
            .when(!selected, |s| s.hover(move |s| s.bg(p.bg_surface_alt)))
            .when(!selected && entry.name.starts_with('.'), |s| {
                s.opacity(0.62)
            })
            .on_click(cx.listener(move |app, e: &ClickEvent, _, cx| {
                let mods = selection_modifiers(e);
                if e.click_count() >= 2 && !mods.shift && !mods.platform && !mods.control {
                    app.open_item(side, on_click.clone(), cx);
                } else {
                    app.select_file(side, &on_click, mods);
                }
                cx.stop_propagation();
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |app, e: &MouseDownEvent, _, cx| {
                    if app.file_ui.ctrl_click(e) {
                        app.select_file(
                            side,
                            &on_menu,
                            gpui::Modifiers {
                                control: true,
                                ..e.modifiers
                            },
                        );
                        cx.stop_propagation();
                        cx.notify();
                        return;
                    }
                    if app
                        .file_pane(side)
                        .is_some_and(|pane| pane.is_selected(&on_menu.path))
                    {
                        if let Some(b) = app.active_tab_mut().and_then(WorkspaceTab::files_mut) {
                            b.active = side;
                        }
                        app.focused_target = FocusedTarget::None;
                    } else {
                        app.select_file(side, &on_menu, gpui::Modifiers::none());
                    }
                    app.file_ui.popup = Some(Popup::Actions(side, e.position));
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .on_drag(drag, move |drag, offset, _, cx| {
                let entry = &drag.entries[0];
                cx.new(|_| {
                    send_view::LiftedFile::new(
                        &entry.name,
                        entry.kind.is_container(),
                        drag.entries.len(),
                        offset,
                        p,
                    )
                })
            })
            .when(entry.kind.is_container(), |s| {
                let dir = path.clone();
                s.drag_over::<TerminalPick>(move |s, _, _, _| {
                    s.bg(p.accent_soft).border_1().border_color(p.accent)
                })
                .on_drop(cx.listener(move |app, f: &TerminalPick, _, cx| {
                    app.send_to(f, SendTarget::Pane(f.tab, side, Some(dir.clone())), cx)
                }))
                .drag_over::<DragFile>(move |s, f, _, _| {
                    if f.side != side {
                        s.bg(p.accent.opacity(0.47))
                    } else {
                        s
                    }
                })
                .on_drop(cx.listener(move |app, f: &DragFile, _, cx| {
                    cx.stop_propagation();
                    app.drop_file(f, side, Some(path.clone()), cx);
                }))
            })
            .child(
                div()
                    .debug_selector(move || format!("file-name-cell-{side}-{cell_name}"))
                    .flex_1()
                    .min_w(px(0.))
                    .pl(px(11. + dx))
                    .pr(px(11. - dx))
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .child(glyph.draw(18., if selected && active { p.accent } else { color }))
                    .child(
                        div()
                            .min_w(px(0.))
                            .flex_1()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .line_height(px(16.))
                                    .text_color(fg)
                                    .truncate()
                                    .text_ellipsis_middle()
                                    .child(entry.name.clone()),
                            )
                            .when(!text.is_empty(), |s| {
                                s.child(
                                    div()
                                        .text_size(px(10.))
                                        .line_height(px(12.))
                                        .font_family("Menlo")
                                        .truncate()
                                        .child(text),
                                )
                            }),
                    ),
            );
        row = row.pr(px(cols.trailing));
        let [date, size, kind] = cols.details();
        for (w, content) in [
            (date, date_string(entry, date < 120.)),
            (
                size,
                if entry.kind.is_container() {
                    if cols.row_height < 35. {
                        String::new()
                    } else {
                        "—".into()
                    }
                } else {
                    format_bytes(entry.size)
                },
            ),
            (kind, kind_label(entry)),
        ] {
            if w > 0. {
                row = row.child(
                    div()
                        .w(px(w))
                        .px(px(if w < 90. { 6. } else { 10. }))
                        .flex_shrink_0()
                        .truncate()
                        .child(content),
                );
            }
        }
        if selected && pane.received.is_some() {
            let base = if active {
                p.accent_soft
            } else {
                p.bg_surface_alt
            };
            return row
                .with_animation(
                    SharedString::from(format!("received-{side}-{}", entry.path)),
                    Animation::new(Duration::from_millis(850)).with_max_fps(30.),
                    move |el, t| el.bg(base.blend(p.success.opacity(0.36 * (1. - t).powi(2)))),
                )
                .into_any_element();
        }
        row.into_any_element()
    }

    fn render_transfer(
        &self,
        job: &TransferJob,
        detached: Option<u64>,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let progress = job.progress.lock().map(|g| *g).unwrap_or(Progress {
            route: Route::Negotiating,
            bytes: 0,
            total: 0,
            item: 1,
            items: 1,
            bytes_per_second: 0,
        });
        let (label, detail, color, icon) = match &job.result {
            Some(Ok(done)) => {
                let route = if done.direct > 0 && done.relayed > 0 {
                    format!("直传 {} · 中转 {}", done.direct, done.relayed)
                } else {
                    done.last_route.map_or("复制", Route::label).to_owned()
                };
                let speed = if progress.bytes_per_second > 0 {
                    format!(" · {}/s", format_bytes(progress.bytes_per_second))
                } else {
                    String::new()
                };
                (
                    format!("{route}完成"),
                    format!(
                        "{} 个文件 · {}{}",
                        done.files,
                        format_bytes(done.bytes),
                        speed
                    ),
                    p.success,
                    Icon::Check,
                )
            }
            Some(Err(error)) => ("未完成".into(), error.clone(), p.danger, Icon::Stop),
            None if job.cancel.load(Ordering::Acquire) => (
                "正在取消".into(),
                "等待当前操作结束".into(),
                p.warning,
                Icon::Stop,
            ),
            None => (
                progress.route.label().into(),
                if progress.route == Route::Negotiating {
                    "正在协商传输方式…".into()
                } else if progress.total == 0 {
                    format!(
                        "已传输 {}{}",
                        format_bytes(progress.bytes),
                        if progress.bytes_per_second > 0 {
                            format!(" · {}/s", format_bytes(progress.bytes_per_second))
                        } else {
                            String::new()
                        }
                    )
                } else {
                    format!(
                        "{} / {}{}",
                        format_bytes(progress.bytes),
                        format_bytes(progress.total),
                        if progress.bytes_per_second > 0 {
                            format!(" · {}/s", format_bytes(progress.bytes_per_second))
                        } else {
                            String::new()
                        }
                    )
                },
                p.accent,
                Icon::Transfer,
            ),
        };
        let stop = job.result.is_none();
        let selector =
            |base: &str| detached.map_or_else(|| base.to_owned(), |n| format!("{base}-{n}"));
        let mut bar = glass::surface(
            id(selector("files-transfer-status"))
                .relative()
                .occlude()
                .flex_shrink_0()
                .w_full()
                .max_w(px(510.))
                .min_w(px(0.))
                .flex()
                .flex_col()
                .overflow_hidden(),
            p,
            true,
            0.28,
        );
        if stop {
            let unknown = progress.total == 0 || progress.route == Route::Negotiating;
            let fraction = if unknown {
                1.
            } else {
                (progress.bytes as f32 / progress.total as f32).clamp(0., 1.)
            };
            let sweep = div()
                .absolute()
                .h_full()
                .w(relative(0.24))
                .rounded_full()
                .bg(if unknown {
                    p.accent
                } else {
                    p.text_primary.opacity(0.55)
                })
                .with_animation(
                    "transfer-sweep",
                    Animation::new(Duration::from_millis(1250))
                        .repeat()
                        .with_max_fps(30.),
                    |s, t| s.left(relative(-0.24 + 1.24 * t)),
                );
            bar = bar.child(
                div()
                    .absolute()
                    .left(px(22.))
                    .right(px(22.))
                    .bottom(px(2.))
                    .h(px(2.))
                    .rounded_full()
                    .bg(p.bg_surface_alt)
                    .child(
                        div()
                            .relative()
                            .overflow_hidden()
                            .h_full()
                            .w(relative(fraction))
                            .when(!unknown, |s| s.bg(color))
                            .child(sweep),
                    ),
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
                .child(icon.draw(16., color))
                .child(div().flex_shrink_0().text_color(color).child(label))
                .child(div().flex_1().min_w(px(0.)).truncate().child(
                    if stop && progress.items > 1 {
                        format!("第 {}/{} 项 · {}", progress.item, progress.items, job.name)
                    } else {
                        job.name.clone()
                    },
                ))
                .child(
                    id(selector("transfer-detail"))
                        .max_w(relative(0.55))
                        .truncate()
                        .tooltip(hint(detail.clone(), p))
                        .text_color(p.text_secondary)
                        .child(detail),
                )
                .child(icon_button(
                    selector("transfer-dismiss"),
                    if stop { Icon::Stop } else { Icon::Close },
                    if stop { "取消传输" } else { "关闭" },
                    p,
                    cx.listener(move |app, _, _, cx| {
                        if let Some(tab) = detached {
                            if tab >= 10_000 {
                                let index = (tab - 10_000) as usize;
                                if !stop && index < app.file_ui.history.len() {
                                    app.file_ui.history.remove(index);
                                }
                            } else {
                                if stop {
                                    if let Some(job) = app.file_ui.detached.get(&tab) {
                                        job.cancel.store(true, Ordering::Release);
                                    }
                                } else if let Some(job) = app.file_ui.detached.remove(&tab) {
                                    app.file_ui.history.push(job);
                                    if app.file_ui.history.len() > 32 {
                                        app.file_ui.history.remove(0);
                                    }
                                }
                            }
                        } else if let Some(b) =
                            app.active_tab_mut().and_then(WorkspaceTab::files_mut)
                        {
                            if stop {
                                if let Some(j) = &b.transfer {
                                    j.cancel.store(true, Ordering::Release);
                                }
                            } else {
                                if let Some(job) = b.transfer.take() {
                                    app.file_ui.history.push(job);
                                    if app.file_ui.history.len() > 32 {
                                        app.file_ui.history.remove(0);
                                    }
                                }
                            }
                        }
                        cx.notify();
                    }),
                )),
        )
        .into_any_element()
    }
}

/// Derive the thumb from GPUI's actual viewport so filtering and resizing need no
/// separate scroll model. Offsets in GPUI are negative below the first row.
struct Track {
    y: Pixels,
    travel: Pixels,
    thumb: Pixels,
    top: Pixels,
    max: Pixels,
}

impl Track {
    fn measure(scroll: &gpui::ScrollHandle) -> Option<Self> {
        let height = scroll.bounds().size.height;
        let max = scroll.max_offset().y;
        if height <= px(25.) || max <= px(0.) {
            return None;
        }
        let thumb = (height * (height / (height + max))).max(px(22.));
        let travel = height - thumb;
        let top = travel * (-scroll.offset().y / max).clamp(0., 1.);
        Some(Self {
            y: scroll.bounds().top(),
            travel,
            thumb,
            top,
            max,
        })
    }
}

impl RtermxApp {
    fn scroll_file_thumb(&self, side: Side, y: Pixels, grab: Pixels) {
        let Some(tab) = self.active_tab() else { return };
        let Some(scroll) = self.file_ui.scroll.get(&(tab.id, side)) else {
            return;
        };
        let handle = &scroll.0.borrow().base_handle;
        if let Some(track) = Track::measure(handle) {
            let fraction = ((y - track.y - grab) / track.travel).clamp(0., 1.);
            handle.set_offset(gpui::point(px(0.), -track.max * fraction));
        }
    }

    fn file_scrollbar(
        &self,
        side: Side,
        scroll: UniformListScrollHandle,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let handle = scroll.0.borrow().base_handle.clone();
        let input = handle.clone();
        let grabbed = self.file_ui.thumb_drag.is_some_and(|(n, _)| side == n);
        id(format!("files-scroll-{side}"))
            .absolute()
            .top_0()
            .bottom_0()
            .right(px(3.))
            .w(px(8.))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |app, e: &MouseDownEvent, _, cx| {
                    if let Some(track) = Track::measure(&input) {
                        let y = e.position.y - track.y - track.top;
                        let grab = if y >= px(0.) && y <= track.thumb {
                            y
                        } else {
                            track.thumb * 0.5
                        };
                        app.file_ui.thumb_drag = Some((side, grab));
                        app.scroll_file_thumb(side, e.position.y, grab);
                        cx.stop_propagation();
                        cx.notify();
                    }
                }),
            )
            .child(
                gpui::canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        if let Some(track) = Track::measure(&handle) {
                            let rect = gpui::Bounds::new(
                                gpui::point(bounds.left() + px(2.), bounds.top() + track.top),
                                gpui::size(px(4.), track.thumb),
                            );
                            window.paint_quad(
                                gpui::fill(
                                    rect,
                                    p.text_muted.opacity(if grabbed { 0.9 } else { 0.47 }),
                                )
                                .corner_radii(px(2.)),
                            );
                        }
                    },
                )
                .size_full(),
            )
    }
}
