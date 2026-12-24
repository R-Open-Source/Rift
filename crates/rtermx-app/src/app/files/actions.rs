use super::*;
use crate::file_browser::TransferCleanup;

impl RtermxApp {
    pub fn toggle_files_panel(&mut self, cx: &mut Context<Self>) {
        self.cancel_file_resize();
        self.cancel_marquee(false);
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        let id = tab.id;
        let remote = tab
            .source_profile
            .clone()
            .filter(|p| p.kind() == ProtocolKind::Ssh);
        let TabKind::LocalTerminal { config, files, .. } = &mut tab.kind else {
            return;
        };
        if let Some(panel) = files {
            panel.visible = !panel.visible;
            self.focused_target = FocusedTarget::TerminalViewport;
            cx.notify();
            return;
        }
        let fs = config
            .working_dir
            .clone()
            .or_else(|| std::env::current_dir().ok())
            .map(LocalFs::new)
            .unwrap_or_else(LocalFs::user_home);
        let mut panel = FileBrowser::new([FilePane::empty(), FilePane::local(fs)], RIGHT);
        panel.follow = remote.is_none();
        let path = panel.current().current_path.clone();
        panel.current_mut().choose_server = remote.is_some();
        *files = Some(Box::new(panel));
        if remote.is_some() {
            self.mount_ssh(id, RIGHT, id, cx);
        } else {
            self.navigate_file_pane(id, RIGHT, path, Navigation::Refresh, cx);
        }
        cx.notify();
    }

    pub(super) fn sync_shell_directory(&mut self, id: u64, cx: &mut Context<Self>) {
        // Inspect only our child process. Never inject command text into a live shell,
        // evaluate a prompt, edit startup files or interpret remote paths as local ones.
        self.file_ui.follow_task = Some(cx.spawn(async move |this, cx| {
            let mut previous = None;
            loop {
                let Ok(snapshot) = this.update(cx, |app, _| {
                    let tab = app.active_tab().filter(|t| t.id == id)?;
                    let TabKind::LocalTerminal { session, .. } = &tab.kind else {
                        return None;
                    };
                    session.process_id()
                }) else {
                    break;
                };
                let Some(pid) = snapshot else { break };
                let cached = previous.take();
                let current = cx
                    .background_executor()
                    .spawn(async move {
                        let cwd = send::cwd_for_pid(pid)?;
                        let stamp = std::fs::metadata(&cwd).and_then(|m| m.modified()).ok();
                        let key = (cwd.clone(), stamp);
                        let names = (cached.as_ref() != Some(&key))
                            .then(|| crate::terminal_listing::Names::read(&cwd));
                        Some((cwd, key, names))
                    })
                    .await;
                if let Some((cwd, key, names)) = current {
                    previous = Some(key);
                    let _ = this.update(cx, |app, cx| {
                        if !app.active_tab().is_some_and(|tab| tab.id == id) {
                            return;
                        }
                        if let Some(names) = names {
                            app.file_ui.shell_directory = Some((id, cwd.clone()));
                            app.file_ui.shell_names = names;
                            cx.notify();
                        }
                        if let Some(panel) = app.active_tab().and_then(WorkspaceTab::files)
                            && panel.visible
                            && panel.follow
                            && panel.current().loading.is_none()
                            && panel.current().fs.protocol() == ProtocolKind::LocalTerminal
                            && panel.current().current_path != cwd
                        {
                            app.navigate_file_pane(id, RIGHT, cwd, Navigation::Refresh, cx);
                        }
                    });
                }
                cx.background_executor()
                    .timer(Duration::from_millis(900))
                    .await;
            }
        }));
    }

    pub(in crate::app) fn ensure_follow_task(&mut self, cx: &mut Context<Self>) {
        let active = self
            .active_tab()
            .filter(|t| matches!(&t.kind, TabKind::LocalTerminal{ssh:None,session,..} if session.is_alive() && session.process_id().is_some()))
            .map(|t| t.id);
        if active != self.file_ui.follow_id {
            self.file_ui.follow_id = active;
            self.file_ui.follow_task = None;
            self.file_ui.shell_directory = None;
            self.file_ui.shell_names = Default::default();
            if let Some(id) = active {
                self.sync_shell_directory(id, cx);
            }
        }
    }

