//! Input events and keystrokes (own types; winit never leaks into the app).

use crate::geometry::{Point, Size};
use std::fmt;
use std::path::PathBuf;

/// Modifier key state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Modifiers {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    /// Super / Windows / Cmd key.
    pub meta: bool,
}

impl Modifiers {
    pub const NONE: Modifiers = Modifiers {
        ctrl: false,
        shift: false,
        alt: false,
        meta: false,
    };
    pub const CTRL: Modifiers = Modifiers {
        ctrl: true,
        shift: false,
        alt: false,
        meta: false,
    };
    pub const SHIFT: Modifiers = Modifiers {
        ctrl: false,
        shift: true,
        alt: false,
        meta: false,
    };
    pub const ALT: Modifiers = Modifiers {
        ctrl: false,
        shift: false,
        alt: true,
        meta: false,
    };
    pub const META: Modifiers = Modifiers {
        ctrl: false,
        shift: false,
        alt: false,
        meta: true,
    };

    pub fn is_empty(&self) -> bool {
        !(self.ctrl || self.shift || self.alt || self.meta)
    }

    /// The platform "command" modifier (Ctrl on Linux/Windows, Cmd on macOS).
    pub fn cmd(&self) -> bool {
        if cfg!(target_os = "macos") {
            self.meta
        } else {
            self.ctrl
        }
    }

    /// True if any of ctrl/alt/meta is held (i.e. the key is a shortcut, not text).
    pub fn has_command_mods(&self) -> bool {
        self.ctrl || self.alt || self.meta
    }
}

/// The modifiers and text a key press carries into the app, from what the OS reported
/// (`mods` held, `text` the layout produced). The one rule for "is this chord typing?":
///
/// - Printable text with Ctrl+Alt held (and not Super) is AltGr text when
///   `ctrl_alt_is_altgr` (Windows): Windows reports AltGr as Ctrl+Alt and Ctrl+Alt+<key>
///   types the layout's AltGr character (German AltGr+Q = "@", AltGr+E = "€"). The text is
///   kept and Ctrl and Alt are dropped (Shift stays), so no Ctrl+Alt binding matches it and
///   every text field inserts it. On a layout without that character (US Ctrl+Alt+E) winit
///   reports no text and the chord stays a shortcut.
/// - Otherwise any of Ctrl/Alt/Super makes the key a shortcut: the text is dropped. On
///   Linux AltGr is its own level (no Ctrl/Alt reported) and xkb's text ignores Ctrl
///   (Ctrl+Alt+E reports "e"), so there text never means AltGr: `ctrl_alt_is_altgr` false.
/// - Control characters (Enter's "\r", Ctrl+letter codes) are never text.
pub fn key_press_text(mods: Modifiers, text: Option<&str>, ctrl_alt_is_altgr: bool) -> (Modifiers, Option<String>) {
    let text = text.filter(|t| !t.is_empty() && t.chars().all(|c| !c.is_control()));
    if ctrl_alt_is_altgr && mods.ctrl && mods.alt && !mods.meta && text.is_some() {
        return (Modifiers { ctrl: false, alt: false, ..mods }, text.map(str::to_string));
    }
    if mods.has_command_mods() {
        return (mods, None);
    }
    (mods, text.map(str::to_string))
}

/// A logical key. `Char` always carries the *unshifted* character (lowercase for letters)
/// so `ctrl+shift+p` arrives as `Key::Char('p')` with `shift` set.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    Char(char),
    Enter,
    Tab,
    Backspace,
    Delete,
    Escape,
    Space,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
    /// F1..=F24.
    F(u8),
    ContextMenu,
    /// Modifier keys pressed on their own.
    Shift,
    Control,
    Alt,
    Meta,
    CapsLock,
    Unknown,
}

impl Key {
    pub fn is_modifier(&self) -> bool {
        matches!(
            self,
            Key::Shift | Key::Control | Key::Alt | Key::Meta | Key::CapsLock
        )
    }

