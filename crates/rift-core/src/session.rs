use serde::{Deserialize, Serialize};

use crate::{ProtocolError, ProtocolKind};

/// File or object entry type for remote/local filesystem browsing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileKind {
    File,
    Directory,
    Symlink,
    Share,
    Bucket,
}

impl FileKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::File => "文件",
            Self::Directory => "文件夹",
            Self::Symlink => "链接",
            Self::Share => "共享",
            Self::Bucket => "存储桶",
        }
    }

    pub const fn is_container(self) -> bool {
        matches!(self, Self::Directory | Self::Share | Self::Bucket)
    }
}

/// Unified metadata entry returned by local, SFTP, SMB, and S3 filesystem backends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    pub name: String,
    pub path: String,
    pub kind: FileKind,
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_epoch_secs: Option<u64>,
    #[serde(default)]
    pub readonly: bool,
    /// Unix mode, when actually supplied by the filesystem.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<u32>,
}

/// One connection attempt only. Intentionally separate from serializable profiles, and
/// never included in the public endpoint exchanged during a server-side copy.
#[derive(Default)]
pub struct SessionAuth {
    pub username: String,
    pub password: String,
    pub token: String,
    pub trusted_fingerprint: String,
    /// Ephemeral OpenSSH master socket, only accepted by the built-in SFTP client.
    pub ssh_control: Option<std::path::PathBuf>,
}

/// Public routing metadata. Never send a config, secret or local key path to a peer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "protocol", rename_all = "snake_case")]
pub enum CopyEndpoint {
    Sftp {
        host: String,
        port: u16,
        username: String,
        host_key: String,
    },
    Smb {
        host: String,
        port: u16,
        share: String,
        principal: String,
    },
    S3 {
        endpoint: Option<String>,
        bucket: String,
    },
}

/// An offload request. `to` is always a fresh staging name in the destination directory.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirectCopy {
    pub peer: CopyEndpoint,
    pub push: bool,
    pub from: String,
    pub to: String,
    pub size: u64,
}

/// Commit one explicit remote edit. Both digests are SHA-256 of the actual
/// bytes. Regular copy/rename operations keep their no-overwrite semantics.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EditCommit {
    pub staged: String,
    pub target: String,
    pub base_sha256: [u8; 32],
    pub saved_sha256: [u8; 32],
    pub saved_size: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EditResult {
    Published,
    AlreadyCurrent,
    Conflict([u8; 32]),
}

/// Filesystem interface shared by local, SFTP, SMB and S3 clients.
pub trait RemoteFs: Send + Sync {
    fn protocol(&self) -> ProtocolKind;
    fn root_path(&self) -> String;
    fn list_dir(&self, path: &str) -> Result<Vec<FileEntry>, ProtocolError>;
    fn stat(&self, path: &str) -> Result<FileEntry, ProtocolError>;
    fn read_bytes(&self, path: &str, max_bytes: usize) -> Result<Vec<u8>, ProtocolError>;
    fn write_bytes(&self, path: &str, data: &[u8]) -> Result<(), ProtocolError>;
    fn mkdir(&self, path: &str) -> Result<(), ProtocolError>;
    fn remove(&self, path: &str) -> Result<(), ProtocolError>;
    fn rename(&self, from: &str, to: &str) -> Result<(), ProtocolError>;

    /// Optional same-volume move. Return false without changing either path
    /// when atomic, exclusive rename is unavailable.
    fn try_move_local(&self, _from: &str, _to: &str) -> Result<bool, ProtocolError> {
        Ok(false)
    }

    /// Nonrecursive deletion for the interactive workspace and staging cleanup.
    /// Older providers may implement remove() recursively, so check them first.
    fn remove_item(&self, path: &str) -> Result<(), ProtocolError> {
        if self.stat(path)?.kind.is_container() && !self.list_dir(path)?.is_empty() {
            return Err(ProtocolError::Other("文件夹不是空的，未删除".into()));
        }
        self.remove(path)
    }

    fn copy_endpoint(&self) -> Option<CopyEndpoint> {
        None
    }

    /// Return false when the two services cannot exchange data without a relay.
    fn direct_copy(&self, _request: &DirectCopy) -> Result<bool, ProtocolError> {
        Ok(false)
    }

