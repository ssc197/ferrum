//! Pure key / mouse -> escape-sequence encoders (no pty, no locks; unit-testable).

/// A logical key. Printable text is `Char`; the app should send IME / composed
/// text through [`crate::Terminal::write`] or `paste`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TermKey {
    Char(char),
    Enter,
    Tab,
    BackTab,
    Backspace,
    Escape,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
    Delete,
    /// F1..=F20.
    F(u8),
    /// Keypad key: digits, `.`, `+`, `-`, `*`, `/`, `=`, or `'\r'` for keypad Enter.
    Keypad(char),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TermMods {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
}

impl TermMods {
    pub const NONE: TermMods = TermMods { shift: false, ctrl: false, alt: false };
    pub const CTRL: TermMods = TermMods { shift: false, ctrl: true, alt: false };
    pub const ALT: TermMods = TermMods { shift: false, ctrl: false, alt: true };
    pub const SHIFT: TermMods = TermMods { shift: true, ctrl: false, alt: false };

    fn any(self) -> bool {
        self.shift || self.ctrl || self.alt
    }
    /// xterm modifier parameter (1 + shift + 2*alt + 4*ctrl).
    fn param(self) -> u8 {
        1 + self.shift as u8 + 2 * self.alt as u8 + 4 * self.ctrl as u8
    }
}

/// Terminal modes relevant to key encoding.
#[derive(Clone, Copy, Debug, Default)]
pub struct KeyModes {
    pub app_cursor: bool,
    pub app_keypad: bool,
}

/// Encodes a key press. Returns an empty vec when the key has no encoding.
pub fn encode_key(key: TermKey, mods: TermMods, modes: KeyModes) -> Vec<u8> {
    let mut out = Vec::with_capacity(8);
    let csi_letter = |letter: u8, out: &mut Vec<u8>| {
        if mods.any() {
            out.extend_from_slice(format!("\x1b[1;{}{}", mods.param(), letter as char).as_bytes());
        } else if modes.app_cursor {
            out.extend_from_slice(&[0x1b, b'O', letter]);
        } else {
            out.extend_from_slice(&[0x1b, b'[', letter]);
        }
    };
    let csi_tilde = |n: u8, out: &mut Vec<u8>| {
        if mods.any() {
            out.extend_from_slice(format!("\x1b[{};{}~", n, mods.param()).as_bytes());
        } else {
            out.extend_from_slice(format!("\x1b[{n}~").as_bytes());
        }
    };
    match key {
        TermKey::Char(c) => {
            // With Shift held the key may arrive unshifted (`ctrl+shift+-`): the control
            // byte is the one of the shifted character on a US layout (`_` -> US).
            let ctrl_char = if mods.shift { us_shifted(c) } else { c };
            if mods.ctrl
                && let Some(b) = ctrl_byte(ctrl_char)
            {
                if mods.alt {
                    out.push(0x1b);
                }
                out.push(b);
            } else {
                if mods.alt {
                    out.push(0x1b);
                }
                let mut buf = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            }
        }
        TermKey::Enter => {
            if mods.alt {
                out.push(0x1b);
            }
            out.push(b'\r');
        }
        TermKey::Tab => {
            if mods.shift {
                out.extend_from_slice(b"\x1b[Z");
            } else {
                if mods.alt {
                    out.push(0x1b);
                }
                out.push(b'\t');
            }
        }
        TermKey::BackTab => out.extend_from_slice(b"\x1b[Z"),
        TermKey::Backspace => {
            if mods.alt {
                out.push(0x1b);
            }
            out.push(if mods.ctrl { 0x08 } else { 0x7f });
        }
        TermKey::Escape => {
            if mods.alt {
                out.push(0x1b);
            }
            out.push(0x1b);
        }
        TermKey::Up => csi_letter(b'A', &mut out),
        TermKey::Down => csi_letter(b'B', &mut out),
        TermKey::Right => csi_letter(b'C', &mut out),
        TermKey::Left => csi_letter(b'D', &mut out),
        TermKey::Home => csi_letter(b'H', &mut out),
        TermKey::End => csi_letter(b'F', &mut out),
        TermKey::Insert => csi_tilde(2, &mut out),
        TermKey::Delete => csi_tilde(3, &mut out),
        TermKey::PageUp => csi_tilde(5, &mut out),
        TermKey::PageDown => csi_tilde(6, &mut out),
        TermKey::F(n) => match n {
            1..=4 => {
                let l = b'P' + (n - 1);
                if mods.any() {
                    out.extend_from_slice(format!("\x1b[1;{}{}", mods.param(), l as char).as_bytes());
                } else {
                    out.extend_from_slice(&[0x1b, b'O', l]);
                }
            }
            5..=20 => {
                let code = match n {
                    5 => 15,
                    6 => 17,
                    7 => 18,
                    8 => 19,
                    9 => 20,
                    10 => 21,
                    11 => 23,
                    12 => 24,
                    13 => 25,
                    14 => 26,
                    15 => 28,
                    16 => 29,
                    17 => 31,
                    18 => 32,
                    19 => 33,
                    _ => 34,
                };
                csi_tilde(code, &mut out);
            }
            _ => {}
        },
        TermKey::Keypad(c) => {
            if modes.app_keypad && !mods.any() {
                let l = match c {
                    '0'..='9' => Some(b'p' + (c as u8 - b'0')),
                    '*' => Some(b'j'),
                    '+' => Some(b'k'),
                    '-' => Some(b'm'),
                    '.' => Some(b'n'),
                    '/' => Some(b'o'),
                    '=' => Some(b'X'),
                    '\r' | '\n' => Some(b'M'),
                    _ => None,
                };
                if let Some(l) = l {
                    out.extend_from_slice(&[0x1b, b'O', l]);
                }
            } else if c == '\n' || c == '\r' {
                return encode_key(TermKey::Enter, mods, modes);
            } else {
                return encode_key(TermKey::Char(c), mods, modes);
            }
        }
    }
    out
}

