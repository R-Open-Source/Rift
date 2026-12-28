//! Transfers originating from a terminal listing. Dragging never writes to
//! either PTY. A drop binds to a concrete destination and presents both paths
//! before resolving the source with stat on a background thread.
mod open;
use super::*;
use crate::terminal_listing::{ListingItem, valid_leaf};
use std::path::Path;

#[derive(Clone)]
pub(in crate::app) struct TerminalPick {
    pub(super) tab: u64,
    pub(super) pid: Option<u32>,
    // A nonempty, immutable snapshot shared by the hit areas, destination
    // tray and drag payload. It stays bound to the original PTY.
    pub(super) items: Arc<[ListingItem]>,
    pub(super) directory: String,
    pub(super) reported: bool,
    pub(super) mixed: bool,
}

impl TerminalPick {
    pub(super) fn new(
        tab: u64,
        pid: Option<u32>,
        items: Arc<[ListingItem]>,
        cwd: Option<&str>,
    ) -> Self {
        let mixed = items.iter().skip(1).any(|e| !e.shares_parent(&items[0]));
        let mut pick = Self {
            tab,
            pid,
            items,
            directory: String::new(),
            reported: false,
            mixed,
        };
        pick.update_directory(cwd);
        pick
    }

    pub(in crate::app) fn len(&self) -> usize {
        self.items.len()
    }

    pub(in crate::app) fn clipboard_text(&self) -> String {
        self.items
            .iter()
            .map(|item| item.display.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub(super) fn label(&self) -> String {
        batch_label(&self.items[0].name, self.items.len())
    }

    /// For a single parent the input is its actual path. For git/tree/find
    /// output spanning multiple parents it is the base for relative paths.
    pub(super) fn needs_base(&self) -> bool {
        !self.mixed
            || self
                .items
                .iter()
                .any(|e| e.source_directory(None).is_none())
    }

    fn update_directory(&mut self, cwd: Option<&str>) {
        let dir = if self.mixed {
            cwd.map(str::to_owned)
        } else {
            self.items[0].source_directory(cwd)
        };
        if let Some(dir) = dir {
            self.directory = dir;
            self.reported = true;
        }
    }

    pub(super) fn parent(&self, item: &ListingItem) -> Option<String> {
        let base = (!self.directory.is_empty()).then_some(self.directory.as_str());
        if self.mixed {
            item.source_directory(base)
        } else {
            base.map(str::to_owned)
        }
    }

    fn path(&self, fs: &dyn RemoteFs, item: &ListingItem) -> Result<String, ProtocolError> {
        let dir = self
            .parent(item)
            .filter(|d| valid_source_dir(d))
            .ok_or_else(|| {
                ProtocolError::InvalidConfig(format!("请核对「{}」的源目录", item.name))
            })?;
        transfer::child_path(fs.protocol(), &expand_directory(fs, dir), &item.name)
    }

    fn note_metadata(item: &mut ListingItem, kind: FileKind, size: u64) {
        item.kind = Some(kind);
        if kind == FileKind::File {
            item.bytes = Some(size);
        }
    }

    fn refresh_local(&mut self, pid: u32) {
        if let Some(cwd) = cwd_for_pid(pid) {
            self.update_directory(Some(&cwd));
        }
        let fs = LocalFs::user_home();
        for i in 0..self.items.len() {
            let item = &self.items[i];
            if let Ok(path) = self.path(&fs, item)
                && let Ok(entry) = fs.stat(&path)
                && item.matches(entry.kind, entry.size)
            {
                Self::note_metadata(
                    &mut Arc::make_mut(&mut self.items)[i],
                    entry.kind,
                    entry.size,
                );
            }
        }
    }
}

fn valid_source_dir(path: &str) -> bool {
    safe_directory(path) && (Path::new(path).is_absolute() || path == "~" || path.starts_with("~/"))
}

#[derive(Clone)]
pub(in crate::app) enum SendTarget {
    Transfers,
    Session(u64),
    Pane(u64, Side, Option<String>),
    Saved(String),
    Local,
}

pub(super) struct PendingSend {
    pub(super) pick: TerminalPick,
    pub(super) target: u64,
    pub(super) side: Side,
    pub(super) choosing: bool,
    folder: Option<String>,
    // Keep the foreground thread free while refreshing local cwd at drop time.
    checking_directory: Option<Arc<()>>,
}

pub(super) struct PathDialog {
    pub(super) pick: TerminalPick,
    /// Opening one file only needs the source directory. A transfer binds
    /// to both the source and the exact generation of the destination pane.
    pub(super) destination: Option<Destination>,
    pub(super) picker: Option<DirectoryPicker>,
}

pub(super) struct Destination {
    tab: u64,
    pub(super) side: Side,
    pub(super) directory: String,
    generation: u64,
}

pub(super) struct DirectoryPicker {
    pub(super) field: FocusedTarget,
    pub(super) loading: bool,
    pub(super) folders: Vec<String>,
    pub(super) parent: Option<String>,
    pub(super) found: bool,
    request: Arc<()>,
}

pub(in crate::app) fn cwd_for_pid(pid: u32) -> Option<String> {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    let pid = Pid::from_u32(pid);
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        true,
        ProcessRefreshKind::nothing()
            .without_tasks()
            .with_cwd(UpdateKind::Always),
    );
    system.process(pid)?.cwd()?.to_str().map(str::to_owned)
}

enum Source {
    Mounted(Arc<dyn RemoteFs>),
    Ssh(Box<ConnectionProfile>, PathBuf),
}

impl Source {
    fn open(self) -> Result<Arc<dyn RemoteFs>, ProtocolError> {
        Ok(match self {
            Self::Mounted(fs) => fs,
            Self::Ssh(profile, socket) => Arc::from(rift_protocols::open_storage(
                &profile,
                &SessionAuth {
                    ssh_control: Some(socket),
                    ..Default::default()
                },
            )?),
        })
    }

