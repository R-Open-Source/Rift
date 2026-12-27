mod embedded;
use crate::file_browser::{FileBrowser, FilePane, LEFT, Navigation, RIGHT};
pub use embedded::EmbeddedSession;
use std::sync::Arc;
use std::time::Duration;

use rift_core::{
    ConnectionProfile, FileEntry, LocalTerminalConfig, ProtocolKind, RemoteFs, ShellSession,
    TerminalSize,
};
use rift_desktop::{LocalPtySession, SshLink};
use rift_protocols::{LocalFs, ProbeReport, probe_connection};
use rift_terminal::WakeCallback;

const MAX_PREVIEW_BYTES: usize = 8 * 1024;

/// Active workspace session tab in the GPUI client.
pub struct WorkspaceTab {
    pub id: u64,
    pub title: String,
    /// Display override for this tab only, independent of the saved connection.
    pub(crate) alias: Option<String>,
    pub kind: TabKind,
    /// Original connection retained across PTY handoff and filesystem connection.
    pub source_profile: Option<ConnectionProfile>,
    pub loading: Option<String>,
    pub(crate) operation_id: u64,
}

impl WorkspaceTab {
    pub fn protocol(&self) -> ProtocolKind {
        match &self.kind {
            TabKind::LocalTerminal { .. } => self
                .source_profile
                .as_ref()
                .map_or(ProtocolKind::LocalTerminal, ConnectionProfile::kind),
            TabKind::FileBrowser { browser } => browser.current().fs.protocol(),
            TabKind::RemoteProfile { profile, .. } => profile.kind(),
            TabKind::NewSession { .. } | TabKind::TerminalsManager | TabKind::PortForwards => {
                ProtocolKind::LocalTerminal
            }
        }
    }
}

/// Concrete content hosted inside a [`WorkspaceTab`].
pub enum TabKind {
    /// A picker has no PTY or network connection.
    NewSession {
        previous: Option<u64>,
    },
    LocalTerminal {
        config: LocalTerminalConfig,
        session: EmbeddedSession,
        ssh: Option<Arc<SshLink>>,
        command_input: String,
        files: Option<Box<FileBrowser>>,
    },
    /// Unified file browser tab for local files and built-in
    /// SFTP / SMB / S3 `RemoteFs` sessions.
    FileBrowser {
        browser: Box<FileBrowser>,
    },
    RemoteProfile {
        profile: ConnectionProfile,
        probe_report: Option<ProbeReport>,
        last_error: Option<String>,
        /// The same split view is retained while authenticating and on retry.
        browser: Option<Box<FileBrowser>>,
    },
    TerminalsManager,
    PortForwards,
}

/// Read-only preview of a selected file in a file browser tab.
#[derive(Debug, Clone)]
pub struct FilePreview {
    pub path: String,
    pub size: u64,
    pub body: String,
}

impl WorkspaceTab {
    pub(crate) fn new_session(id: u64, previous: Option<u64>) -> Self {
        Self {
            id,
            title: "新建会话".into(),
            alias: None,
            source_profile: None,
            loading: None,
            operation_id: 0,
            kind: TabKind::NewSession { previous },
        }
    }

    pub fn display_title(&self) -> String {
        if let Some(alias) = &self.alias {
            return alias.clone();
        }
        match &self.kind {
            TabKind::FileBrowser { browser } => self
                .single_storage_profile()
                .map_or_else(|| browser.tab_label(), |profile| profile.name.clone()),
            TabKind::LocalTerminal {
                session, ssh: None, ..
            } if matches!(
                self.title.as_str(),
                "Local Shell" | "本地终端" | "本机" | "本机终端"
            ) && self
                .source_profile
                .as_ref()
                .is_none_or(|p| p.id == "local-default") =>
            {
                std::path::Path::new(session.shell())
                    .file_name()
                    .and_then(|s| s.to_str())
                    .filter(|name| !name.is_empty())
                    .map_or_else(|| "本机".to_owned(), |name| format!("本机 · {name}"))
            }
            _ => self.title.clone(),
        }
    }

    pub fn open_local_terminal(
        id: u64,
        title: String,
        config: LocalTerminalConfig,
        wake: Option<WakeCallback>,
    ) -> Result<Self, String> {
        Self::open_shell(id, title, config, wake, None, TerminalSize::DEFAULT)
    }
    pub(crate) fn open_shell(
        id: u64,
        title: String,
        config: LocalTerminalConfig,
        wake: Option<WakeCallback>,
        ssh: Option<Arc<SshLink>>,
        size: TerminalSize,
    ) -> Result<Self, String> {
        let command = ssh.as_ref().map(|s| s.command(&config));
        let session = LocalPtySession::spawn(command.as_ref().unwrap_or(&config), size, wake)
            .map_err(|err| err.to_string())?;
        Ok(Self {
            id,
            title,
            source_profile: None,
            loading: None,
            operation_id: 0,
            alias: None,
            kind: TabKind::LocalTerminal {
                config,
                session: session.into(),
                ssh,
                command_input: String::new(),
                files: None,
            },
        })
    }