/// The character Shift produces from `c` on a US layout (`c` itself otherwise).
fn us_shifted(c: char) -> char {
    match c {
        '1' => '!',
        '2' => '@',
        '3' => '#',
        '4' => '$',
        '5' => '%',
        '6' => '^',
        '7' => '&',
        '8' => '*',
        '9' => '(',
        '0' => ')',
        '-' => '_',
        '=' => '+',
        '[' => '{',
        ']' => '}',
        '\\' => '|',
        ';' => ':',
        '\'' => '"',
        ',' => '<',
        '.' => '>',
        '/' => '?',
        '`' => '~',
        other => other,
    }
}

/// xterm's control bytes for Ctrl + a character (Ctrl+@ / Ctrl+Space NUL, Ctrl+[ ESC,
/// Ctrl+\\ FS, Ctrl+] GS, Ctrl+^ / Ctrl+6 RS, Ctrl+_ / Ctrl+- / Ctrl+/ US, Ctrl+? / Ctrl+8
/// DEL, and xterm's digit row: Ctrl+2 NUL, Ctrl+3 ESC, Ctrl+4 FS, Ctrl+5 GS, Ctrl+7 US).
fn ctrl_byte(c: char) -> Option<u8> {
    match c {
        'a'..='z' => Some(c as u8 - b'a' + 1),
        'A'..='Z' => Some(c as u8 - b'A' + 1),
        ' ' | '@' | '2' => Some(0),
        '[' | '3' | '{' => Some(0x1b),
        '\\' | '4' | '|' => Some(0x1c),
        ']' | '5' | '}' => Some(0x1d),
        '^' | '6' | '~' => Some(0x1e),
        '_' | '7' | '/' | '-' => Some(0x1f),
        '?' | '8' => Some(0x7f),
        _ => None,
    }
}

