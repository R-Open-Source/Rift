//! Small, one-colour outline icons. The data stays in the executable, including in tests.
use gpui::{
    App, AppContext, Context, InteractiveElement, IntoElement, ParentElement, Render, Rgba,
    SharedString, StatefulInteractiveElement, Styled, Window, div, px, svg,
};
use rift_core::ProtocolKind;

use super::{ButtonMotion, ThemePalette};

#[derive(Clone, Copy)]
pub(super) enum Icon {
    Mark,
    Library,
    Grid,
    List,
    Pin,
    Terminal,
    Server,
    Folder,
    Archive,
    Cloud,
    Devices,
    Drive,
    File,
    Settings,
    Search,
    Filter,
    Sidebar,
    TopTabs,
    Plus,
    Minus,
    Close,
    More,
    Check,
    Edit,
    Trash,
    Sun,
    Moon,
    Flash,
    Return,
    Clear,
    Stop,
    Restart,
    Chevron,
    Down,
    Home,
    Key,
    Forward,
    Play,
    Identity,
    Back,
    Up,
    FolderSolid,
    FileSolid,
    RightPanel,
    Expand,
    Copy,
    Duplicate,
    SelectAll,
    Cut,
    Paste,
    History,
    Transfer,
    Swap,
    ArrowLeft,
    ArrowRight,
    Eye,
    EyeOff,
    FolderAdd,
    Tag,
}

impl Icon {
    pub(super) fn protocol(kind: ProtocolKind) -> Self {
        match kind {
            ProtocolKind::LocalTerminal => Self::Terminal,
            ProtocolKind::Ssh => Self::Server,
            ProtocolKind::Sftp => Self::Archive,
            ProtocolKind::Smb => Self::Drive,
            ProtocolKind::S3 => Self::Cloud,
        }
    }