    pub(in crate::app) fn switch_transfer_local(&mut self, fs: LocalFs, cx: &mut Context<Self>) {
        self.switch_pane(LEFT, FilePane::local(fs), cx);
    }

    pub(super) fn expand_files(&mut self, cx: &mut Context<Self>) {
        let Some(panel) = self.active_tab().and_then(WorkspaceTab::files) else {
            return;
        };
        let p = panel.current();
        if p.choose_server {
            self.enter_transfers();
            cx.notify();
            return;
        }
        let mut selected = FilePane::new(p.fs.clone(), p.profile.clone());
        selected.ssh_socket = p.ssh_socket.clone();
        selected.file_link = p.file_link.clone();
        selected.sort = p.sort;
        selected.descending = p.descending;
        selected.filter.clone_from(&p.filter);
        selected.filtering = p.filtering;
        selected.show_hidden = p.show_hidden;
        selected.accept(
            p.current_path.clone(),
            p.entries.clone(),
            Navigation::Refresh,
        );
        selected.selection = p.selection.clone();
        let remote = selected.fs.protocol().supports_filesystem();
        if let Some(index) = self.transfer_index() {
            let id = self.tabs[index].id;
            let side = if remote { RIGHT } else { LEFT };
            if remote {
                self.reset_file_side(id, RIGHT);
                self.tabs[index].dismiss_storage_request();
            }
            let tab = &mut self.tabs[index];
            let browser = tab.files_mut().unwrap();
            selected.generation = browser.panes[side].generation + 1;
            let old = std::mem::replace(&mut browser.panes[side], selected);
            browser.active = side;
            self.file_ui.scroll.remove(&(id, side));
            self.select_tab(index);
            cx.background_executor()
                .spawn(async move { drop(old) })
                .detach();
            cx.notify();
            return;
        }
        let browser = if remote {
            FileBrowser::new([FilePane::empty(), selected], RIGHT)
        } else {
            FileBrowser::new([selected, FilePane::empty()], LEFT)
        };
        let id = self.alloc_tab_id();
        self.tabs
            .push(WorkspaceTab::file_tab(id, "文件传输".into(), browser));
        self.active_tab = Some(self.tabs.len() - 1);
        self.reconcile_focus_for_active_tab();
        cx.notify();
    }

    pub(super) fn switch_pane(&mut self, side: Side, mut new: FilePane, cx: &mut Context<Self>) {
        self.dismiss_file_popup();
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        let id = tab.id;
        let Some(browser) = tab.files_mut() else {
            return;
        };
        browser.follow = false;
        browser.active = side;
        new.generation = browser.panes[side].generation + 1;
        let path = new.current_path.clone();
        let previous = std::mem::replace(&mut browser.panes[side], new);
        self.file_ui.scroll.remove(&(id, side));
        cx.background_executor()
            .spawn(async move { drop(previous) })
            .detach();
        self.navigate_file_pane(id, side, path, Navigation::Refresh, cx);
    }

    pub(super) fn choose_profile(
        &mut self,
        side: Side,
        profile: ConnectionProfile,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_file_popup();
        let Some(id) = self.active_tab().map(|t| t.id) else {
            return;
        };
        if side == RIGHT
            && let Some(TabKind::RemoteProfile {
                profile: pending, ..
            }) = self.active_tab().map(|t| &t.kind)
            && pending.id == profile.id
            && pending.config == profile.config
        {
            self.retry_active_remote_profile_async(cx);
            return;
        }
        if profile.kind() == ProtocolKind::Ssh {
            self.choose_ssh_files(id, side, profile, cx);
        } else {
            self.connect_files(id, Some(side), profile, SessionAuth::default(), cx);
        }
    }

    pub(super) fn select_file(
        &mut self,
        side: Side,
        entry: &FileEntry,
        modifiers: gpui::Modifiers,
    ) {
        let Some(browser) = self.active_tab_mut().and_then(WorkspaceTab::files_mut) else {
            return;
        };
        browser.active = side;
        let pane = browser.current_mut();
        pane.select(
            &entry.path,
            modifiers.platform || modifiers.control,
            modifiers.shift,
        );
        pane.last_error = None;
        self.focused_target = FocusedTarget::None;
    }