    pub(crate) fn remote_terminal(
        id: u64,
        title: String,
        remote: rift_link::RemoteTerminal,
    ) -> Self {
        Self {
            id,
            title,
            source_profile: None,
            loading: None,
            operation_id: 0,
            alias: None,
            kind: TabKind::LocalTerminal {
                config: LocalTerminalConfig::default(),
                session: EmbeddedSession::Remote(remote),
                ssh: None,
                command_input: String::new(),
                files: None,
            },
        }
    }
    pub fn remote(&self) -> Option<&rift_link::RemoteTerminal> {
        match &self.kind {
            TabKind::LocalTerminal { session, .. } => session.remote(),
            _ => None,
        }
    }
    pub fn share(&self) -> Option<&rift_link::Share> {
        match &self.kind {
            TabKind::LocalTerminal { session, .. } => session.share(),
            _ => None,
        }
    }
    pub fn open_local_files(id: u64, fs: LocalFs) -> Self {
        Self::open_file_browser(
            id,
            "文件传输".to_string(),
            "本地文件".to_string(),
            Box::new(fs),
        )
    }

    pub fn open_file_browser(
        id: u64,
        title: String,
        _badge_label: String,
        fs: Box<dyn RemoteFs>,
    ) -> Self {
        let browser = FileBrowser::with_primary(Arc::from(fs), None);
        Self::file_tab(id, title, browser)
    }

    pub fn file_tab(id: u64, title: String, browser: FileBrowser) -> Self {
        Self {
            id,
            title,
            source_profile: browser.current().profile.clone(),
            loading: None,
            operation_id: 0,
            alias: None,
            kind: TabKind::FileBrowser {
                browser: Box::new(browser),
            },
        }
    }

    pub fn ssh_link(&self) -> Option<&SshLink> {
        self.ssh_transport().map(Arc::as_ref)
    }

    /// Keep the exact login alive while other channels still need its socket.
    pub(crate) fn ssh_transport(&self) -> Option<&Arc<SshLink>> {
        match &self.kind {
            TabKind::LocalTerminal {
                ssh: Some(s),
                session,
                ..
            } if session.is_alive() => Some(s),
            _ => None,
        }
    }
    pub fn ssh_socket(&self) -> Option<&std::path::Path> {
        self.ssh_link()?.socket()
    }
    pub(crate) fn is_transfer(&self) -> bool {
        matches!(
            self.kind,
            TabKind::FileBrowser { .. } | TabKind::RemoteProfile { .. }
        )
    }

    pub fn files(&self) -> Option<&FileBrowser> {
        match &self.kind {
            TabKind::FileBrowser { browser }
            | TabKind::RemoteProfile {
                browser: Some(browser),
                ..
            }
            | TabKind::LocalTerminal {
                files: Some(browser),
                ..
            } => Some(browser),
            _ => None,
        }
    }
    pub fn files_mut(&mut self) -> Option<&mut FileBrowser> {
        match &mut self.kind {
            TabKind::FileBrowser { browser }
            | TabKind::RemoteProfile {
                browser: Some(browser),
                ..
            }
            | TabKind::LocalTerminal {
                files: Some(browser),
                ..
            } => Some(browser),
            _ => None,
        }
    }

    pub fn open_remote_profile(id: u64, profile: ConnectionProfile) -> Self {
        let title = profile.name.clone();
        Self {
            id,
            title,
            source_profile: Some(profile.clone()),
            loading: None,
            operation_id: 0,
            alias: None,
            kind: TabKind::RemoteProfile {
                profile,
                probe_report: None,
                last_error: None,
                browser: Some(Box::new(FileBrowser::empty(RIGHT))),
            },
        }
    }

