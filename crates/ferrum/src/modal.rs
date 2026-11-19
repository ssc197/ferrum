//! A simple modal dialog (e.g. Save / Don't Save / Cancel). Blocks other input.
//!
//! **Safe by construction.** Every button except the cancel button is *dangerous* unless
//! the dialog declares it safe ([`Modal::safe`] / [`Modal::safe_default`]); a dangerous
//! button can further be declared *irreversible* ([`Modal::irreversible`]: trusting a
//! folder, deleting permanently, discarding changes, Don't Save, overwriting, server edits
//! outside the workspace). The button focused when the dialog appears (the *default*) is the
//! cancel button unless a safe button is declared the default. Input rules, enforced here
//! for every dialog:
//! * **Input guard**: every key and mouse event is ignored for [`INPUT_GUARD`] after the
//!   dialog became the front dialog (shown, or advanced from the queue) — keys typed into
//!   the editor as a dialog pops up cannot answer it. The guard runs on the workbench's
//!   monotonic clock (`Workbench::clock`), which the scripted harness advances explicitly.
//!   One exception: a dialog the user's own command raised in the same input event (not a
//!   background one) takes a plain Enter inside the guard on its SAFE default button
//!   (Ctrl+W, Enter saves); a swallowed Tab / arrow / click before that Enter cancels it.
//! * Window focus returning restarts the guard (`Workbench` calls [`Modal::became_front`]).
//! * Key repeat (a held key) never activates a button or moves focus.
//! * Escape chooses the cancel button.
//! * Enter activates the focused button. A dangerous (or irreversible) button only after
//!   the user moved focus to it (Tab / Shift+Tab / arrow keys) after the guard. Arrow keys
//!   stop at the ends (no wrap); Tab / Shift+Tab cycle.
//! * A dialog raised by a background event (not by the user's own input event; also every
//!   dialog advanced from the queue) takes Enter after the guard on a SAFE focused button
//!   (the highlighted default: Don't Trust, Keep My Changes, Cancel); a dangerous button
//!   still needs the focus move.
//! * Mouse: a button is activated by press AND release on that same button, the press made
//!   after the guard (a double-click's second press on a dialog that just appeared under
//!   the pointer does nothing).
//! * Space and printable keys never activate anything; text typed while a dialog is up
//!   is discarded (the dialog consumes every event).
//! * Painting: the FOCUSED button carries the filled primary style and a 2 px focus ring;
//!   every other button (the default included, once focus left it) is secondary.

use crate::theme::UiTheme;
use crate::workbench::{Metrics, Workbench};
use ferrum_gfx::{Cx, Event, FontId, Key, MouseButton, Point, Rect, RectStyle, Scene};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub type ModalCallback = Box<dyn FnOnce(&mut Workbench, &mut Cx, usize)>;

/// How long a dialog ignores all input after it became the front dialog.
pub const INPUT_GUARD: Duration = Duration::from_millis(400);

pub struct Modal {
    pub message: String,
    pub detail: String,
    pub buttons: Vec<String>,
    /// Index of the button chosen by Escape (always safe).
    pub cancel: usize,
    /// The focused button (initially [`Modal::default`]).
    pub selected: usize,
    /// The button focused when the dialog appears (always a safe one).
    pub default: usize,
    /// Per button: needs an explicit focus move + Enter, or a click.
    pub dangerous: Vec<bool>,
    /// Per button: irreversible (implies dangerous).
    pub irreversible: Vec<bool>,
    /// Raised by a background event (or advanced from the queue), not by the user's own
    /// input event: Enter needs a focus move after the guard first.
    pub background: bool,
    /// Clock time (`Workbench::clock`) the dialog became the front dialog.
    shown_at: Option<Duration>,
    /// The user moved focus with the keyboard after the guard elapsed.
    focus_moved: bool,
    /// A key / press the guard swallowed since the dialog became the front dialog (other
    /// than a plain Enter): the user was navigating, so a later Enter inside the guard is
    /// no longer accepted as "the default button".
    guard_swallowed: bool,
    /// The button the left mouse button was pressed on (after the guard).
    pressed: Option<usize>,
    /// The document this dialog is about: a queued dialog whose document was closed
    /// meanwhile is dropped (its callback runs with the cancel choice).
    pub doc: Option<crate::docs::DocId>,
    /// The folder this dialog is about: dropped (without running its callback) when
    /// another folder is opened.
    pub folder: Option<crate::host::HostPath>,
    on_result: Option<ModalCallback>,
    hits: Vec<(Rect, usize)>,
    pub hover: Option<usize>,
}

