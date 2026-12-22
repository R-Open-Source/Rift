use gpui::{Rgba, rgb};
use rtermx_core::ProtocolKind;

/// Visual theme palette for the GPUI desktop workspace.
#[derive(Debug, Clone, Copy)]
pub struct ThemePalette {
    pub bg_window: Rgba,
    pub bg_surface: Rgba,
    pub bg_surface_alt: Rgba,
    pub bg_elevated: Rgba,
    pub bg_input: Rgba,
    pub bg_terminal: Rgba,
    pub border: Rgba,
    pub border_focus: Rgba,
    pub text_primary: Rgba,
    pub text_secondary: Rgba,
    pub text_muted: Rgba,
    pub text_terminal: Rgba,
    pub text_on_accent: Rgba,
    pub accent: Rgba,
    pub accent_soft: Rgba,
    pub success: Rgba,
    pub success_soft: Rgba,
    pub warning: Rgba,
    pub warning_soft: Rgba,
    pub danger: Rgba,
    pub danger_soft: Rgba,
    pub neutral_soft: Rgba,
}

impl ThemePalette {
    pub fn dark() -> Self {
        let canvas = rgb(0x131419);
        Self {
            bg_window: canvas,
            bg_surface: rgb(0x1b1c22),
            bg_surface_alt: rgb(0x24262e),
            bg_elevated: rgb(0x30323d),
            bg_input: rgb(0x22242c),
            bg_terminal: canvas,
            border: rgb(0x30323a),
            border_focus: rgb(0x8d9aff),
            text_primary: rgb(0xedeef4),
            text_secondary: rgb(0xb9bdca),
            text_muted: rgb(0x9297a6),
            text_terminal: rgb(0xe1e3ed),
            text_on_accent: rgb(0x171934),
            accent: rgb(0xa6afff),
            accent_soft: rgb(0x303451),
            success: rgb(0x68d6af),
            success_soft: rgb(0x1d3732),
            warning: rgb(0xeac58a),
            warning_soft: rgb(0x3a3227),
            danger: rgb(0xff949e),
            danger_soft: rgb(0x422832),
            neutral_soft: rgb(0x2a2c36),
        }
    }

    pub fn light() -> Self {
        let canvas = rgb(0xffffff);
        Self {
            bg_window: canvas,
            bg_surface: rgb(0xf5f6f9),
            bg_surface_alt: rgb(0xebedf3),
            bg_elevated: rgb(0xe2e5ee),
            bg_input: rgb(0xffffff),
            bg_terminal: canvas,
            border: rgb(0xe0e2ea),
            border_focus: rgb(0x4a52bf),
            text_primary: rgb(0x222430),
            text_secondary: rgb(0x4b5062),
            text_muted: rgb(0x676c7f),
            text_terminal: rgb(0x2e3040),
            text_on_accent: rgb(0xffffff),
            accent: rgb(0x545bca),
            accent_soft: rgb(0xe4e7ff),
            success: rgb(0x21684e),
            success_soft: rgb(0xe0f0e9),
            warning: rgb(0x825819),
            warning_soft: rgb(0xf8edda),
            danger: rgb(0xa73e4b),
            danger_soft: rgb(0xf8e7ea),
            neutral_soft: rgb(0xe2e9f1),
        }
    }

    pub fn for_mode(dark_mode: bool) -> Self {
        if dark_mode {
            Self::dark()
        } else {
            Self::light()
        }
    }

    /// Blend surfaces across a theme change. Foreground glyphs use the
    /// contrasting palette throughout, so dark and light text never cancel.
    pub(crate) fn transition(light: f32) -> Self {
        if light <= 0. {
            return Self::dark();
        }
        if light >= 1. {
            return Self::light();
        }
        let d = Self::dark();
        let l = Self::light();
        let mix = |a: Rgba, b: Rgba| a.blend(b.opacity(light));
        let dark = light < 0.40;
        let ink = Self::for_mode(dark);
        let edge = if dark { rgb(0xffffff) } else { rgb(0x06070b) };
        let contrast = (1. - (light - 0.40).abs() / 0.36).max(0.);
        let boost = |color: Rgba| color.blend(edge.opacity(0.94 * contrast));
        Self {
            bg_window: mix(d.bg_window, l.bg_window),
            bg_terminal: mix(d.bg_terminal, l.bg_terminal),
            bg_surface: mix(d.bg_surface, l.bg_surface),
            bg_surface_alt: mix(d.bg_surface_alt, l.bg_surface_alt),
            bg_input: mix(d.bg_input, l.bg_input),
            bg_elevated: mix(d.bg_elevated, l.bg_elevated),
            border: mix(d.border, l.border),
            accent_soft: mix(d.accent_soft, l.accent_soft),
            success_soft: mix(d.success_soft, l.success_soft),
            danger_soft: mix(d.danger_soft, l.danger_soft),
            warning_soft: mix(d.warning_soft, l.warning_soft),
            neutral_soft: mix(d.neutral_soft, l.neutral_soft),
            text_primary: boost(ink.text_primary),
            text_secondary: boost(ink.text_secondary),
            text_muted: boost(ink.text_muted),
            text_terminal: boost(ink.text_terminal),
            ..ink
        }
    }

    /// Returns `(background, foreground)` colors for a protocol badge.
    pub fn protocol_badge(&self, kind: ProtocolKind) -> (Rgba, Rgba) {
        match kind {
            ProtocolKind::LocalTerminal => (self.success_soft, self.success),
            ProtocolKind::Ssh => (self.accent_soft, self.accent),
            ProtocolKind::Sftp => (self.warning_soft, self.warning),
            ProtocolKind::Smb => (self.neutral_soft, self.text_secondary),
            ProtocolKind::S3 => (self.accent_soft, self.accent),
        }
    }
}