    /// Change only the right side of the permanent file workspace. Preserve
    /// the left pane (including its in-flight listing), selection and layout.
    pub(crate) fn request_storage(&mut self, profile: ConnectionProfile) -> FilePane {
        self.operation_id += 1;
        self.title = profile.name.clone();
        self.source_profile = Some(profile.clone());
        let pending = TabKind::RemoteProfile {
            profile,
            probe_report: None,
            last_error: None,
            browser: None,
        };
        let mut browser = match std::mem::replace(&mut self.kind, pending) {
            TabKind::FileBrowser { browser }
            | TabKind::RemoteProfile {
                browser: Some(browser),
                ..
            } => browser,
            _ => unreachable!("only the file workspace can switch storage"),
        };
        let old = std::mem::replace(&mut browser.panes[RIGHT], FilePane::empty());
        browser.panes[RIGHT].generation = old.generation + 1;
        browser.active = RIGHT;
        if !browser.transferring() {
            browser.transfer = None;
        }
        self.loading = browser.panes[LEFT].loading.clone();
        if let TabKind::RemoteProfile { browser: slot, .. } = &mut self.kind {
            *slot = Some(browser);
        }
        old
    }

    pub(crate) fn dismiss_storage_request(&mut self) {
        if let TabKind::RemoteProfile { browser, .. } = &mut self.kind {
            let mut browser = browser.take().expect("pending file workspace");
            let right = &mut browser.panes[RIGHT];
            right.generation += 1;
            right.loading = None;
            right.choose_server = true;
            browser.active = LEFT;
            self.operation_id += 1;
            self.title = "文件传输".into();
            self.source_profile = None;
            self.loading = browser.panes[LEFT].loading.clone();
            self.kind = TabKind::FileBrowser { browser };
        }
    }

    /// Upgrade a pending connection in place. Preserve the left directory,
    /// selection, divider, and the tab id that any outstanding tasks refer to.
    pub(crate) fn attach_storage(&mut self, pane: crate::file_browser::FilePane) {
        let TabKind::RemoteProfile { browser, .. } = &mut self.kind else {
            return;
        };
        let mut browser = browser
            .take()
            .expect("pending connection owns its split view");
        let mut pane = pane;
        pane.generation = browser.panes[RIGHT].generation + 1;
        browser.panes[RIGHT] = pane;
        browser.active = RIGHT;
        self.loading = browser.panes.iter().find_map(|p| p.loading.clone());
        self.kind = TabKind::FileBrowser { browser };
    }