pub enum ModalOutcome {
    None,
    Chosen(usize),
}

impl Modal {
    /// A dialog whose `cancel` button is the default and every other button dangerous;
    /// declare safe buttons with [`Modal::safe`] / [`Modal::safe_default`].
    pub fn new(
        message: &str,
        detail: &str,
        buttons: &[&str],
        cancel: usize,
        on_result: impl FnOnce(&mut Workbench, &mut Cx, usize) + 'static,
    ) -> Modal {
        let n = buttons.len();
        let cancel = cancel.min(n.saturating_sub(1));
        Modal {
            message: message.to_string(),
            detail: detail.to_string(),
            buttons: buttons.iter().map(|s| s.to_string()).collect(),
            cancel,
            selected: cancel,
            default: cancel,
            dangerous: (0..n).map(|i| i != cancel).collect(),
            irreversible: vec![false; n],
            background: false,
            shown_at: None,
            focus_moved: false,
            guard_swallowed: false,
            pressed: None,
            doc: None,
            folder: None,
            on_result: Some(Box::new(on_result)),
            hits: Vec::new(),
            hover: None,
        }
    }

    /// Declare button `i` safe (not destructive): Enter may activate it without a focus move.
    pub fn safe(mut self, i: usize) -> Modal {
        if let Some(d) = self.dangerous.get_mut(i) {
            *d = false;
        }
        if let Some(d) = self.irreversible.get_mut(i) {
            *d = false;
        }
        self
    }

    /// Declare button `i` safe and make it the default (focused when the dialog appears).
    pub fn safe_default(mut self, i: usize) -> Modal {
        if i < self.buttons.len() {
            self = self.safe(i);
            self.default = i;
            self.selected = i;
        }
        self
    }

    /// Declare button `i` irreversible (it is dangerous too; never the cancel button).
    pub fn irreversible(mut self, i: usize) -> Modal {
        if i < self.buttons.len() && i != self.cancel {
            self.irreversible[i] = true;
            self.dangerous[i] = true;
            if self.default == i {
                self.default = self.cancel;
                self.selected = self.cancel;
            }
        }
        self
    }

    /// Tie the dialog to a document (dropped from the queue when the document closes).
    pub fn for_doc(mut self, doc: crate::docs::DocId) -> Modal {
        self.doc = Some(doc);
        self
    }

    /// Tie the dialog to the open folder `root` (dropped when another folder opens).
    pub fn for_folder(mut self, root: impl Into<crate::host::HostPath>) -> Modal {
        self.folder = Some(root.into());
        self
    }

    pub fn is_dangerous(&self, i: usize) -> bool {
        self.dangerous.get(i).copied().unwrap_or(true)
    }

    pub fn is_irreversible(&self, i: usize) -> bool {
        self.irreversible.get(i).copied().unwrap_or(false)
    }

    pub fn take_callback(&mut self) -> Option<ModalCallback> {
        self.on_result.take()
    }

    /// The dialog became the front dialog at clock time `now` (shown or advanced from the
    /// queue): the input guard starts, earlier focus moves / presses are forgotten.
    pub fn became_front(&mut self, now: Duration) {
        self.shown_at = Some(now);
        self.focus_moved = false;
        self.guard_swallowed = false;
        self.pressed = None;
        // The button Enter hits first is always a safe one (the builders keep it so; this
        // is the last line of defence for a hand-built dialog).
        if self.is_dangerous(self.default) {
            self.default = self.cancel;
        }
        self.selected = self.default;
    }

    /// Input is still ignored at clock time `now`.
    pub fn guarded(&self, now: Duration) -> bool {
        match self.shown_at {
            Some(t) => now < t + INPUT_GUARD,
            None => true,
        }
    }

