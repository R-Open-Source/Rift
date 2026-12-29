//! Platform-agnostic core models for `rift`:
//! connection profiles, protocol validation, URI parsing, unified session traits,
//! custom terminal launch planning (Ghostty / WezTerm / Alacritty / Kitty / custom),
//! and atomic TOML persistence.
//!
//! This crate intentionally has zero UI or desktop-PTY dependencies so desktop and future
//! mobile frontends can share the exact same domain layer.

mod error;
mod forward;
pub use forward::{ForwardKind, ForwardRule};
mod protocol;
mod search;
pub use search::{ConnectionSearch, SearchRank};
mod session;
mod store;
mod terminal;
mod terminal_io;
pub use terminal_io::{
    ControlAccess, StreamError, TerminalChange, TerminalEvent, TerminalFrame, TerminalOutput,
    TerminalSubscription,
};

pub use error::{CoreError, ProtocolError};
pub use protocol::{
    ConnectionConfig, ConnectionProfile, LocalTerminalConfig, ProtocolKind, S3Config, SftpConfig,
    SmbConfig, SshAuth, SshConfig, parse_quick_uri,
};
pub use session::{
    CopyEndpoint, DirectCopy, EditCommit, EditResult, FileEntry, FileKind, RemoteFs, SessionAuth,
    ShellSession, TerminalCell, TerminalColor, TerminalSize, TerminalSnapshot,
};
pub use store::{
    AppSettings, DriveKind, FileColumnWidths, HostArray, HostDrive, HostDrives, HostHardware,
    LoginIdentity, ProfileStore, RaidQuery, SettingsStore, ShortcutBinding, SyncIndex,
    TerminalCursorStyle, UpdateChannel, WindowMaterial,
};
pub use terminal::{
    ExternalTerminalProfile, LaunchSpec, TerminalBackendKind, TerminalPreset, TerminalTarget,
    build_local_launch_spec, builtin_terminal_presets, builtin_terminal_presets_for_os,
    resolve_default_shell, resolve_default_shell_for_os,
};
