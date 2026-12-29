//! Xterm application mouse reports. Coordinates supplied by the viewport are
//! zero-based cell indices. The active VT mode controls which reports exist.
use vt100::{MouseProtocolEncoding as Encoding, MouseProtocolMode as Mode};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MouseProtocol {
    pub(crate) mode: Mode,
    pub(crate) encoding: Encoding,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MouseAction {
    Down(MouseButton),
    Up(MouseButton),
    Move(Option<MouseButton>),
    WheelUp,
    WheelDown,
    WheelLeft,
    WheelRight,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MouseModifiers {
    pub shift: bool,
    pub alt: bool,
    pub control: bool,
}

impl MouseProtocol {
    pub(crate) fn from_screen(screen: &vt100::Screen) -> Option<Self> {
        let mode = screen.mouse_protocol_mode();
        (mode != Mode::None && screen.scrollback() == 0).then_some(Self {
            mode,
            encoding: screen.mouse_protocol_encoding(),
        })
    }

    pub fn motion(self, held: bool) -> bool {
        self.mode == Mode::AnyMotion || (held && self.mode == Mode::ButtonMotion)
    }

    pub fn report(
        self,
        action: MouseAction,
        col: u16,
        row: u16,
        mods: MouseModifiers,
    ) -> Option<Vec<u8>> {
        use MouseAction::*;
        let button = |b| match b {
            MouseButton::Left => 0u8,
            MouseButton::Middle => 1,
            MouseButton::Right => 2,
        };
        let release = matches!(action, Up(_));
        let mut code = match action {
            Down(b) => button(b),
            _ if self.mode == Mode::Press => return None,
            Up(b) if self.encoding == Encoding::Sgr => button(b),
            Up(_) => 3,
            Move(b) if self.motion(b.is_some()) => 32 + b.map_or(3, button),
            Move(_) => return None,
            WheelUp => 64,
            WheelDown => 65,
            WheelLeft => 66,
            WheelRight => 67,
        };
        if self.mode != Mode::Press {
            code |= (u8::from(mods.shift) * 4)
                | (u8::from(mods.alt) * 8)
                | (u8::from(mods.control) * 16);
        }
        let x = u32::from(col) + 1;
        let y = u32::from(row) + 1;
        match self.encoding {
            Encoding::Sgr => {
                let end = if release { 'm' } else { 'M' };
                Some(format!("\x1b[<{code};{x};{y}{end}").into_bytes())
            }
            Encoding::Urxvt => Some(format!("\x1b[{};{x};{y}M", code + 32).into_bytes()),
            // Never wrap a far-away click onto an unrelated cell.
            Encoding::Default if x <= 223 && y <= 223 => {
                Some(vec![27, b'[', b'M', code + 32, x as u8 + 32, y as u8 + 32])
            }
            Encoding::Utf8 if x <= 2015 && y <= 2015 => {
                let mut report = String::from("\x1b[M");
                for value in [u32::from(code), x, y] {
                    report.push(char::from_u32(value + 32)?);
                }
                Some(report.into_bytes())
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{TerminalEmulator, Vt100Emulator};
    use MouseAction::*;
    use MouseButton::*;
    use rift_core::TerminalSize;

    #[test]
    fn btop_gestures_use_sgr_then_restore_shell_input() {
        let mut vt = Vt100Emulator::new(TerminalSize::DEFAULT);
        assert!(vt.mouse_protocol().is_none());
        vt.feed(b"\x1b[?1049h\x1b[?1002h\x1b[?1015h\x1b[?100");
        vt.feed(b"6h");
        let protocol = vt.mouse_protocol().unwrap();
        for (action, report) in [
            (Down(Left), "\x1b[<0;12;1M"),
            (Up(Left), "\x1b[<0;12;1m"),
            (Down(Middle), "\x1b[<1;12;1M"),
            (Up(Right), "\x1b[<2;12;1m"),
            (Move(Some(Left)), "\x1b[<32;12;1M"),
            (WheelUp, "\x1b[<64;12;1M"),
            (WheelDown, "\x1b[<65;12;1M"),
            (WheelLeft, "\x1b[<66;12;1M"),
            (WheelRight, "\x1b[<67;12;1M"),
        ] {
            assert_eq!(
                protocol
                    .report(action, 11, 0, MouseModifiers::default())
                    .unwrap(),
                report.as_bytes()
            );
        }
        assert!(
            protocol
                .report(Move(None), 0, 0, MouseModifiers::default())
                .is_none()
        );
        vt.feed(b"\x1b[?1003h");
        assert_eq!(
            vt.mouse_protocol()
                .unwrap()
                .report(
                    Move(None),
                    257,
                    39,
                    MouseModifiers {
                        alt: true,
                        control: true,
                        shift: false
                    }
                )
                .unwrap(),
            b"\x1b[<59;258;40M"
        );
        vt.feed(b"\x1b[?1003l\x1b[?1006l\x1b[?1015l\x1b[?1002l\x1b[?1049l");
        assert!(vt.mouse_protocol().is_none());
    }

    #[test]
    fn normal_x10_utf8_and_urxvt_have_distinct_encoding_and_limits() {
        let mut vt = Vt100Emulator::new(TerminalSize::DEFAULT);
        let send = |v: &Vt100Emulator, action, x| {
            v.mouse_protocol()
                .unwrap()
                .report(action, x, 0, MouseModifiers::default())
        };
        vt.feed(b"\x1b[?9h");
        assert_eq!(send(&vt, Down(Left), 0).unwrap(), b"\x1b[M !!");
        assert_eq!(send(&vt, Up(Left), 0), None);
        vt.feed(b"\x1b[?1000h");
        assert_eq!(send(&vt, Up(Right), 222).unwrap(), b"\x1b[M#\xff!");
        assert_eq!(send(&vt, Down(Left), 223), None);
        assert_eq!(send(&vt, Move(Some(Middle)), 0), None);
        vt.feed(b"\x1b[?1005h");
        assert_eq!(send(&vt, Down(Left), 95).unwrap(), b"\x1b[M \xc2\x80!");
        assert_eq!(send(&vt, Down(Left), 2015), None);
        vt.feed(b"\x1b[?1015h");
        assert_eq!(send(&vt, Down(Left), 275).unwrap(), b"\x1b[32;276;1M");
        let mut viewer = Vt100Emulator::new(TerminalSize::DEFAULT);
        viewer.feed(vt.live_frame().vt.as_bytes());
        assert_eq!(viewer.mouse_protocol(), vt.mouse_protocol());
        vt.feed(b"\x1b[?1015l\x1b[?1000l");
        assert!(vt.mouse_protocol().is_none());
    }
}