    /// Handle one event at clock time `now` (see the module docs for the rules).
    pub fn event(&mut self, ev: &Event, now: Duration) -> ModalOutcome {
        if self.guarded(now) {
            // Everything is ignored (and a press started now never completes a click),
            // with ONE exception: a plain Enter on a dialog the user's own command raised
            // in the same input event (Ctrl+W, Enter) takes the SAFE default button. Focus
            // moves and clicks stay ignored, so a dangerous button is unreachable here; a
            // swallowed Tab / arrow / click before the Enter cancels the exception (the
            // user was heading elsewhere).
            self.pressed = None;
            match ev {
                Event::KeyDown { key: Key::Enter, mods, repeat: false, .. }
                    if !mods.ctrl && !mods.alt && !mods.meta && !self.background && !self.guard_swallowed && !self.is_dangerous(self.default) =>
                {
                    return ModalOutcome::Chosen(self.default);
                }
                Event::KeyDown { key, repeat: false, .. } if !key.is_modifier() && *key != Key::Enter => self.guard_swallowed = true,
                Event::MouseDown { .. } => self.guard_swallowed = true,
                _ => {}
            }
            return ModalOutcome::None;
        }
        match ev {
            Event::KeyDown { repeat: true, .. } => {}
            Event::KeyDown { key, mods, .. } => match key {
                Key::Escape => return ModalOutcome::Chosen(self.cancel),
                Key::Enter if !mods.ctrl && !mods.alt && !mods.meta => {
                    // A dangerous button is never what Enter hits first: it needs a
                    // deliberate focus move (the default is always safe). That holds for
                    // background dialogs too: Enter on a SAFE button (the default, or one
                    // focused by the user) is accepted, so the highlighted choice answers.
                    if !self.is_dangerous(self.selected) || self.focus_moved {
                        return ModalOutcome::Chosen(self.selected);
                    }
                }
                Key::Tab if !mods.shift => {
                    self.selected = (self.selected + 1) % self.buttons.len().max(1);
                    self.focus_moved = true;
                }
                Key::Tab => {
                    let n = self.buttons.len().max(1);
                    self.selected = (self.selected + n - 1) % n;
                    self.focus_moved = true;
                }
                // Arrow keys stop at the ends (no wrap from the safe rightmost button to
                // the dangerous leftmost one: "Right, Enter" must not trust a folder).
                Key::Right => {
                    let to = (self.selected + 1).min(self.buttons.len().saturating_sub(1));
                    self.focus_moved |= to != self.selected;
                    self.selected = to;
                }
                Key::Left => {
                    let to = self.selected.saturating_sub(1);
                    self.focus_moved |= to != self.selected;
                    self.selected = to;
                }
                // Space, printable keys and everything else: ignored (discarded).
                _ => {}
            },
            Event::MouseMove { pos, .. } => {
                self.hover = self.hit(*pos);
            }
            Event::MouseDown { button: MouseButton::Left, pos, .. } => {
                self.pressed = self.hit(*pos);
            }
            Event::MouseUp { button: MouseButton::Left, pos, .. } => {
                let pressed = self.pressed.take();
                if let Some(i) = self.hit(*pos)
                    && pressed == Some(i)
                {
                    return ModalOutcome::Chosen(i);
                }
            }
            _ => {}
        }
        ModalOutcome::None
    }

    /// Painted button rectangles `[x, y, w, h]` by button index (for scripted tests).
    pub fn button_rects(&self) -> Vec<[f32; 4]> {
        let mut v: Vec<(usize, [f32; 4])> = self.hits.iter().map(|(r, i)| (*i, [r.x, r.y, r.w, r.h])).collect();
        v.sort_by_key(|(i, _)| *i);
        v.into_iter().map(|(_, r)| r).collect()
    }

    fn hit(&self, pos: Point) -> Option<usize> {
        self.hits.iter().find(|(r, _)| r.contains(pos)).map(|(_, i)| *i)
    }

