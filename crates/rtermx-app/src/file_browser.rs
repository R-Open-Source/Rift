//! Per-tab file navigation. Both panes own independent connections, history,
//! selection, sort and request generations, including when they use the same profile.
use std::collections::HashSet;
use std::sync::{Arc, Mutex, OnceLock, atomic::AtomicBool};

use rtermx_core::{ConnectionProfile, FileEntry, FileKind, ProtocolKind, RemoteFs};
use rtermx_protocols::{
    LocalFs,
    transfer::{Progress, Summary},
};

use crate::{FilePreview, parent_path_for_protocol};

pub const LEFT: usize = 0;
pub const RIGHT: usize = 1;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SortBy {
    #[default]
    Name,
    Modified,
    Size,
    Kind,
}

#[derive(Clone, Copy, Debug)]
pub enum Navigation {
    Visit,
    Back,
    Forward,
    Refresh,
}

/// Keep the Shift anchor separate from the moving keyboard cursor. The
/// selection is keyed by path so a sort cannot transfer different rows.
#[derive(Default, Debug, PartialEq, Eq, Clone)]
pub(crate) struct Selection {
    paths: HashSet<String>,
    pub(crate) cursor: Option<String>,
    anchor: Option<String>,
}

pub struct FilePane {
    pub fs: Arc<dyn RemoteFs>,
    pub profile: Option<ConnectionProfile>,
    pub current_path: String,
    pub entries: Vec<FileEntry>,
    terminal_names: std::sync::OnceLock<crate::terminal_listing::Names>,
    pub(crate) selection: Selection,
    selected_files: OnceLock<Arc<[FileEntry]>>,
    pub selected_preview: Option<FilePreview>,
    pub last_error: Option<String>,
    pub loading: Option<String>,
    pub filter: String,
    pub filtering: bool,
    pub show_hidden: bool,
    pub sort: SortBy,
    pub descending: bool,
    pub choose_server: bool,
    pub(crate) generation: u64,
    pub(crate) received: Option<String>,
    /// Identity of a shared login. Never redirect a mount to another login
    /// for the same host, even if its original terminal is gone.
    pub(crate) ssh_socket: Option<std::path::PathBuf>,
    /// An SFTP pane owns its control directory, including when it originally
    /// shared the SSH transport with a terminal.
    pub(crate) file_link: Option<Arc<rtermx_desktop::SshLink>>,
    pub(crate) history: Vec<String>,
    pub(crate) forward: Vec<String>,
}

impl FilePane {
    pub fn new(fs: Arc<dyn RemoteFs>, profile: Option<ConnectionProfile>) -> Self {
        Self {
            current_path: fs.root_path(),
            fs,
            profile,
            entries: vec![],
            terminal_names: Default::default(),
            selection: Selection::default(),
            selected_files: OnceLock::new(),
            selected_preview: None,
            last_error: None,
            loading: None,
            filter: String::new(),
            filtering: false,
            show_hidden: true,
            sort: SortBy::Name,
            descending: false,
            choose_server: false,
            generation: 0,
            received: None,
            ssh_socket: None,
            file_link: None,
            history: vec![],
            forward: vec![],
        }
    }

    /// An unopened location has no directory, credentials or listing. Resolve
    /// the user's home only after an explicit "本地文件" selection.
    pub(crate) fn empty() -> Self {
        let mut pane = Self::local(LocalFs::new(""));
        pane.choose_server = true;
        pane
    }

    pub fn local(fs: LocalFs) -> Self {
        Self::new(Arc::new(fs), None)
    }

    pub fn parent(&self) -> Option<String> {
        self.parent_of(&self.current_path)
    }

    pub(crate) fn parent_of(&self, path: &str) -> Option<String> {
        // The saved directory is a start location. The host/share/bucket root
        // remains reachable from an SSH home directory or a saved nested prefix.
        let protocol = self.fs.protocol();
        let root = if protocol == ProtocolKind::S3 {
            ""
        } else {
            "/"
        };
        parent_path_for_protocol(protocol, path, root)
    }

    /// Reuse the mounted listing across repaints without cloning thousands
    /// of remote names or starting any new requests on pointer movement.
    pub(crate) fn terminal_names(&self) -> &crate::terminal_listing::Names {
        self.terminal_names.get_or_init(|| {
            let mut names = crate::terminal_listing::Names::default();
            for entry in self.entries.iter().take(8192) {
                names.insert(entry.name.clone(), entry.kind);
            }
            names
        })
    }

    pub fn selected_count(&self) -> usize {
        self.selection.paths.len()
    }

    pub fn is_selected(&self, path: &str) -> bool {
        self.selection.paths.contains(path)
    }

    /// Single-item actions must never silently target one of multiple files.
    pub fn selected_entry(&self) -> Option<&FileEntry> {
        if self.selected_count() != 1 {
            return None;
        }
        self.entries
            .iter()
            .find(|e| self.is_selected(&e.path) && self.matches(e))
    }

