use super::TextSpan;
use rift_core::{TerminalColor, TerminalSnapshot};

const FG: i32 = 0xe2e6f2;
const BG: i32 = 0x131419;
const ANSI: [i32; 16] = [
    0x161821, 0xe27878, 0x82c7a5, 0xf3ca78, 0x85a5ed, 0xc099eb, 0x78c9cf, 0xd6d9e3, 0x6f7791,
    0xff8989, 0x96e6bd, 0xffdd98, 0xa3bfff, 0xdab8ff, 0x9ce7ec, 0xf7f8fd,
];
fn rgb(c: TerminalColor, base: i32) -> i32 {
    match c {
        TerminalColor::Default => base,
        TerminalColor::Rgb(r, g, b) => i32::from_be_bytes([0, r, g, b]),
        TerminalColor::Indexed(n @ 0..=15) => ANSI[n as usize],
        TerminalColor::Indexed(n @ 16..=231) => {
            let n = n - 16;
            let val = |i: u8| if i == 0 { 0 } else { 55 + i * 40 };
            i32::from_be_bytes([0, val(n / 36), val(n / 6 % 6), val(n % 6)])
        }
        TerminalColor::Indexed(n) => i32::from(n - 232) * 0x0a0a0a + 0x080808,
    }
}

// Coalesce only simple consecutive cells of identical style. Wide glyphs and
// combining clusters retain their grid positions even with proportional fallback fonts.
pub(super) fn spans(frame: &TerminalSnapshot) -> Vec<TextSpan> {
    let mut out = Vec::<TextSpan>::new();
    for (y, line) in frame.cells.iter().enumerate() {
        let mut joinable = false;
        for (x, cell) in line.iter().enumerate() {
            if cell.continuation || cell.width == 0 {
                continue;
            }
            let (mut ink, mut paper) = (rgb(cell.foreground, FG), rgb(cell.background, BG));
            if cell.inverse {
                std::mem::swap(&mut ink, &mut paper);
            }
            if cell.dim {
                ink = ((ink & 0xfefefe) >> 1) + ((paper & 0xfefefe) >> 1);
            }
            let text = if cell.text.is_empty() {
                " "
            } else {
                cell.text.as_str()
            };
            let simple = cell.width == 1 && text.len() == 1 && text.is_ascii();
            if text == " " && paper == BG && !cell.underline {
                joinable = false;
                continue;
            }
            if simple
                && joinable
                && let Some(last) = out.last_mut()
                && last.col + last.width == x as u16
                && last.ink == ink
                && last.paper == paper
                && last.bold == cell.bold
                && last.italic == cell.italic
                && last.underline == cell.underline
            {
                last.text.push_str(text);
                last.width += 1;
            } else {
                out.push(TextSpan {
                    row: y as u16,
                    col: x as u16,
                    width: cell.width.into(),
                    text: text.to_owned(),
                    ink,
                    paper,
                    bold: cell.bold,
                    italic: cell.italic,
                    underline: cell.underline,
                });
            }
            joinable = simple;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn terminal_palette_handles_ansi_grayscale_cube_and_true_color() {
        assert_eq!(rgb(TerminalColor::Indexed(196), 0), 0xff0000);
        assert_eq!(rgb(TerminalColor::Indexed(255), 0), 0xeeeeee);
        assert_eq!(rgb(TerminalColor::Rgb(1, 2, 3), 0), 0x010203);
    }
}