    pub(super) fn open_item(&mut self, side: Side, item: FileEntry, cx: &mut Context<Self>) {
        self.select_file(side, &item, gpui::Modifiers::none());
        if item.kind.is_container() {
            self.navigate(side, item.path, Navigation::Visit, cx);
        } else if item.kind == FileKind::File {
            if self
                .file_pane(side)
                .is_some_and(|p| p.fs.protocol() == ProtocolKind::Sftp)
            {
                self.edit_remote_file(side, item, cx);
            } else {
                self.preview_active_file_async(item, cx);
            }
        } else if let Some(pane) = self.file_pane_mut(side) {
            pane.last_error = Some("为避免误操作，不自动跟随链接".into());
            cx.notify();
        }
    }

    pub(super) fn toggle_filter(&mut self, side: Side, cx: &mut Context<Self>) {
        if let Some(pane) = self.file_pane_mut(side) {
            pane.filtering = !pane.filtering;
            if !pane.filtering {
                pane.filter.clear();
            }
            self.focused_target = if pane.filtering {
                FocusedTarget::FileFilter(side)
            } else {
                FocusedTarget::None
            };
            self.sync_text_editor();
        }
        cx.notify();
    }

    pub(super) fn edit_path(&mut self, side: Side, cx: &mut Context<Self>) {
        self.dismiss_file_popup();
        let Some(browser) = self.active_tab_mut().and_then(WorkspaceTab::files_mut) else {
            return;
        };
        let pane = &browser.panes[side];
        if pane.choose_server {
            return;
        }
        browser.active = side;
        self.file_ui.input = if pane.fs.protocol() == ProtocolKind::S3 {
            format!("/{}", pane.current_path.trim_matches('/'))
        } else {
            pane.current_path.clone()
        };
        self.focused_target = FocusedTarget::FilePath(side);
        self.sync_text_editor();
        self.text_editor.select_all();
        cx.notify();
    }

    pub(super) fn finish_path(&mut self, side: Side, submit: bool, cx: &mut Context<Self>) {
        if self.focused_target != FocusedTarget::FilePath(side) {
            return;
        }
        let input = std::mem::take(&mut self.file_ui.input);
        self.focused_target = FocusedTarget::None;
        self.sync_text_editor();
        cx.notify();
        if !submit || input.is_empty() {
            return;
        }
        let Some(pane) = self.file_pane(side) else {
            return;
        };
        let mut path = input;
        if pane.fs.protocol() == ProtocolKind::LocalTerminal
            && (path == "~" || path.starts_with("~/"))
        {
            path = path.replacen('~', &LocalFs::user_home().root_path(), 1);
        } else if pane.fs.protocol() == ProtocolKind::LocalTerminal
            && !std::path::Path::new(&path).is_absolute()
        {
            path = std::path::Path::new(&pane.current_path)
                .join(path)
                .display()
                .to_string();
        } else if pane.fs.protocol() == ProtocolKind::S3 {
            path = path.trim_matches('/').into();
        } else if pane.fs.protocol().supports_filesystem() && !path.starts_with('/') {
            path = format!("{}/{}", pane.current_path.trim_end_matches('/'), path);
        }
        self.navigate(side, path, Navigation::Visit, cx);
    }

    pub(super) fn begin_action(&mut self, side: Side, action: Action, cx: &mut Context<Self>) {
        let Some(pane) = self.file_pane(side) else {
            return;
        };
        if action == Action::Delete && pane.fs.protocol() == ProtocolKind::LocalTerminal {
            // Local deletion is a reversible OS operation. Don't create a
            // permanent-delete dialog just to submit it immediately.
            self.apply_file_action(side, action, cx);
            return;
        }
        self.file_ui.input = match action {
            Action::Rename => pane
                .selected_entry()
                .map(|e| e.name.clone())
                .unwrap_or_default(),
            _ => String::new(),
        };
        self.file_ui.error = None;
        self.file_ui.popup = Some(Popup::Dialog(side, action));
        self.focused_target = match action {
            Action::Delete => FocusedTarget::None,
            Action::Connect => FocusedTarget::FileAddress,
            _ => FocusedTarget::FileName,
        };
        self.sync_text_editor();
        self.text_editor.select_all();
        cx.notify();
    }