    /// Share one immutable drag payload between all selected rows. In particular
    /// Ctrl+A on a large bucket must not copy the whole listing for every row.
    pub fn selected_entries(&self) -> Arc<[FileEntry]> {
        self.selected_files
            .get_or_init(|| {
                self.entries
                    .iter()
                    .filter(|e| self.is_selected(&e.path) && self.matches(e))
                    .cloned()
                    .collect()
            })
            .clone()
    }

    pub fn clear_selection(&mut self) {
        self.selection = Selection::default();
        self.selected_files.take();
        self.received = None;
    }

    pub fn select_only(&mut self, path: String) {
        self.select_paths([path]);
    }

    pub(crate) fn select_paths(&mut self, paths: impl IntoIterator<Item = String>) {
        self.clear_selection();
        for path in paths {
            self.selection.anchor.get_or_insert_with(|| path.clone());
            self.selection.cursor = Some(path.clone());
            self.selection.paths.insert(path);
        }
    }

    pub(crate) fn restore_selection(&mut self, selection: Selection) {
        self.selection = selection;
        self.selected_files.take();
        self.received = None;
    }

    /// Rebuild from the selection at mouse-down. Reversing direction while
    /// holding a modifier must never toggle the same rows repeatedly.
    pub(crate) fn sweep(
        &mut self,
        original: &Selection,
        visible: &[usize],
        start: isize,
        end: isize,
        add: bool,
        extend: bool,
    ) {
        let start = if extend {
            original
                .anchor
                .as_ref()
                .and_then(|anchor| {
                    visible
                        .iter()
                        .position(|&n| self.entries[n].path == *anchor)
                })
                .map_or(start, |row| row as isize)
        } else {
            start
        };
        let mut next = if add {
            original.clone()
        } else {
            Selection::default()
        };
        let low = start.min(end).max(0) as usize;
        let high = (start.max(end) + 1).max(0).min(visible.len() as isize) as usize;
        if low < high {
            for &i in &visible[low..high] {
                let path = &self.entries[i].path;
                if !add || extend || !next.paths.remove(path) {
                    next.paths.insert(path.clone());
                }
            }
            let path_at = |i: isize| {
                self.entries[visible[i.clamp(low as isize, high as isize - 1) as usize]]
                    .path
                    .clone()
            };
            next.anchor = Some(path_at(start));
            next.cursor = Some(path_at(end));
        }
        self.restore_selection(next);
    }

    pub(crate) fn select_all(&mut self) {
        let paths: Vec<_> = self
            .visible_indices()
            .into_iter()
            .map(|i| self.entries[i].path.clone())
            .collect();
        self.select_paths(paths);
    }

    pub(crate) fn select(&mut self, path: &str, toggle: bool, extend: bool) {
        self.received = None;
        self.selected_files.take();
        if extend && let Some(anchor) = &self.selection.anchor {
            let indices = self.visible_indices();
            let index = |p: &str| indices.iter().position(|&i| self.entries[i].path == p);
            if let (Some(a), Some(b)) = (index(anchor), index(path)) {
                let selection = &mut self.selection;
                if !toggle {
                    selection.paths.clear();
                }
                for &idx in &indices[a.min(b)..=a.max(b)] {
                    selection.paths.insert(self.entries[idx].path.clone());
                }
                selection.cursor = Some(path.into());
                return;
            }
        }
        if !toggle {
            self.select_only(path.into());
            return;
        }
        let selection = &mut self.selection;
        if selection.paths.remove(path) {
            if selection.cursor.as_deref() == Some(path) {
                selection.cursor = self
                    .entries
                    .iter()
                    .find(|e| selection.paths.contains(&e.path))
                    .map(|e| e.path.clone());
            }
        } else {
            selection.paths.insert(path.into());
            selection.cursor = Some(path.into());
        }
        selection.anchor.clone_from(&selection.cursor);
    }

    /// Filtering, hiding dotfiles and refreshing must also remove invisible
    /// rows from the next batch, even after clearing the filter.
    pub(crate) fn retain_visible_selection(&mut self) {
        self.selected_files.take();
        if self.selected_count() == 0 {
            return;
        }
        let kept: Vec<_> = self
            .visible_indices()
            .into_iter()
            .map(|i| &self.entries[i].path)
            .filter(|p| self.is_selected(p))
            .cloned()
            .collect();
        if kept.len() != self.selected_count() {
            self.select_paths(kept);
        }
    }

    pub fn visible_indices(&self) -> Vec<usize> {
        let query = self.filter.trim().to_lowercase();
        self.entries
            .iter()
            .enumerate()
            .filter_map(|(i, e)| {
                ((self.show_hidden || !e.name.starts_with('.'))
                    && (query.is_empty() || e.name.to_lowercase().contains(&query)))
                .then_some(i)
            })
            .collect()
    }