    pub fn paint(&mut self, scene: &mut Scene, cx: &mut Cx, area: Rect, th: &UiTheme, m: &Metrics) {
        self.hits.clear();
        scene.push_layer();
        scene.fill_rect(area, ferrum_gfx::Color::rgba(0x0000004d));
        let w = m.px(520.0).min(area.w - m.px(40.0));
        let msg = cx.text().shape(&self.message, FontId::UI, m.ui + 1.0, th.fg);
        // Word-wrap the detail to the text column.
        let text_w = w - m.px(64.0) - m.px(16.0);
        let lines = wrap_detail(&self.detail, text_w, |t| cx.text().shape(t, FontId::UI, m.ui, th.desc_fg).width());
        let lh = m.px(20.0);
        let h = m.px(130.0) + lh * lines.len().saturating_sub(1) as f32;
        let r = Rect::new(
            area.x + (area.w - w) * 0.5,
            area.y + (area.h * 0.3 - h * 0.5).max(m.px(40.0)),
            w,
            h,
        );
        scene.shadow_rounded(r.translate(Point::new(0.0, 4.0)), 6.0, m.px(18.0), th.shadow);
        scene.rect(
            r,
            RectStyle {
                fill: th.widget_bg,
                border_color: th.widget_border,
                border_width: 1.0,
                radius: 6.0,
            },
        );
        // Warning glyph.
        let is = m.px(28.0);
        crate::icons::draw(
            scene,
            crate::icons::Icon::Warning,
            Rect::new(r.x + m.px(20.0), r.y + m.px(22.0), is, is),
            th.warning_icon,
        );
        let tx = r.x + m.px(64.0);
        scene.push_clip(Rect::new(tx, r.y, r.right() - tx - m.px(12.0), r.h));
        scene.draw_text_line(&msg, Point::new(tx, r.y + m.px(18.0)), m.px(24.0));
        for (i, l) in lines.iter().enumerate() {
            let det = cx.text().shape(l, FontId::UI, m.ui, th.desc_fg);
            scene.draw_text_line(&det, Point::new(tx, r.y + m.px(46.0) + lh * i as f32), lh);
        }
        scene.pop_clip();
        let bh = m.px(28.0);
        let mut bx = r.right() - m.px(16.0);
        let by = r.bottom() - bh - m.px(16.0);
        for i in (0..self.buttons.len()).rev() {
            let l = cx.text().shape(&self.buttons[i], FontId::UI, m.ui, th.button_fg);
            let bw = (l.width() + m.px(28.0)).max(m.px(80.0));
            bx -= bw;
            let b = Rect::new(bx, by, bw, bh);
            // The FOCUSED button carries the primary (filled) style and a focus ring; every
            // other button is secondary, so the style always shows what Enter would do.
            let focused = i == self.selected;
            let (bg, fg) = if focused {
                (th.button_bg, th.button_fg)
            } else {
                (th.button_secondary_bg, th.button_secondary_fg)
            };
            let bg = if self.hover == Some(i) { bg.lerp(ferrum_gfx::Color::WHITE, 0.08) } else { bg };
            if focused {
                // 2 px ring, 2 px outside the button.
                scene.rect(
                    Rect::new(b.x - m.px(3.0), b.y - m.px(3.0), b.w + m.px(6.0), b.h + m.px(6.0)),
                    RectStyle { fill: ferrum_gfx::Color::TRANSPARENT, border_color: th.focus_border, border_width: m.px(2.0), radius: 5.0 },
                );
            }
            scene.rect(
                b,
                RectStyle {
                    fill: bg,
                    border_color: if focused { th.button_fg.fade(0.6) } else { th.widget_border },
                    border_width: 1.0,
                    radius: 3.0,
                },
            );
            let l = cx.text().shape(&self.buttons[i], FontId::UI, m.ui, fg);
            scene.draw_text_line(&l, Point::new(b.x + (b.w - l.width()) * 0.5, b.y), b.h);
            self.hits.push((b, i));
            bx -= m.px(8.0);
        }
        scene.pop_layer();
    }
}

