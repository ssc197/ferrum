//! Single-line text input (palette / search boxes): caret, selection, word motions,
//! clipboard, IME preedit, mouse selection, undo.

use crate::app::Cx;
use crate::geometry::{Color, Point, Rect};
use crate::input::{Event, Key, MouseButton};
use crate::scene::{RectStyle, Scene};
use crate::text::{FontId, ShapedLine, TextStyle};
use std::ops::Range;
use zeroize::Zeroize;

/// `text` shaped to fit `max_w`: cut with a trailing `\u{2026}` when it does not. (The one
/// ellipsis helper: `ferrum::view_kit::ellipsize` is this function.)
pub fn ellipsize(cx: &mut Cx, text: &str, font: FontId, fs: f32, max_w: f32, fg: Color) -> Arc<ShapedLine> {
    let full = cx.text().shape(text, font, fs, fg);
    if full.width() <= max_w {
        return full;
    }
    let chars: Vec<char> = text.chars().collect();
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let s: String = chars[..mid].iter().collect::<String>() + "\u{2026}";
        if cx.text().shape(&s, font, fs, fg).width() <= max_w {
            lo = mid
        } else {
            hi = mid - 1
        }
    }
    let s: String = chars[..lo].iter().collect::<String>() + "\u{2026}";
    cx.text().shape(&s, font, fs, fg)
}
use std::sync::Arc;

#[derive(Clone, Copy, Debug)]
pub struct TextInputStyle {
    pub font: FontId,
    pub font_size: f32,
    pub text: Color,
    pub placeholder: Color,
    pub background: Color,
    pub border: Color,
    pub focus_border: Color,
    pub selection: Color,
    pub caret: Color,
    pub radius: f32,
    pub padding: f32,
}

impl Default for TextInputStyle {
    /// VS Code dark `input.*` colors.
    fn default() -> Self {
        Self {
            font: FontId::UI,
            font_size: 13.0,
            text: Color::rgb(0xcccccc),
            placeholder: Color::rgb(0x989898),
            background: Color::rgb(0x313131),
            border: Color::rgb(0x3c3c3c),
            focus_border: Color::rgb(0x0078d4),
            selection: Color::rgba(0x264f78ff),
            caret: Color::rgb(0xaeafad),
            radius: 2.0,
            padding: 6.0,
        }
    }
}

/// What happened in [`TextInput::event`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TextInputResponse {
    /// The event was consumed.
    pub handled: bool,
    /// Text content changed.
    pub changed: bool,
    /// Enter pressed.
    pub submitted: bool,
    /// Escape pressed.
    pub cancelled: bool,
}

#[derive(Debug, Clone)]
pub struct TextInput {
    text: String,
    cursor: usize,
    anchor: usize,
    focused: bool,
    dragging: bool,
    preedit: String,
    scroll_x: f32,
    /// Bumped on every content change.
    rev: u64,
    undo: Vec<(String, usize, usize)>,
    redo: Vec<(String, usize, usize)>,
    /// Where the input was last painted (for mouse mapping).
    rect: Rect,
    line: Option<Arc<ShapedLine>>,
    pub placeholder: String,
    pub style: TextInputStyle,
}

