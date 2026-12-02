//! A single-line input for a secret value (a passphrase, an API key): the Quick Input's
//! secret step uses it in place of the text input: never shown, never
//! copied, never logged, never kept for undo).
//!
//! * The value lives in a [`Zeroizing`] buffer: it is wiped when dropped, by [`SecretInput::wipe`]
//!   and when it grows (the old buffer is wiped before it is freed); a removed character is
//!   overwritten before the length shrinks. [`SecretInput::take`] moves the buffer out as a
//!   [`SecretValue`] without a copy.
//! * Painting shapes one "•" per character and never the value; `Debug` prints the length
//!   only; there is no `Clone`, no copy, no cut, no undo and no reveal.
//! * Keys: text appends (the caret is always at the end); Backspace removes the last
//!   character; Ctrl+Backspace clears; Ctrl+A selects all (shown as a selection), and then
//!   Backspace or Delete clears and typed or pasted text replaces it; Ctrl+V and Shift+Insert
//!   paste through [`SecretInput::paste`]; Enter submits, Escape cancels; Ctrl+C, Ctrl+X,
//!   Ctrl+Insert, Shift+Delete, Ctrl+Z, Ctrl+Y, the arrows, Home, End and IME preedit do
//!   nothing.

use ferrum_vault::secret::SecretValue;
use ferrum_gfx::ui::{TextInputResponse, TextInputStyle};
use ferrum_gfx::{Cx, Event, Key, MouseButton, Point, Rect, RectStyle, Scene};
use std::fmt;
use zeroize::{Zeroize, Zeroizing};

/// What is painted for each character.
const BULLET: &str = "•";

/// See the module docs. No `Clone`.
pub struct SecretInput {
    value: Zeroizing<String>,
    /// Ctrl+A was pressed: the next Backspace or Delete clears, the next text replaces.
    all_selected: bool,
    focused: bool,
    /// Bumped on every change of the value.
    rev: u64,
    /// Where the input was last painted (a click inside focuses it).
    rect: Rect,
    pub placeholder: String,
    pub style: TextInputStyle,
}

impl fmt::Debug for SecretInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SecretInput({} characters)", self.len())
    }
}

impl Default for SecretInput {
    fn default() -> Self {
        Self::new()
    }
}

impl SecretInput {
    pub fn new() -> SecretInput {
        SecretInput {
            value: Zeroizing::new(String::new()),
            all_selected: false,
            focused: false,
            rev: 0,
            rect: Rect::ZERO,
            placeholder: String::new(),
            style: TextInputStyle::default(),
        }
    }

    /// The length in characters.
    pub fn len(&self) -> usize {
        self.value.chars().count()
    }

    pub fn is_empty(&self) -> bool {
        self.value.is_empty()
    }

    pub fn is_focused(&self) -> bool {
        self.focused
    }

    pub fn set_focused(&mut self, f: bool) {
        self.focused = f;
    }

    /// The rect the input occupied at the last paint.
    pub fn rect(&self) -> Rect {
        self.rect
    }

    /// Run `check` on the value (the Quick Input's secret step validates before it accepts).
    /// A plain `fn` keeps the value from being captured anywhere.
    pub fn check(&self, check: fn(&str) -> Result<(), String>) -> Result<(), String> {
        check(&self.value)
    }

    /// Append `s` (replacing everything after Ctrl+A). Grows into a new buffer and wipes the
    /// old one, so no copy of the value is left in freed memory.
    fn push(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        if std::mem::take(&mut self.all_selected) {
            self.value.zeroize();
        }
        let need = self.value.len() + s.len();
        if need > self.value.capacity() {
            let mut grown = Zeroizing::new(String::with_capacity(need.max(self.value.capacity() * 2).max(64)));
            grown.push_str(&self.value);
            grown.push_str(s);
            self.value = grown;
        } else {
            self.value.push_str(s);
        }
        self.rev += 1;
    }

    /// Typed text: control characters (a Tab, a newline) are dropped.
    fn push_typed(&mut self, s: &str) {
        for part in s.split(char::is_control) {
            self.push(part);
        }
    }

