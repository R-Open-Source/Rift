//! The local bridge resolves the exact PTY process requested by a client.
//! It never types into whichever tab happens to be selected or into a dialog.
use super::*;
use rtermx_core::ControlAccess;
use rtermx_desktop::control::{Command, ControlServer, Reply, default_directory};

#[derive(Default)]
pub(super) struct LocalControl {
    server: Option<ControlServer>,
    directory: Option<PathBuf>,
    error: Option<String>,
}
impl LocalControl {
    pub(super) fn access(&self) -> ControlAccess {
        self.server
            .as_ref()
            .map_or(ControlAccess::Disabled, |s| s.access)
    }
}

impl RtermxApp {
    /// Alternate private run directory for hosts embedding the app and for
    /// integration tests. Cannot redirect a listener which is already running.
    pub fn set_control_directory(&mut self, path: PathBuf) {
        if self.control.server.is_none() {
            self.control.directory = Some(path);
        }
    }

    pub(super) fn process_control(&mut self, cx: &mut Context<Self>) {
        for _ in 0..16 {
            let Some(query) = self
                .control
                .server
                .as_ref()
                .and_then(ControlServer::next_query)
            else {
                break;
            };
            query.respond(|command| self.dispatch_terminal_command(command, cx));
        }
    }

    fn start_control(&mut self, access: ControlAccess) -> Result<(), String> {
        self.control.server = None;
        if access == ControlAccess::Disabled {
            return Ok(());
        }
        let dir = self
            .control
            .directory
            .clone()
            .map_or_else(default_directory, Ok)?;
        self.control.server = Some(ControlServer::start(&dir, access, self.make_wake())?);
        Ok(())
    }

    pub(super) fn restore_control(&mut self) {
        if let Err(message) = self.start_control(self.settings.settings().terminal_control) {
            self.status_message = format!("本机控制未启动，{message}");
            self.control.error = Some(message);
        }
    }
    pub fn set_terminal_control(&mut self, access: ControlAccess, cx: &mut Context<Self>) {
        self.control.error = None;
        let mut next = self.settings.clone();
        next.settings_mut().terminal_control = access;
        let result = self
            .start_control(access)
            .and_then(|()| next.save().map_err(|e| e.to_string()));
        match result {
            Ok(()) => {
                self.settings = next;
                self.status_message = match access {
                    ControlAccess::Disabled => "本机控制已关闭",
                    ControlAccess::ReadOnly => "本机控制已切换为只读",
                    ControlAccess::ReadWrite => "本机控制已允许读写",
                }
                .into();
            }
            Err(e) => {
                self.control.server = None;
                self.settings.settings_mut().terminal_control = ControlAccess::Disabled;
                let _ = self.settings.save();
                self.control.error = Some(format!("本机控制已关闭，{e}"));
            }
        }
        cx.notify();
    }
    fn dispatch_terminal_command(
        &mut self,
        command: Command,
        cx: &mut Context<Self>,
    ) -> Result<Reply, String> {
        if !command.allowed(self.control.access()) {
            return Err("当前未授权该操作".into());
        }
        let pid = match &command {
            Command::Sessions => {
                let mut list = String::new();
                for tab in &self.tabs {
                    if let TabKind::LocalTerminal { session, .. } = &tab.kind
                        && let Some(pid) = session.process_id()
                    {
                        let marker = if Some(tab.id) == self.active_tab().map(|t| t.id) {
                            "*"
                        } else {
                            ""
                        };
                        let title = tab.display_title().replace(char::is_control, " ");
                        list.push_str(&format!(
                            "{pid}\t{marker}\t{}\t{title}\n",
                            tab.protocol().scheme()
                        ));
                    }
                }
                return Ok(Reply::Text(list));
            }
            Command::New(directory) => {
                if self.show_new_profile_modal || self.active_authentication() {
                    return Err("请先完成当前对话框".into());
                }
                let prev = self.tabs.len();
                self.open_embedded_local_terminal(
                    "本地终端".into(),
                    LocalTerminalConfig {
                        working_dir: directory.clone(),
                        ..Default::default()
                    },
                );
                if self.tabs.len() <= prev {
                    return Err(self.status_message.clone());
                }
                let Some(TabKind::LocalTerminal { session, .. }) =
                    self.active_tab().map(|t| &t.kind)
                else {
                    return Err("未能打开本地终端".into());
                };
                let pid = session.process_id().ok_or("未能确定终端进程")?;
                cx.notify();
                return Ok(Reply::Text(format!("{pid}\n")));
            }
            Command::Read(id, _)
            | Command::Keys(id, _)
            | Command::Write(id, _)
            | Command::Events(id)
            | Command::Follow(id) => *id,
        };
        let tab=self.tabs.iter().find(|tab|matches!(&tab.kind,TabKind::LocalTerminal{session,..} if session.process_id()==Some(pid)))
            .ok_or("未找到指定会话，请用 rtermx ctl sessions 查看在线终端")?;
        let TabKind::LocalTerminal { session, ssh, .. } = &tab.kind else {
            return Err("不是终端会话".into());
        };
        if !session.is_alive() || ssh.as_ref().is_some_and(|s| s.socket().is_none()) {
            return Err("终端尚未通过 SSH 认证或已断开".into());
        }
        let payload = match command {
            Command::Read(_, rows) => {
                let text = session.read_text(rows).map_err(|e| e.to_string())?;
                return Ok(Reply::Text(if text.is_empty() {
                    text
                } else {
                    format!("{text}\n")
                }));
            }
            Command::Events(_) | Command::Follow(_) => {
                return session
                    .subscribe_output()
                    .map(Reply::Feed)
                    .map_err(|e| e.to_string());
            }
            Command::Write(_, data) => data,
            Command::Keys(_, keys) => {
                let application = session.snapshot().application_cursor;
                let mut bytes = Vec::new();
                for key in keys {
                    let keystroke = gpui::Keystroke::parse_with_os(
                        &key,
                        if cfg!(target_os = "macos") {
                            gpui::OperatingSystem::Mac
                        } else {
                            gpui::OperatingSystem::Linux
                        },
                    )
                    .map_err(|_| "无法识别按键")?;
                    let event = KeyDownEvent {
                        keystroke,
                        is_held: false,
                        prefer_character_input: false,
                    };
                    bytes.extend(
                        crate::terminal_view::key_bytes(&event, application)
                            .ok_or("该组合键无法发送到终端")?,
                    );
                }
                bytes
            }
            Command::Sessions | Command::New(_) => unreachable!(),
        };
        // All bytes, including a named key sequence, enter the PTY's single
        // bounded input FIFO in one operation. Never select or refocus the tab.
        session.write_bytes(&payload).map_err(|e| e.to_string())?;
        cx.notify();
        Ok(Reply::Text(String::new()))
    }