    pub(super) fn submit_file_dialog(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.active_tab().map(|t| t.id) else {
            return;
        };
        if let Some(a) = self.file_ui.auth.remove(&id) {
            if !a.confirm_key
                && (a.auth.password.is_empty()
                    || (a.profile.kind() == ProtocolKind::S3 && a.auth.username.is_empty()))
            {
                self.file_ui.auth.insert(id, a);
                self.file_ui.error = Some("请填写完整的认证信息".into());
                cx.notify();
                return;
            }
            self.dismiss_file_popup();
            if let Some(ssh) = a.ssh {
                ssh.submit(a.auth.password, a.remember);
                cx.notify();
            } else {
                self.connect_files_using(
                    id,
                    a.side,
                    a.profile,
                    FileLogin::Storage(a.auth, a.remember),
                    cx,
                );
            }
            return;
        }
        if matches!(self.file_ui.popup, Some(Popup::Paths(_))) {
            self.submit_terminal_paths(cx);
            return;
        }
        let Some(Popup::Dialog(side, action)) = self.file_ui.popup else {
            return;
        };
        self.apply_file_action(side, action, cx);
    }

    fn apply_file_action(&mut self, side: Side, action: Action, cx: &mut Context<Self>) {
        let Some(id) = self.active_tab().map(|t| t.id) else {
            return;
        };
        let input = self.file_ui.input.clone();
        let Some(pane) = self.file_pane(side) else {
            return;
        };
        if action == Action::Connect {
            let raw = input.trim();
            let addr = if raw.contains("://") {
                raw.to_owned()
            } else {
                format!("ssh://{raw}")
            };
            match parse_quick_uri(&addr) {
                Ok(p) => match as_storage_profile(p) {
                    Some(profile) => self.choose_profile(side, profile, cx),
                    None => self.file_ui.error = Some("请选择 SSH、SMB 或 S3 连接".into()),
                },
                Err(e) => self.file_ui.error = Some(e.to_string()),
            }
            cx.notify();
            return;
        }
        let fs = pane.fs.clone();
        let item = pane.selected_entry().cloned();
        let local = fs.protocol() == ProtocolKind::LocalTerminal;
        if action == Action::Delete
            && (pane.loading.is_some() || pane.choose_server || item.is_none())
        {
            return;
        }
        let directory = pane.current_path.clone();
        let target = if action != Action::Delete {
            match transfer::child_path(fs.protocol(), &pane.current_path, &input) {
                Ok(path) if !input.trim().is_empty() => path,
                _ => {
                    self.file_ui.error = Some("请输入有效名称，不可含路径分隔符".into());
                    cx.notify();
                    return;
                }
            }
        } else {
            String::new()
        };
        self.dismiss_file_popup();
        if local && action == Action::Delete {
            self.focused_target = FocusedTarget::None;
        }
        let Some(pane) = self.file_pane_mut(side) else {
            return;
        };
        pane.generation += 1;
        let generation = pane.generation;
        pane.loading = Some("正在处理…".into());
        cx.spawn(async move |this, cx| {
            let result =
                cx.background_executor()
                    .spawn(async move {
                        match (action, item) {
                            (Action::Create, _) => transfer::ensure_missing(&*fs, &target)
                                .and_then(|_| fs.mkdir(&target)),
                            (Action::Rename, Some(item)) => transfer::ensure_missing(&*fs, &target)
                                .and_then(|_| fs.rename(&item.path, &target)),
                            (Action::Delete, Some(item)) => fs.stat(&item.path).and_then(|live| {
                                if live.kind != item.kind
                                    || (!item.kind.is_container()
                                        && (live.size, live.modified_epoch_secs)
                                            != (item.size, item.modified_epoch_secs))
                                {
                                    return Err(ProtocolError::Other(
                                        "所选文件已更改，请刷新后重试".into(),
                                    ));
                                }
                                if local {
                                    if std::path::Path::new(&item.path).parent()
                                        != Some(std::path::Path::new(&directory))
                                    {
                                        return Err(ProtocolError::Other(
                                            "文件位置已更改，请刷新后重试".into(),
                                        ));
                                    }
                                    rtermx_desktop::move_to_trash(&item)
                                } else {
                                    fs.remove_item(&item.path)
                                }
                            }),
                            _ => Err(ProtocolError::Other("请选择文件".into())),
                        }
                    })
                    .await;
            let _ = this.update(cx, |app, cx| {
                let Some(p) = app
                    .tabs
                    .iter_mut()
                    .find(|tab| tab.id == id)
                    .and_then(WorkspaceTab::files_mut)
                    .map(|b| &mut b.panes[side])
                else {
                    return;
                };
                if p.generation != generation {
                    return;
                }
                p.loading = None;
                match result {
                    Ok(()) => {
                        app.refresh(id, side, cx);
                        app.refresh(id, 1 - side, cx);
                    }
                    Err(err) => p.last_error = Some(err.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Start the same transfer as dragging the selection onto the opposite pane.
    pub fn copy_selected(&mut self, side: Side, cx: &mut Context<Self>) {
        self.dismiss_file_popup();
        if let Some(tab) = self.active_tab()
            && let Some(pane) = self.file_pane(side)
            && pane.selected_count() > 0
        {
            self.drop_file(
                &DragFile {
                    tab_id: tab.id,
                    side,
                    generation: pane.generation,
                    entries: pane.selected_entries(),
                },
                1 - side,
                None,
                cx,
            );
        }
    }

    pub(super) fn set_file_clipboard(&mut self, side: Side, cut: bool, cx: &mut Context<Self>) {
        let Some(pane) = self.file_pane(side) else {
            return;
        };
        let entries = pane.selected_entries();
        if entries.is_empty() {
            return;
        }
        let text = entries
            .iter()
            .map(|e| e.path.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
        self.file_ui.clipboard = Some(FileClipboard {
            fs: pane.fs.clone(),
            file_link: pane.file_link.clone(),
            entries,
            cut,
        });
        self.dismiss_file_popup();
        cx.notify();
    }

    pub(super) fn paste_file_clipboard(&mut self, cx: &mut Context<Self>) {
        let Some(clipboard) = self.file_ui.clipboard.clone() else {
            return;
        };
        let Some(tab) = self.active_tab() else { return };
        let Some(browser) = tab.files() else { return };
        let to = browser.active;
        let pane = &browser.panes[to];
        if pane.choose_server || pane.loading.is_some() || clipboard.entries.is_empty() {
            return;
        }
        let source = clipboard.fs.clone();
        let entries = clipboard.entries.clone();
        let names = entries.iter().map(|e| e.name.clone()).collect::<Vec<_>>();
        let cleanup = clipboard.cut.then(|| TransferCleanup {
            fs: source.clone(),
            entries: entries.clone(),
        });
        self.start_transfer(
            to,
            pane.current_path.clone(),
            names,
            clipboard.file_link.clone(),
            cleanup,
            move |_| Ok((source, entries)),
            cx,
        );
        self.file_ui.clipboard = None;
        cx.notify();
    }

    pub(super) fn drop_file(
        &mut self,
        drag: &DragFile,
        to: Side,
        folder: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if drag.side == to {
            return;
        }
        let Some(tab) = self.active_tab_mut().filter(|t| t.id == drag.tab_id) else {
            return;
        };
        let Some(browser) = tab.files_mut() else {
            return;
        };
        if browser.transferring() {
            browser.panes[to].last_error = Some("当前传输尚未结束".into());
            cx.notify();
            return;
        }
        let src = &browser.panes[drag.side];
        let dst = &browser.panes[to];
        if src.generation != drag.generation
            || dst.loading.is_some()
            || dst.choose_server
            || src.loading.is_some()
        {
            browser.panes[to].last_error = Some("请先连接目标并等待读取完成".into());
            cx.notify();
            return;
        }
        let directory = folder.unwrap_or_else(|| dst.current_path.clone());
        let source = src.fs.clone();
        let source_link = src.file_link.clone();
        let entries = drag.entries.clone();
        let names = entries.iter().map(|e| e.name.clone()).collect();
        self.start_transfer(
            to,
            directory,
            names,
            source_link,
            None,
            move |_| Ok((source, entries)),
            cx,
        );
    }

    /// A terminal selection resolves against the real filesystem on this same
    /// worker before entering the usual no-clobber, cancellable transfer path.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn start_transfer(
        &mut self,
        to: Side,
        directory: String,
        names: Vec<String>,
        source_link: Option<Arc<rtermx_desktop::SshLink>>,
        cleanup: Option<TransferCleanup>,
        resolve: impl FnOnce(&AtomicBool) -> Result<TransferSource, ProtocolError> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        let id = tab.id;
        let Some(browser) = tab.files_mut() else {
            return;
        };
        if browser.transferring()
            || browser.panes[to].choose_server
            || browser.panes[to].loading.is_some()
        {
            return;
        }
        let destination = browser.panes[to].fs.clone();
        let destination_link = browser.panes[to].file_link.clone();
        let destination_generation = browser.panes[to].generation;
        let Some(first) = names.first() else {
            return;
        };
        let name = batch_label(first, names.len());
        let previous_selection = browser.panes[to].selection.clone();
        let arrivals = if browser.panes[to].current_path == directory {
            names
                .iter()
                .filter_map(|name| {
                    transfer::child_path(destination.protocol(), &directory, name).ok()
                })
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        browser.panes[to].received = None;
        let progress = Arc::new(Mutex::new(Progress {
            route: Route::Negotiating,
            bytes: 0,
            total: 0,
            item: 1,
            items: names.len(),
            bytes_per_second: 0,
        }));
        let cancel = Arc::new(AtomicBool::new(false));
        browser.panes[to].last_error = None;
        browser.transfer = Some(TransferJob {
            name,
            progress: progress.clone(),
            cancel: cancel.clone(),
            result: None,
        });
        let dirty = self.pty_dirty.clone();
        let job_id = cancel.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    // Keep both control directories available throughout
                    // source lookup, direct-copy negotiation and publication.
                    let _links = (source_link, destination_link);
                    if cancel.load(Ordering::Acquire) {
                        return Err("传输已取消".to_owned());
                    }
                    let (source, entries) = resolve(&cancel).map_err(|e| e.to_string())?;
                    let copied = transfer::copy_many(
                        &*source,
                        &entries,
                        &*destination,
                        &directory,
                        &cancel,
                        |p| {
                            if let Ok(mut lock) = progress.lock() {
                                *lock = p;
                            }
                            dirty.store(true, Ordering::Release);
                        },
                    )
                    .map_err(|e| e.to_string());
                    if copied.is_ok()
                        && let Some(cleanup) = cleanup
                    {
                        for entry in cleanup.entries.iter() {
                            cleanup
                                .fs
                                .remove_item(&entry.path)
                                .map_err(|e| e.to_string())?;
                        }
                    }
                    copied
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                if let Some(job) = app.file_ui.detached.get_mut(&id)
                    && Arc::ptr_eq(&job.cancel, &job_id)
                {
                    job.result = Some(result);
                    cx.notify();
                    return;
                }
                let Some(browser) = app
                    .tabs
                    .iter_mut()
                    .find(|tab| tab.id == id)
                    .and_then(WorkspaceTab::files_mut)
                else {
                    return;
                };
                let Some(job) = browser
                    .transfer
                    .as_mut()
                    .filter(|job| Arc::ptr_eq(&job.cancel, &job_id))
                else {
                    return;
                };
                let pane = &mut browser.panes[to];
                if result.is_ok()
                    && pane.generation == destination_generation
                    && pane.selection == previous_selection
                    && !arrivals.is_empty()
                {
                    let first = arrivals[0].clone();
                    pane.select_paths(arrivals);
                    pane.received = Some(first);
                }
                job.result = Some(result);
                if pane.generation == destination_generation {
                    app.refresh(id, to, cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn insert_path(&mut self, drag: &DragFile, cx: &mut Context<Self>) {
        if !self.active_tab().is_some_and(|t| t.id == drag.tab_id)
            || !self
                .file_pane(drag.side)
                .is_some_and(|p| p.generation == drag.generation)
            || drag.entries.is_empty()
            || drag
                .entries
                .iter()
                .any(|e| e.path.chars().any(char::is_control))
        {
            return;
        }
        // One quoted shell word per path, one PTY write, and no execution.
        let escaped = drag
            .entries
            .iter()
            .map(|entry| {
                if cfg!(windows) {
                    format!("'{}'", entry.path.replace('\'', "''"))
                } else {
                    format!("'{}'", entry.path.replace('\'', "'\\''"))
                }
            })
            .collect::<Vec<_>>()
            .join(" ");
        if self.write_terminal_input(escaped.as_bytes()) {
            self.focused_target = FocusedTarget::TerminalViewport;
            cx.notify();
        }
    }

    pub(super) fn copy_file_paths(&self, side: Side, cx: &mut Context<Self>) {
        if let Some(pane) = self.file_pane(side)
            && pane.selected_count() > 0
        {
            let paths = pane.selected_entries();
            let text = paths
                .iter()
                .map(|e| e.path.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
        }
    }

    pub(in crate::app) fn file_text_mut(&mut self) -> Option<&mut String> {
        match self.focused_target {
            FocusedTarget::FileFilter(side) => Some(&mut self.file_pane_mut(side)?.filter),
            FocusedTarget::FileName | FocusedTarget::FileAddress | FocusedTarget::FilePath(_) => {
                Some(&mut self.file_ui.input)
            }
            FocusedTarget::SendFrom | FocusedTarget::SendTo => {
                let Some(Popup::Paths(draft)) = self.file_ui.popup.as_mut() else {
                    return None;
                };
                Some(if self.focused_target == FocusedTarget::SendFrom {
                    &mut draft.pick.directory
                } else {
                    &mut draft.destination.as_mut()?.directory
                })
            }
            FocusedTarget::AuthId => Some(&mut self.auth_mut()?.username),
            FocusedTarget::AuthSecret => Some(&mut self.auth_mut()?.password),
            FocusedTarget::AuthToken => Some(&mut self.auth_mut()?.token),
            _ => None,
        }
    }

    pub(in crate::app) fn handle_files_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(tab) = self.active_tab() else {
            return false;
        };
        let id = tab.id;
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        let prompt = self.file_ui.auth.get(&id);
        if prompt.is_some() || self.file_ui.popup.is_some() {
            if key == "escape" {
                if self.close_directory_picker() {
                    return true;
                }
                self.dismiss_file_popup();
                return true;
            }
            if key == "tab" && matches!(self.file_ui.popup, Some(Popup::Paths(_))) {
                self.close_directory_picker();
                self.focused_target = if matches!(&self.file_ui.popup, Some(Popup::Paths(d)) if d.destination.is_none())
                {
                    FocusedTarget::SendFrom
                } else if self.focused_target == FocusedTarget::SendFrom
                    || matches!(&self.file_ui.popup, Some(Popup::Paths(d)) if !d.pick.needs_base())
                {
                    FocusedTarget::SendTo
                } else {
                    FocusedTarget::SendFrom
                };
                self.sync_text_editor();
                return true;
            }
            if prompt.is_some()
                || matches!(
                    self.file_ui.popup,
                    Some(Popup::Dialog(..) | Popup::Paths(_))
                )
            {
                if key == "enter" {
                    if !prompt.is_some_and(|p| p.confirm_key)
                        && !matches!(self.file_ui.popup, Some(Popup::Dialog(_, Action::Delete)))
                    {
                        self.submit_file_dialog(cx);
                    }
                    return true;
                }
                if key == "tab" && prompt.is_some_and(|p| p.profile.kind() == ProtocolKind::S3) {
                    self.focused_target = match (self.focused_target, mods.shift) {
                        (FocusedTarget::AuthId, false) | (FocusedTarget::AuthToken, true) => {
                            FocusedTarget::AuthSecret
                        }
                        (FocusedTarget::AuthSecret, false) | (FocusedTarget::AuthId, true) => {
                            FocusedTarget::AuthToken
                        }
                        _ => FocusedTarget::AuthId,
                    };
                    return true;
                }
                if matches!(
                    self.focused_target,
                    FocusedTarget::None | FocusedTarget::TerminalViewport
                ) {
                    return true;
                }
                return self.edit_text_key(event, window, cx) || mods.platform || mods.control;
            }
            return true;
        }
        // Workspace menus sit above file rows. Let them own Escape
        // and the other shortcuts until it closes, even with a selection.
        if self.ui.menu_open() {
            return false;
        }
        let Some(files) = tab.files().filter(|f| f.visible) else {
            return false;
        };
        if let FocusedTarget::FilePath(side) = self.focused_target {
            return match key {
                "enter" | "escape" => {
                    self.finish_path(side, key == "enter", cx);
                    true
                }
                "l" if mods.platform || mods.control => {
                    self.text_editor.select_all();
                    true
                }
                _ => self.edit_text_key(event, window, cx),
            };
        }
        if let FocusedTarget::FileFilter(side) = self.focused_target {
            if key == "escape" {
                self.toggle_filter(side, cx);
                return true;
            }
            if key == "enter" {
                self.focused_target = FocusedTarget::None;
                return true;
            }
            return false;
        }
        if self.focused_target != FocusedTarget::None {
            return false;
        }
        let side = files.active;
        let p = files.current();
        if key == "escape" && self.pending_file_login(side) {
            self.cancel_file_login(side);
            cx.notify();
            return true;
        }
        if key == "tab" && tab.is_transfer() {
            if self.single_file_side().is_none() {
                self.active_tab_mut().unwrap().files_mut().unwrap().active = 1 - side;
            }
            return true;
        }
        if p.choose_server {
            if key == "escape"
                && self
                    .file_ui
                    .pending_send
                    .as_ref()
                    .is_some_and(|p| p.target == id && p.choosing)
            {
                self.file_ui.pending_send = None;
                cx.notify();
                return true;
            }
            if key == "escape"
                && self
                    .file_ui
                    .reveal
                    .is_some_and(|r| r.tab == id && r.side == side)
            {
                self.close_file_side(side, cx);
                return true;
            }
            return false;
        }
        if (mods.platform || mods.control) && !mods.alt {
            match key {
                "a" => {
                    if let Some(pane) = self.file_pane_mut(side) {
                        pane.select_all();
                    }
                    return true;
                }
                "c" => {
                    self.set_file_clipboard(side, false, cx);
                    return true;
                }
                "x" => {
                    self.set_file_clipboard(side, true, cx);
                    return true;
                }
                "v" => {
                    self.paste_file_clipboard(cx);
                    return true;
                }
                _ => (),
            }
        }
        let mac_trash = cfg!(target_os = "macos")
            && mods.platform
            && key == "backspace"
            && p.fs.protocol() == ProtocolKind::LocalTerminal;
        let delete = key == "delete" && mods == gpui::Modifiers::none();
        if (mac_trash || delete) && p.selected_entry().is_some() {
            if !event.is_held {
                self.begin_action(side, Action::Delete, cx);
            }
            return true;
        }
        let app_key = mods.platform || (mods.control && !cfg!(target_os = "macos"));
        if app_key && !matches!(key, "up" | "down") {
            match key {
                "f" => self.toggle_filter(side, cx),
                "r" => self.refresh(id, side, cx),
                "l" => self.edit_path(side, cx),
                _ => return false,
            }
            return true;
        }
        match key {
            "escape" if p.selected_count() > 0 => {
                self.file_pane_mut(side).unwrap().clear_selection()
            }
            "enter" | "space" if p.selected_entry().is_some() => {
                let entry = p.selected_entry().unwrap().clone();
                if key == "space" && entry.kind == FileKind::File {
                    self.preview_active_file_async(entry, cx);
                } else {
                    self.open_item(side, entry, cx);
                }
            }
            "backspace" if p.parent().is_some() => {
                self.navigate(side, p.parent().unwrap(), Navigation::Visit, cx)
            }
            "f2" if p.selected_entry().is_some() => self.begin_action(side, Action::Rename, cx),
            "up" | "down" => {
                let visible = p.visible_indices();
                if visible.is_empty() {
                    return true;
                }
                let here = visible
                    .iter()
                    .position(|&i| p.selection.cursor.as_ref() == Some(&p.entries[i].path));
                let next = here.map_or(0, |i| {
                    if key == "up" {
                        i.saturating_sub(1)
                    } else {
                        (i + 1).min(visible.len() - 1)
                    }
                });
                let row = next + usize::from(p.parent().is_some());
                let entry = p.entries[visible[next]].clone();
                self.select_file(side, &entry, mods);
                if let Some(scroll) = self.file_ui.scroll.get(&(id, side)) {
                    scroll.scroll_to_item(row, gpui::ScrollStrategy::Nearest);
                }
            }
            _ => return false,
        }
        true
    }
}