impl Default for TextInput {
    fn default() -> Self {
        Self::new()
    }
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The start of the word before byte `i` of `text` (words, punctuation runs; the shared
/// word rule of every text control, `TextArea` included).
pub fn prev_word_in(text: &str, i: usize) -> usize {
    let mut it = text[..i].char_indices().rev().peekable();
    // Skip whitespace, then a run of word or punctuation chars.
    while let Some(&(_, c)) = it.peek() {
        if c.is_whitespace() {
            it.next();
        } else {
            break;
        }
    }
    let Some(&(_, first)) = it.peek() else {
        return 0;
    };
    let word = is_word(first);
    let mut pos = i;
    while let Some(&(o, c)) = it.peek() {
        if !c.is_whitespace() && is_word(c) == word {
            pos = o;
            it.next();
        } else {
            break;
        }
    }
    if pos == i { 0 } else { pos }
}

/// The end of the word after byte `i` of `text`.
pub fn next_word_in(text: &str, i: usize) -> usize {
    let s = &text[i..];
    let mut it = s.char_indices().peekable();
    while let Some(&(_, c)) = it.peek() {
        if c.is_whitespace() {
            it.next();
        } else {
            break;
        }
    }
    let Some(&(_, first)) = it.peek() else {
        return text.len();
    };
    let word = is_word(first);
    while let Some(&(_, c)) = it.peek() {
        if !c.is_whitespace() && is_word(c) == word {
            it.next();
        } else {
            break;
        }
    }
    it.peek().map(|&(o, _)| i + o).unwrap_or(text.len())
}

/// The word (or whitespace / punctuation run) at byte `i` of `text`; `i` is a char boundary.
pub fn word_range_in(text: &str, i: usize) -> Range<usize> {
    let c = text[i..]
        .chars()
        .next()
        .or_else(|| text[..i].chars().next_back());
    let Some(c) = c else { return 0..0 };
    let class = |ch: char| {
        if ch.is_whitespace() {
            0
        } else if is_word(ch) {
            1
        } else {
            2
        }
    };
    let k = class(c);
    let mut start = i;
    for (o, ch) in text[..i].char_indices().rev() {
        if class(ch) != k {
            break;
        }
        start = o;
    }
    let mut end = i;
    for (o, ch) in text[i..].char_indices() {
        if class(ch) != k {
            break;
        }
        end = i + o + ch.len_utf8();
    }
    start..end
}


impl TextInput {
    pub fn new() -> Self {
        Self {
            text: String::new(),
            cursor: 0,
            anchor: 0,
            focused: false,
            dragging: false,
            preedit: String::new(),
            scroll_x: 0.0,
            rev: 0,
            undo: Vec::new(),
            redo: Vec::new(),
            rect: Rect::ZERO,
            line: None,
            placeholder: String::new(),
            style: TextInputStyle::default(),
        }
    }

    pub fn with_placeholder(mut self, p: impl Into<String>) -> Self {
        self.placeholder = p.into();
        self
    }

    pub fn text(&self) -> &str {
        &self.text
    }
    /// Replace the content; caret moves to the end. Clears undo history.
    pub fn set_text(&mut self, t: impl Into<String>) {
        self.text = t.into().replace(['\n', '\r'], " ");
        self.cursor = self.text.len();
        self.anchor = self.cursor;
        self.undo.clear();
        self.redo.clear();
        self.rev += 1;
    }
    /// Empty the box and overwrite what it held where it lies: the text, every undo and redo
    /// step and the IME preedit are zeroized before they are dropped (a key or a pasted
    /// command moved out of a plain box must not stay readable in memory). Copies the
    /// allocator made earlier, when the text grew, are out of reach.
    pub fn wipe(&mut self) {
        self.text.zeroize();
        for (t, _, _) in self.undo.iter_mut().chain(self.redo.iter_mut()) {
            t.zeroize();
        }
        self.undo.clear();
        self.redo.clear();
        self.preedit.zeroize();
        self.line = None;
        self.cursor = 0;
        self.anchor = 0;
        self.scroll_x = 0.0;
        self.rev += 1;
    }
    pub fn cursor(&self) -> usize {
        self.cursor
    }
    /// Selected byte range (ordered).
    pub fn selection(&self) -> Range<usize> {
        self.cursor.min(self.anchor)..self.cursor.max(self.anchor)
    }
    pub fn selected_text(&self) -> &str {
        &self.text[self.selection()]
    }
    pub fn set_selection(&mut self, anchor: usize, cursor: usize) {
        self.anchor = self.clamp_boundary(anchor);
        self.cursor = self.clamp_boundary(cursor);
    }
    pub fn select_all(&mut self) {
        self.anchor = 0;
        self.cursor = self.text.len();
    }
    pub fn is_focused(&self) -> bool {
        self.focused
    }
    pub fn set_focused(&mut self, f: bool) {
        self.focused = f;
        if !f {
            self.dragging = false;
            self.preedit.clear();
        }
    }
    /// The rect the input occupied at the last paint.
    pub fn rect(&self) -> Rect {
        self.rect
    }

    fn clamp_boundary(&self, mut i: usize) -> usize {
        i = i.min(self.text.len());
        while !self.text.is_char_boundary(i) {
            i -= 1;
        }
        i
    }

    fn prev_char(&self, i: usize) -> usize {
        self.text[..i]
            .char_indices()
            .next_back()
            .map(|(o, _)| o)
            .unwrap_or(0)
    }
    fn next_char(&self, i: usize) -> usize {
        self.text[i..]
            .chars()
            .next()
            .map(|c| i + c.len_utf8())
            .unwrap_or(self.text.len())
    }
    fn prev_word(&self, i: usize) -> usize {
        prev_word_in(&self.text, i)
    }
    fn next_word(&self, i: usize) -> usize {
        next_word_in(&self.text, i)
    }
    fn word_at(&self, i: usize) -> Range<usize> {
        word_range_in(&self.text, self.clamp_boundary(i))
    }

    fn snapshot(&mut self) {
        self.rev += 1;
        self.undo
            .push((self.text.clone(), self.anchor, self.cursor));
        if self.undo.len() > 100 {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    // ----- editing primitives (public for tests and programmatic use) -----

    /// Replace the selection with `s` (newlines become spaces).
    pub fn insert(&mut self, s: &str) {
        let s = s.replace(['\n', '\r'], " ");
        if s.is_empty() && self.selection().is_empty() {
            return;
        }
        self.snapshot();
        let r = self.selection();
        self.text.replace_range(r.clone(), &s);
        self.cursor = r.start + s.len();
        self.anchor = self.cursor;
    }

    fn delete_range(&mut self, r: Range<usize>) -> bool {
        if r.is_empty() {
            return false;
        }
        self.snapshot();
        self.text.replace_range(r.clone(), "");
        self.cursor = r.start;
        self.anchor = r.start;
        true
    }

    pub fn backspace(&mut self, word: bool) -> bool {
        let sel = self.selection();
        if !sel.is_empty() {
            return self.delete_range(sel);
        }
        let start = if word {
            self.prev_word(self.cursor)
        } else {
            self.prev_char(self.cursor)
        };
        self.delete_range(start..self.cursor)
    }

    pub fn delete_forward(&mut self, word: bool) -> bool {
        let sel = self.selection();
        if !sel.is_empty() {
            return self.delete_range(sel);
        }
        let end = if word {
            self.next_word(self.cursor)
        } else {
            self.next_char(self.cursor)
        };
        self.delete_range(self.cursor..end)
    }

    fn move_to(&mut self, pos: usize, select: bool) {
        self.cursor = pos;
        if !select {
            self.anchor = pos;
        }
    }

    pub fn move_left(&mut self, word: bool, select: bool) {
        let sel = self.selection();
        if !select && !sel.is_empty() && !word {
            self.move_to(sel.start, false);
            return;
        }
        let p = if word {
            self.prev_word(self.cursor)
        } else {
            self.prev_char(self.cursor)
        };
        self.move_to(p, select);
    }

    pub fn move_right(&mut self, word: bool, select: bool) {
        let sel = self.selection();
        if !select && !sel.is_empty() && !word {
            self.move_to(sel.end, false);
            return;
        }
        let p = if word {
            self.next_word(self.cursor)
        } else {
            self.next_char(self.cursor)
        };
        self.move_to(p, select);
    }

    pub fn home(&mut self, select: bool) {
        self.move_to(0, select);
    }
    pub fn end(&mut self, select: bool) {
        self.move_to(self.text.len(), select);
    }

    pub fn undo(&mut self) -> bool {
        if let Some((t, a, c)) = self.undo.pop() {
            self.rev += 1;
            self.redo.push((
                std::mem::replace(&mut self.text, t),
                self.anchor,
                self.cursor,
            ));
            self.anchor = a;
            self.cursor = c;
            true
        } else {
            false
        }
    }
    pub fn redo(&mut self) -> bool {
        if let Some((t, a, c)) = self.redo.pop() {
            self.rev += 1;
            self.undo.push((
                std::mem::replace(&mut self.text, t),
                self.anchor,
                self.cursor,
            ));
            self.anchor = a;
            self.cursor = c;
            true
        } else {
            false
        }
    }

    fn index_at(&self, p: Point) -> usize {
        let x = p.x - self.rect.x - self.style.padding + self.scroll_x;
        match &self.line {
            Some(l) if !self.text.is_empty() => self.clamp_boundary(l.index_for_x(x)),
            _ => 0,
        }
    }

    /// Handle an event. Only reacts to keys while focused; a click inside focuses it,
    /// a click outside unfocuses (and is reported as not handled).
    pub fn event(&mut self, ev: &Event, cx: &mut Cx) -> TextInputResponse {
        let mut r = TextInputResponse::default();
        let rev = self.rev;
        match ev {
            Event::MouseDown {
                button: MouseButton::Left,
                pos,
                click_count,
                mods,
            } => {
                if self.rect.contains(*pos) {
                    self.focused = true;
                    let i = self.index_at(*pos);
                    match click_count {
                        2 => {
                            let w = self.word_at(i);
                            self.anchor = w.start;
                            self.cursor = w.end;
                        }
                        n if *n >= 3 => self.select_all(),
                        _ => {
                            self.move_to(i, mods.shift);
                            self.dragging = true;
                        }
                    }
                    r.handled = true;
                } else if self.focused {
                    self.set_focused(false);
                    cx.request_redraw();
                }
            }
            Event::MouseMove { pos, .. } if self.dragging => {
                let i = self.index_at(*pos);
                self.move_to(i, true);
                r.handled = true;
            }
            Event::MouseUp {
                button: MouseButton::Left,
                ..
            } if self.dragging => {
                self.dragging = false;
                r.handled = true;
            }
            Event::TextInput(s) if self.focused => {
                self.preedit.clear();
                self.insert(s);
                r.handled = true;
            }
            Event::ImePreedit { text, .. } if self.focused => {
                self.preedit = text.clone();
                r.handled = true;
            }
            Event::KeyDown {
                key, mods, text, ..
            } if self.focused => {
                let cmd = mods.cmd();
                r.handled = true;
                match key {
                    Key::Left => self.move_left(cmd, mods.shift),
                    Key::Right => self.move_right(cmd, mods.shift),
                    Key::Home => self.home(mods.shift),
                    Key::End => self.end(mods.shift),
                    Key::Backspace => {
                        self.backspace(cmd);
                    }
                    Key::Delete => {
                        self.delete_forward(cmd);
                    }
                    Key::Enter => r.submitted = true,
                    Key::Escape => r.cancelled = true,
                    Key::Char('a') if cmd => self.select_all(),
                    Key::Char('c') if cmd => {
                        if !self.selection().is_empty() {
                            cx.clipboard_set(self.selected_text().to_string());
                        }
                    }
                    Key::Char('x') if cmd => {
                        if !self.selection().is_empty() {
                            cx.clipboard_set(self.selected_text().to_string());
                            self.delete_range(self.selection());
                        }
                    }
                    Key::Char('v') if cmd => {
                        if let Some(t) = cx.clipboard_get() {
                            self.insert(&t);
                        }
                    }
                    Key::Char('z') if cmd && mods.shift => {
                        self.redo();
                    }
                    Key::Char('z') if cmd => {
                        self.undo();
                    }
                    Key::Char('y') if cmd => {
                        self.redo();
                    }
                    _ => match text {
                        Some(t) if !mods.has_command_mods() => self.insert(t),
                        _ => r.handled = key.is_modifier(),
                    },
                }
            }
            _ => {}
        }
        r.changed = self.rev != rev;
        if r.handled || r.changed {
            cx.request_redraw();
        }
        r
    }

    /// Paint into `rect` and remember it for mouse hit-testing.
    pub fn paint(&mut self, scene: &mut Scene, cx: &mut Cx, rect: Rect) {
        self.rect = rect;
        let st = self.style;
        scene.rect(
            rect,
            RectStyle {
                fill: st.background,
                border_color: if self.focused {
                    st.focus_border
                } else {
                    st.border
                },
                border_width: 1.0,
                radius: st.radius,
            },
        );
        let inner = rect.inset_xy(st.padding, 1.0);
        // Compose display text with IME preedit at the caret.
        let (display, preedit_range) = if self.preedit.is_empty() {
            (None, None)
        } else {
            let mut d = self.text.clone();
            d.insert_str(self.cursor, &self.preedit);
            (Some(d), Some(self.cursor..self.cursor + self.preedit.len()))
        };
        let shown = display.as_deref().unwrap_or(&self.text);
        let mut runs = vec![(0..shown.len(), TextStyle::color(st.text))];
        if let Some(p) = &preedit_range {
            runs = vec![
                (0..p.start, TextStyle::color(st.text)),
                (p.clone(), TextStyle::color(st.text).underline()),
                (p.end..shown.len(), TextStyle::color(st.text)),
            ];
        }
        let line = cx.text().shape_line(shown, st.font, st.font_size, &runs);
        let caret_idx = preedit_range.as_ref().map(|p| p.end).unwrap_or(self.cursor);
        let caret_x = line.x_for_index(caret_idx);
        // Keep the caret visible.
        let vis = inner.w - 2.0;
        if caret_x - self.scroll_x > vis {
            self.scroll_x = caret_x - vis;
        } else if caret_x < self.scroll_x {
            self.scroll_x = caret_x;
        }
        self.scroll_x = self.scroll_x.clamp(0.0, (line.width() - vis).max(0.0));
        scene.push_clip(inner);
        let x0 = inner.x - self.scroll_x;
        let lh = inner.h;
        if self.text.is_empty() && self.preedit.is_empty() && !self.placeholder.is_empty() {
            // cut with an ellipsis where the field is too narrow for it (never a hard clip)
            let ph = ellipsize(cx, &self.placeholder, st.font, st.font_size, inner.w.max(0.0), st.placeholder);
            scene.draw_text_line(&ph, Point::new(inner.x, inner.y), lh);
        } else {
            let sel = self.selection();
            if self.focused && !sel.is_empty() && self.preedit.is_empty() {
                let a = line.x_for_index(sel.start);
                let b = line.x_for_index(sel.end);
                let sh = line.height().ceil() + 4.0;
                scene.fill_rect(
                    Rect::new(x0 + a, inner.y + (lh - sh) * 0.5, b - a, sh),
                    st.selection,
                );
            }
            scene.draw_text_line(&line, Point::new(x0, inner.y), lh);
        }
        if self.focused {
            let ch = line.height().ceil() + 2.0;
            scene.fill_rect(
                Rect::new(
                    (x0 + caret_x).round(),
                    inner.y + ((lh - ch) * 0.5).round(),
                    1.0,
                    ch,
                ),
                st.caret,
            );
            cx.set_ime_cursor_area(Rect::new(x0 + caret_x, inner.y, 1.0, lh));
        }
        scene.pop_clip();
        self.line = Some(line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ti(s: &str) -> TextInput {
        let mut t = TextInput::new();
        t.set_text(s);
        t
    }

    #[test]
    fn insert_and_delete() {
        let mut t = ti("hello");
        t.insert(" world");
        assert_eq!(t.text(), "hello world");
        t.backspace(false);
        assert_eq!(t.text(), "hello worl");
        t.backspace(true);
        assert_eq!(t.text(), "hello ");
        t.backspace(true);
        assert_eq!(t.text(), "");
        t.backspace(false); // no-op on empty
        assert_eq!(t.cursor(), 0);
        t.insert("a\nb");
        assert_eq!(t.text(), "a b");
    }

    #[test]
    fn selection_and_motion() {
        let mut t = ti("foo bar_baz.qux");
        t.home(false);
        t.move_right(true, false);
        assert_eq!(t.cursor(), 3);
        t.move_right(true, false);
        assert_eq!(t.cursor(), 11); // "bar_baz" is one word
        t.move_right(true, false);
        assert_eq!(t.cursor(), 12); // "." punctuation run
        t.move_left(true, true);
        assert_eq!(t.selection(), 11..12);
        assert_eq!(t.selected_text(), ".");
        t.insert("::");
        assert_eq!(t.text(), "foo bar_baz::qux");
        t.select_all();
        t.move_left(false, false);
        assert_eq!(t.cursor(), 0);
        t.end(true);
        assert_eq!(t.selection(), 0..t.text().len());
        t.delete_forward(false);
        assert_eq!(t.text(), "");
    }

    #[test]
    fn unicode_boundaries() {
        let mut t = ti("añ世🙂");
        t.backspace(false);
        assert_eq!(t.text(), "añ世");
        t.move_left(false, false);
        assert_eq!(t.cursor(), "añ".len());
        t.delete_forward(false);
        assert_eq!(t.text(), "añ");
        t.set_selection(2, 100);
        assert_eq!(t.selection(), 1..3);
    }

    #[test]
    fn undo_redo() {
        let mut t = ti("");
        t.insert("a");
        t.insert("b");
        assert!(t.undo());
        assert_eq!(t.text(), "a");
        assert!(t.redo());
        assert_eq!(t.text(), "ab");
        assert!(t.undo() && t.undo());
        assert_eq!(t.text(), "");
        assert!(!t.undo());
    }

    /// `wipe` overwrites the text where it lies (a key or a pasted command moved out of a
    /// plain box must not stay in memory), and drops the undo and redo history.
    #[test]
    fn wipe_overwrites_the_text_and_drops_its_history() {
        let mut t = ti("");
        t.insert("zq7canary-wipe-me");
        t.insert("-and-more");
        assert!(t.undo() && t.redo());
        let (p, cap) = (t.text.as_ptr(), t.text.capacity());
        t.wipe();
        assert_eq!(t.text(), "");
        assert!(!t.undo() && !t.redo(), "no history to bring the text back");
        assert_eq!((t.text.as_ptr(), t.text.capacity()), (p, cap), "wiped where it lies, not replaced");
        // SAFETY: the same allocation is still owned by `t.text` (same pointer and capacity,
        // checked above), and `wipe` wrote every byte of it.
        let bytes = unsafe { std::slice::from_raw_parts(p, cap) };
        assert!(bytes.iter().all(|b| *b == 0), "the old text is overwritten");
    }

    #[test]
    fn word_select() {
        let t = ti("let foo_bar = 1;");
        assert_eq!(t.word_at(5), 4..11);
        assert_eq!(t.word_at(0), 0..3);
        assert_eq!(t.word_at(16), 15..16);
    }
}