    fn read_range(&self, path: &str, offset: u64, len: usize) -> Result<Vec<u8>, ProtocolError> {
        if offset == 0 {
            self.read_bytes(path, len)
        } else {
            Err(ProtocolError::Other("当前文件服务不支持分块读取".into()))
        }
    }

    /// Ordered writes to a unique staging path. The final chunk must be durable before return.
    fn write_chunk(
        &self,
        path: &str,
        _target: &str,
        offset: u64,
        bytes: &[u8],
        total: u64,
    ) -> Result<(), ProtocolError> {
        if offset == 0 && bytes.len() as u64 == total {
            self.write_bytes(path, bytes)
        } else {
            Err(ProtocolError::Other("当前文件服务不支持分块写入".into()))
        }
    }

    /// Only backends supporting checked replacement may handle edit saves.
    /// The caller removes the staging file unless it was published.
    fn commit_edit(&self, _edit: &EditCommit) -> Result<EditResult, ProtocolError> {
        Err(ProtocolError::Other("当前文件服务不支持安全回传".into()))
    }

    fn abort_write(&self, path: &str) -> Result<(), ProtocolError> {
        match self.remove_item(path) {
            Err(ProtocolError::NotFound(_)) => Ok(()),
            result => result,
        }
    }
}

/// Terminal viewport size in character cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalSize {
    pub cols: u16,
    pub rows: u16,
}

impl TerminalSize {
    pub const DEFAULT: Self = Self {
        cols: 100,
        rows: 28,
    };

    pub fn clamped(cols: u16, rows: u16) -> Self {
        Self {
            cols: cols.clamp(10, 500),
            rows: rows.clamp(4, 200),
        }
    }
}

impl Default for TerminalSize {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// A terminal color before applying the UI's default palette.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TerminalColor {
    #[default]
    Default,
    Indexed(u8),
    Rgb(u8, u8, u8),
}

/// One physical grid cell, including blank cells with a colored background.
/// A wide glyph occupies two cells: its leading cell has width 2, and its
/// continuation has width 0 and must not paint the text a second time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalCell {
    pub text: String,
    pub width: u8,
    pub continuation: bool,
    pub foreground: TerminalColor,
    pub background: TerminalColor,
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: bool,
    pub inverse: bool,
}

/// Immutable snapshot of a terminal emulator screen buffer for UI rendering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalSnapshot {
    pub cols: u16,
    pub rows: u16,
    pub lines: Vec<String>,
    pub cells: Vec<Vec<TerminalCell>>,
    pub cursor_row: u16,
    pub cursor_col: u16,
    pub cursor_visible: bool,
    pub application_cursor: bool,
    pub bracketed_paste: bool,
    /// Absolute row and column where the current bracketed-paste mode began.
    #[serde(default)]
    pub bracketed_paste_start: Option<(usize, u16)>,
    /// The foreground program requested mouse events. Do not emulate shell edits.
    #[serde(default)]
    pub mouse_tracking: bool,
    pub scrollback_offset: usize,
    /// Absolute row of the first visible cell, independent of the scroll thumb.
    #[serde(default)]
    pub first_row: usize,
    /// The oldest retained row. Earlier rows have left the history buffer.
    #[serde(default)]
    pub oldest_row: usize,
    /// Shell-reported path (OSC 7). Never a connection address or authority.
    #[serde(default)]
    pub reported_directory: Option<String>,
    #[serde(default)]
    pub alternate_screen: bool,
    /// True when a displayed row continues on the next row.
    #[serde(default)]
    pub wrapped_rows: Vec<bool>,
    pub alive: bool,
    pub exit_status: Option<String>,
}

/// Unified interactive shell interface for embedded Local PTY and SSH shell backends.
pub trait ShellSession: Send + Sync {
    fn write_bytes(&self, data: &[u8]) -> Result<(), ProtocolError>;
    fn resize(&self, size: TerminalSize) -> Result<(), ProtocolError>;
    fn snapshot(&self) -> TerminalSnapshot;
    /// Read the live screen and optional history, independent of local scrolling.
    fn read_text(&self, rows: Option<usize>) -> Result<String, ProtocolError>;
    /// Attach atomically to the current screen and subsequent native PTY output.
    fn subscribe_output(&self) -> Result<crate::TerminalSubscription, ProtocolError>;
    fn is_alive(&self) -> bool;
    fn close(&self) -> Result<(), ProtocolError>;
}
