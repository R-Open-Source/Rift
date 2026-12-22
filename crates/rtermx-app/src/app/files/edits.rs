//! Remote editor sessions outlive tab changes. Every watched file owns its
//! original SFTP channel and at most one in-flight save.
use super::*;
use rtermx_desktop::remote_edit::{Change, Save, WorkingFile};
use std::path::Path;

mod view;

#[derive(Default)]
pub(super) struct Edits {
    rows: BTreeMap<u64, Edit>,
    next_id: u64,
    timer: Option<gpui::Task<()>>,
    confirming: Option<u64>,
}

#[derive(PartialEq, Eq, Clone)]
enum Phase {
    Watching,
    Settling,
    Uploading,
    Synced(String),
    Failed(String),
    Conflict([u8; 32]),
    Offline(String),
    Connecting,
}

struct Edit {
    // Keep identity for explicit recovery, but never keep an independent
    // SFTP process running just because an offline draft still exists.
    fs: Option<Arc<dyn RemoteFs>>,
    endpoint: Option<rtermx_core::CopyEndpoint>,
    socket: Option<PathBuf>,
    profile: Option<ConnectionProfile>,
    local: PathBuf,
    remote: String,
    // None only while the background executor owns this file.
    file: Option<WorkingFile>,
    cancel: Arc<AtomicBool>,
    phase: Phase,
    replace: Option<[u8; 32]>,
    failures: u8,
    retry_ticks: usize,
}

impl Drop for Edit {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

impl Edit {
    fn matches(&self, fs: &Arc<dyn RemoteFs>, socket: Option<&Path>) -> bool {
        self.fs.as_ref().is_some_and(|live| Arc::ptr_eq(fs, live))
            || socket.is_some() && socket == self.socket.as_deref()
    }

    fn online(&self, tabs: &[WorkspaceTab]) -> bool {
        if let Some(socket) = &self.socket {
            ssh::socket_online(tabs, socket)
        } else {
            tabs.iter()
                .filter_map(WorkspaceTab::files)
                .flat_map(|b| &b.panes)
                .any(|p| !p.choose_server && self.matches(&p.fs, None))
        }
    }

    fn set_phase(&mut self, phase: Phase, cx: &mut Context<RtermxApp>) {
        if self.phase != phase {
            self.phase = phase;
            cx.notify();
        }
    }
}

impl Edits {
    pub(super) fn active(&self) -> bool {
        !self.rows.is_empty()
    }

    pub(super) fn channel(&self, socket: &Path) -> Option<Arc<dyn RemoteFs>> {
        self.rows
            .values()
            .find(|e| {
                e.socket.as_deref() == Some(socket)
                    && !matches!(e.phase, Phase::Offline(_) | Phase::Failed(_))
            })
            .and_then(|e| e.fs.clone())
    }