    pub(super) fn draw(self, size: f32, color: Rgba) -> gpui::Svg {
        macro_rules! path {
            ($path:literal) => { concat!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="black" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d=""#,
                $path, r#""/></svg>"#,
            ) };
        }
        let data = match self {
            Self::Library => path!("M3 4h4v16H3zM10 4h3v16h-3zM16 5l3-1 3 15-3 1zM3 8h4m3 8h3"),
            Self::Grid => path!("M4 4h6v6H4zM14 4h6v6h-6zM4 14h6v6H4zM14 14h6v6h-6z"),
            Self::List => path!("M4 5h1m3 0h12M4 12h1m3 0h12M4 19h1m3 0h12"),
            Self::Pin => path!("m14 3 7 7-3 1-4 4v4l-9-9h4l4-4ZM3 21l6.5-6.5"),
            Self::Mark => {
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M3 4.5h4.3l7.5 7.5L7.3 19.5H3l7.5-7.5zM13.5 16.5H22v3h-11.5z"/></svg>"#
            }
            Self::Terminal => {
                path!("M5 4h14q2 0 2 2v12q0 2-2 2H5q-2 0-2-2V6q0-2 2-2ZM7 9l3 3-3 3m5 0h5")
            }
            Self::Server => path!(
                "M5 3.5h14q2 0 2 2v3q0 2-2 2H5q-2 0-2-2v-3q0-2 2-2ZM5 13.5h14q2 0 2 2v3q0 2-2 2H5q-2 0-2-2v-3q0-2 2-2ZM7 7h.5M7 17h.5m4.5-10h5m-5 10h5"
            ),
            Self::Folder => path!("M3 7q0-2 2-2h5l2 2h7q2 0 2 2v8q0 2-2 2H5q-2 0-2-2ZM3 10h18"),
            Self::Archive => {
                path!("M3 10V7q0-2 2-2h5l2 2h7q2 0 2 2v8q0 2-2 2H5q-2 0-2-2ZM8 13h8m-3-3 3 3-3 3")
            }
            Self::Drive => {
                path!("M3 13.5 6 5h12l3 8.5v4q0 2-2 2H5q-2 0-2-2ZM3 13h18M7 16.5h.5m3 0h.5")
            }
            Self::Devices => path!(
                "M12 17H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h13a2 2 0 0 1 2 2v2M9 17v4m-4 0h7m4-11h5a1 1 0 0 1 1 1v9a1 1 0 0 1-1 1h-5a1 1 0 0 1-1-1v-9a1 1 0 0 1 1-1Zm2 8h1"
            ),
            Self::Cloud => path!("M6 18a4.5 4.5 0 0 1-.3-9A6.5 6.5 0 0 1 18.2 10 4 4 0 0 1 18 18Z"),
            Self::File => path!("M6 3h8l5 5v13H5V4a1 1 0 0 1 1-1ZM14 3v6h5m-10 4h6m-6 4h5"),
            Self::Settings => path!(
                "M10.4 2.4Q10.6 2 11 2h2q.5 0 .6.4l.6 2.1q.9.3 1.7.7l1.9-1q.4-.2.8.1l1.2 1.2q.3.4.1.8l-1 1.9q.4.8.7 1.7l2 .6q.4.1.4.6v1.8q0 .5-.4.6l-2 .6q-.3.9-.7 1.7l1 1.9q.2.4-.1.8l-1.2 1.2q-.4.3-.8.1l-1.9-1q-.8.4-1.7.7l-.6 2.1q-.1.4-.6.4h-2q-.5 0-.6-.4l-.6-2.1q-.9-.3-1.7-.7l-1.9 1q-.4.2-.8-.1l-1.2-1.2q-.3-.4-.1-.8l1-1.9q-.4-.8-.7-1.7l-2-.6q-.4-.1-.4-.6v-1.8q0-.5.4-.6l2-.6q.3-.9.7-1.7l-1-1.9q-.2-.4.1-.8l1.2-1.2q.4-.3.8-.1l1.9 1q.8-.4 1.7-.7zM15.4 12a3.4 3.4 0 1 1-6.8 0 3.4 3.4 0 1 1 6.8 0Z"
            ),
            Self::Search => path!("M17.5 10.5a7 7 0 1 1-14 0 7 7 0 1 1 14 0ZM16 16l5 5"),
            Self::Filter => path!("M3 6h18M6 12h12m-9 6h6"),
            Self::Sidebar => path!("M5 4h14q2 0 2 2v12q0 2-2 2H5q-2 0-2-2V6q0-2 2-2ZM9 4v16"),
            Self::TopTabs => path!("M4 4h16v16H4ZM4 9h16M9 4v5M15 4v5"),
            Self::Plus => path!("M5 12h14M12 5v14"),
            Self::Minus => path!("M5 12h14"),
            Self::Close => path!("m6 6 12 12M6 18 18 6"),
            Self::More => {
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><circle cx="5" cy="12" r="1.7"/><circle cx="12" cy="12" r="1.7"/><circle cx="19" cy="12" r="1.7"/></svg>"#
            }
            Self::Check => path!("M4 12.5 9.5 18 20 6.5"),
            Self::Edit => path!("m4 15 12-12 5 5L9 20l-6 1ZM13 6l5 5"),
            Self::Trash => {
                path!("M3 6h18M9 6V3h6v3m-10 0 1.2 14q.1 1 1.2 1h9.2q1.1 0 1.2-1L19 6m-9 4v7m4-7v7")
            }
            Self::Sun => path!(
                "M16.5 12a4.5 4.5 0 1 1-9 0 4.5 4.5 0 1 1 9 0ZM12 2v2m0 16v2M2 12h2m16 0h2M5 5l1.5 1.5m11 11L19 19M5 19l1.5-1.5m11-11L19 5"
            ),
            Self::Moon => path!("M20.5 14A9 9 0 1 1 10 3.5 8 8 0 0 0 20.5 14Z"),
            Self::Flash => path!("m14 2-10 12h7l-1 8L20 10h-7Z"),
            Self::Return => path!("M20 5v7a3 3 0 0 1-3 3H4m5-5-5 5 5 5"),
            Self::Clear => path!("M10 19H6l-4-4 12-12 7 7-9 9Zm-3-9 7 7m-2 2h9"),
            Self::Stop => path!("M6 5h12q1 0 1 1v12q0 1-1 1H6q-1 0-1-1V6q0-1 1-1Z"),
            Self::Restart => path!("M4 5v5h5M4 10a8.1 8.1 0 1 1 1 6"),
            Self::Chevron => path!("m9 6 6 6-6 6"),
            Self::Down => path!("m6 9 6 6 6-6"),
            Self::Home => path!("M3 10.5 12 3l9 7.5M5 9.5V20h5v-6h4v6h5V9.5"),
            Self::Back => path!("m15 6-6 6 6 6"),
            Self::Up => path!("m6 15 6-6 6 6"),
            Self::FolderSolid => {
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M2 5Q2 3 4 3h6l2.5 3H20q2 0 2 2v11q0 2-2 2H4q-2 0-2-2Z"/></svg>"#
            }
            Self::FileSolid => {
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M5 2h9v6h6v14H5Z M15 2l5 5h-5Z"/></svg>"#
            }
            Self::RightPanel => path!("M5 4h14q2 0 2 2v12q0 2-2 2H5q-2 0-2-2V6q0-2 2-2ZM15 4v16"),
            Self::Expand => path!("M9 4H4v5m11-5h5v5M4 15v5h5m6 0h5v-5M4 4l6 6m4 4 6 6"),
            Self::Cut => path!(
                "M9 6a3 3 0 1 1-6 0 3 3 0 0 1 6 0ZM9 18a3 3 0 1 1-6 0 3 3 0 0 1 6 0ZM8.2 8.2 20 20M8.2 15.8 20 4"
            ),
            Self::Paste => {
                path!("M9 5H6q-2 0-2 2v12q0 2 2 2h12q2 0 2-2V7q0-2-2-2h-3M9 3h6v4H9ZM8 12h8m-8 4h5")
            }
            Self::History => path!("M3 11a9 9 0 1 1 2.5 7M3 5v6h6M12 7v5l3.5 2"),
            Self::SelectAll => path!(
                "M7 3H4a1 1 0 0 0-1 1v3M17 3h3a1 1 0 0 1 1 1v3M3 17v3a1 1 0 0 0 1 1h3M17 21h3a1 1 0 0 0 1-1v-3M8 8h8v8H8ZM3 11v2M21 11v2M11 3h2M11 21h2"
            ),
            Self::Copy => path!("M9 9h11v11H9ZM5 15H4V4h11v1"),
            Self::Duplicate => path!(
                "M6 15H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h8a2 2 0 0 1 2 2v1M11 9h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2h-8a2 2 0 0 1-2-2v-8a2 2 0 0 1 2-2M12.5 15h5M15 12.5v5"
            ),
            Self::Transfer => path!("M3 8h18l-4-4m4 12H3l4 4"),
            Self::ArrowRight => path!("M4 12h16m-6-6 6 6-6 6"),
            Self::ArrowLeft => path!("M19 12H5l5-5m-5 5 5 5"),
            Self::Swap => path!("M5 12h14m-5-5 5 5-5 5"),
            Self::Eye => path!("M2 12q10-16 20 0-10 16-20 0ZM9 12a3 3 0 1 1 6 0 3 3 0 1 1-6 0"),
            Self::EyeOff => path!(
                "m3 3 18 18M9.6 5.4Q16 3.8 22 12q-1.2 2-3.2 3.7M6.1 6.8Q3.8 8.7 2 12q6.6 10.3 14.9 5.2M10 10a3 3 0 0 0 4 4"
            ),
            Self::FolderAdd => {
                path!("M3 7q0-2 2-2h5l2 2h7q2 0 2 2v8q0 2-2 2H5q-2 0-2-2ZM9 13h6m-3-3v6")
            }
            Self::Key => path!("M15 14a6 6 0 1 0-5-5L3 16v5h5v-3h3v-2l2-2zM16 7h.3"),
            Self::Forward => path!("M4 6h9a6 6 0 0 1 0 12H5m4-4-4 4 4 4M4 4v4M2 6h4"),
            Self::Play => path!("M7 4 20 12 7 20Z"),
            Self::Tag => path!("M3 3h9l9 9-9 9-9-9ZM7.8 7.8a.95.95 0 1 0 .1 0Z"),
            Self::Identity => path!(
                "M4 5h16q2 0 2 2v10q0 2-2 2H4q-2 0-2-2V7q0-2 2-2ZM6 15q2-3 5 0M7 10a1.5 1.5 0 1 0 3 0 1.5 1.5 0 1 0-3 0M14 10h4m-4 4h4"
            ),
        };
        svg()
            .data(data.as_bytes())
            .size(px(size))
            .flex_shrink_0()
            .text_color(color)
    }
}

