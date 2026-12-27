//! GPU-accelerated desktop UI crate for `rift`, built on **GPUI**.

mod app;
mod argv;
pub mod file_browser;
mod form;
mod session_tab;
mod terminal_listing;
mod terminal_view;
mod theme;

pub use app::{
    FocusedTarget, ProtocolFilter, RiftApp, resolve_terminal_font_family, split_line_at_display_col,
};
pub use form::{ConnectionDraft, CustomTerminalDraft};
pub use session_tab::{
    EmbeddedSession, FilePreview, TabKind, WorkspaceTab, format_bytes, parent_path_for_protocol,
};
pub use theme::ThemePalette;