    pub(super) fn reopen_on(
        &self,
        socket: &Path,
        path: impl Fn(&dyn RemoteFs) -> Option<String>,
        cx: &gpui::App,
    ) -> bool {
        if let Some(edit) = self.rows.values().find(|edit| {
            edit.socket.as_deref() == Some(socket)
                && edit.fs.as_deref().and_then(&path).as_deref() == Some(&edit.remote)
        }) {
            cx.open_with_system(&edit.local);
            return true;
        }
        false
    }
}

impl RtermxApp {
    pub(super) fn watch_edit(
        &mut self,
        file: WorkingFile,
        fs: Arc<dyn RemoteFs>,
        socket: Option<PathBuf>,
        profile: Option<ConnectionProfile>,
        cx: &mut Context<Self>,
    ) {
        let edits = &mut self.file_ui.edits;
        if let Some(open) = edits
            .rows
            .values()
            .find(|e| e.matches(&fs, socket.as_deref()) && e.remote == file.remote_path())
        {
            cx.open_with_system(&open.local);
            cx.background_executor()
                .spawn(async move { drop((file, fs)) })
                .detach();
            return;
        }
        edits.next_id += 1;
        let id = edits.next_id;
        let local = file.local_path().to_owned();
        edits.rows.insert(
            id,
            Edit {
                remote: file.remote_path().to_owned(),
                local: local.clone(),
                endpoint: fs.copy_endpoint(),
                fs: Some(fs),
                socket,
                profile,
                file: Some(file),
                phase: Phase::Watching,
                cancel: Arc::new(AtomicBool::new(false)),
                replace: None,
                failures: 0,
                retry_ticks: 0,
            },
        );
        if edits.timer.is_none() {
            edits.timer = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(350))
                        .await;
                    if this.update(cx, |app, cx| app.poll_edits(cx)).is_err() {
                        break;
                    }
                }
            }));
        }
        cx.open_with_system(&local);
        cx.notify();
    }

    pub(super) fn edit_remote_file(&mut self, side: Side, item: FileEntry, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab() else { return };
        let id = tab.id;
        let Some(pane) = tab.files().map(|b| &b.panes[side]) else {
            return;
        };
        if pane.loading.is_some() || pane.choose_server || pane.fs.protocol() != ProtocolKind::Sftp
        {
            return;
        }
        let socket = pane.ssh_socket.clone();
        let fs = pane.fs.clone();
        let profile = pane.profile.clone();
        if let Some(edit) = self
            .file_ui
            .edits
            .rows
            .values()
            .find(|e| e.matches(&fs, socket.as_deref()) && e.remote == item.path)
        {
            cx.open_with_system(&edit.local);
            return;
        }
        let Some(pane) = self.file_pane_mut(side) else {
            return;
        };
        pane.generation += 1;
        let generation = pane.generation;
        pane.loading = Some("正在打开远程文件…".into());
        let request = Arc::new(AtomicBool::new(false));
        self.file_ui.cancel_open();
        self.file_ui.opening = Some(request.clone());
        cx.spawn(async move |this, cx| {
            let source = fs.clone();
            let cancel = request.clone();
            let result = cx
                .background_executor()
                .spawn(async move { WorkingFile::download(&*source, &item, &cancel) })
                .await;
            let _ = this.update(cx, |app, cx| {
                let current = app
                    .file_ui
                    .opening
                    .as_ref()
                    .is_some_and(|c| Arc::ptr_eq(c, &request));
                if current {
                    app.file_ui.opening = None;
                }
                let active = app.active_tab().is_some_and(|t| t.id == id);
                let Some(pane) = app
                    .tabs
                    .iter_mut()
                    .find(|t| t.id == id)
                    .and_then(WorkspaceTab::files_mut)
                    .map(|b| &mut b.panes[side])
                    .filter(|p| p.generation == generation && Arc::ptr_eq(&p.fs, &fs))
                else {
                    return;
                };
                pane.loading = None;
                cx.notify();
                if !current || !active {
                    return;
                }
                match result {
                    Ok(file) => app.watch_edit(file, fs, socket, profile, cx),
                    Err(err) => pane.last_error = Some(format!("无法打开远程文件，{err}")),
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn poll_edits(&mut self, cx: &mut Context<Self>) {
        for (&id, edit) in &mut self.file_ui.edits.rows {
            if matches!(edit.phase, Phase::Connecting | Phase::Offline(_)) {
                continue;
            }
            if !edit.online(&self.tabs) {
                edit.cancel.store(true, Ordering::Release);
                edit.replace = None;
                if let Some(fs) = edit.fs.take() {
                    cx.background_executor()
                        .spawn(async move { drop(fs) })
                        .detach();
                }
                edit.set_phase(
                    Phase::Offline("连接已断开，重新登录原主机后可恢复回传".into()),
                    cx,
                );
                continue;
            }
            match edit.phase {
                Phase::Conflict(_) => continue,
                Phase::Failed(_) if edit.failures >= 4 => continue,
                Phase::Failed(_) if edit.retry_ticks > 0 => {
                    edit.retry_ticks -= 1;
                    continue;
                }
                _ => (),
            }
            let Some(fs) = edit.fs.clone() else { continue };
            let Some(mut file) = edit.file.take() else {
                continue;
            };
            let cancel = edit.cancel.clone();
            let replace = edit.replace;
            cx.spawn(async move |this, cx| {
                let (draft, change) = cx
                    .background_executor()
                    .spawn(async move {
                        let state = file.observe();
                        (file, state)
                    })
                    .await;
                let (draft, outcome) = if matches!(change, Ok(Change::Ready)) {
                    let _ = this.update(cx, |app, cx| {
                        if let Some(row) = app.file_ui.edits.rows.get_mut(&id)
                            && !cancel.load(Ordering::Acquire)
                        {
                            row.set_phase(Phase::Uploading, cx);
                        }
                    });
                    cx.background_executor()
                        .spawn(async move {
                            let mut draft = draft;
                            let res = draft.save(&*fs, replace, &cancel).map(Some);
                            (draft, res)
                        })
                        .await
                } else {
                    (
                        draft,
                        change.map(|state| match state {
                            Change::Clean => None,
                            _ => Some(Save::ChangedAgain),
                        }),
                    )
                };
                let _ = this.update(cx, |app, cx| {
                    let Some(edit) = app.file_ui.edits.rows.get_mut(&id) else {
                        let mut draft = draft;
                        draft.keep();
                        return;
                    };
                    edit.file = Some(draft);
                    if edit.cancel.load(Ordering::Acquire) {
                        return;
                    }
                    match outcome {
                        Ok(None) => {
                            if matches!(edit.phase, Phase::Settling | Phase::Failed(_)) {
                                edit.set_phase(Phase::Watching, cx);
                            }
                            edit.failures = 0;
                            edit.replace = None;
                        }
                        Ok(Some(Save::Unchanged)) => {
                            edit.failures = 0;
                            edit.replace = None;
                            edit.set_phase(Phase::Watching, cx);
                        }
                        Ok(Some(Save::ChangedAgain)) => {
                            // Approval is scoped to one save, never to the
                            // next revision produced while that save ran.
                            edit.replace = None;
                            edit.failures = 0;
                            edit.set_phase(Phase::Settling, cx);
                        }
                        Ok(Some(Save::Synced)) => {
                            edit.failures = 0;
                            edit.replace = None;
                            edit.set_phase(
                                Phase::Synced(chrono::Local::now().format("%H:%M:%S").to_string()),
                                cx,
                            );
                            app.refresh_edited_file(id, cx);
                        }
                        Ok(Some(Save::Conflict(hash))) => {
                            edit.replace = None;
                            edit.set_phase(Phase::Conflict(hash), cx);
                        }
                        Err(err) => {
                            // A denied write or a missing target must not
                            // trigger repeated uploads behind the user's back.
                            edit.failures = match &err {
                                ProtocolError::Io(_) | ProtocolError::Timeout(_) => {
                                    edit.failures.saturating_add(1)
                                }
                                _ => 4,
                            };
                            edit.retry_ticks = match edit.failures {
                                1 => 3,
                                2 => 9,
                                _ => 27,
                            };
                            edit.set_phase(Phase::Failed(err.to_string()), cx);
                        }
                    }
                });
            })
            .detach();
        }
    }

    fn refresh_edited_file(&mut self, id: u64, cx: &mut Context<Self>) {
        let edit = &self.file_ui.edits.rows[&id];
        let mut affected = Vec::new();
        for tab in &self.tabs {
            if let Some(browser) = tab.files() {
                for (side, pane) in browser.panes.iter().enumerate() {
                    if edit.matches(&pane.fs, pane.ssh_socket.as_deref())
                        && pane.entries.iter().any(|f| f.path == edit.remote)
                    {
                        affected.push((tab.id, side));
                    }
                }
            }
        }
        for (tab, side) in affected {
            self.refresh(tab, side, cx);
        }
    }
}

impl RtermxApp {
    fn retry_edit(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(edit) = self.file_ui.edits.rows.get_mut(&id) else {
            return;
        };
        if edit.file.is_none() {
            return;
        }
        edit.failures = 0;
        edit.retry_ticks = 0;
        if edit.socket.is_none() && !matches!(edit.phase, Phase::Offline(_)) {
            edit.set_phase(Phase::Settling, cx);
            return;
        }
        let Some(profile) = edit.profile.clone() else {
            return;
        };
        let matches = |p: &ConnectionProfile| p.id == profile.id && p.config == profile.config;
        // Never redirect a write at an unrelated host after a tab closes.
        // Resume is explicit and requires an already authenticated session.
        let endpoint = edit.endpoint.clone();
        if edit.socket.is_none() {
            let replacement = self
                .tabs
                .iter()
                .filter_map(WorkspaceTab::files)
                .flat_map(|b| &b.panes)
                .find(|p| {
                    !p.choose_server
                        && p.ssh_socket.is_none()
                        && p.profile.as_ref().is_some_and(matches)
                        && endpoint.is_some()
                        && p.fs.copy_endpoint() == endpoint
                });
            if let Some(pane) = replacement {
                let retired = edit.fs.replace(pane.fs.clone());
                cx.background_executor()
                    .spawn(async move { drop(retired) })
                    .detach();
                edit.cancel = Arc::new(AtomicBool::new(false));
                edit.set_phase(Phase::Settling, cx);
            } else {
                edit.set_phase(Phase::Offline("请先重新连接原 SFTP 主机".into()), cx);
            }
            return;
        }
        // A broken SFTP subsystem can be replaced on the same live
        // master. Prefer that exact session over another login to this host.
        let original = edit
            .socket
            .as_ref()
            .filter(|s| ssh::socket_online(&self.tabs, s));
        let Some(socket) = original.cloned().or_else(|| {
            self.tabs.iter().find_map(|t| {
                ssh::file_profile(t).filter(matches)?;
                t.ssh_socket().map(PathBuf::from)
            })
        }) else {
            edit.set_phase(
                Phase::Offline("请先重新登录原 SSH 主机，再点恢复回传".into()),
                cx,
            );
            return;
        };
        edit.set_phase(Phase::Connecting, cx);
        cx.spawn(async move |this, cx| {
            let master = socket.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    rtermx_protocols::open_storage(
                        &profile,
                        &SessionAuth {
                            ssh_control: Some(master),
                            ..Default::default()
                        },
                    )
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                let Some(edit) = app.file_ui.edits.rows.get_mut(&id) else {
                    return;
                };
                match result {
                    Ok(fs)
                        if ssh::socket_online(&app.tabs, &socket)
                            && (edit.socket.as_ref() == Some(&socket)
                                || endpoint.is_some() && fs.copy_endpoint() == endpoint) =>
                    {
                        let retired = edit.fs.replace(Arc::from(fs));
                        cx.background_executor()
                            .spawn(async move { drop(retired) })
                            .detach();
                        edit.socket = Some(socket);
                        edit.cancel = Arc::new(AtomicBool::new(false));
                        edit.set_phase(Phase::Settling, cx);
                    }
                    Ok(_) => edit.set_phase(
                        Phase::Offline("无法核对原主机身份，未自动回传。请保留本地修改。".into()),
                        cx,
                    ),
                    Err(err) => edit.set_phase(Phase::Offline(err.to_string()), cx),
                }
            });
        })
        .detach();
    }

    fn stop_edit(&mut self, id: u64, cx: &mut Context<Self>) {
        let edits = &mut self.file_ui.edits;
        if let Some(mut edit) = edits.rows.remove(&id) {
            edit.cancel.store(true, Ordering::Release);
            if let Some(file) = &mut edit.file {
                file.keep();
            }
            cx.background_executor()
                .spawn(async move { drop(edit) })
                .detach();
        }
        if edits.rows.is_empty() {
            edits.timer = None;
            self.restore_workspace_focus();
        }
        cx.notify();
    }

    pub(in crate::app) fn clear_edit_confirm(&mut self) {
        self.file_ui.edits.confirming = None;
    }
}