/// Word-wrap `detail` to `width` (measured by `measure`). Paragraphs (`\n`) each wrap on
/// their own (path lists are one path per line); a token wider than the column (a long
/// path without spaces) is broken into pieces that fit, so no text is ever clipped.
pub fn wrap_detail(detail: &str, width: f32, mut measure: impl FnMut(&str) -> f32) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for para in detail.split('\n') {
        let mut line = String::new();
        for word in para.split_whitespace() {
            let cand = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
            if measure(&cand) <= width {
                line = cand;
            } else if measure(word) <= width {
                lines.push(std::mem::take(&mut line));
                line = word.to_string();
            } else {
                // A token wider than the column: fill the rest of the current line, then
                // continue on new lines, character by character.
                let mut cur = if line.is_empty() { String::new() } else { format!("{line} ") };
                let mut tok = 0usize;
                for ch in word.chars() {
                    cur.push(ch);
                    tok += 1;
                    if measure(&cur) > width {
                        cur.pop();
                        if tok == 1 {
                            // Not even one character fits after the text already there.
                            if !cur.trim().is_empty() {
                                lines.push(cur.trim_end().to_string());
                            }
                            cur = ch.to_string();
                        } else {
                            lines.push(std::mem::take(&mut cur));
                            cur.push(ch);
                        }
                        tok = 1;
                    }
                }
                line = cur;
            }
        }
        if !line.is_empty() {
            lines.push(line);
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_gfx::Modifiers;

    /// Clock time well after the guard of a dialog shown at 0.
    const LATER: Duration = Duration::from_millis(1000);

    fn key(k: Key) -> Event {
        Event::KeyDown { key: k, mods: Modifiers::NONE, text: None, repeat: false }
    }

    fn shown(m: Modal) -> Modal {
        let mut m = m;
        m.became_front(Duration::ZERO);
        m
    }

    fn chosen_at(m: &mut Modal, ev: Event, now: Duration) -> Option<usize> {
        match m.event(&ev, now) {
            ModalOutcome::Chosen(i) => Some(i),
            ModalOutcome::None => None,
        }
    }

    fn chosen(m: &mut Modal, ev: Event) -> Option<usize> {
        chosen_at(m, ev, LATER)
    }

    /// The widget property behind the dialogs: a dangerous button is never the default,
    /// Space / printable keys never choose anything, Enter on a dangerous button needs a
    /// deliberate focus move first, Escape is always the cancel button.
    #[test]
    fn dangerous_buttons_need_a_deliberate_focus_move() {
        let mut m = shown(Modal::new("Delete?", "", &["Delete Permanently", "Cancel"], 1, |_, _, _| {}));
        assert_eq!((m.default, m.selected), (1, 1));
        assert!(m.is_dangerous(0) && !m.is_dangerous(1));
        for k in [Key::Space, Key::Char('h'), Key::Char('y'), Key::Char(' '), Key::Backspace] {
            assert_eq!(chosen(&mut m, key(k)), None, "{k:?}");
        }
        assert_eq!(chosen(&mut m, Event::TextInput("yes ".into())), None);
        // Enter hits the safe default.
        assert_eq!(chosen(&mut m, key(Key::Enter)), Some(1));
        // Tab to the dangerous button, then Enter: deliberate.
        let mut m = shown(Modal::new("Delete?", "", &["Delete Permanently", "Cancel"], 1, |_, _, _| {}));
        assert_eq!(chosen(&mut m, key(Key::Tab)), None);
        assert_eq!(m.selected, 0);
        assert_eq!(chosen(&mut m, key(Key::Space)), None, "Space never activates");
        assert_eq!(chosen(&mut m, key(Key::Enter)), Some(0));
        // Escape: cancel, from anywhere.
        let mut m = shown(Modal::new("Delete?", "", &["Delete Permanently", "Cancel"], 1, |_, _, _| {}));
        chosen(&mut m, key(Key::Left));
        assert_eq!(chosen(&mut m, key(Key::Escape)), Some(1));
    }

    #[test]
    fn a_declared_safe_default_is_focused_and_enter_takes_it() {
        let mut m = shown(Modal::new("Save?", "", &["Save", "Don't Save", "Cancel"], 2, |_, _, _| {}).safe_default(0));
        assert_eq!((m.default, m.selected), (0, 0));
        assert!(!m.is_dangerous(0) && m.is_dangerous(1) && !m.is_dangerous(2));
        assert_eq!(chosen(&mut m, key(Key::Space)), None);
        assert_eq!(chosen(&mut m, key(Key::Enter)), Some(0));
        // "Don't Save" (discards changes) after a focus move only.
        let mut m = shown(Modal::new("Save?", "", &["Save", "Don't Save", "Cancel"], 2, |_, _, _| {}).safe_default(0));
        chosen(&mut m, key(Key::Tab));
        assert_eq!(m.selected, 1);
        assert_eq!(chosen(&mut m, key(Key::Enter)), Some(1));
        // A safe non-default button (Compare) needs no special care.
        let mut m = shown(Modal::new("Changed", "", &["Overwrite", "Compare", "Cancel"], 2, |_, _, _| {}).safe(1));
        assert_eq!(m.selected, 2);
        chosen(&mut m, key(Key::Left));
        assert_eq!(chosen(&mut m, key(Key::Enter)), Some(1));
        // A modified Enter (ctrl+enter) does nothing.
        let mut m = shown(Modal::new("x", "", &["Go", "Cancel"], 1, |_, _, _| {}));
        let ev = Event::KeyDown { key: Key::Enter, mods: Modifiers::CTRL, text: None, repeat: false };
        assert_eq!(chosen(&mut m, ev), None);
    }

    /// Every key / mouse event in the first INPUT_GUARD after the
    /// dialog became the front dialog is ignored — the "Tab fn x() {} Enter" typed as a
    /// dialog pops up, "Right Enter" on the trust prompt, a stray Tab + Enter on the close
    /// prompt. Afterwards the normal rules apply (focus moves made in the guard are gone).
    #[test]
    fn input_guard_ignores_everything_right_after_the_dialog_appears() {
        let guard_end = INPUT_GUARD;
        let just_before = guard_end - Duration::from_millis(1);
        for (buttons, cancel, safe_default) in
            [(vec!["Trust Folder", "Don't Trust"], 1, None), (vec!["Save", "Don't Save", "Cancel"], 2, Some(0)), (vec!["Reload", "Keep Mine"], 1, None)]
        {
            let mk = || {
                let m = Modal::new("q", "", &buttons, cancel, |_, _, _| {});
                shown(match safe_default {
                    Some(i) => m.safe_default(i),
                    None => m,
                })
            };
            let mut m = mk();
            let default = m.selected;
            for t in [0, 10, 200, just_before.as_millis() as u64] {
                let t = Duration::from_millis(t);
                for ev in [key(Key::Tab), key(Key::Right), key(Key::Left), key(Key::Char('f')), key(Key::Enter), key(Key::Escape)] {
                    assert_eq!(chosen_at(&mut m, ev, t), None, "{buttons:?} at {t:?}");
                }
                assert_eq!(m.selected, default, "no focus move inside the guard");
            }
            // After the guard: Enter takes the (safe) default; a dangerous button needs a
            // focus move made after the guard.
            let mut m = mk();
            chosen_at(&mut m, key(Key::Tab), just_before);
            assert_eq!(chosen_at(&mut m, key(Key::Enter), guard_end), Some(default));
        }
        // Mouse: a click inside the guard does nothing; a press inside the guard released
        // after it does nothing either.
        let mut m = shown(Modal::new("q", "", &["Go", "Cancel"], 1, |_, _, _| {}));
        let r = Rect::new(10.0, 10.0, 50.0, 20.0);
        m.hits = vec![(r, 0)];
        let at = Point::new(20.0, 20.0);
        let down = Event::MouseDown { button: MouseButton::Left, pos: at, click_count: 2, mods: Modifiers::NONE };
        let up = Event::MouseUp { button: MouseButton::Left, pos: at, mods: Modifiers::NONE };
        assert_eq!(chosen_at(&mut m, down.clone(), Duration::from_millis(50)), None);
        assert_eq!(chosen_at(&mut m, up.clone(), LATER), None, "press inside the guard");
        // Press + release after the guard on the same button: a click.
        assert_eq!(chosen_at(&mut m, down.clone(), LATER), None, "activation is on release");
        assert_eq!(chosen_at(&mut m, up.clone(), LATER), Some(0));
        // Press on the button, release elsewhere: nothing.
        let mut m = shown(Modal::new("q", "", &["Go", "Cancel"], 1, |_, _, _| {}));
        m.hits = vec![(r, 0)];
        chosen_at(&mut m, down, LATER);
        assert_eq!(chosen_at(&mut m, Event::MouseUp { button: MouseButton::Left, pos: Point::new(300.0, 300.0), mods: Modifiers::NONE }, LATER), None);
        // Queue advance restarts the guard (and makes the dialog a background one, as
        // `Workbench::set_front_modal` does: no fast Enter).
        let mut m = shown(Modal::new("q", "", &["Go", "Cancel"], 1, |_, _, _| {}));
        m.background = true;
        m.became_front(LATER);
        assert_eq!(chosen_at(&mut m, key(Key::Enter), LATER + Duration::from_millis(100)), None);
        assert_eq!(chosen_at(&mut m, key(Key::Enter), LATER + INPUT_GUARD), Some(1));
    }

    fn at(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    /// A dialog raised by the user's own command takes a fast Enter on its SAFE
    /// default inside the guard; Tab / arrows / clicks stay ignored, a swallowed navigation
    /// key cancels the exception, so no dangerous button is reachable in the guard.
    #[test]
    fn fast_enter_on_a_user_raised_dialog_takes_only_the_safe_default() {
        let mk = || shown(Modal::new("Save?", "", &["Save", "Don't Save", "Cancel"], 2, |_, _, _| {}).safe_default(0).irreversible(1));
        let mut m = mk();
        assert_eq!(chosen_at(&mut m, key(Key::Enter), at(10)), Some(0), "Ctrl+W, Enter saves");
        // Tab then Enter inside the guard: nothing.
        let mut m = mk();
        assert_eq!(chosen_at(&mut m, key(Key::Tab), at(10)), None);
        assert_eq!(chosen_at(&mut m, key(Key::Enter), at(20)), None);
        assert_eq!(m.selected, 0, "no focus move inside the guard");
        // Arrows, a click, printable keys: same.
        for ev in [key(Key::Right), key(Key::Left), key(Key::Char('d')), Event::MouseDown { button: MouseButton::Left, pos: Point::new(1.0, 1.0), click_count: 1, mods: Modifiers::NONE }] {
            let mut m = mk();
            assert_eq!(chosen_at(&mut m, ev, at(10)), None);
            assert_eq!(chosen_at(&mut m, key(Key::Enter), at(20)), None);
        }
        // A bare modifier key (Ctrl released) does not cancel it; key repeat never accepts.
        let mut m = mk();
        assert_eq!(chosen_at(&mut m, key(Key::Control), at(5)), None);
        let rep = Event::KeyDown { key: Key::Enter, mods: Modifiers::NONE, text: None, repeat: true };
        assert_eq!(chosen_at(&mut m, rep, at(10)), None);
        assert_eq!(chosen_at(&mut m, key(Key::Enter), at(20)), Some(0));
        // Escape inside the guard is still ignored.
        let mut m = mk();
        assert_eq!(chosen_at(&mut m, key(Key::Escape), at(10)), None);
        // A background dialog ignores an immediate Enter.
        let mut m = mk();
        m.background = true;
        assert_eq!(chosen_at(&mut m, key(Key::Enter), at(10)), None);
        // A restarted guard (focus returned) keeps the same rules for the new window.
        let mut m = mk();
        m.became_front(at(1000));
        assert_eq!(chosen_at(&mut m, key(Key::Tab), at(1100)), None);
        assert_eq!(chosen_at(&mut m, key(Key::Enter), at(1200)), None);
        // A dialog whose default is dangerous by construction is repaired to the cancel button.
        let mut m = Modal::new("q", "", &["Go", "Cancel"], 1, |_, _, _| {});
        m.default = 0;
        m.became_front(Duration::ZERO);
        assert_eq!((m.default, m.selected), (1, 1));
    }

    /// Arrows stop at the ends; Tab / Shift+Tab cycle.
    #[test]
    fn arrows_do_not_wrap_but_tab_cycles() {
        let mk = || shown(Modal::new("Trust?", "", &["Trust Folder", "Don't Trust"], 1, |_, _, _| {}).irreversible(0));
        let mut m = mk();
        assert_eq!(chosen(&mut m, key(Key::Right)), None);
        assert_eq!(m.selected, 1, "Right on the rightmost button stays");
        assert_eq!(chosen(&mut m, key(Key::Enter)), Some(1), "Right, Enter picks Don't Trust");
        let mut m = mk();
        chosen(&mut m, key(Key::Left));
        assert_eq!(m.selected, 0);
        chosen(&mut m, key(Key::Left));
        assert_eq!(m.selected, 0, "Left on the leftmost button stays");
        let mut m = mk();
        chosen(&mut m, key(Key::Tab));
        assert_eq!(m.selected, 0, "Tab wraps");
        chosen(&mut m, Event::KeyDown { key: Key::Tab, mods: Modifiers::SHIFT, text: None, repeat: false });
        assert_eq!(m.selected, 1, "Shift+Tab wraps back");
    }

    /// Review ce_l: a long token without spaces is broken, never clipped.
    #[test]
    fn long_tokens_wrap_without_losing_text() {
        let measure = |t: &str| t.chars().count() as f32 * 8.0;
        let path = format!("/home/user/{}/file.rs", "very-long-directory-name/".repeat(6));
        let detail = format!("'{path}' will change.\nsecond paragraph here");
        let lines = wrap_detail(&detail, 200.0, measure);
        assert!(lines.iter().all(|l| measure(l) <= 200.0), "{lines:?}");
        let joined: String = lines.iter().take(lines.len() - 1).flat_map(|l| l.chars()).filter(|c| !c.is_whitespace()).collect();
        let want: String = format!("'{path}'willchange.secondparagraphhere").chars().filter(|c| !c.is_whitespace()).collect();
        assert_eq!(format!("{joined}{}", lines.last().unwrap().replace(' ', "")), want, "every character survives");
        assert!(lines.len() > 5);
        assert_eq!(wrap_detail("a b c", 200.0, measure), vec!["a b c".to_string()]);
        assert_eq!(wrap_detail("", 200.0, measure), Vec::<String>::new());
    }

    /// The button a bare Enter reaches (no focus move) is safe in every dialog
    /// the builders can produce.
    #[test]
    fn the_enter_default_is_never_dangerous() {
        for n in 1..=4usize {
            let names: Vec<String> = (0..n).map(|i| format!("b{i}")).collect();
            let refs: Vec<&str> = names.iter().map(String::as_str).collect();
            for cancel in 0..n {
                for choice in 0..=n {
                    for irr in 0..=n {
                        let mut m = Modal::new("q", "", &refs, cancel, |_, _, _| {});
                        if choice < n {
                            m = m.safe_default(choice);
                        }
                        if irr < n {
                            m = m.irreversible(irr);
                        }
                        for bg in [false, true] {
                            m.background = bg;
                            m.became_front(Duration::ZERO);
                            assert!(!m.is_dangerous(m.selected), "n={n} cancel={cancel} safe_default={choice} irreversible={irr}");
                            assert_eq!(m.selected, m.default);
                            assert!(!m.is_irreversible(m.selected));
                        }
                    }
                }
            }
        }
    }

    /// Key repeat never moves focus or activates; a background dialog takes no Enter
    /// before a focus move made after the guard; irreversible buttons are never default.
    #[test]
    fn repeats_background_dialogs_and_irreversible_buttons() {
        let rep = |k: Key| Event::KeyDown { key: k, mods: Modifiers::NONE, text: None, repeat: true };
        let mut m = shown(Modal::new("q", "", &["Delete Permanently", "Cancel"], 1, |_, _, _| {}).irreversible(0));
        assert!(m.is_irreversible(0) && m.is_dangerous(0) && m.selected == 1);
        assert_eq!(chosen(&mut m, rep(Key::Tab)), None);
        assert_eq!(m.selected, 1, "a held Tab does not move focus");
        assert_eq!(chosen(&mut m, rep(Key::Enter)), None, "a held Enter does not activate");
        assert_eq!(chosen(&mut m, rep(Key::Escape)), None);
        chosen(&mut m, key(Key::Tab));
        assert_eq!(chosen(&mut m, rep(Key::Enter)), None);
        assert_eq!(chosen(&mut m, key(Key::Enter)), Some(0));
        // irreversible() on a default moves the default to cancel.
        let m = Modal::new("q", "", &["Save", "Don't Save", "Cancel"], 2, |_, _, _| {}).safe_default(0).irreversible(1);
        assert_eq!((m.default, m.selected), (0, 0));
        // Background: Enter on the highlighted SAFE default is accepted after the guard
        // (it selects the non-destructive choice) ...
        let mk = || {
            let mut m = shown(Modal::new("File changed on disk", "", &["Reload", "Keep Mine"], 1, |_, _, _| {}).irreversible(0));
            m.background = true;
            m
        };
        let mut m = mk();
        assert_eq!(chosen(&mut m, key(Key::Enter)), Some(1));
        // ... Right stops at the rightmost button (no wrap to the dangerous one) ...
        let mut m = mk();
        assert_eq!(chosen(&mut m, key(Key::Right)), None);
        assert_eq!(m.selected, 1);
        assert_eq!(chosen(&mut m, key(Key::Enter)), Some(1));
        // ... and the dangerous button needs a deliberate focus move first.
        let mut m = mk();
        chosen(&mut m, key(Key::Left));
        assert_eq!(m.selected, 0);
        assert_eq!(chosen(&mut m, key(Key::Enter)), Some(0));
        // Escape still cancels a background dialog after the guard.
        let mut m = shown(Modal::new("q", "", &["Reload", "Keep Mine"], 1, |_, _, _| {}));
        m.background = true;
        assert_eq!(chosen(&mut m, key(Key::Escape)), Some(1));
    }
}