    pub(super) fn control_settings(&self, p: ThemePalette, cx: &mut Context<Self>) -> gpui::Div {
        let access = self.control.access();
        let mut choices = div()
            .flex()
            .p(px(3.))
            .rounded(px(7.))
            .bg(p.bg_surface_alt)
            .gap(px(3.));
        for (id, mode, label) in [
            ("control-off", ControlAccess::Disabled, "关闭"),
            ("control-read", ControlAccess::ReadOnly, "只读"),
            ("control-write", ControlAccess::ReadWrite, "读写"),
        ] {
            let selected = access == mode;
            choices = choices.child(
                div()
                    .id(id)
                    .debug_selector(move || id.into())
                    .px(px(14.))
                    .h(px(29.))
                    .rounded(px(5.))
                    .flex()
                    .items_center()
                    .button_motion()
                    .text_size(px(12.))
                    .text_color(if selected { p.accent } else { p.text_secondary })
                    .when(selected, |s| s.bg(p.accent_soft))
                    .when(!selected, |s| s.hover(move |s| s.bg(p.bg_elevated)))
                    .on_click(cx.listener(move |app, _, _, cx| app.set_terminal_control(mode, cx)))
                    .child(label),
            );
        }
        let mut panel=div().flex().flex_col().flex_shrink_0().gap(px(9.))
            .child(div().flex().items_center().justify_between().flex_wrap().gap(px(8.))
                .child(div().text_size(px(14.)).font_weight(gpui::FontWeight::SEMIBOLD).child("本机终端控制")).child(choices))
            .child(div().text_size(px(12.)).text_color(if access==ControlAccess::ReadWrite{p.warning}else{p.text_secondary}).child(
                match access{
                    ControlAccess::Disabled=>"允许本机同一账户的程序通过 rtermx ctl 访问会话。只读可查看终端输出，读写还可执行命令。",
                    ControlAccess::ReadOnly=>"同一账户的程序可读取本地与 SSH 终端的屏幕、历史和实时输出。",
                    ControlAccess::ReadWrite=>"同一账户的程序可读取全部终端内容、创建会话，并在本地和 SSH 终端执行命令。",
                }));
        if let Some(e) = &self.control.error {
            panel = panel.child(div().text_color(p.danger).child(e.clone()));
        }
        if access != ControlAccess::Disabled {
            panel = panel.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .py(px(6.))
                    .px(px(10.))
                    .rounded(px(7.))
                    .bg(p.bg_input)
                    .child(dot(p.success))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .truncate()
                            .text_size(px(12.))
                            .child("rtermx ctl sessions"),
                    )
                    .child(icon_button(
                        "control-copy",
                        Icon::Copy,
                        "复制列出会话的命令",
                        p,
                        cx.listener(|app, _, _, cx| {
                            let bin = std::env::current_exe()
                                .map(|p| p.display().to_string())
                                .unwrap_or_else(|_| "rtermx".into());
                            let cmd = format!("'{}' ctl sessions", bin.replace('\'', "'\\''"));
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(cmd));
                            app.status_message = "已复制命令".into();
                            cx.notify();
                        }),
                    )),
            );
        }
        panel
    }
}