    /// VS Code style name (`"pageup"`, `"f5"`, `"a"`, `"/"`).
    pub fn name(&self) -> String {
        let s = match self {
            Key::Char(c) => return c.to_lowercase().collect(),
            Key::Enter => "enter",
            Key::Tab => "tab",
            Key::Backspace => "backspace",
            Key::Delete => "delete",
            Key::Escape => "escape",
            Key::Space => "space",
            Key::Up => "up",
            Key::Down => "down",
            Key::Left => "left",
            Key::Right => "right",
            Key::Home => "home",
            Key::End => "end",
            Key::PageUp => "pageup",
            Key::PageDown => "pagedown",
            Key::Insert => "insert",
            Key::F(n) => return format!("f{n}"),
            Key::ContextMenu => "contextmenu",
            Key::Shift => "shift",
            Key::Control => "ctrl",
            Key::Alt => "alt",
            Key::Meta => "meta",
            Key::CapsLock => "capslock",
            Key::Unknown => "unknown",
        };
        s.to_string()
    }

    /// Parse a VS Code style key name (case-insensitive).
    pub fn from_name(name: &str) -> Option<Key> {
        let lower = name.to_ascii_lowercase();
        let k = match lower.as_str() {
            "enter" | "return" => Key::Enter,
            "tab" => Key::Tab,
            "backspace" => Key::Backspace,
            "delete" | "del" => Key::Delete,
            "escape" | "esc" => Key::Escape,
            "space" => Key::Space,
            "up" | "uparrow" => Key::Up,
            "down" | "downarrow" => Key::Down,
            "left" | "leftarrow" => Key::Left,
            "right" | "rightarrow" => Key::Right,
            "home" => Key::Home,
            "end" => Key::End,
            "pageup" => Key::PageUp,
            "pagedown" => Key::PageDown,
            "insert" => Key::Insert,
            "contextmenu" => Key::ContextMenu,
            "capslock" => Key::CapsLock,
            _ => {
                if let Some(n) = lower.strip_prefix('f').and_then(|n| n.parse::<u8>().ok())
                    && (1..=24).contains(&n)
                {
                    return Some(Key::F(n));
                }
                let mut chars = lower.chars();
                match (chars.next(), chars.next()) {
                    (Some(' '), None) => Key::Space,
                    (Some(c), None) => Key::Char(c),
                    _ => return None,
                }
            }
        };
        Some(k)
    }
}

/// One key + modifiers, e.g. `ctrl+shift+p`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Keystroke {
    pub key: Key,
    pub mods: Modifiers,
}

/// Error from [`Keystroke::parse`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeystrokeParseError(pub String);

impl fmt::Display for KeystrokeParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid keystroke: {}", self.0)
    }
}

impl std::error::Error for KeystrokeParseError {}

impl Keystroke {
    pub const fn new(key: Key, mods: Modifiers) -> Self {
        Self { key, mods }
    }

    /// Parse a single VS Code style keystroke: `"ctrl+shift+p"`, `"alt+f4"`, `"ctrl++"`.
    /// Modifier names: `ctrl`, `shift`, `alt`/`option`, `meta`/`cmd`/`win`/`super`.
    pub fn parse(s: &str) -> Result<Keystroke, KeystrokeParseError> {
        let err = || KeystrokeParseError(s.to_string());
        let s = s.trim();
        if s.is_empty() {
            return Err(err());
        }
        let mut mods = Modifiers::NONE;
        let mut rest = s;
        // Last component is the key; it may itself be "+" (e.g. "ctrl++").
        while let Some(idx) = rest.find('+') {
            if idx == 0 {
                break; // key is "+" or starts with '+'
            }
            let part = &rest[..idx];
            match part.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => mods.ctrl = true,
                "shift" => mods.shift = true,
                "alt" | "option" => mods.alt = true,
                "meta" | "cmd" | "win" | "super" => mods.meta = true,
                _ => return Err(err()),
            }
            rest = &rest[idx + 1..];
        }
        let key = Key::from_name(rest).ok_or_else(err)?;
        Ok(Keystroke { key, mods })
    }

    /// Parse a chord sequence separated by whitespace: `"ctrl+k ctrl+s"`.
    pub fn parse_sequence(s: &str) -> Result<Vec<Keystroke>, KeystrokeParseError> {
        let v: Result<Vec<_>, _> = s.split_whitespace().map(Keystroke::parse).collect();
        let v = v?;
        if v.is_empty() {
            return Err(KeystrokeParseError(s.to_string()));
        }
        Ok(v)
    }

    /// Format a chord sequence as `"ctrl+k ctrl+s"`.
    pub fn format_sequence(seq: &[Keystroke]) -> String {
        seq.iter()
            .map(|k| k.to_string())
            .collect::<Vec<_>>()
            .join(" ")
    }
}