    /// Remove the last character, overwriting its bytes first.
    fn pop(&mut self) {
        let Some(c) = self.value.chars().next_back() else { return };
        let end = self.value.len();
        let start = end - c.len_utf8();
        self.value.replace_range(start..end, &"\0".repeat(c.len_utf8()));
        self.value.truncate(start);
        self.rev += 1;
    }

    /// Append pasted text with its leading and trailing whitespace (newlines too) removed.
    pub fn paste(&mut self, text: &str) {
        self.push(text.trim());
    }

    /// Empty the field, wiping its buffer.
    pub fn wipe(&mut self) {
        if !self.value.is_empty() {
            self.rev += 1;
        }
        self.value.zeroize();
        self.all_selected = false;
    }

    /// Move the value out (no copy); the field is empty after.
    pub fn take(&mut self) -> SecretValue {
        self.all_selected = false;
        self.rev += 1;
        SecretValue::new(std::mem::take(&mut *self.value))
    }

    fn paste_clipboard(&mut self, cx: &mut Cx) {
        if let Some(t) = cx.clipboard_get() {
            let t = Zeroizing::new(t);
            self.paste(&t);
        }
    }

    /// Handle an event. Keys only while focused; a click inside focuses it, a click outside
    /// unfocuses (not handled). See the module docs for the keys.
    pub fn event(&mut self, ev: &Event, cx: &mut Cx) -> TextInputResponse {
        let mut r = TextInputResponse::default();
        let rev = self.rev;
        let selected = self.all_selected;
        match ev {
            Event::MouseDown { button: MouseButton::Left, pos, .. } => {
                if self.rect.contains(*pos) {
                    self.focused = true;
                    self.all_selected = false;
                    r.handled = true;
                } else if self.focused {
                    self.focused = false;
                    self.all_selected = false;
                }
            }
            Event::TextInput(s) if self.focused => {
                self.push_typed(s);
                r.handled = true;
            }
            Event::ImePreedit { .. } if self.focused => r.handled = true,
            Event::KeyDown { key, mods, text, .. } if self.focused => {
                let cmd = mods.cmd();
                let plain = !mods.ctrl && !mods.alt && !mods.meta && !mods.shift;
                r.handled = true;
                match key {
                    Key::Enter => r.submitted = true,
                    Key::Escape => r.cancelled = true,
                    Key::Backspace if cmd || self.all_selected => self.wipe(),
                    Key::Backspace => self.pop(),
                    Key::Delete if plain && self.all_selected => self.wipe(),
                    Key::Char('a') if cmd => self.all_selected = !self.value.is_empty(),
                    Key::Char('v') if cmd => self.paste_clipboard(cx),
                    Key::Insert if mods.shift && !mods.ctrl => self.paste_clipboard(cx),
                    Key::Left | Key::Right | Key::Up | Key::Down | Key::Home | Key::End => self.all_selected = false,
                    // copy, cut, undo, redo and the rest: nothing
                    Key::Char('c' | 'x' | 'z' | 'y') if cmd => {}
                    Key::Delete | Key::Insert => {}
                    _ => match text {
                        Some(t) if !mods.has_command_mods() => {
                            self.push_typed(t);
                        }
                        _ => r.handled = key.is_modifier(),
                    },
                }
            }
            _ => {}
        }
        r.changed = self.rev != rev;
        if r.handled || r.changed || selected != self.all_selected {
            cx.request_redraw();
        }
        r
    }