struct Hint(SharedString, ThemePalette);

impl Render for Hint {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .max_w((window.viewport_size().width - px(32.)).min(px(560.)))
            .bg(self.1.bg_elevated)
            .text_color(self.1.text_primary)
            .text_size(px(12.))
            .px(px(9.))
            .py(px(5.))
            .rounded(px(6.))
            .shadow_md()
            .border_1()
            .border_color(self.1.border)
            .child(self.0.clone())
    }
}

pub(super) fn hint(
    label: impl Into<SharedString>,
    palette: ThemePalette,
) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView {
    let label = label.into();
    move |_, cx| cx.new(|_| Hint(label.clone(), palette)).into()
}

pub(super) fn icon_button(
    id: impl Into<SharedString>,
    icon: Icon,
    label: impl Into<SharedString>,
    p: ThemePalette,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    let id = id.into();
    div()
        .id(id.clone())
        .debug_selector(move || id.to_string())
        .size(px(28.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .button_motion()
        .rounded(px(6.))
        .text_color(p.text_secondary)
        .hover(move |s| s.bg(p.bg_elevated).text_color(p.text_primary))
        .tooltip(hint(label.into(), p))
        .on_click(on_click)
        .child(icon.draw(17., p.text_secondary))
}

pub(super) fn dot(color: Rgba) -> gpui::Div {
    div().size(px(6.)).rounded_full().bg(color).flex_shrink_0()
}
