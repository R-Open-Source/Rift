//! Text paths interoperate with the terminal. Only an item we placed on the
//! clipboard can request a move. Native file lists are always copied.
use super::*;
use gpui::{ClipboardEntry, ClipboardItem};
use std::collections::HashSet;

pub(super) struct FileClipboard {
    token: String,
    fs: Arc<dyn RemoteFs>,
    entries: Arc<[FileEntry]>,
    location: String,
    link: Option<Arc<rtermx_desktop::SshLink>>,
    cut_paths: HashSet<String>,
    busy: bool,
}

impl RtermxApp {
    pub(super) fn cut_source_panes(&self) -> Vec<(u64, Side, u64)> {
        let mut result = Vec::new();
        if let Some(clip) = &self.file_ui.clipboard {
            for tab in &self.tabs {
                if let Some(browser) = tab.files() {
                    for (side, pane) in browser.panes.iter().enumerate() {
                        if !pane.choose_server && Arc::ptr_eq(&pane.fs, &clip.fs) {
                            result.push((tab.id, side, pane.generation));
                        }
                    }
                }
            }
        }
        result
    }

    pub(super) fn is_cut_entry(&self, pane: &FilePane, entry: &FileEntry) -> bool {
        self.file_ui.clipboard.as_ref().is_some_and(|clip| {
            Arc::ptr_eq(&clip.fs, &pane.fs) && clip.cut_paths.contains(&entry.path)
        })
    }

    fn release_clipboard(&mut self, cx: &mut Context<Self>) {
        if let Some(old) = self.file_ui.clipboard.take() {
            // The last SFTP handle can close an entire connection.
            cx.background_executor()
                .spawn(async move { drop(old) })
                .detach();
        }
    }

    pub(super) fn cancel_cut(&mut self, cx: &mut Context<Self>) -> bool {
        if self
            .file_ui
            .clipboard
            .as_ref()
            .is_some_and(|c| !c.cut_paths.is_empty() && !c.busy)
        {
            self.release_clipboard(cx);
            return true;
        }
        false
    }

    pub(super) fn set_file_clipboard(&mut self, side: Side, cut: bool, cx: &mut Context<Self>) {
        let Some(pane) = self.file_pane(side).filter(|pane| pane.loading.is_none()) else {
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
        let token = format!("rtermx-files-{}", uuid::Uuid::new_v4());
        cx.write_to_clipboard(ClipboardItem::new_string_with_metadata(text, token.clone()));
        let clip = FileClipboard {
            token,
            fs: pane.fs.clone(),
            location: format!("{}  {}", view::pane_label(pane), pane.current_path),
            link: pane.file_link.clone(),
            cut_paths: if cut {
                entries.iter().map(|entry| entry.path.clone()).collect()
            } else {
                HashSet::new()
            },
            entries,
            busy: false,
        };
        self.release_clipboard(cx);
        self.file_ui.clipboard = Some(clip);
        self.dismiss_file_popup();
        self.focused_target = FocusedTarget::None;
        cx.notify();
    }

    /// Complete only the cut that started this job. The user may already
    /// have copied a different selection before the network reply arrives.
    pub(super) fn finish_cut(&mut self, token: &str, success: bool, cx: &mut Context<Self>) {
        let Some(clip) = self.file_ui.clipboard.as_mut().filter(|c| c.token == token) else {
            return;
        };
        clip.busy = false;
        if success {
            self.release_clipboard(cx);
        }
    }

    pub(super) fn paste_file_clipboard(
        &mut self,
        side: Side,
        folder: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_file_popup();
        self.focused_target = FocusedTarget::None;
        cx.notify();
        let Some(browser) = self.active_tab_mut().and_then(WorkspaceTab::files_mut) else {
            return;
        };
        browser.active = side;
        if browser.transferring() {
            browser.current_mut().last_error = Some("当前传输尚未结束，请稍后粘贴".into());
            return;
        }
        let pane = browser.current_mut();
        if pane.choose_server || pane.loading.is_some() {
            return;
        }
        let directory = folder.unwrap_or_else(|| pane.current_path.clone());
        let item = cx.read_from_clipboard();
        let token = item.as_ref().and_then(ClipboardItem::metadata);
        if let Some(clip) = self
            .file_ui
            .clipboard
            .as_ref()
            .filter(|c| Some(&c.token) == token)
        {
            if clip.busy {
                self.file_pane_mut(side).unwrap().last_error = Some("所选文件正在移动".into());
                return;
            }
            let source = clip.fs.clone();
            let entries = clip.entries.clone();
            let moving = !clip.cut_paths.is_empty();
            let request = TransferRequest {
                names: entries.iter().map(|e| e.name.clone()).collect(),
                origin: clip.location.clone(),
                source_link: clip.link.clone(),
                cut: moving.then(|| clip.token.clone()),
            };
            if self.start_transfer(side, directory, request, move |_| Ok((source, entries)), cx)
                && moving
                && let Some(clip) = self.file_ui.clipboard.as_mut()
            {
                clip.busy = true;
            }
            return;
        }

        self.release_clipboard(cx);
        let paths: Vec<_> = item
            .into_iter()
            .flat_map(|i| i.into_entries())
            .filter_map(|entry| match entry {
                ClipboardEntry::ExternalPaths(paths) => Some(paths.0),
                _ => None,
            })
            .flatten()
            .collect();
        if paths.is_empty() {
            self.file_pane_mut(side).unwrap().last_error = Some("请先复制或剪切文件".into());
            return;
        }
        let names: Option<Vec<_>> = paths
            .iter()
            .map(|path| {
                if !path.is_absolute() || path.to_str().is_none() {
                    return None;
                }
                Some(path.file_name()?.to_str()?.to_owned())
            })
            .collect();
        let Some(names) = names else {
            self.file_pane_mut(side).unwrap().last_error =
                Some("剪贴板中包含无效的本地路径".into());
            return;
        };
        let request = TransferRequest {
            names,
            origin: "本地剪贴板".into(),
            source_link: None,
            cut: None,
        };
        self.start_transfer(
            side,
            directory,
            request,
            move |cancel| {
                let fs = Arc::new(LocalFs::user_home());
                let mut entries = Vec::with_capacity(paths.len());
                for path in paths {
                    if cancel.load(Ordering::Acquire) {
                        return Err(ProtocolError::Other("传输已取消".into()));
                    }
                    entries.push(fs.stat(path.to_str().expect("validated clipboard path"))?);
                }
                Ok((fs, entries.into()))
            },
            cx,
        );
    }
}