    /// Paint into `rect`: the box, one "•" per character (or the placeholder), the
    /// selection after Ctrl+A, and the caret at the end. The value itself is never shaped.
    pub fn paint(&mut self, scene: &mut Scene, cx: &mut Cx, rect: Rect) {
        self.rect = rect;
        let st = self.style;
        scene.rect(
            rect,
            RectStyle { fill: st.background, border_color: if self.focused { st.focus_border } else { st.border }, border_width: 1.0, radius: st.radius },
        );
        let inner = rect.inset_xy(st.padding, 1.0);
        let lh = inner.h;
        scene.push_clip(inner);
        let n = self.len();
        let (width, height) = if n == 0 {
            if !self.placeholder.is_empty() {
                let ph = cx.text().shape(&self.placeholder, st.font, st.font_size, st.placeholder);
                scene.draw_text_line(&ph, Point::new(inner.x, inner.y), lh);
            }
            (0.0, cx.text().shape(BULLET, st.font, st.font_size, st.text).height())
        } else {
            let line = cx.text().shape(&BULLET.repeat(n), st.font, st.font_size, st.text);
            // keep the end (the caret) in view
            let x0 = inner.x - (line.width() - (inner.w - 2.0)).max(0.0);
            if self.focused && self.all_selected {
                let sh = line.height().ceil() + 4.0;
                scene.fill_rect(Rect::new(x0, inner.y + (lh - sh) * 0.5, line.width(), sh), st.selection);
            }
            scene.draw_text_line(&line, Point::new(x0, inner.y), lh);
            ((x0 - inner.x) + line.width(), line.height())
        };
        if self.focused {
            let ch = height.ceil() + 2.0;
            let x = (inner.x + width).round();
            scene.fill_rect(Rect::new(x, inner.y + ((lh - ch) * 0.5).round(), 1.0, ch), st.caret);
            cx.set_ime_cursor_area(Rect::new(x, inner.y, 1.0, lh));
        }
        scene.pop_clip();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_gfx::{Modifiers, Painted, Rect, Scene, Size, TextConfig};

    fn cx() -> Cx {
        Cx::offscreen(TextConfig::default(), Size::new(800.0, 600.0), 1.0)
    }

    fn key(input: &mut SecretInput, cx: &mut Cx, key: Key, mods: Modifiers) -> TextInputResponse {
        input.event(&Event::KeyDown { key, mods, text: None, repeat: false }, cx)
    }

    /// One real keypress per character, as a keyboard delivers it: `KeyDown` with its text,
    /// the key lowercased and Shift held for a capital (`Event::TextInput` is an IME commit).
    fn press(input: &mut SecretInput, cx: &mut Cx, c: char) -> TextInputResponse {
        let key = if c == ' ' { Key::Space } else { Key::Char(c.to_ascii_lowercase()) };
        let mods = if c.is_ascii_uppercase() { Modifiers::SHIFT } else { Modifiers::NONE };
        input.event(&Event::KeyDown { key, mods, text: Some(c.to_string()), repeat: false }, cx)
    }

    fn typed(s: &str, cx: &mut Cx) -> SecretInput {
        let mut input = SecretInput::new();
        input.set_focused(true);
        for c in s.chars() {
            press(&mut input, cx, c);
        }
        input
    }

    #[test]
    fn every_typed_key_appends() {
        let mut cx = cx();
        let all = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789 -_=+[]{};:'\",.<>/?`~!@#$%^&*()|";
        let mut input = SecretInput::new();
        input.set_focused(true);
        for c in all.chars() {
            let r = press(&mut input, &mut cx, c);
            assert!(r.handled && r.changed, "{c:?} was not typed");
        }
        assert_eq!(input.take().expose(), all);
        let mut input = typed("correct horse battery staple", &mut cx);
        assert_eq!(input.take().expose(), "correct horse battery staple");
        // an IME commit appends too
        let mut input = typed("ab", &mut cx);
        input.event(&Event::TextInput("世界".into()), &mut cx);
        assert_eq!(input.take().expose(), "ab世界");
    }

    #[test]
    fn typing_backspace_and_clear() {
        let mut cx = cx();
        let mut input = typed("abc", &mut cx);
        assert_eq!(input.len(), 3);
        let r = key(&mut input, &mut cx, Key::Backspace, Modifiers::NONE);
        assert!(r.handled && r.changed);
        assert_eq!(input.len(), 2);
        key(&mut input, &mut cx, Key::Backspace, Modifiers::CTRL);
        assert_eq!(input.len(), 0);
        assert!(input.is_empty());
        // Ctrl+A then Delete clears too; Ctrl+A then Backspace as well
        input.event(&Event::TextInput("héllo wörld".into()), &mut cx);
        assert_eq!(input.len(), 11, "characters, not bytes");
        key(&mut input, &mut cx, Key::Char('a'), Modifiers::CTRL);
        key(&mut input, &mut cx, Key::Delete, Modifiers::NONE);
        assert!(input.is_empty());
        input.event(&Event::TextInput("xyz".into()), &mut cx);
        key(&mut input, &mut cx, Key::Char('a'), Modifiers::CTRL);
        key(&mut input, &mut cx, Key::Backspace, Modifiers::NONE);
        assert!(input.is_empty());
        // Delete without Ctrl+A does nothing (the caret is at the end)
        input.event(&Event::TextInput("xyz".into()), &mut cx);
        key(&mut input, &mut cx, Key::Delete, Modifiers::NONE);
        assert_eq!(input.len(), 3);
        // arrows, Ctrl+Z and IME preedit change nothing
        key(&mut input, &mut cx, Key::Left, Modifiers::NONE);
        key(&mut input, &mut cx, Key::Char('z'), Modifiers::CTRL);
        input.event(&Event::ImePreedit { text: "zz".into(), cursor: None }, &mut cx);
        key(&mut input, &mut cx, Key::Backspace, Modifiers::NONE);
        assert_eq!(input.take().expose(), "xy", "the caret stayed at the end");
        // Enter and Escape
        assert!(key(&mut input, &mut cx, Key::Enter, Modifiers::NONE).submitted);
        assert!(key(&mut input, &mut cx, Key::Escape, Modifiers::NONE).cancelled);
        // an unfocused input takes no keys
        input.set_focused(false);
        input.event(&Event::TextInput("q".into()), &mut cx);
        assert!(input.is_empty());
    }

    #[test]
    fn a_paste_is_trimmed() {
        let mut input = SecretInput::new();
        input.paste("  sk-live-0123456789\r\n");
        assert_eq!(input.take().expose(), "sk-live-0123456789");
        // Ctrl+V and Shift+Insert paste the clipboard through `paste`
        let mut cx = cx();
        cx.clipboard_set("\tpass phrase \n");
        let mut input = typed("a-", &mut cx);
        key(&mut input, &mut cx, Key::Char('v'), Modifiers::CTRL);
        key(&mut input, &mut cx, Key::Insert, Modifiers::SHIFT);
        assert_eq!(input.take().expose(), "a-pass phrasepass phrase");
    }

    #[test]
    fn copy_and_cut_do_nothing() {
        let mut cx = cx();
        cx.clipboard_set("before");
        let mut input = typed("canary-0123456789", &mut cx);
        key(&mut input, &mut cx, Key::Char('a'), Modifiers::CTRL);
        key(&mut input, &mut cx, Key::Char('c'), Modifiers::CTRL);
        key(&mut input, &mut cx, Key::Char('x'), Modifiers::CTRL);
        key(&mut input, &mut cx, Key::Insert, Modifiers::CTRL);
        key(&mut input, &mut cx, Key::Delete, Modifiers::SHIFT);
        assert_eq!(cx.clipboard_get().as_deref(), Some("before"));
        assert_eq!(input.len(), 17, "cut removed nothing");
    }

    #[test]
    fn debug_and_paint_never_show_the_value() {
        let mut cx = cx();
        let mut input = typed("canary-01234", &mut cx);
        input.event(&Event::TextInput("5".into()), &mut cx);
        input.event(&Event::ImePreedit { text: "canary".into(), cursor: None }, &mut cx);
        let dbg = format!("{input:?}");
        assert!(!dbg.contains("canary"), "{dbg}");
        assert_eq!(dbg, "SecretInput(13 characters)");
        let mut scene = Scene::new(Size::new(800.0, 600.0), 1.0);
        input.paint(&mut scene, &mut cx, Rect::new(10.0, 10.0, 300.0, 30.0));
        let texts: Vec<String> = scene
            .inspect()
            .into_iter()
            .filter_map(|p| match p {
                Painted::Text { text, .. } => Some(text),
                _ => None,
            })
            .collect();
        assert!(texts.iter().all(|t| !t.contains("canary") && !t.contains('0')), "{texts:?}");
        assert_eq!(texts, vec!["•".repeat(13)]);
    }

    #[test]
    fn take_empties_the_field() {
        let mut cx = cx();
        let mut input = typed("sk-0123456789", &mut cx);
        let v = input.take();
        assert_eq!(v.expose(), "sk-0123456789");
        assert!(input.is_empty());
        assert_eq!(input.len(), 0);
        assert_eq!(input.take().expose(), "", "a second take is empty");
        // wipe empties too
        input.paste("abcdefgh");
        input.wipe();
        assert!(input.is_empty());
    }
}