// ---------------------------------------------------------------- mouse

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseKind {
    Press(MouseButton),
    Release(MouseButton),
    /// Pointer motion; `Some(button)` when a button is held (drag).
    Move(Option<MouseButton>),
    /// Wheel; positive `lines` scrolls up (towards history), negative down.
    ScrollUp,
    ScrollDown,
    ScrollLeft,
    ScrollRight,
}

/// A mouse event at a viewport cell (0-based).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MouseEvent {
    pub kind: MouseKind,
    pub row: usize,
    pub col: usize,
    pub mods: TermMods,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct MouseModes {
    /// 1000 / 9: report presses and releases.
    pub click: bool,
    /// 1002: also motion while a button is held.
    pub drag: bool,
    /// 1003: all motion.
    pub motion: bool,
    /// 1006.
    pub sgr: bool,
    /// 1005.
    pub utf8: bool,
}

impl MouseModes {
    pub fn active(self) -> bool {
        self.click || self.drag || self.motion
    }
}

/// Encodes a mouse event, or `None` when the active modes don't report it.
pub fn encode_mouse(ev: MouseEvent, modes: MouseModes) -> Option<Vec<u8>> {
    if !modes.active() {
        return None;
    }
    let btn = |b: MouseButton| match b {
        MouseButton::Left => 0u32,
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
    };
    let (mut cb, release, motion) = match ev.kind {
        MouseKind::Press(b) => (btn(b), false, false),
        MouseKind::Release(b) => (btn(b), true, false),
        MouseKind::Move(Some(b)) => {
            if !(modes.drag || modes.motion) {
                return None;
            }
            (btn(b), false, true)
        }
        MouseKind::Move(None) => {
            if !modes.motion {
                return None;
            }
            (3, false, true)
        }
        MouseKind::ScrollUp => (64, false, false),
        MouseKind::ScrollDown => (65, false, false),
        MouseKind::ScrollLeft => (66, false, false),
        MouseKind::ScrollRight => (67, false, false),
    };
    if ev.mods.shift {
        cb += 4;
    }
    if ev.mods.alt {
        cb += 8;
    }
    if ev.mods.ctrl {
        cb += 16;
    }
    if motion {
        cb += 32;
    }
    let (x, y) = (ev.col as u32 + 1, ev.row as u32 + 1);
    if modes.sgr {
        let tail = if release { 'm' } else { 'M' };
        return Some(format!("\x1b[<{cb};{x};{y}{tail}").into_bytes());
    }
    if release {
        // Legacy encodings can't say which button was released.
        cb = (cb & !3) | 3;
    }
    let mut out = vec![0x1b, b'[', b'M'];
    let mut push = |v: u32| -> bool {
        let v = v + 32;
        if modes.utf8 {
            match char::from_u32(v) {
                Some(c) if v < 2048 => {
                    let mut b = [0u8; 4];
                    out.extend_from_slice(c.encode_utf8(&mut b).as_bytes());
                    true
                }
                _ => false,
            }
        } else if v <= 255 {
            out.push(v as u8);
            true
        } else {
            false
        }
    };
    if push(cb) && push(x) && push(y) { Some(out) } else { None }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(key: TermKey, mods: TermMods, app: bool) -> Vec<u8> {
        encode_key(key, mods, KeyModes { app_cursor: app, app_keypad: false })
    }

    #[test]
    fn keys() {
        assert_eq!(k(TermKey::Up, TermMods::NONE, false), b"\x1b[A");
        assert_eq!(k(TermKey::Up, TermMods::NONE, true), b"\x1bOA");
        assert_eq!(k(TermKey::Up, TermMods::CTRL, true), b"\x1b[1;5A");
        assert_eq!(k(TermKey::Char('c'), TermMods::CTRL, false), b"\x03");
        assert_eq!(k(TermKey::Char('x'), TermMods::ALT, false), b"\x1bx");
        assert_eq!(k(TermKey::Delete, TermMods::NONE, false), b"\x1b[3~");
        assert_eq!(k(TermKey::F(1), TermMods::NONE, false), b"\x1bOP");
        assert_eq!(k(TermKey::F(5), TermMods::SHIFT, false), b"\x1b[15;2~");
        assert_eq!(k(TermKey::Tab, TermMods::SHIFT, false), b"\x1b[Z");
        assert_eq!(k(TermKey::Backspace, TermMods::NONE, false), b"\x7f");
        assert_eq!(k(TermKey::Char('é'), TermMods::NONE, false), "é".as_bytes());
    }

    /// The whole Ctrl + punctuation / digit table against xterm, with and without
    /// Shift (keys may arrive unshifted with Shift held, e.g. `ctrl+shift+-`).
    #[test]
    fn ctrl_punctuation_and_digits_match_xterm() {
        let cs = TermMods { shift: true, ctrl: true, alt: false };
        let table: &[(char, TermMods, u8)] = &[
            ('@', TermMods::CTRL, 0x00),
            (' ', TermMods::CTRL, 0x00),
            ('2', TermMods::CTRL, 0x00),
            ('2', cs, 0x00), // ctrl+shift+2 = ctrl+@
            ('[', TermMods::CTRL, 0x1b),
            ('3', TermMods::CTRL, 0x1b),
            ('\\', TermMods::CTRL, 0x1c),
            ('4', TermMods::CTRL, 0x1c),
            (']', TermMods::CTRL, 0x1d),
            ('5', TermMods::CTRL, 0x1d),
            ('^', TermMods::CTRL, 0x1e),
            ('6', TermMods::CTRL, 0x1e),
            ('6', cs, 0x1e), // ctrl+shift+6 = ctrl+^
            ('_', TermMods::CTRL, 0x1f),
            ('-', TermMods::CTRL, 0x1f),
            ('-', cs, 0x1f), // ctrl+shift+- = ctrl+_ (the reported case)
            ('_', cs, 0x1f),
            ('/', TermMods::CTRL, 0x1f),
            ('7', TermMods::CTRL, 0x1f),
            ('?', TermMods::CTRL, 0x7f),
            ('/', cs, 0x7f), // ctrl+shift+/ = ctrl+?
            ('8', TermMods::CTRL, 0x7f),
            ('a', TermMods::CTRL, 0x01),
            ('A', cs, 0x01),
            ('z', cs, 0x1a),
        ];
        for &(c, m, want) in table {
            assert_eq!(k(TermKey::Char(c), m, false), vec![want], "ctrl{} + {c:?}", if m.shift { "+shift" } else { "" });
        }
        // Alt prefixes ESC.
        assert_eq!(k(TermKey::Char('-'), TermMods { shift: true, ctrl: true, alt: true }, false), b"\x1b\x1f");
        // Digits without a control code are sent as themselves.
        assert_eq!(k(TermKey::Char('1'), TermMods::CTRL, false), b"1");
        assert_eq!(k(TermKey::Char('9'), TermMods::CTRL, false), b"9");
    }

    #[test]
    fn mouse() {
        let m = MouseModes { click: true, sgr: true, ..Default::default() };
        let ev = MouseEvent { kind: MouseKind::Press(MouseButton::Left), row: 4, col: 9, mods: TermMods::NONE };
        assert_eq!(encode_mouse(ev, m).unwrap(), b"\x1b[<0;10;5M");
        let ev = MouseEvent { kind: MouseKind::Release(MouseButton::Left), ..ev };
        assert_eq!(encode_mouse(ev, m).unwrap(), b"\x1b[<0;10;5m");
        let legacy = MouseModes { click: true, ..Default::default() };
        let ev = MouseEvent { kind: MouseKind::Press(MouseButton::Right), ..ev };
        assert_eq!(encode_mouse(ev, legacy).unwrap(), vec![0x1b, b'[', b'M', 32 + 2, 32 + 10, 32 + 5]);
        let mv = MouseEvent { kind: MouseKind::Move(None), ..ev };
        assert!(encode_mouse(mv, m).is_none());
    }
}