impl fmt::Display for Keystroke {
    /// Canonical VS Code order: `ctrl+shift+alt+meta+key`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.mods.ctrl {
            f.write_str("ctrl+")?;
        }
        if self.mods.shift {
            f.write_str("shift+")?;
        }
        if self.mods.alt {
            f.write_str("alt+")?;
        }
        if self.mods.meta {
            f.write_str("meta+")?;
        }
        f.write_str(&self.key.name())
    }
}

impl std::str::FromStr for Keystroke {
    type Err = KeystrokeParseError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Keystroke::parse(s)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    Back,
    Forward,
    Other(u16),
}

/// Mouse cursor shapes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CursorIcon {
    #[default]
    Default,
    Text,
    Pointer,
    Grab,
    Grabbing,
    ResizeEw,
    ResizeNs,
    ResizeNwse,
    ResizeNesw,
    ColResize,
    RowResize,
    Move,
    NotAllowed,
    Wait,
    Progress,
    Crosshair,
    Help,
    /// Hide the cursor.
    None,
}

/// Events delivered to [`crate::AppHandler::event`]. Positions are logical pixels
/// relative to the window's top-left.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// `text` is the text this key would insert (None when ctrl/alt/meta are held or the
    /// key produces no printable text). Apps should try keybindings first, then insert text.
    KeyDown {
        key: Key,
        mods: Modifiers,
        text: Option<String>,
        repeat: bool,
    },
    KeyUp {
        key: Key,
        mods: Modifiers,
    },
    ModifiersChanged(Modifiers),
    /// Committed IME text (or text from an input method). Insert as-is.
    TextInput(String),
    /// IME composition in progress. Empty `text` means the preedit was cleared.
    /// `cursor` is a byte range inside `text`.
    ImePreedit {
        text: String,
        cursor: Option<(usize, usize)>,
    },
    /// `click_count` is 1, 2 (double), 3 (triple), ... for rapid clicks at the same spot.
    MouseDown {
        button: MouseButton,
        pos: Point,
        click_count: u32,
        mods: Modifiers,
    },
    MouseUp {
        button: MouseButton,
        pos: Point,
        mods: Modifiers,
    },
    MouseMove {
        pos: Point,
        mods: Modifiers,
    },
    MouseLeave,
    /// `delta` in logical pixels: positive `y` scrolls content toward its end (down),
    /// positive `x` toward the right. Line-based wheel deltas are converted to pixels.
    /// `precise` is true for touchpad (pixel) deltas.
    Scroll {
        delta: Point,
        pos: Point,
        mods: Modifiers,
        precise: bool,
    },
    /// New logical window size.
    Resize(Size),
    Focus(bool),
    ScaleChanged(f32),
    FilesDropped(Vec<PathBuf>),
    /// A [`crate::Waker`] was called.
    Wake,
    /// A timer requested with [`crate::Cx::request_timer`] fired.
    Timer(u64),
    /// Result of [`crate::Cx::clipboard_request`]: the clipboard text (empty when the
    /// clipboard is empty, unavailable, or its owner did not answer).
    ClipboardText(String),
    /// The user asked to close the window. Call [`crate::Cx::quit`] to actually quit.
    CloseRequested,
}

impl Event {
    /// The keystroke of a `KeyDown`, for keybinding lookup.
    pub fn keystroke(&self) -> Option<Keystroke> {
        match self {
            Event::KeyDown { key, mods, .. } => Some(Keystroke::new(*key, *mods)),
            _ => None,
        }
    }