    fn resolve(
        self,
        pick: TerminalPick,
        cancel: &AtomicBool,
    ) -> Result<TransferSource, ProtocolError> {
        let fs = self.open()?;
        let mut files = Vec::with_capacity(pick.items.len());
        for item in pick.items.iter() {
            if cancel.load(Ordering::Acquire) {
                return Err(ProtocolError::Other("传输已取消".into()));
            }
            let path = pick.path(&*fs, item)?;
            let mut file = fs.stat(&path).map_err(|err| match err {
                ProtocolError::NotFound(_) => {
                    ProtocolError::NotFound(format!("{path}，请核对源目录"))
                }
                other => other,
            })?;
            if !item.matches(file.kind, file.size) {
                return Err(ProtocolError::Other(format!(
                    "「{}」的类型或大小与终端列表不符，请刷新列表后重试",
                    item.name
                )));
            }
            file.name = item.name.clone();
            file.path = path;
            files.push(file);
        }
        Ok((fs, files.into()))
    }
}

fn expand_directory(fs: &dyn RemoteFs, directory: String) -> String {
    if fs.protocol() == ProtocolKind::S3 {
        return directory.trim_matches('/').into();
    }
    if directory == "~" || directory.is_empty() {
        fs.root_path()
    } else if let Some(path) = directory.strip_prefix("~/") {
        format!("{}/{}", fs.root_path().trim_end_matches('/'), path)
    } else {
        directory
    }
}

fn safe_directory(path: &str) -> bool {
    !path.is_empty()
        && !path.chars().any(|c| {
            c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        && !path.split(['/', '\\']).any(|part| part == "..")
}

pub(super) fn default_side(tab: &WorkspaceTab) -> Option<Side> {
    match &tab.kind {
        TabKind::LocalTerminal { session, .. }
            if session.remote().is_none() && session.is_alive() =>
        {
            Some(RIGHT)
        }
        TabKind::RemoteProfile { .. } => Some(RIGHT),
        TabKind::FileBrowser { browser } => {
            // A local + bucket tab always receives on the bucket, even if the
            // user last selected a row in the local pane.
            let active = browser.active;
            [active, 1 - active]
                .into_iter()
                .find(|&n| !browser.panes[n].choose_server && browser.panes[n].profile.is_some())
                .or_else(|| {
                    [active, 1 - active]
                        .into_iter()
                        .find(|&n| !browser.panes[n].choose_server)
                })
        }
        _ => None,
    }
}

impl RiftApp {
    fn send_source(&self, pick: &TerminalPick) -> Option<Source> {
        let source = self.tabs.iter().find(|t| t.id == pick.tab)?;
        let TabKind::LocalTerminal { session, ssh, .. } = &source.kind else {
            return None;
        };
        if session.remote().is_some() || !session.is_alive() || session.process_id() != pick.pid {
            return None;
        }
        if ssh.is_none() && source.protocol() == ProtocolKind::LocalTerminal {
            return Some(Source::Mounted(Arc::new(LocalFs::user_home())));
        }
        let master = source.ssh_socket()?;
        if let Some(existing) = self
            .tabs
            .iter()
            .filter_map(WorkspaceTab::files)
            .flat_map(|b| &b.panes)
            .find(|p| !p.choose_server && p.ssh_socket.as_deref() == Some(master))
        {
            return Some(Source::Mounted(existing.fs.clone()));
        }
        if let Some(fs) = self.file_ui.edits.channel(master) {
            return Some(Source::Mounted(fs));
        }
        Some(Source::Ssh(
            Box::new(ssh::file_profile(source)?),
            master.to_owned(),
        ))
    }

    fn complete_ssh_directory(&self, pick: &mut TerminalPick) {
        if pick.directory.is_empty()
            && let Some(tab) = self.active_tab()
            && tab.protocol() == ProtocolKind::Ssh
            && let Some(pane) = tab.files().map(|b| &b.panes[RIGHT])
            && !pane.choose_server
            && pane.ssh_socket.is_some()
            && pane.ssh_socket.as_deref() == tab.ssh_socket()
        {
            pick.update_directory(Some(&pane.current_path));
        }
    }

    pub(in crate::app) fn send_to(
        &mut self,
        pick: &TerminalPick,
        dest: SendTarget,
        cx: &mut Context<Self>,
    ) {
        self.file_ui.picked = None;
        self.terminal_view_state.borrow_mut().clear_selection();
        if !self.active_tab().is_some_and(|t| t.id == pick.tab) {
            return;
        }
        let mut pick = pick.clone();
        let local_pid = pick.pid.filter(|_| {
            self.active_tab()
                .is_some_and(|t| t.protocol() == ProtocolKind::LocalTerminal)
        });
        self.complete_ssh_directory(&mut pick);
        let explicit_pane = matches!(dest, SendTarget::Pane(..));
        let mut choosing = false;
        let (side, folder) = match dest {
            SendTarget::Transfers => {
                self.enter_transfers();
                let tab = self.active_tab().unwrap();
                let side = default_side(tab);
                choosing = side.is_none();
                if self.can_retry_storage(tab.id) {
                    self.retry_active_remote_profile_async(cx);
                }
                (side.unwrap_or(LEFT), None)
            }
            SendTarget::Session(id) | SendTarget::Pane(id, _, _) => {
                let Some(index) = self.tabs.iter().position(|t| t.id == id) else {
                    return;
                };
                let Some(side) = default_side(&self.tabs[index]) else {
                    return;
                };
                self.select_tab(index);
                if !explicit_pane && self.can_retry_storage(id) {
                    self.retry_active_remote_profile_async(cx);
                }
                match dest {
                    SendTarget::Pane(_, n, folder) => (n, folder),
                    _ => (side, None),
                }
            }
            SendTarget::Saved(id) => {
                let Some(p) = self.store.get(&id).cloned().and_then(as_storage_profile) else {
                    return;
                };
                if p.kind() == ProtocolKind::Ssh {
                    self.enter_transfers();
                    let tab = self.active_tab().unwrap();
                    let browser = tab.files().unwrap();
                    if browser.transferring() || self.file_ui.awaiting_auth(tab.id) {
                        cx.notify();
                        return;
                    }
                    // Prefer an empty position. A drop on a saved host never
                    // starts a shell, even while the file workspace is empty.
                    let side = if browser.panes[LEFT].choose_server
                        && browser.panes[LEFT].loading.is_none()
                    {
                        LEFT
                    } else {
                        RIGHT
                    };
                    if browser.panes[side].loading.is_some() {
                        cx.notify();
                        return;
                    }
                    if side == RIGHT {
                        self.active_tab_mut().unwrap().dismiss_storage_request();
                    }
                    self.choose_profile(side, p, cx);
                    (side, None)
                } else {
                    self.open_profile_async(p.clone(), cx);
                    let Some(t) = self.active_tab().filter(|t| t.id != pick.tab) else {
                        return;
                    };
                    let side = t
                        .files()
                        .and_then(|b| {
                            b.panes.iter().position(|pane| {
                                pane.profile
                                    .as_ref()
                                    .is_some_and(|s| s.id == p.id && s.config == p.config)
                            })
                        })
                        .unwrap_or(RIGHT);
                    (side, None)
                }
            }
            SendTarget::Local => {
                self.open_local_files_tab_async(LocalFs::user_home(), cx);
                (LEFT, None)
            }
        };
        if self.active_tab().is_some_and(|t| {
            matches!(t.kind, TabKind::LocalTerminal { .. }) && !t.files().is_some_and(|b| b.visible)
        }) {
            self.toggle_files_panel(cx);
        }
        let Some(tab) = self.active_tab() else { return };
        let target = tab.id;
        // A terminal's file panel can be browsing a completely different
        // host. A drop on its session name must target the actual session.
        if !explicit_pane
            && let TabKind::LocalTerminal {
                config,
                ssh,
                files: Some(files),
                ..
            } = &tab.kind
            && !files.transferring()
            && files.panes[RIGHT].loading.is_none()
        {
            let pane = &files.panes[RIGHT];
            if ssh.is_some()
                && (pane.ssh_socket.is_none() || pane.ssh_socket.as_deref() != tab.ssh_socket())
            {
                self.mount_ssh(target, RIGHT, target, cx);
            } else if ssh.is_none() && pane.fs.protocol() != ProtocolKind::LocalTerminal {
                let fs = config
                    .working_dir
                    .clone()
                    .map(LocalFs::new)
                    .unwrap_or_else(LocalFs::user_home);
                self.switch_pane(RIGHT, FilePane::local(fs), cx);
            }
        }
        let Some(browser) = self.active_tab_mut().and_then(WorkspaceTab::files_mut) else {
            return;
        };
        if browser.transferring() {
            browser.panes[side].last_error = Some("当前传输尚未结束".into());
            cx.notify();
            return;
        }
        browser.active = side;
        let request = Arc::new(());
        self.file_ui.pending_send = Some(PendingSend {
            pick,
            target,
            side,
            choosing,
            folder,
            checking_directory: local_pid.map(|_| request.clone()),
        });
        if let Some(pid) = local_pid {
            let mut pick = self.file_ui.pending_send.as_ref().unwrap().pick.clone();
            cx.spawn(async move |this, cx| {
                let pick = cx
                    .background_executor()
                    .spawn(async move {
                        pick.refresh_local(pid);
                        pick
                    })
                    .await;
                let _ = this.update(cx, |app, cx| {
                    let Some(pending) = app.file_ui.pending_send.as_mut().filter(|p| {
                        p.checking_directory
                            .as_ref()
                            .is_some_and(|r| Arc::ptr_eq(r, &request))
                    }) else {
                        return;
                    };
                    pending.checking_directory = None;
                    pending.pick = pick;
                    cx.notify();
                });
            })
            .detach();
        }
        cx.notify();
    }

    /// Authentication and opening an SSH subsystem can span many frames. Only
    /// present the path editor when that exact target is visible and ready.
    pub(in crate::app) fn sync_terminal_send(&mut self, cx: &mut Context<Self>) {
        if self
            .file_ui
            .picked
            .as_ref()
            .is_some_and(|(pick, dragging)| {
                (*dragging && !cx.has_active_drag())
                    || !self.active_tab().is_some_and(|t| t.id == pick.tab &&
                        matches!(&t.kind, TabKind::LocalTerminal {session,..} if session.is_alive() && session.process_id() == pick.pid))
                    || self.focused_target != FocusedTarget::TerminalViewport
            })
        {
            self.file_ui.picked = None;
            self.terminal_view_state.borrow_mut().clear_selection();
        }
        let Some(pending) = &self.file_ui.pending_send else {
            return;
        };
        if !self.active_tab().is_some_and(|t| t.id == pending.target) {
            // A fresh drop is scoped to this chooser.
            if pending.choosing {
                self.file_ui.pending_send = None;
            }
            return;
        }
        if pending.checking_directory.is_some()
            || self.file_ui.auth.contains_key(&pending.target)
            || self.show_new_profile_modal
            || self.file_ui.popup.is_some()
        {
            return;
        }
        let Some(pane) = self.file_pane(pending.side) else {
            self.file_ui.pending_send = None;
            return;
        };
        if pane.loading.is_some() {
            return;
        }
        if pending.choosing && pane.choose_server && pane.last_error.is_none() {
            return;
        }
        if pane.choose_server || pane.last_error.is_some() {
            self.file_ui.pending_send = None;
            return;
        }
        let generation = pane.generation;
        let mut directory = pane.current_path.clone();
        if pane.fs.protocol() == ProtocolKind::S3 {
            directory = format!("/{}", directory.trim_start_matches('/'));
        }
        let PendingSend {
            pick,
            target,
            side,
            folder,
            ..
        } = self.file_ui.pending_send.take().unwrap();
        self.focused_target = if pick.needs_base() && pick.directory.is_empty() {
            FocusedTarget::SendFrom
        } else {
            FocusedTarget::SendTo
        };
        self.file_ui.popup = Some(Popup::Paths(Box::new(PathDialog {
            pick,
            destination: Some(Destination {
                tab: target,
                side,
                directory: folder.unwrap_or(directory),
                generation,
            }),
            picker: None,
        })));
        self.file_ui.error = None;
        self.sync_text_editor();
    }

    pub(super) fn browse_send_directory(
        &mut self,
        field: FocusedTarget,
        next: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(Popup::Paths(draft)) = self.file_ui.popup.as_ref() else {
            return;
        };
        if next.is_none() && draft.picker.as_ref().is_some_and(|p| p.field == field) {
            self.close_directory_picker();
            cx.notify();
            return;
        }
        let from = field == FocusedTarget::SendFrom;
        let Some(source) = (if from {
            self.send_source(&draft.pick)
        } else {
            draft
                .destination
                .as_ref()
                .and_then(|d| self.file_pane(d.side))
                .map(|p| Source::Mounted(p.fs.clone()))
        }) else {
            self.file_ui.error = Some("该会话已断开，请重新连接".into());
            cx.notify();
            return;
        };
        let directory = next.unwrap_or_else(|| {
            if from {
                draft.pick.directory.clone()
            } else {
                draft.destination.as_ref().unwrap().directory.clone()
            }
        });
        if !directory.is_empty() && !safe_directory(&directory) {
            self.file_ui.error = Some("请先填写有效的目录".into());
            cx.notify();
            return;
        }
        let pick = draft.pick.clone();
        let request = Arc::new(());
        let Some(Popup::Paths(draft)) = &mut self.file_ui.popup else {
            return;
        };
        draft.picker = Some(DirectoryPicker {
            field,
            loading: true,
            folders: Vec::new(),
            parent: None,
            found: false,
            request: request.clone(),
        });
        self.focused_target = FocusedTarget::None;
        self.file_ui.error = None;
        self.sync_text_editor();
        cx.spawn(async move |this, cx| {
            let list = cx
                .background_executor()
                .spawn(async move {
                    let fs = source.open()?;
                    let dir = expand_directory(&*fs, directory);
                    let entries = fs.list_dir(&dir)?;
                    let found = if from && !pick.mixed {
                        let index: std::collections::HashMap<_, _> =
                            entries.iter().map(|e| (e.name.as_str(), e)).collect();
                        pick.items
                            .iter()
                            .map(|item| {
                                let e = index.get(item.name.as_str())?;
                                item.matches(e.kind, e.size).then_some((e.kind, e.size))
                            })
                            .collect::<Option<Vec<_>>>()
                    } else {
                        // Mixed parents are checked individually during resolution.
                        Some(Vec::new())
                    };
                    let mut folders = entries
                        .into_iter()
                        .filter(|entry| entry.kind.is_container() && valid_leaf(&entry.name))
                        .map(|entry| entry.name)
                        .collect::<Vec<_>>();
                    folders.sort_by_cached_key(|n| (n.starts_with('.'), n.to_lowercase()));
                    let parent = crate::parent_path_for_protocol(
                        fs.protocol(),
                        &dir,
                        if fs.protocol() == ProtocolKind::S3 {
                            ""
                        } else {
                            "/"
                        },
                    );
                    let display = |path: String| {
                        if fs.protocol() == ProtocolKind::S3 {
                            format!("/{}", path.trim_start_matches('/'))
                        } else {
                            path
                        }
                    };
                    Ok::<_, ProtocolError>((display(dir), parent.map(display), folders, found))
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                let Some(Popup::Paths(draft)) = &mut app.file_ui.popup else {
                    return;
                };
                let Some(picker) = draft
                    .picker
                    .as_mut()
                    .filter(|p| Arc::ptr_eq(&request, &p.request))
                else {
                    return;
                };
                match list {
                    Ok((path, parent, folders, found)) => {
                        picker.loading = false;
                        picker.folders = folders;
                        picker.found = found.is_some();
                        picker.parent = parent;
                        if from {
                            draft.pick.directory = path;
                            draft.pick.reported = found.is_some();
                            if let Some(entries) = found {
                                for (item, (kind, size)) in
                                    Arc::make_mut(&mut draft.pick.items).iter_mut().zip(entries)
                                {
                                    TerminalPick::note_metadata(item, kind, size);
                                }
                            }
                        } else {
                            if let Some(dest) = &mut draft.destination {
                                dest.directory = path;
                            }
                        }
                    }
                    Err(err) => {
                        draft.picker = None;
                        app.file_ui.error = Some(err.to_string());
                        app.focused_target = field;
                        app.sync_text_editor();
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(in crate::app) fn close_directory_picker(&mut self) -> bool {
        if let Some(Popup::Paths(draft)) = &mut self.file_ui.popup
            && let Some(picker) = draft.picker.take()
        {
            self.focused_target = picker.field;
            self.sync_text_editor();
            return true;
        }
        false
    }

    pub(super) fn submit_terminal_paths(&mut self, cx: &mut Context<Self>) {
        let Some(Popup::Paths(draft)) = self.file_ui.popup.as_ref() else {
            return;
        };
        if let Some(picker) = &draft.picker {
            if picker.loading {
                return;
            }
            if picker.field == FocusedTarget::SendFrom && !picker.found {
                self.file_ui.error = Some("当前目录中缺少所选项目，请核对源目录".into());
                cx.notify();
                return;
            }
        }
        let mut names = std::collections::HashSet::new();
        for item in draft.pick.items.iter() {
            if !valid_leaf(&item.name)
                || !draft
                    .pick
                    .parent(item)
                    .is_some_and(|p| valid_source_dir(&p))
            {
                self.file_ui.error = Some(format!(
                    "请填写「{}」的完整源目录，例如 /srv/project 或 ~/scripts",
                    item.name
                ));
                cx.notify();
                return;
            }
            if !names.insert(&item.name) {
                self.file_ui.error = Some(format!("存在同名项目「{}」，请分开传输", item.name));
                cx.notify();
                return;
            }
        }
        let Some(destination) = draft.destination.as_ref() else {
            let pick = draft.pick.clone();
            self.dismiss_file_popup();
            self.start_system_open(pick, cx);
            return;
        };
        let Some(pane) = self.file_pane(destination.side) else {
            return;
        };
        let Some(source) = self.send_source(&draft.pick) else {
            self.file_ui.error = Some("源终端已结束或 SSH 文件通道不可用，请重新连接".into());
            cx.notify();
            return;
        };
        if !self.active_tab().is_some_and(|t| t.id == destination.tab)
            || pane.generation != destination.generation
            || pane.loading.is_some()
            || pane.choose_server
        {
            self.file_ui.error = Some("目标位置已变化，请重新选择".into());
            cx.notify();
            return;
        }
        let mut directory = destination.directory.clone();
        let kind = pane.fs.protocol();
        if !safe_directory(&directory)
            || (kind != ProtocolKind::S3
                && !Path::new(&directory).is_absolute()
                && !directory.starts_with('/'))
        {
            self.file_ui.error = Some("请填写完整的目标目录".into());
            cx.notify();
            return;
        }
        if kind == ProtocolKind::S3 {
            directory = directory.trim_matches('/').to_owned();
        }
        let side = destination.side;
        let pick = draft.pick.clone();
        let source_link = self
            .tabs
            .iter()
            .find(|tab| tab.id == pick.tab)
            .and_then(WorkspaceTab::ssh_transport)
            .cloned();
        let source_label = self
            .tabs
            .iter()
            .find(|tab| tab.id == pick.tab)
            .map(WorkspaceTab::display_title)
            .unwrap_or_else(|| "终端".into());
        self.dismiss_file_popup();
        self.start_transfer(
            side,
            directory,
            TransferRequest {
                names: pick.items.iter().map(|e| e.name.clone()).collect(),
                origin: format!("{}  {}", source_label, pick.directory),
                source_link,
                cut: None,
            },
            move |cancel| source.resolve(pick, cancel),
            cx,
        );
    }
}
