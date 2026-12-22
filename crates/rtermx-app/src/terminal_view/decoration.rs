//! Paint terminal surfaces and Powerline joins independently of font side bearings.
use super::*;
use gpui::{PathBuilder, Window};

fn neutral(color: TerminalColor) -> Option<bool> {
    match color {
        TerminalColor::Rgb(0, 0, 0) | TerminalColor::Indexed(16) => Some(false),
        TerminalColor::Rgb(255, 255, 255) | TerminalColor::Indexed(231) => Some(true),
        _ => None,
    }
}

// A status line, swatch or a rectangular selection is not a screen background.
// Only consider explicit black or white widely distributed across alternate rows.
fn base_color(screen: &TerminalSnapshot) -> Option<bool> {
    if !screen.alternate_screen || screen.cells.is_empty() {
        return None;
    }
    let mut rows = [0, 0];
    for row in &screen.cells {
        let mut counts = [0, 0];
        for cell in row {
            if !cell.inverse
                && let Some(light) = neutral(cell.background)
            {
                counts[usize::from(light)] += 1;
            }
        }
        for i in 0..2 {
            if counts[i] * 2 > row.len() {
                rows[i] += 1;
            }
        }
    }
    [false, true]
        .into_iter()
        .find(|light| rows[usize::from(*light)] * 3 >= screen.cells.len() * 2)
}

/// The grid and its padding must have a single base. Only substitute a theme
/// of the same polarity. Preserve e.g. white-on-black TUI text in a light app.
#[derive(Clone, Copy)]
pub(crate) struct Surface {
    pub(crate) colors: ThemePalette,
    pub(crate) background: Rgba,
    base: Option<bool>,
}

impl Surface {
    pub(crate) fn new(
        screen: &TerminalSnapshot,
        mut colors: ThemePalette,
        mut background: Rgba,
    ) -> Self {
        let base = base_color(screen);
        if let Some(light) = base
            && light != (colors.bg_terminal.r > 0.5)
        {
            colors = if light {
                ThemePalette::light()
            } else {
                ThemePalette::dark()
            };
            background = rgb(if light { 0xffffff } else { 0 });
            colors.bg_terminal = background;
        }
        Self {
            colors,
            background,
            base,
        }
    }

    pub(super) fn is_base(self, color: TerminalColor) -> bool {
        self.base.is_some() && neutral(color) == self.base
    }
}

/// Rounded caps and triangular separators must touch the adjacent coloured
/// cell even at fractional font advances. Clip to the same pixel grid as
/// paint_quad, and extend the straight edge past the clip by one device pixel.
pub(super) fn paint_separator(
    text: &str,
    rect: Bounds<Pixels>,
    color: Rgba,
    window: &mut Window,
) -> bool {
    let (round, right, thin) = match text {
        "\u{e0b0}" => (false, true, false),
        "\u{e0b1}" => (false, true, true),
        "\u{e0b2}" => (false, false, false),
        "\u{e0b3}" => (false, false, true),
        "\u{e0b4}" => (true, true, false),
        "\u{e0b5}" => (true, true, true),
        "\u{e0b6}" => (true, false, false),
        "\u{e0b7}" => (true, false, true),
        _ => return false,
    };
    let rect = Bounds::from_corners(
        window.pixel_snap_point(rect.origin),
        window.pixel_snap_point(rect.bottom_right()),
    );
    let (base, tip) = if right {
        (rect.left(), rect.right())
    } else {
        (rect.right(), rect.left())
    };
    let (top, mid, bottom) = (rect.top(), rect.center().y, rect.bottom());
    let unit = px(1. / window.scale_factor());
    let lip = if right { base - unit } else { base + unit };
    let mut path = if thin {
        PathBuilder::stroke((rect.size.width * 0.14).max(unit))
    } else {
        PathBuilder::fill()
    };
    path.move_to(point(lip, top));
    path.line_to(point(base, top));
    if round {
        let dx = (tip - base) * 0.5522848;
        let dy = (bottom - top) * 0.2761424;
        path.cubic_bezier_to(point(tip, mid), point(base + dx, top), point(tip, mid - dy));
        path.cubic_bezier_to(
            point(base, bottom),
            point(tip, mid + dy),
            point(base + dx, bottom),
        );
    } else {
        path.line_to(point(tip, mid));
        path.line_to(point(base, bottom));
    }
    path.line_to(point(lip, bottom));
    if !thin {
        path.close();
    }
    let Ok(shape) = path.build() else {
        return false;
    };
    window.with_content_mask(Some(ContentMask { bounds: rect }), |window| {
        window.paint_path(shape, color);
    });
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use rtermx_terminal::{TerminalEmulator, Vt100Emulator};

    #[test]
    fn fullscreen_neutral_base_follows_material_but_preserves_colors_and_contrast() {
        let mut term = Vt100Emulator::new(TerminalSize { cols: 20, rows: 6 });
        let black = TerminalColor::Rgb(0, 0, 0);
        let dark = ThemePalette::dark();
        let glass = dark.bg_terminal.opacity(0.86);
        term.feed(b"\x1b[48;2;0;0;0m\x1b[2J");
        assert_eq!(base_color(&term.snapshot(true, None)), None);
        term.feed(b"\x1b[?1049h\x1b[48;2;0;0;0m                    ");
        assert_eq!(base_color(&term.snapshot(true, None)), None);
        term.feed(b"\x1b[H\x1b[48;2;0;0;0m\x1b[2J\x1b[48;2;32;168;77m CPU ");
        let screen = term.snapshot(true, None);
        let surface = Surface::new(&screen, dark, glass);
        assert_eq!(surface.background, glass);
        assert!(surface.is_base(black));
        assert!(surface.is_base(TerminalColor::Indexed(16)));
        assert!(!surface.is_base(TerminalColor::Rgb(32, 168, 77)));
        let light = ThemePalette::light();
        let surface = Surface::new(&screen, light, light.bg_terminal);
        assert_eq!(surface.background, rgb(0));
        assert_eq!(surface.colors.text_terminal, dark.text_terminal);
        term.feed(b"\x1b[?1049l");
        assert_eq!(base_color(&term.snapshot(true, None)), None);
    }
}