    /// Pointer position for mouse events.
    pub fn pos(&self) -> Option<Point> {
        match self {
            Event::MouseDown { pos, .. }
            | Event::MouseUp { pos, .. }
            | Event::MouseMove { pos, .. }
            | Event::Scroll { pos, .. } => Some(*pos),
            _ => None,
        }
    }
}

/// Double/triple click detection.
#[derive(Debug, Default)]
pub(crate) struct ClickTracker {
    last: Option<(std::time::Instant, Point, MouseButton, u32)>,
}

impl ClickTracker {
    pub const INTERVAL: std::time::Duration = std::time::Duration::from_millis(500);
    pub const SLOP: f32 = 4.0;

    pub fn press(&mut self, now: std::time::Instant, pos: Point, button: MouseButton) -> u32 {
        let count = match self.last {
            Some((t, p, b, n))
                if b == button
                    && now.duration_since(t) <= Self::INTERVAL
                    && p.distance(pos) <= Self::SLOP =>
            {
                n + 1
            }
            _ => 1,
        };
        self.last = Some((now, pos, button, count));
        count
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CTRL_ALT: Modifiers = Modifiers { ctrl: true, shift: false, alt: true, meta: false };
    const CTRL_ALT_SHIFT: Modifiers = Modifiers { ctrl: true, shift: true, alt: true, meta: false };

    #[test]
    fn us_ctrl_alt_e_has_no_text_and_stays_a_shortcut() {
        // Windows, US layout: Ctrl+Alt+E produces no character.
        assert_eq!(key_press_text(CTRL_ALT, None, true), (CTRL_ALT, None));
        assert_eq!(key_press_text(CTRL_ALT_SHIFT, None, true), (CTRL_ALT_SHIFT, None));
    }

    #[test]
    fn altgr_q_on_german_types_at_and_drops_ctrl_alt() {
        // Windows, German layout: AltGr (= Ctrl+Alt) + Q produces "@".
        assert_eq!(key_press_text(CTRL_ALT, Some("@"), true), (Modifiers::NONE, Some("@".into())));
    }

    #[test]
    fn altgr_e_types_euro() {
        assert_eq!(key_press_text(CTRL_ALT, Some("€"), true), (Modifiers::NONE, Some("€".into())));
        for t in ["{", "[", "]", "}", "\\", "|", "~"] {
            assert_eq!(key_press_text(CTRL_ALT, Some(t), true), (Modifiers::NONE, Some(t.into())), "{t}");
        }
    }

    #[test]
    fn ctrl_alt_shift_chord_with_text_keeps_shift() {
        // A layout with a Shift+AltGr level (e.g. Polish AltGr+Shift+A = "Ą").
        assert_eq!(key_press_text(CTRL_ALT_SHIFT, Some("Ą"), true), (Modifiers::SHIFT, Some("Ą".into())));
    }

    #[test]
    fn ctrl_alt_with_meta_or_control_text_is_not_altgr() {
        let with_meta = Modifiers { meta: true, ..CTRL_ALT };
        assert_eq!(key_press_text(with_meta, Some("@"), true), (with_meta, None));
        assert_eq!(key_press_text(CTRL_ALT, Some("\u{5}"), true), (CTRL_ALT, None));
        assert_eq!(key_press_text(CTRL_ALT, Some(""), true), (CTRL_ALT, None));
    }

    #[test]
    fn ctrl_or_alt_alone_never_types() {
        assert_eq!(key_press_text(Modifiers::CTRL, Some("c"), true), (Modifiers::CTRL, None));
        assert_eq!(key_press_text(Modifiers::CTRL, None, true), (Modifiers::CTRL, None));
        assert_eq!(key_press_text(Modifiers::ALT, Some("e"), true), (Modifiers::ALT, None));
    }

    #[test]
    fn without_the_windows_rule_ctrl_alt_text_is_dropped() {
        // Linux reports Ctrl+Alt+E with the unmodified text "e" (xkb ignores Ctrl): a shortcut.
        assert_eq!(key_press_text(CTRL_ALT, Some("e"), false), (CTRL_ALT, None));
    }

    #[test]
    fn plain_and_shifted_text_pass_through() {
        assert_eq!(key_press_text(Modifiers::NONE, Some("a"), true), (Modifiers::NONE, Some("a".into())));
        assert_eq!(key_press_text(Modifiers::SHIFT, Some("@"), false), (Modifiers::SHIFT, Some("@".into())));
        assert_eq!(key_press_text(Modifiers::NONE, Some("\r"), true), (Modifiers::NONE, None));
    }

    #[test]
    fn parse_simple() {
        let k = Keystroke::parse("ctrl+shift+p").unwrap();
        assert_eq!(k.key, Key::Char('p'));
        assert!(k.mods.ctrl && k.mods.shift && !k.mods.alt);
        assert_eq!(k.to_string(), "ctrl+shift+p");
        assert_eq!(Keystroke::parse("Shift+Ctrl+P").unwrap(), k);
        assert_eq!(Keystroke::parse("f5").unwrap().key, Key::F(5));
        assert_eq!(Keystroke::parse("alt+F12").unwrap().to_string(), "alt+f12");
        assert_eq!(Keystroke::parse("ctrl+pageup").unwrap().key, Key::PageUp);
        assert_eq!(Keystroke::parse("ctrl+`").unwrap().key, Key::Char('`'));
        assert_eq!(Keystroke::parse("ctrl+/").unwrap().key, Key::Char('/'));
        assert_eq!(Keystroke::parse("cmd+s").unwrap().mods, Modifiers::META);
        assert_eq!(Keystroke::parse("space").unwrap().key, Key::Space);
        assert_eq!(Keystroke::parse("escape").unwrap().to_string(), "escape");
    }

    #[test]
    fn parse_plus_key() {
        let k = Keystroke::parse("ctrl++").unwrap();
        assert_eq!(k.key, Key::Char('+'));
        assert!(k.mods.ctrl);
        assert_eq!(k.to_string(), "ctrl++");
        assert_eq!(Keystroke::parse("+").unwrap().key, Key::Char('+'));
        assert_eq!(Keystroke::parse("ctrl+=").unwrap().key, Key::Char('='));
    }

    #[test]
    fn parse_errors() {
        assert!(Keystroke::parse("").is_err());
        assert!(Keystroke::parse("hyper+x").is_err());
        assert!(Keystroke::parse("ctrl+notakey").is_err());
        assert!(Keystroke::parse("f99").is_err());
        assert!(Keystroke::parse_sequence("   ").is_err());
    }

    #[test]
    fn chords() {
        let seq = Keystroke::parse_sequence("ctrl+k  ctrl+s").unwrap();
        assert_eq!(seq.len(), 2);
        assert_eq!(seq[1], Keystroke::new(Key::Char('s'), Modifiers::CTRL));
        assert_eq!(Keystroke::format_sequence(&seq), "ctrl+k ctrl+s");
    }

    #[test]
    fn click_counts() {
        let mut t = ClickTracker::default();
        let now = std::time::Instant::now();
        let p = Point::new(10.0, 10.0);
        assert_eq!(t.press(now, p, MouseButton::Left), 1);
        assert_eq!(
            t.press(
                now + std::time::Duration::from_millis(100),
                p,
                MouseButton::Left
            ),
            2
        );
        assert_eq!(
            t.press(
                now + std::time::Duration::from_millis(200),
                Point::new(11.0, 10.0),
                MouseButton::Left
            ),
            3
        );
        assert_eq!(
            t.press(
                now + std::time::Duration::from_millis(300),
                Point::new(50.0, 10.0),
                MouseButton::Left
            ),
            1
        );
        assert_eq!(
            t.press(
                now + std::time::Duration::from_millis(2000),
                Point::new(50.0, 10.0),
                MouseButton::Left
            ),
            1
        );
        assert_eq!(
            t.press(
                now + std::time::Duration::from_millis(2100),
                Point::new(50.0, 10.0),
                MouseButton::Right
            ),
            1
        );
    }
}