    /// A file session opened via a bookmark retains that bookmark's name
    /// until the user chooses a different server pair.
    pub(crate) fn single_storage_profile(&self) -> Option<&ConnectionProfile> {
        match &self.kind {
            TabKind::RemoteProfile { profile, .. } => Some(profile),
            TabKind::FileBrowser { browser } => {
                let mut connected = browser
                    .panes
                    .iter()
                    .filter(|p| !p.choose_server)
                    .filter_map(|p| p.profile.as_ref());
                let first = connected.next()?;
                if connected.next().is_none() {
                    Some(first)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    pub fn open_terminals_manager(id: u64) -> Self {
        Self {
            id,
            title: "终端设置".to_string(),
            source_profile: None,
            loading: None,
            operation_id: 0,
            alias: None,
            kind: TabKind::TerminalsManager,
        }
    }

    /// Submit with the same carriage return as the terminal's Return key.
    pub fn send_terminal_command(&mut self) -> Result<(), String> {
        if let TabKind::LocalTerminal {
            session,
            command_input,
            ..
        } = &mut self.kind
        {
            let mut payload = command_input.clone();
            payload.push('\r');
            session.write_str(&payload).map_err(|err| err.to_string())?;
            command_input.clear();
            Ok(())
        } else {
            Ok(())
        }
    }

    /// Writes raw bytes directly to a live embedded terminal session (for direct keyboard typing).
    pub fn write_terminal_bytes(&self, bytes: &[u8]) -> Result<(), String> {
        if let TabKind::LocalTerminal { session, .. } = &self.kind {
            session.write_bytes(bytes).map_err(|err| err.to_string())
        } else {
            Ok(())
        }
    }

    /// Sends Ctrl+C (`0x03`) to a local terminal session.
    pub fn send_interrupt(&self) -> Result<(), String> {
        self.write_terminal_bytes(&[0x03])
    }

    /// Clears the screen of a local terminal session.
    pub fn clear_terminal(&self) {
        if let TabKind::LocalTerminal { session, .. } = &self.kind {
            session.clear_screen();
        }
    }

    /// Restarts a local terminal session using its original configuration.
    pub fn restart_terminal(&mut self, wake: Option<WakeCallback>) -> Result<(), String> {
        if let TabKind::LocalTerminal {
            config,
            session,
            ssh,
            files,
            ..
        } = &mut self.kind
        {
            if session.remote().is_some() {
                return Err("请在远程设备中重新接入共享会话".into());
            }
            let next = ssh
                .as_ref()
                .map(|link| {
                    link.restart(wake.clone().unwrap_or_else(|| Arc::new(|| {})))
                        .map(Arc::new)
                })
                .transpose()?;
            let command = next.as_ref().map(|s| s.command(config));
            let current = session.snapshot();
            let new_session = LocalPtySession::spawn(
                command.as_ref().unwrap_or(config),
                TerminalSize::clamped(current.cols, current.rows),
                wake,
            )
            .map_err(|err| err.to_string())?;
            *session = new_session.into();
            if ssh.is_some() {
                *files = None;
            }
            *ssh = next;
        }
        Ok(())
    }

    /// Resizes an embedded local PTY session if the viewport dimensions changed.
    pub fn resize_terminal(&self, size: TerminalSize) {
        if let TabKind::LocalTerminal { session, .. } = &self.kind {
            let _ = session.resize(size);
        }
    }

    /// Computes the protocol-aware parent directory for a file browser tab.
    pub fn parent_path(&self) -> Option<String> {
        self.files()?.current().parent()
    }

    pub fn navigate_dir(&mut self, next_path: String) -> Result<(), String> {
        if let Some(browser) = self.files_mut() {
            let pane = browser.current_mut();
            match pane.fs.list_dir(&next_path) {
                Ok(entries) => pane.accept(next_path, entries, Navigation::Visit),
                Err(error) => {
                    pane.last_error = Some(error.to_string());
                    return Err(error.to_string());
                }
            }
        }
        Ok(())
    }

    pub fn preview_file(&mut self, entry: &FileEntry) -> Result<(), String> {
        if let Some(browser) = self.files_mut() {
            let pane = browser.current_mut();
            let bytes = pane
                .fs
                .read_bytes(&entry.path, MAX_PREVIEW_BYTES)
                .map_err(|error| {
                    pane.last_error = Some(error.to_string());
                    error.to_string()
                })?;
            pane.selected_preview = Some(FilePreview {
                path: entry.path.clone(),
                size: entry.size,
                body: preview_body(bytes, entry.size),
            });
            pane.last_error = None;
        }
        Ok(())
    }

    /// Runs a live TCP reachability probe for a remote profile tab.
    pub fn run_probe(&mut self) {
        if let TabKind::RemoteProfile {
            profile,
            probe_report,
            last_error,
            ..
        } = &mut self.kind
        {
            match probe_connection(profile, Duration::from_secs(2)) {
                Ok(report) => {
                    *probe_report = Some(report);
                    *last_error = None;
                }
                Err(err) => {
                    *probe_report = None;
                    *last_error = Some(err.to_string());
                }
            }
        }
    }
}

/// Computes a parent path respecting protocol semantics:
/// - `LocalTerminal` uses OS-native `LocalFs::parent_path`.
/// - Remote protocols (`Sftp`, `Smb`, `S3`) use POSIX `/` separators and preserve empty S3 roots.
pub fn parent_path_for_protocol(
    protocol: ProtocolKind,
    current_path: &str,
    root_path: &str,
) -> Option<String> {
    if protocol == ProtocolKind::LocalTerminal {
        return LocalFs::parent_path(current_path);
    }

    let normalized = current_path.replace('\\', "/");
    let trimmed = normalized.trim_end_matches('/');
    let root_norm = root_path.replace('\\', "/");
    let root_trimmed = root_norm.trim_end_matches('/');

    if trimmed.is_empty() || trimmed == root_trimmed {
        return None;
    }

    let has_leading_slash = normalized.starts_with('/');
    match trimmed.rsplit_once('/') {
        Some(("", _)) => Some("/".to_string()),
        Some((parent, _)) => Some(parent.to_string()),
        None => {
            if has_leading_slash {
                Some("/".to_string())
            } else if root_trimmed.is_empty() {
                Some(String::new())
            } else {
                Some(root_path.to_string())
            }
        }
    }
}

/// Formats byte sizes into readable units (`B`, `KB`, `MB`, `GB`).
pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.1} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

/// Decodes a bounded preview without misclassifying UTF-8 split by the byte limit as binary.
pub(crate) fn preview_body(bytes: Vec<u8>, size: u64) -> String {
    let truncated = size > bytes.len() as u64;
    let text = match std::str::from_utf8(&bytes) {
        Ok(text) => text,
        Err(error) if error.error_len().is_none() && truncated => {
            std::str::from_utf8(&bytes[..error.valid_up_to()]).unwrap_or_default()
        }
        Err(_) => return format!("<二进制文件：{size} 字节，预览内容不是 UTF-8 文本>"),
    };
    if truncated {
        format!("{text}\n\n…（仅预览 {} 字节，共 {size} 字节）", bytes.len())
    } else {
        text.to_string()
    }
}