    fn matches(&self, e: &FileEntry) -> bool {
        (self.show_hidden || !e.name.starts_with('.'))
            && e.name
                .to_lowercase()
                .contains(&self.filter.trim().to_lowercase())
    }

    pub fn load(&mut self) {
        match self.fs.list_dir(&self.current_path) {
            Ok(entries) => self.accept(self.current_path.clone(), entries, Navigation::Refresh),
            Err(e) => self.last_error = Some(e.to_string()),
        }
    }

    pub fn accept(&mut self, path: String, entries: Vec<FileEntry>, nav: Navigation) {
        if self.current_path != path {
            let old = std::mem::replace(&mut self.current_path, path);
            match nav {
                Navigation::Visit => {
                    self.history.push(old);
                    self.forward.clear();
                }
                Navigation::Back => {
                    self.history.pop();
                    self.forward.push(old);
                }
                Navigation::Forward => {
                    self.forward.pop();
                    self.history.push(old);
                }
                Navigation::Refresh => (),
            }
            self.clear_selection();
            self.filter.clear();
        }
        self.terminal_names.take();
        self.entries = entries;
        self.sort_entries();
        self.retain_visible_selection();
        self.selected_preview = None;
        self.last_error = None;
        self.loading = None;
        self.choose_server = false;
    }

    pub fn order_by(&mut self, by: SortBy) {
        self.descending = if self.sort == by {
            !self.descending
        } else {
            matches!(by, SortBy::Modified | SortBy::Size)
        };
        self.sort = by;
        self.sort_entries();
    }

    fn sort_entries(&mut self) {
        self.selected_files.take();
        self.entries.sort_by(|a, b| {
            let compare = match self.sort {
                SortBy::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                SortBy::Modified => a.modified_epoch_secs.cmp(&b.modified_epoch_secs),
                SortBy::Size => a.size.cmp(&b.size),
                SortBy::Kind => kind_label(a).cmp(&kind_label(b)),
            };
            b.kind
                .is_container()
                .cmp(&a.kind.is_container())
                .then(if self.descending {
                    compare.reverse()
                } else {
                    compare
                })
                .then_with(|| a.name.cmp(&b.name))
        });
    }
}

pub fn kind_label(item: &FileEntry) -> String {
    if item.kind == FileKind::File
        && let Some((base, ext)) = item.name.rsplit_once('.')
        && !base.is_empty()
        && !ext.is_empty()
    {
        return ext.to_lowercase();
    }
    item.kind.label().to_owned()
}

pub struct TransferJob {
    pub name: String,
    pub progress: Arc<Mutex<Progress>>,
    pub cancel: Arc<AtomicBool>,
    pub result: Option<Result<Summary, String>>,
}

/// Source items held by the file workspace clipboard for a later paste.
/// Keeping the provider handle means paste works across local, SFTP, SMB and
/// S3 panes without serializing credentials or routing through the OS clipboard.
#[derive(Clone)]
pub struct TransferCleanup {
    pub fs: Arc<dyn RemoteFs>,
    pub entries: Arc<[FileEntry]>,
}

pub struct FileBrowser {
    pub panes: [FilePane; 2],
    pub active: usize,
    pub transfer: Option<TransferJob>,
    pub split: f32,
    pub visible: bool,
    pub follow: bool,
}

impl FileBrowser {
    pub(crate) fn empty(active: usize) -> Self {
        Self::new([FilePane::empty(), FilePane::empty()], active)
    }

    pub fn local(fs: LocalFs) -> Self {
        Self::new([FilePane::local(fs), FilePane::empty()], LEFT)
    }

    pub fn new(panes: [FilePane; 2], active: usize) -> Self {
        Self {
            panes,
            active,
            transfer: None,
            split: 0.5,
            visible: true,
            follow: false,
        }
    }

    pub fn with_primary(fs: Arc<dyn RemoteFs>, profile: Option<ConnectionProfile>) -> Self {
        let mut primary = FilePane::new(fs, profile);
        primary.load();
        if primary.fs.protocol() == ProtocolKind::LocalTerminal {
            Self::new([primary, FilePane::empty()], LEFT)
        } else {
            Self::new([FilePane::empty(), primary], RIGHT)
        }
    }

    pub fn current(&self) -> &FilePane {
        &self.panes[self.active]
    }
    pub fn current_mut(&mut self) -> &mut FilePane {
        &mut self.panes[self.active]
    }
    pub fn tab_label(&self) -> String {
        let [a, b] = &self.panes;
        if a.choose_server || b.choose_server {
            return "文件传输".into();
        }
        let label = |p: &FilePane| {
            if let Some(profile) = &p.profile {
                profile.name.clone()
            } else if a.profile.is_some() || b.profile.is_some() {
                "本地".to_owned()
            } else {
                std::path::Path::new(&p.current_path)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "本地".into())
            }
        };
        format!("{} ⇄ {}", label(a), label(b))
    }
    pub fn transferring(&self) -> bool {
        self.transfer.as_ref().is_some_and(|t| t.result.is_none())
    }
}
