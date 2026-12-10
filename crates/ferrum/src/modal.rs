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
//!   is discarded (the dialog consumes every event), except into a typed-confirmation field
//!   ([`Modal::with_phrase`]): only key presses type there (no paste, no input-method text,
//!   no command), and Turn On waits for the exact phrase and its own guard after each edit.
//! * Painting: the FOCUSED button carries the filled primary style and a 2 px focus ring;
//!   every other button (the default included, once focus left it) is secondary.
//!
//! Look: a 45 % scrim; the box 440 wide (560 with Learn more
//! expanded; the summary form keeps 640 / 720), radius 14, `ferrum.surface.raised`, a 1 px
//! popup border, elevation 2, padding 20; the title in `ui.heading` (a 16 px level icon
//! before it for warnings and errors), the body in `ui.body` 8 px below; buttons 20 px
//! below the body, right-aligned, 34 high, radius 8.

use crate::theme::UiTheme;
use crate::workbench::{Metrics, UI_MEDIUM, UI_SEMIBOLD, Workbench};
use ferrum_gfx::{Cx, Event, FontId, Key, MouseButton, Point, Rect, RectStyle, Scene};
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
    /// A structured body (short bullets, a footer line and a "Show Details" disclosure with
    /// a scrollable list) painted instead of `detail`; `detail` keeps the full text.
    pub summary: Option<Summary>,
    /// What the dialog is (so its owner can withdraw it when there is nothing left to
    /// decide, e.g. the agent project-configuration dialog after Stop).
    pub tag: Option<&'static str>,
    /// The long text behind a "Learn more" link under the body (the trust dialog): the
    /// link expands the dialog in place to show it in a scrollable block, and collapses it
    /// again. It sits in the Tab order like the summary's "Show Details" disclosure.
    pub learn_more: Option<String>,
    /// Safety notes shown under the body without expanding, each on its own line with a
    /// warning icon.
    pub notes: Vec<String>,
    /// "Learn more" is expanded.
    pub expanded: bool,
    /// A 16 px level icon before the title (warnings and errors).
    pub level: Option<crate::notify::Level>,
    /// The Learn more text wrapped for its block width, the block's first shown line, how
    /// many it shows, and its rect.
    more_wrap: Option<(u32, Vec<String>)>,
    more_scroll: usize,
    more_visible: usize,
    more_rect: Rect,
    learn_rect: Rect,
    rect: Rect,
    /// How many first buttons answer only once the details list was shown to its end (Review and confirm; Confirm and Restore): disabled until
    /// then, and Enter never chooses one unless the user moved the focus to it. 0: none.
    read_first: usize,
    /// When the event loop first saw each of those buttons enabled: its own input guard runs
    /// from then, for a click and for a key alike (set at the first event after it).
    enabled_at: [Option<Duration>; 2],
    /// A typed confirmation above the buttons (Vault in Agent Mode): the first button is
    /// disabled until it holds the phrase exactly.
    field: Option<PhraseField>,
    /// A check box row above the buttons (the import preview's "Replace existing").
    check: Option<CheckRow>,
}

/// The typed confirmation of a dialog: the line that asks for it, the phrase, what the user's own
/// key presses typed, when that last changed (the first button's guard runs from then), and where
/// the field was painted.
struct PhraseField {
    line: String,
    phrase: String,
    text: String,
    edited_at: Option<Duration>,
    rect: Rect,
}

/// The most characters the field takes (the phrase is short).
const PHRASE_CHARS: usize = 64;

/// The optional check row of a dialog: its label, the state its owner reads, whether it
/// answers, and where it was painted.
struct CheckRow {
    label: String,
    state: std::rc::Rc<std::cell::Cell<bool>>,
    enabled: bool,
    rect: Rect,
}

/// How a line of a structured dialog body is coloured.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Normal,
    Muted,
    Warning,
    Good,
    /// Something dangerous (a setting that runs a command): the error colour.
    Danger,
}

impl Tone {
    pub fn name(&self) -> &'static str {
        match self {
            Tone::Normal => "normal",
            Tone::Muted => "muted",
            Tone::Warning => "warning",
            Tone::Good => "good",
            Tone::Danger => "danger",
        }
    }

    fn color(&self, th: &UiTheme) -> ferrum_gfx::Color {
        match self {
            Tone::Normal => th.fg,
            Tone::Muted => th.desc_fg,
            Tone::Warning => th.warning_icon,
            Tone::Good => th.state_success,
            Tone::Danger => th.error_icon,
        }
    }
}

/// One row of the Details list: a text (wrapped), an optional state tag at the right of
/// its first line, an indent level, and whether it is a heading (a path).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetailRow {
    pub text: String,
    pub tag: Option<(String, Tone)>,
    /// A check box before the row's first line (its state is read by the dialog's owner):
    /// in the Tab order after the disclosure, ticked by Enter on it or a click, one at a
    /// time; ticking chooses nothing and re-arms the input guard.
    pub check: Option<std::rc::Rc<std::cell::Cell<bool>>>,
    /// The dialog's own sentence about the row (what an answer does to it):
    /// painted on a tinted band with a mark in the list's gutter, which no row's text reaches
    /// (every text is clipped to the column right of it), so a value never passes as one.
    pub answer: bool,
    pub indent: u8,
    pub strong: bool,
    pub tone: Tone,
}

impl DetailRow {
    pub fn head(text: impl Into<String>, tag: Option<(&str, Tone)>) -> DetailRow {
        DetailRow { text: text.into(), tag: tag.map(|(t, c)| (t.to_string(), c)), check: None, answer: false, indent: 0, strong: true, tone: Tone::Normal }
    }
    pub fn line(text: impl Into<String>, tone: Tone) -> DetailRow {
        DetailRow { text: text.into(), tag: None, check: None, answer: false, indent: 1, strong: false, tone }
    }
    pub fn para(text: impl Into<String>) -> DetailRow {
        DetailRow { text: text.into(), tag: None, check: None, answer: false, indent: 0, strong: false, tone: Tone::Muted }
    }
    /// A line of the dialog's own text about the row above it (see [`DetailRow::answer`]).
    pub fn answer(text: impl Into<String>, tone: Tone) -> DetailRow {
        DetailRow { text: text.into(), tag: None, check: None, answer: true, indent: 1, strong: false, tone }
    }
    /// The row with a check box (see [`DetailRow::check`]).
    pub fn with_check(mut self, state: std::rc::Rc<std::cell::Cell<bool>>) -> DetailRow {
        self.check = Some(state);
        self
    }
}

/// One laid-out line of the details: (row index, text, first line of the row).
type WrappedLine = (usize, String, bool);

/// The focus slots of `s`'s check boxes in a dialog of `buttons` buttons, while its details
/// are shown: (slot, row index), from two past the check row's slot.
fn row_slots(buttons: usize, s: &Summary) -> Vec<(usize, usize)> {
    if !s.expanded {
        return Vec::new();
    }
    s.checked_rows().into_iter().enumerate().map(|(k, i)| (buttons + 2 + k, i)).collect()
}

/// The structured body of a consequential confirmation (VS Code: a one-line message, what
/// matters for the decision, and the rest behind "Show Details").
#[derive(Clone, Debug, Default)]
pub struct Summary {
    /// At most three short lines.
    pub bullets: Vec<(String, Tone)>,
    /// One plain sentence under the bullets.
    pub footer: String,
    /// What the gated buttons do, for the line by them while the list is read ("confirm",
    /// "restore", "confirm or restore"; empty: "confirm").
    pub answer_verb: &'static str,
    pub details: Vec<DetailRow>,
    pub expanded: bool,
    /// Scroll offset of the details list, in lines.
    pub scroll: usize,
    /// The details' rows wrapped for a text width, each only once it was shown (None: not
    /// laid out yet, counted as one line). A list of any length costs what its visible part
    /// costs; every line can still be scrolled to (the count grows as rows are laid out).
    wrapped: Option<(u32, Vec<Option<Vec<String>>>)>,
    /// Lines the list showed in the last paint, and its rectangle.
    visible: usize,
    /// Every line of every row has been painted inside the list's view at least once since the
    /// dialog opened (the end alone is not enough, nor a jump past rows): a list
    /// that fits at its first paint, a longer one once scrolled through. Never unset.
    pub seen_end: bool,
    /// Per row, per wrapped line: painted in view. A row whose layout changes (a new
    /// width, another line count) starts again.
    seen: Vec<Vec<bool>>,
    /// The list was laid out again since the dialog last looked ([`Summary::relayout`]): the
    /// gated buttons' guards start again.
    relaid: bool,
    /// The end was shown at the list's first paint (a list that fits): the first button's
    /// guard is the dialog's own.
    seen_at_first_paint: bool,
    painted_once: bool,
    /// The rows with a line painted in the last paint, in order (scripted tests read what is
    /// visible, not the list's model).
    painted: Vec<usize>,
    list_rect: Rect,
    /// The rows painted with the dialog's gutter mark, and with its band, in the last paint
    /// (a test asserts that no value line has either).
    marked: Vec<usize>,
    banded: Vec<usize>,
    /// The text column of the last paint (right of the gutter), and each painted line's text:
    /// (row, the line's rect, the clip in effect when it was drawn), from the scene itself
    /// (a test asserts no line can reach the gutter).
    column: Rect,
    lines: Vec<(usize, Rect, Rect)>,
    /// Where each row's check box (and its first line) was painted: (row index, rect).
    check_rects: Vec<(usize, Rect)>,
    toggle_rect: Rect,
}

/// Details lists up to this many rows are wrapped whole at the first paint; longer ones
/// (a review of thousands of rows) only wrap what they show.
// Lists over 500 rows keep the lazy estimate by design: End / Page Down converge after a few
// presses (each lays out more rows) and nothing becomes unreachable.
const EAGER_ROWS: usize = 500;

impl Summary {
    pub fn new(bullets: Vec<(String, Tone)>, footer: &str, details: Vec<DetailRow>) -> Summary {
        Summary { bullets, footer: footer.to_string(), details, ..Default::default() }
    }

    fn toggle_label(&self) -> &'static str {
        if self.expanded { "Hide Details" } else { "Show Details" }
    }

    fn max_scroll(&self) -> usize {
        self.total_lines().saturating_sub(self.visible.max(1))
    }

    /// Lines of the details as laid out so far (a row not laid out yet counts as one).
    fn total_lines(&self) -> usize {
        self.wrapped.as_ref().map_or(0, |w| w.1.iter().map(|r| r.as_ref().map_or(1, |l| l.len().max(1))).sum())
    }

    /// The first line of row `row`.
    fn line_of_row(&self, row: usize) -> usize {
        self.wrapped.as_ref().map_or(0, |w| w.1.iter().take(row).map(|r| r.as_ref().map_or(1, |l| l.len().max(1))).sum())
    }

    /// A new wrap width: the rows are laid out
    /// again and what was read of them starts again, for every row. Nothing else resets the
    /// layout. The dialog clears its buttons' guards when it sees [`Summary::relaid`].
    fn relayout(&mut self, width: u32) {
        self.wrapped = Some((width, vec![None; self.details.len()]));
        self.seen = Vec::new();
        self.seen_end = false;
        self.relaid = true;
    }

    /// Lay out (for `width`) the rows that cover the `visible` lines from the scroll offset,
    /// each through `wrap` once, and return those lines: (row, text, first line of the row).
    fn lay_out_visible(&mut self, width: u32, visible: usize, wrap: &dyn Fn(usize) -> Vec<String>) -> Vec<WrappedLine> {
        if self.wrapped.as_ref().is_none_or(|w| w.0 != width) {
            self.relayout(width);
        }
        // (the rows of `details` may be lent to the layout: count the laid-out slots)
        let n = self.wrapped.as_ref().map_or(0, |w| w.1.len());
        if self.seen.len() != n {
            self.seen = vec![Vec::new(); n];
        }
        self.scroll = self.scroll.min(self.max_scroll_for(visible));
        let Some((_, rows)) = self.wrapped.as_mut() else { return Vec::new() };
        let seen = &mut self.seen;
        let mut out = Vec::new();
        let mut line = 0usize;
        for (i, r) in rows.iter_mut().enumerate() {
            if out.len() >= visible {
                break;
            }
            let n = r.as_ref().map_or(1, |l| l.len().max(1));
            if line + n <= self.scroll {
                line += n;
                continue;
            }
            let lines = r.get_or_insert_with(|| wrap(i));
            if lines.is_empty() {
                lines.push(String::new());
            }
            if seen[i].len() != lines.len() {
                seen[i] = vec![false; lines.len()];
            }
            for (k, l) in lines.iter().enumerate() {
                if line >= self.scroll && out.len() < visible {
                    out.push((i, l.clone(), k == 0));
                    seen[i][k] = true;
                }
                line += 1;
            }
        }
        out
    }

    /// The list's lines for one paint, with room for at most `room` lines and the check box
    /// of row `focus` (if any) in view: (lines shown, the lines).
    fn settle(&mut self, width: u32, room: usize, focus: Option<usize>, wrap: &dyn Fn(usize) -> Vec<String>) -> (usize, Vec<WrappedLine>) {
        let room = room.max(1);
        if self.wrapped.as_ref().is_none_or(|w| w.0 != width) {
            self.relayout(width);
        }
        // a list that fits a dialog is laid out whole: its length is exact at once, so Page
        // Down moves a whole page and End reaches the end (an unlaid row counts as one line
        // and the scroll is clamped to that count, which stopped them short)
        // (the rows of `details` are lent to the layout while it runs: count the laid-out slots)
        let rows = self.wrapped.as_ref().map_or(0, |w| w.1.len());
        if rows <= EAGER_ROWS {
            for row in 0..rows {
                self.ensure_row(row, wrap);
            }
        }
        if let Some(row) = focus.filter(|r| self.wrapped.as_ref().is_some_and(|w| *r < w.1.len())) {
            // the focused row and the rows above it that fill the view down to its end are
            // laid out first, so its place is known before the scroll is chosen
            let mut below = self.ensure_row(row, wrap);
            let mut k = row;
            while k > 0 && below < room {
                k -= 1;
                below += self.ensure_row(k, wrap);
            }
            let at = self.line_of_row(row);
            let end = at + self.ensure_row(row, wrap);
            let fits = self.total_lines().clamp(1, room);
            if at < self.scroll {
                self.scroll = at;
            } else if end > self.scroll + fits {
                self.scroll = (end - fits).min(at);
            }
        }
        // laying out can only add lines: lay out again while the list can grow (at most once
        // per line of room; each row is wrapped once)
        let mut visible = 0;
        let mut shown = Vec::new();
        for _ in 0..=room {
            let v = self.total_lines().clamp(1, room);
            if v == visible {
                break;
            }
            visible = v;
            shown = self.lay_out_visible(width, visible, wrap);
        }
        (visible, shown)
    }

    /// Lay out row `row` if it is not yet; its line count.
    fn ensure_row(&mut self, row: usize, wrap: &dyn Fn(usize) -> Vec<String>) -> usize {
        let Some(r) = self.wrapped.as_mut().and_then(|w| w.1.get_mut(row)) else { return 0 };
        let lines = r.get_or_insert_with(|| wrap(row));
        if lines.is_empty() {
            lines.push(String::new());
        }
        lines.len()
    }

    /// Every line of every row painted in view at least once.
    fn all_seen(&self) -> bool {
        let Some((_, rows)) = self.wrapped.as_ref() else { return false };
        self.seen.len() == rows.len() && rows.iter().zip(&self.seen).all(|(r, s)| r.as_ref().is_some_and(|l| s.len() == l.len().max(1) && s.iter().all(|x| *x)))
    }

    /// (settings seen whole, settings): a setting is a heading row and the rows under it (every
    /// row its own setting in a list without headings).
    fn seen_settings(&self) -> (usize, usize) {
        let row_seen = |i: usize| self.seen.get(i).is_some_and(|s| !s.is_empty() && s.iter().all(|x| *x));
        let mut groups: Vec<Vec<usize>> = Vec::new();
        let headed = self.details.iter().any(|d| d.strong);
        for (i, d) in self.details.iter().enumerate() {
            if !headed || d.strong || groups.is_empty() {
                groups.push(vec![i]);
            } else if let Some(g) = groups.last_mut() {
                g.push(i);
            }
        }
        (groups.iter().filter(|g| g.iter().all(|i| row_seen(*i))).count(), groups.len())
    }

    /// The line by the buttons while the first button waits for the list to be read.
    pub fn progress(&self) -> String {
        let (n, m) = self.seen_settings();
        let verb = if self.answer_verb.is_empty() { "confirm" } else { self.answer_verb };
        format!("Read to the end to {verb}: {n} of {m} {} seen.", if m == 1 { "setting" } else { "settings" })
    }

    /// [`Summary::max_scroll`] for `visible` lines.
    fn max_scroll_for(&self, visible: usize) -> usize {
        self.total_lines().saturating_sub(visible.max(1))
    }

    fn scroll_by(&mut self, lines: i64) {
        let to = (self.scroll as i64 + lines).clamp(0, self.max_scroll() as i64);
        self.scroll = to as usize;
    }

    /// For dump-state: everything the dialog can show, and what it shows now.
    pub fn dump(&self) -> serde_json::Value {
        serde_json::json!({
            "bullets": self.bullets.iter().map(|(t, c)| serde_json::json!({"text": t, "tone": c.name()})).collect::<Vec<_>>(),
            "footer": self.footer,
            "expanded": self.expanded,
            "toggle": self.toggle_label(),
            "toggleRect": [self.toggle_rect.x, self.toggle_rect.y, self.toggle_rect.w, self.toggle_rect.h],
            "listRect": [self.list_rect.x, self.list_rect.y, self.list_rect.w, self.list_rect.h],
            "column": [self.column.x, self.column.y, self.column.w, self.column.h],
            "lines": self.lines.iter().map(|(i, r, c)| serde_json::json!({"row": i, "rect": [r.x, r.y, r.w, r.h], "clip": [c.x, c.y, c.w, c.h]})).collect::<Vec<_>>(),
            "scroll": self.scroll,
            "maxScroll": self.max_scroll(),
            "visibleLines": self.visible,
            "seenEnd": self.seen_end,
            "progress": (!self.seen_end).then(|| self.progress()),
            "paintedRows": self.painted,
            "details": self
                .details
                .iter()
                .enumerate()
                .map(|(i, r)| {
                    let rect = self.check_rects.iter().find(|(k, _)| *k == i).map(|(_, b)| serde_json::json!([b.x, b.y, b.w, b.h]));
                    serde_json::json!({"text": r.text, "tag": r.tag.as_ref().map(|t| t.0.clone()), "check": r.check.as_ref().map(|c| c.get()), "answer": r.answer, "mark": self.marked.contains(&i), "band": self.banded.contains(&i), "checkRect": rect, "indent": r.indent, "heading": r.strong})
                })
                .collect::<Vec<_>>(),
        })
    }

    /// The rows with a check box, in order (row indices).
    fn checked_rows(&self) -> Vec<usize> {
        self.details.iter().enumerate().filter(|(_, r)| r.check.is_some()).map(|(i, _)| i).collect()
    }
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
            summary: None,
            tag: None,
            learn_more: None,
            notes: Vec::new(),
            expanded: false,
            level: None,
            more_wrap: None,
            more_scroll: 0,
            more_visible: 0,
            more_rect: Rect::ZERO,
            learn_rect: Rect::ZERO,
            rect: Rect::ZERO,
            read_first: 0,
            enabled_at: [None; 2],
            field: None,
            check: None,
        }
    }

    /// A typed confirmation (as a protected card's "Type <env> to allow"): `line` above a field,
    /// and the first button disabled until the field holds exactly `phrase` (as typed: case and
    /// spaces count). Only the user's key presses type into it (a paste, input-method text or a
    /// command never do), and every edit starts that button's input guard again: it answers a
    /// click, or Enter once the user moved the focus onto it, only after that guard.
    pub fn with_phrase(mut self, line: &str, phrase: &str) -> Modal {
        self.field = Some(PhraseField { line: line.to_string(), phrase: phrase.to_string(), text: String::new(), edited_at: None, rect: Rect::ZERO });
        self
    }

    /// Button `i` waits for the typed phrase (the first button of a dialog with a field).
    fn phrase_gated(&self, i: usize) -> bool {
        self.field.is_some() && i == 0 && i != self.cancel
    }

    /// The field holds the phrase exactly.
    fn phrase_typed(&self) -> bool {
        self.field.as_ref().is_some_and(|f| f.text == f.phrase)
    }

    /// The phrase is typed and the guard of its last edit is over at `now`.
    fn phrase_answers(&self, now: Duration) -> bool {
        self.phrase_typed() && self.field.as_ref().and_then(|f| f.edited_at).is_some_and(|t| now >= t + INPUT_GUARD)
    }

    /// One edit of the field by a key press (`text`: a character; None: Backspace). The first
    /// button's guard starts again, a focus move onto it is forgotten, and a press held on a
    /// button answers nothing when released.
    fn edit_phrase(&mut self, text: Option<&str>, now: Duration) {
        let Some(f) = self.field.as_mut() else { return };
        match text {
            Some(t) if f.text.chars().count() + t.chars().count() > PHRASE_CHARS => return,
            Some(t) => f.text.push_str(t),
            None => {
                if f.text.pop().is_none() {
                    return;
                }
            }
        }
        f.edited_at = Some(now);
        self.focus_moved = false;
        self.pressed = None;
        if self.phrase_gated(self.selected) {
            self.selected = self.cancel;
        }
    }

    /// The field for the dump: its line, its text and where it was painted.
    pub fn dump_field(&self) -> serde_json::Value {
        match &self.field {
            Some(f) => serde_json::json!({"line": f.line, "text": f.text, "rect": [f.rect.x, f.rect.y, f.rect.w, f.rect.h]}),
            None => serde_json::Value::Null,
        }
    }

    /// A check box row above the buttons. `state` is read by the dialog's owner in its
    /// callback. The row is in the Tab order after the "Show Details" disclosure and before
    /// the buttons; Enter or a click toggles it (and re-arms the input guard, like
    /// `toggle_details`); Space and printable keys do nothing; it never chooses a button.
    pub fn with_check(mut self, label: &str, state: std::rc::Rc<std::cell::Cell<bool>>) -> Modal {
        self.check = Some(CheckRow { label: label.to_string(), state, enabled: true, rect: Rect::ZERO });
        self
    }

    /// A disabled check row is painted with `th.desc_fg`, is not in the Tab order and does
    /// not toggle.
    pub fn check_enabled(mut self, enabled: bool) -> Modal {
        if let Some(c) = self.check.as_mut() {
            c.enabled = enabled;
        }
        self
    }

    /// The focus slot of the check row (two past the last button; the disclosure is one past).
    pub fn check_slot(&self) -> Option<usize> {
        self.check.as_ref().map(|_| self.buttons.len() + 1)
    }

    fn check_live(&self) -> bool {
        self.check.as_ref().is_some_and(|c| c.enabled)
    }

    /// The focus slots of the details' check boxes (shown only while the details are), from
    /// three past the last button: (slot, row index).
    fn row_check_slots(&self) -> Vec<(usize, usize)> {
        self.summary.as_ref().map(|s| row_slots(self.buttons.len(), s)).unwrap_or_default()
    }

    /// The details row whose check box is the focus slot `slot`.
    fn row_check_at(&self, slot: usize) -> Option<usize> {
        self.row_check_slots().into_iter().find(|(s, _)| *s == slot).map(|(_, i)| i)
    }

    /// Tick or untick the details row `row` (each box on its own): nothing is chosen, the
    /// focus stays on the box, and the input guard starts over (an Enter or a click right
    /// after does nothing, a button needs a new deliberate move).
    fn toggle_row_check(&mut self, row: usize, now: Duration) {
        let Some(c) = self.summary.as_ref().and_then(|s| s.details.get(row)).and_then(|r| r.check.clone()) else { return };
        c.set(!c.get());
        self.shown_at = Some(now);
        self.focus_moved = false;
        self.guard_swallowed = true;
        self.pressed = None;
    }

    /// `/modal/check` for the dump: label, state, enabled, rect.
    pub fn dump_check(&self) -> serde_json::Value {
        match &self.check {
            Some(c) => serde_json::json!({"label": c.label, "on": c.state.get(), "enabled": c.enabled, "rect": [c.rect.x, c.rect.y, c.rect.w, c.rect.h]}),
            None => serde_json::Value::Null,
        }
    }

    fn toggle_check(&mut self, now: Duration) {
        if let Some(c) = self.check.as_ref().filter(|c| c.enabled) {
            c.state.set(!c.state.get());
            self.became_front(now);
            // The user was navigating: an Enter inside the new guard is not "the default".
            self.guard_swallowed = true;
        }
    }

    /// Height the check row (or the typed confirmation) adds above the buttons.
    fn check_h(&self, m: &Metrics) -> f32 {
        let field = if self.field.is_some() { m.px(12.0) + m.px(20.0) + m.px(4.0) + m.px(28.0) } else { 0.0 };
        field + if self.check.is_some() { m.px(12.0) + m.px(20.0) } else { 0.0 }
    }

    /// The typed confirmation above the buttons (and the check row): its line, then a 28 px field
    /// with the text and a still caret (no blink timer), its border the focus colour (typing goes
    /// there wherever the focus is).
    fn paint_field(&mut self, scene: &mut Scene, cx: &mut Cx, r: Rect, bottom: f32, th: &UiTheme, m: &Metrics) {
        let Some(f) = self.field.as_mut() else { return };
        let (lh, fh) = (m.px(20.0), m.px(28.0));
        let (x, w) = (r.x + m.px(20.0), r.w - m.px(40.0));
        let fy = bottom - m.px(12.0) - fh;
        let line = crate::view_kit::ellipsize(cx, &f.line, FontId::UI, m.ui, w, th.fg);
        scene.draw_text_line(&line, Point::new(x, fy - m.px(4.0) - lh), lh);
        let fr = Rect::new(x, fy, w, fh);
        scene.rect(fr, RectStyle { fill: th.input_bg, border_color: th.focus_border, border_width: 1.0, radius: m.px(4.0) });
        let t = cx.text().shape(&f.text, FontId::UI, m.ui, th.input_fg);
        let tx = fr.x + m.px(8.0);
        scene.push_clip(fr.inset(1.0));
        scene.draw_text_line(&t, Point::new(tx, fr.y), fh);
        let cx_ = (tx + t.width()).min(fr.right() - m.px(4.0));
        scene.fill_rect(Rect::new(cx_, fr.y + m.px(6.0), m.px(1.0).max(1.0), fh - m.px(12.0)), th.input_fg);
        scene.pop_clip();
        f.rect = fr;
    }

    /// Replace what runs with the chosen button (a dialog built by a pure function gets its
    /// action from the caller).
    pub fn with_result(mut self, on_result: impl FnOnce(&mut Workbench, &mut Cx, usize) + 'static) -> Modal {
        self.on_result = Some(Box::new(on_result));
        self
    }

    /// A "Learn more" link under the body that shows `text` in place.
    pub fn with_learn_more(mut self, text: impl Into<String>) -> Modal {
        self.learn_more = Some(text.into());
        self
    }

    /// Safety notes shown under the body, each with a warning icon.
    pub fn with_notes(mut self, notes: Vec<String>) -> Modal {
        self.notes = notes;
        self
    }

    /// A 16 px level icon before the title.
    pub fn with_level(mut self, level: crate::notify::Level) -> Modal {
        self.level = Some(level);
        self
    }

    /// The painted box `[x, y, w, h]`, the Learn more link's rect and the Learn more lines
    /// shown now (for scripted tests).
    pub fn dump_layout(&self) -> serde_json::Value {
        let j = |r: Rect| serde_json::json!([r.x, r.y, r.w, r.h]);
        let shown: Vec<String> = match (&self.more_wrap, self.expanded) {
            (Some((_, l)), true) => l.iter().skip(self.more_scroll).take(self.more_visible).cloned().collect(),
            _ => Vec::new(),
        };
        serde_json::json!({
            "rect": j(self.rect),
            "learnMoreRect": self.learn_more.as_ref().map(|_| j(self.learn_rect)),
            "moreLines": shown,
            "moreScroll": self.more_scroll,
            "moreTotal": self.more_wrap.as_ref().filter(|_| self.expanded).map_or(0, |w| w.1.len()),
        })
    }

    pub fn with_tag(mut self, tag: &'static str) -> Modal {
        self.tag = Some(tag);
        self
    }

    /// Paint `summary` (bullets, footer, "Show Details") instead of the running `detail`
    /// text. The disclosure button is safe and sits in the Tab order right before the cancel
    /// button (so Tab from the default still reaches the first action button first).
    pub fn with_summary(mut self, summary: Summary) -> Modal {
        self.summary = Some(summary);
        self
    }

    /// The focus slot of the "Show Details" disclosure or the "Learn more" link (one past
    /// the buttons), if any.
    pub fn toggle_slot(&self) -> Option<usize> {
        (self.summary.is_some() || self.learn_more.is_some()).then_some(self.buttons.len())
    }

    /// The Tab order: the buttons by index, the disclosure right before the cancel button.
    fn tab_order(&self) -> Vec<usize> {
        // a disabled button takes no focus
        let mut seq: Vec<usize> = (0..self.buttons.len()).filter(|i| self.button_enabled(*i)).collect();
        if let Some(t) = self.toggle_slot() {
            let at = seq.iter().position(|i| *i == self.cancel).unwrap_or(seq.len());
            seq.insert(at, t);
        }
        if let Some(c) = self.check_slot().filter(|_| self.check_live()) {
            // right after the disclosure, else before every button
            let at = self.toggle_slot().and_then(|t| seq.iter().position(|i| *i == t)).map_or(0, |p| p + 1);
            seq.insert(at, c);
        }
        // the details' boxes, in their order, right after the disclosure
        if let Some(at) = self.toggle_slot().and_then(|t| seq.iter().position(|i| *i == t)) {
            for (k, (slot, _)) in self.row_check_slots().into_iter().enumerate() {
                seq.insert(at + 1 + k, slot);
            }
        }
        seq
    }

    /// Expand / collapse the details. The dialog's size and its buttons' places change, so
    /// the input guard starts over and the focus returns to the safe default, exactly as
    /// when the dialog appeared.
    fn toggle_details(&mut self, now: Duration) {
        if let Some(s) = self.summary.as_mut() {
            s.expanded = !s.expanded;
            s.scroll = 0;
        } else if self.learn_more.is_some() {
            self.expanded = !self.expanded;
            self.more_scroll = 0;
        }
        self.became_front(now);
    }

    fn more_max_scroll(&self) -> usize {
        self.more_wrap.as_ref().map_or(0, |w| w.1.len()).saturating_sub(self.more_visible.max(1))
    }

    fn more_scroll_by(&mut self, lines: i64) {
        self.more_scroll = (self.more_scroll as i64 + lines).clamp(0, self.more_max_scroll() as i64) as usize;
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
        for i in 0..self.read_first.min(self.enabled_at.len()) {
            if self.enabled_at[i].is_none() && self.button_enabled(i) {
                // enabled at the first paint: the dialog's own guard; later: from the first
                // event after the paint that enabled it
                let first = self.summary.as_ref().is_some_and(|s| s.seen_at_first_paint);
                self.enabled_at[i] = Some(if first { self.shown_at.unwrap_or(now) } else { now });
            }
        }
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
        // the typed confirmation: only the user's own key presses (one printable character, or
        // Backspace) type into it; a paste (Ctrl+V has no text, and a clipboard answer is not
        // taken), input-method text and every other event never do
        if self.field.is_some()
            && let Event::KeyDown { key, mods, text, repeat: false } = ev
            && !mods.ctrl
            && !mods.alt
            && !mods.meta
        {
            if *key == Key::Backspace {
                self.edit_phrase(None, now);
                return ModalOutcome::None;
            }
            if let Some(t) = text.as_deref().filter(|t| t.chars().count() == 1 && !t.chars().any(char::is_control))
                && !matches!(key, Key::Enter | Key::Tab | Key::Escape)
            {
                self.edit_phrase(Some(t), now);
                return ModalOutcome::None;
            }
        }
        match ev {
            Event::KeyDown { repeat: true, .. } => {}
            Event::KeyDown { key, mods, .. } => match key {
                Key::Escape => return ModalOutcome::Chosen(self.cancel),
                Key::Enter if !mods.ctrl && !mods.alt && !mods.meta => {
                    if Some(self.selected) == self.toggle_slot() {
                        // The disclosure decides nothing: it shows or hides the details.
                        self.toggle_details(now);
                        return ModalOutcome::None;
                    }
                    if Some(self.selected) == self.check_slot() {
                        self.toggle_check(now);
                        return ModalOutcome::None;
                    }
                    if let Some(row) = self.row_check_at(self.selected) {
                        self.toggle_row_check(row, now);
                        return ModalOutcome::None;
                    }
                    if self.selected >= self.buttons.len() {
                        return ModalOutcome::None;
                    }
                    // A dangerous button is never what Enter hits first: it needs a
                    // deliberate focus move (the default is always safe). That holds for
                    // background dialogs too: Enter on a SAFE button (the default, or one
                    // focused by the user) is accepted, so the highlighted choice answers.
                    // A button that needs the list read answers a key only when enabled,
                    // focused by the user's own move, and past its guard since it was enabled
                    if self.gated(self.selected) {
                        return if self.gated_answers(self.selected, now) && self.focus_moved { ModalOutcome::Chosen(self.selected) } else { ModalOutcome::None };
                    }
                    // the typed confirmation's button: the phrase, its guard, the user's move
                    if self.phrase_gated(self.selected) {
                        return if self.phrase_answers(now) && self.focus_moved { ModalOutcome::Chosen(self.selected) } else { ModalOutcome::None };
                    }
                    if !self.is_dangerous(self.selected) || self.focus_moved {
                        return ModalOutcome::Chosen(self.selected);
                    }
                }
                // Space answers the focused button of a review list, as Enter does
                Key::Space if self.read_first > 0 && !mods.ctrl && !mods.alt && !mods.meta && self.selected < self.buttons.len() => {
                    if self.gated(self.selected) {
                        if self.gated_answers(self.selected, now) && self.focus_moved {
                            return ModalOutcome::Chosen(self.selected);
                        }
                    } else if !self.is_dangerous(self.selected) || self.focus_moved {
                        return ModalOutcome::Chosen(self.selected);
                    }
                }
                Key::Tab => {
                    let seq = self.tab_order();
                    let n = seq.len().max(1);
                    let at = seq.iter().position(|i| *i == self.selected).unwrap_or(0);
                    let to = if mods.shift { (at + n - 1) % n } else { (at + 1) % n };
                    self.selected = seq.get(to).copied().unwrap_or(self.selected);
                    self.focus_moved = true;
                }
                // Arrow keys stop at the ends (no wrap from the safe rightmost button to
                // the dangerous leftmost one: "Right, Enter" must not trust a folder). They
                // move among the buttons only (the disclosure is reached with Tab).
                Key::Right if self.selected < self.buttons.len() => {
                    let mut to = (self.selected + 1).min(self.buttons.len().saturating_sub(1));
                    // a disabled button takes no focus
                    if !self.button_enabled(to) {
                        to = self.selected;
                    }
                    self.focus_moved |= to != self.selected;
                    self.selected = to;
                }
                Key::Left if self.selected < self.buttons.len() => {
                    let mut to = self.selected.saturating_sub(1);
                    // a disabled button takes no focus
                    if !self.button_enabled(to) {
                        to = self.selected;
                    }
                    self.focus_moved |= to != self.selected;
                    self.selected = to;
                }
                // The details list scrolls with the keyboard wherever the focus is.
                Key::Up | Key::Down | Key::PageUp | Key::PageDown | Key::Home | Key::End if self.expanded => {
                    let page = self.more_visible.saturating_sub(1).max(1) as i64;
                    match key {
                        Key::Up => self.more_scroll_by(-1),
                        Key::Down => self.more_scroll_by(1),
                        Key::PageUp => self.more_scroll_by(-page),
                        Key::PageDown => self.more_scroll_by(page),
                        Key::Home => self.more_scroll = 0,
                        _ => self.more_scroll = self.more_max_scroll(),
                    }
                }
                Key::Up | Key::Down | Key::PageUp | Key::PageDown | Key::Home | Key::End => {
                    if let Some(s) = self.summary.as_mut().filter(|s| s.expanded) {
                        let page = s.visible.saturating_sub(1).max(1) as i64;
                        match key {
                            Key::Up => s.scroll_by(-1),
                            Key::Down => s.scroll_by(1),
                            Key::PageUp => s.scroll_by(-page),
                            Key::PageDown => s.scroll_by(page),
                            Key::Home => s.scroll = 0,
                            _ => s.scroll = s.max_scroll(),
                        }
                    }
                }
                // Space, printable keys and everything else: ignored (discarded).
                _ => {}
            },
            Event::MouseMove { pos, .. } => {
                self.hover = self.hit(*pos);
            }
            Event::MouseDown { button: MouseButton::Left, pos, .. } => {
                self.pressed = self.hit(*pos);
                // a press on a gated button of a review list counts only past its guard
                if self.pressed.is_some_and(|i| self.gated(i) && !self.gated_answers(i, now)) {
                    self.pressed = None;
                }
                // and on the typed confirmation's button only with the phrase, past its guard
                if self.pressed.is_some_and(|i| self.phrase_gated(i) && !self.phrase_answers(now)) {
                    self.pressed = None;
                }
            }
            Event::MouseUp { button: MouseButton::Left, pos, .. } => {
                let pressed = self.pressed.take();
                if let Some(i) = self.hit(*pos)
                    && pressed == Some(i)
                {
                    if Some(i) == self.toggle_slot() {
                        self.toggle_details(now);
                        return ModalOutcome::None;
                    }
                    if Some(i) == self.check_slot() {
                        self.toggle_check(now);
                        return ModalOutcome::None;
                    }
                    if let Some(row) = self.row_check_at(i) {
                        self.toggle_row_check(row, now);
                        return ModalOutcome::None;
                    }
                    if i >= self.buttons.len() || !self.button_enabled(i) {
                        return ModalOutcome::None;
                    }
                    return ModalOutcome::Chosen(i);
                }
            }
            Event::Scroll { delta, pos, .. } if self.expanded && self.more_rect.contains(*pos) => {
                let lines = (delta.y / 16.0).round() as i64;
                self.more_scroll_by(if lines == 0 { delta.y.signum() as i64 } else { lines });
            }
            Event::Scroll { delta, pos, .. } => {
                if let Some(s) = self.summary.as_mut().filter(|s| s.expanded && s.list_rect.contains(*pos)) {
                    let lines = (delta.y / 20.0).round() as i64;
                    s.scroll_by(if lines == 0 { delta.y.signum() as i64 } else { lines });
                }
            }
            _ => {}
        }
        ModalOutcome::None
    }

    /// Button `i` is one of the first buttons of an [`Modal::after_reading_for`] dialog.
    fn gated(&self, i: usize) -> bool {
        i < self.read_first && i < self.buttons.len()
    }

    /// Gated button `i` answers now: enabled, and its own input guard over since it became so.
    fn gated_answers(&self, i: usize, now: Duration) -> bool {
        self.button_enabled(i) && self.enabled_at.get(i).copied().flatten().is_some_and(|t| now >= t + INPUT_GUARD)
    }

    /// Button `i` takes the focus and answers: a gated button only once the details list was
    /// shown to its end.
    pub fn button_enabled(&self, i: usize) -> bool {
        (!self.gated(i) || self.summary.as_ref().is_some_and(|s| s.seen_end)) && (!self.phrase_gated(i) || self.phrase_typed())
    }

    /// The first button is disabled (no focus, no answer) until the details list was shown to
    /// its end, by scrolling or by keys; then it answers a click, or Enter / Space once the
    /// user moved the focus onto it, each past its own input guard: for
    /// Review and confirm, whose digest covers rows that do not all fit the dialog.
    pub fn after_reading(self) -> Modal {
        self.after_reading_for(1)
    }

    /// [`Modal::after_reading`] for the first `n` buttons (at most 2: Confirm and Restore over
    /// one list): each is disabled until the list was read, then waits its own
    /// input guard; the cancel button is never one of them.
    pub fn after_reading_for(mut self, n: usize) -> Modal {
        self.read_first = n.min(self.enabled_at.len()).min(self.cancel);
        self
    }

    /// Painted button rectangles `[x, y, w, h]` by button index (for scripted tests).
    pub fn button_rects(&self) -> Vec<[f32; 4]> {
        let mut v: Vec<(usize, [f32; 4])> = self.hits.iter().filter(|(_, i)| *i < self.buttons.len()).map(|(r, i)| (*i, [r.x, r.y, r.w, r.h])).collect();
        v.sort_by_key(|(i, _)| *i);
        v.into_iter().map(|(_, r)| r).collect()
    }

    fn hit(&self, pos: Point) -> Option<usize> {
        self.hits.iter().find(|(r, _)| r.contains(pos)).map(|(_, i)| *i)
    }

    /// The structured form: message (wrapped), bullets, footer, the details list when
    /// expanded, and the button row with the disclosure at its left.
    fn paint_summary(&mut self, scene: &mut Scene, cx: &mut Cx, area: Rect, th: &UiTheme, m: &Metrics) {
        let Some(mut sum) = self.summary.take() else { return };
        let w = m.px(if sum.expanded { 720.0 } else { 640.0 }).min(area.w - m.px(40.0));
        let pad = m.px(20.0);
        let text_w = w - pad * 2.0;
        let lh = m.px(20.0);
        let msg_lh = m.px(22.0);
        let icon_in = m.px(16.0) + m.px(8.0);
        let msg_lines = wrap_detail(&self.message, text_w - icon_in, |t| cx.text().shape(t, UI_SEMIBOLD, m.px(16.0), th.text_strong).width());
        let bullet_in = m.px(14.0);
        let bullets: Vec<(Vec<String>, Tone)> =
            sum.bullets.iter().map(|(t, tone)| (wrap_detail(t, text_w - bullet_in, |x| cx.text().shape(x, FontId::UI, m.ui, th.fg).width()), *tone)).collect();
        let footer = wrap_detail(&sum.footer, text_w, |t| cx.text().shape(t, FontId::UI, m.ui, th.desc_fg).width());
        // the details list: wrapped once per width
        let row_h = m.px(19.0);
        let list_pad = m.px(8.0);
        let list_w = text_w;
        let inner_w = list_w - list_pad * 2.0 - m.px(8.0);
        // A list with the dialog's own lines keeps a gutter at its
        // left that only the dialog paints into (no row's text starts in it or reaches it)
        let gutter = if sum.details.iter().any(|d| d.answer) { m.px(10.0) } else { 0.0 };
        if sum.expanded && sum.wrapped.as_ref().is_none_or(|c| c.0 != inner_w as u32) {
            sum.relayout(inner_w as u32);
        }
        let head_h = pad + msg_lh * msg_lines.len().max(1) as f32 + m.px(8.0);
        let bullets_h: f32 = bullets.iter().map(|b| lh * b.0.len().max(1) as f32).sum::<f32>() + if bullets.is_empty() { 0.0 } else { m.px(4.0) };
        let footer_h = if footer.is_empty() { 0.0 } else { m.px(6.0) + lh * footer.len() as f32 };
        let bh = m.px(34.0);
        // One line above the buttons while the first button waits for the list
        let progress_h = if self.read_first > 0 { lh + m.px(6.0) } else { 0.0 };
        let buttons_h = pad + bh + pad + self.check_h(m) + progress_h;
        let fixed = head_h + bullets_h + footer_h + buttons_h;
        let room = if sum.expanded { ((area.h - m.px(60.0) - fixed - m.px(12.0) - list_pad * 2.0) / row_h).floor().max(3.0) as usize } else { 0 };
        // the focused check box is in view
        let slots = row_slots(self.buttons.len(), &sum);
        let focused_row = slots.iter().find(|(s, _)| *s == self.selected).map(|(_, i)| *i);
        // only the rows shown are laid out (a list of any length paints at the cost of its
        // visible part); its height and the focus scroll come from them, in this same paint
        // (no line of a value waits for a later frame)
        let (visible, shown): (usize, Vec<WrappedLine>) = if sum.expanded {
            let text = std::cell::RefCell::new(cx.text());
            // (the rows are lent to the layout, not copied: the list may be long)
            let details = std::mem::take(&mut sum.details);
            let wrap = |i: usize| {
                let row = &details[i];
                let tag_w = row.tag.as_ref().map_or(0.0, |(t, _)| text.borrow_mut().shape(t, FontId::UI, m.ui_small, th.fg).width() + m.px(14.0));
                let box_w = if row.check.is_some() { m.px(20.0) } else { 0.0 };
                let avail = (inner_w - gutter - row.indent as f32 * m.px(14.0) - tag_w - box_w).max(m.px(80.0));
                wrap_detail(&row.text, avail, |t| text.borrow_mut().shape(t, FontId::UI, m.ui_small + 1.0, th.fg).width())
            };
            let out = sum.settle(inner_w as u32, room.min(18), focused_row, &wrap);
            sum.details = details;
            // a new layout: the gated buttons wait for the list again, and then for their own
            // guard again; one that fit at its first paint no longer did at this width
            if std::mem::take(&mut sum.relaid) {
                self.enabled_at = [None; 2];
                // the focus on a button that is disabled now goes back to the default: an Enter
                // answers only a button the user moved to after it was enabled
                if self.gated(self.selected) {
                    self.selected = self.default;
                    self.focus_moved = false;
                }
                if sum.painted_once {
                    sum.seen_at_first_paint = false;
                }
            }
            // every line of every row has been painted in view
            if sum.all_seen() {
                if !sum.seen_end && !sum.painted_once {
                    sum.seen_at_first_paint = true;
                }
                sum.seen_end = true;
            }
            sum.painted_once = true;
            sum.painted = out.1.iter().map(|l| l.0).collect();
            sum.painted.dedup();
            out
        } else {
            (0, Vec::new())
        };
        sum.visible = visible;
        let list_h = if sum.expanded { m.px(12.0) + list_pad * 2.0 + row_h * visible as f32 } else { 0.0 };
        let h = fixed + list_h;
        let y = (area.y + (area.h * 0.3 - h * 0.5).max(m.px(40.0))).min((area.bottom() - h - m.px(20.0)).max(area.y + m.px(8.0)));
        let r = Rect::new((area.x + (area.w - w) * 0.5).round(), y.round(), w, h);
        self.rect = r;
        crate::view_kit::popup_box(scene, th, m, r, m.px(14.0), th.surface_raised, th.popup_border, 2);
        let is = m.px(16.0);
        let tx = r.x + pad;
        let mut yy = r.y + pad;
        crate::icons::draw(scene, crate::icons::Icon::Warning, Rect::new(tx, yy + (msg_lh - is) * 0.5, is, is), th.warning_icon);
        for l in &msg_lines {
            let sl = cx.text().shape(l, UI_SEMIBOLD, m.px(16.0), th.text_strong);
            scene.draw_text_line(&sl, Point::new(tx + icon_in, yy), msg_lh);
            yy += msg_lh;
        }
        yy += m.px(8.0);
        for (lines, tone) in &bullets {
            let col = tone.color(th);
            let dot = m.px(4.0);
            scene.fill_rounded(Rect::new(tx + m.px(2.0), yy + (lh - dot) * 0.5, dot, dot), dot * 0.5, col);
            for l in lines {
                let sl = cx.text().shape(l, FontId::UI, m.ui, col);
                scene.draw_text_line(&sl, Point::new(tx + bullet_in, yy), lh);
                yy += lh;
            }
        }
        if !bullets.is_empty() {
            yy += m.px(4.0);
        }
        if !footer.is_empty() {
            yy += m.px(6.0);
            for l in &footer {
                let sl = cx.text().shape(l, FontId::UI, m.ui, th.desc_fg);
                scene.draw_text_line(&sl, Point::new(tx, yy), lh);
                yy += lh;
            }
        }
        sum.list_rect = Rect::ZERO;
        sum.check_rects.clear();
        if sum.expanded {
            let lr = Rect::new(tx, yy + m.px(12.0), list_w, list_pad * 2.0 + row_h * visible as f32);
            sum.list_rect = lr;
            scene.rect(lr, RectStyle { fill: th.editor_bg, border_color: th.popup_border, border_width: 1.0, radius: m.px(8.0) });
            scene.push_clip(lr.inset(1.0));
            sum.marked.clear();
            sum.banded.clear();
            sum.lines.clear();
            {
                let mut ly = lr.y + list_pad;
                // the text column: every row's text is painted inside it, never in the gutter
                let col_x = lr.x + list_pad + gutter;
                let column = Rect::new(col_x, lr.y, (lr.right() - col_x).max(0.0), lr.h);
                sum.column = column;
                for (i, text, first) in shown.iter() {
                    let row = &sum.details[*i];
                    let mut x = col_x + row.indent as f32 * m.px(14.0);
                    let col = if row.strong { th.fg } else { row.tone.color(th) };
                    if row.answer {
                        // the dialog's own line: a tinted band across the list and a mark in the
                        // gutter, where no text of a row can paint
                        scene.fill_rect(Rect::new(lr.x + m.px(1.0), ly, lr.w - m.px(2.0), row_h), th.list_inactive_bg);
                        scene.fill_rounded(Rect::new(lr.x + list_pad, ly + m.px(3.0), m.px(3.0), row_h - m.px(6.0)), m.px(1.5), th.desc_fg);
                        sum.banded.push(*i);
                        sum.marked.push(*i);
                    }
                    scene.push_clip(column);
                    if let Some(c) = &row.check {
                        // a 14 px box before the first line; the row's lines all start after it
                        let bs = m.px(14.0);
                        if *first {
                            let b = Rect::new(x, ly + (row_h - bs) * 0.5, bs, bs);
                            let slot = slots.iter().find(|(_, r)| r == i).map(|(s, _)| *s);
                            let hot = slot.is_some() && self.hover == slot;
                            scene.rect(b, RectStyle { fill: th.surface_raised, border_color: if hot { th.fg } else { th.popup_border }, border_width: 1.0, radius: m.px(3.0) });
                            if c.get() {
                                crate::view_kit::draw_glyph(scene, crate::view_kit::Glyph::Check, b, th.fg);
                            }
                            if slot == Some(self.selected) {
                                scene.border(b.inset(-m.px(2.0)), 1.0, m.px(5.0), th.focus_border);
                            }
                            let hit = Rect::new(b.x, ly, lr.right() - list_pad - b.x, row_h);
                            sum.check_rects.push((*i, hit));
                            if let Some(s) = slot {
                                self.hits.push((hit, s));
                            }
                        }
                        x += m.px(20.0);
                    }
                    let sl = cx.text().shape(text, FontId::UI, m.ui_small + 1.0, col);
                    scene.draw_text_line(&sl, Point::new(x, ly), row_h);
                    sum.lines.push((*i, Rect::new(x, ly, sl.width(), row_h), scene.current_clip()));
                    if *first && let Some((tag, tone)) = &row.tag {
                        let tl = cx.text().shape(tag, FontId::UI, m.ui_small, tone.color(th));
                        let tr = Rect::new(lr.right() - list_pad - m.px(8.0) - tl.width() - m.px(10.0), ly + m.px(1.0), tl.width() + m.px(10.0), row_h - m.px(2.0));
                        scene.fill_rounded(tr, m.px(4.0), tone.color(th).fade(0.14));
                        scene.draw_text_line(&tl, Point::new(tr.x + m.px(5.0), tr.y), tr.h);
                    }
                    scene.pop_clip();
                    ly += row_h;
                }
            }
            scene.pop_clip();
            let max = sum.max_scroll();
            if max > 0 {
                let track = Rect::new(lr.right() - m.px(7.0), lr.y + m.px(3.0), m.px(4.0), lr.h - m.px(6.0));
                let frac = visible as f32 / sum.total_lines().max(1) as f32;
                let th_h = (track.h * frac).max(m.px(18.0));
                let ty = track.y + (track.h - th_h) * (sum.scroll as f32 / max as f32);
                scene.fill_rounded(Rect::new(track.x, ty, track.w, th_h), 2.0, th.desc_fg.fade(0.45));
            }
        }
        // buttons: the disclosure at the left, the choices at the right
        let by = r.bottom() - bh - pad;
        if self.read_first > 0 && !sum.seen_end {
            let pl = cx.text().shape(&sum.progress(), FontId::UI, m.ui, th.desc_fg);
            scene.draw_text_line(&pl, Point::new(tx, by - self.check_h(m) - progress_h), lh);
        }
        let slot = self.buttons.len();
        let tl = cx.text().shape(sum.toggle_label(), FontId::UI, m.ui, th.button_secondary_fg);
        let tb = Rect::new(tx, by, (tl.width() + m.px(32.0)).ceil(), bh);
        if self.selected == slot {
            crate::view_kit::focus_ring(scene, th, m, tb, m.px(8.0));
        }
        let bg = if self.hover == Some(slot) { th.button_secondary_hover_bg } else { th.button_secondary_bg };
        scene.fill_rounded(tb, m.px(8.0), bg);
        scene.draw_text_line(&tl, Point::new((tb.x + (tb.w - tl.width()) * 0.5).round(), tb.y), tb.h);
        self.hits.push((tb, slot));
        sum.toggle_rect = tb;
        self.summary = Some(sum);
        self.paint_buttons(scene, cx, r, th, m);
    }

    /// The check row, 12 px above the buttons: a 16 px box (radius 4) with the label after it.
    /// Keyboard focus is a 1 px `focus_border` ring; the mark is the dialog's text colour.
    fn paint_check(&mut self, scene: &mut Scene, cx: &mut Cx, r: Rect, buttons_y: f32, th: &UiTheme, m: &Metrics) {
        let slot = self.buttons.len() + 1;
        let (focused, hot) = (self.selected == slot, self.hover == Some(slot));
        let Some(c) = self.check.as_mut() else { return };
        let (rh, bx) = (m.px(20.0), m.px(16.0));
        let fg = if c.enabled { th.fg } else { th.desc_fg };
        let l = cx.text().shape(&c.label, FontId::UI, m.ui, fg);
        let row = Rect::new(r.x + m.px(20.0), buttons_y - m.px(12.0) - rh, (bx + m.px(8.0) + l.width()).ceil(), rh);
        let b = Rect::new(row.x, row.y + (rh - bx) * 0.5, bx, bx);
        scene.rect(b, RectStyle { fill: th.surface_raised, border_color: if hot && c.enabled { th.fg } else { th.popup_border }, border_width: 1.0, radius: m.px(4.0) });
        if c.state.get() {
            crate::view_kit::draw_glyph(scene, crate::view_kit::Glyph::Check, b, fg);
        }
        if focused && c.enabled {
            scene.border(b.inset(-m.px(2.0)), 1.0, m.px(6.0), th.focus_border);
        }
        scene.draw_text_line(&l, Point::new(b.right() + m.px(8.0), row.y), rh);
        c.rect = row;
        if c.enabled {
            self.hits.push((row, slot));
        }
    }

    /// The buttons: right-aligned 20 px in, 20 px above the box's
    /// bottom, 8 px apart, 34 high, radius 8, padding 0 16, at least 80 wide. The FOCUSED
    /// button carries the primary fill and the focus ring; every other one is secondary, so
    /// the style always shows what Enter would do.
    fn paint_buttons(&mut self, scene: &mut Scene, cx: &mut Cx, r: Rect, th: &UiTheme, m: &Metrics) {
        let bh = m.px(34.0);
        let mut bx = r.right() - m.px(20.0);
        let by = r.bottom() - bh - m.px(20.0);
        self.paint_check(scene, cx, r, by, th, m);
        let above = if self.check.is_some() { m.px(12.0) + m.px(20.0) } else { 0.0 };
        self.paint_field(scene, cx, r, by - above, th, m);
        for i in (0..self.buttons.len()).rev() {
            let focused = i == self.selected;
            let (bg, hover_bg, fg) = if !self.button_enabled(i) {
                // disabled: no hover, the muted text
                (th.button_secondary_bg, th.button_secondary_bg, th.desc_fg)
            } else if focused {
                (th.button_bg, th.button_hover_bg, th.button_fg)
            } else {
                (th.button_secondary_bg, th.button_secondary_hover_bg, th.button_secondary_fg)
            };
            let font = if focused { UI_MEDIUM } else { FontId::UI };
            let l = cx.text().shape(&self.buttons[i], font, m.ui, fg);
            let bw = (l.width() + m.px(32.0)).max(m.px(80.0)).ceil();
            bx -= bw;
            let b = Rect::new(bx, by, bw, bh);
            if focused {
                crate::view_kit::focus_ring(scene, th, m, b, m.px(8.0));
            }
            scene.fill_rounded(b, m.px(8.0), if self.hover == Some(i) { hover_bg } else { bg });
            scene.draw_text_line(&l, Point::new((b.x + (b.w - l.width()) * 0.5).round(), b.y), b.h);
            self.hits.push((b, i));
            bx -= m.px(8.0);
        }
    }

    pub fn paint(&mut self, scene: &mut Scene, cx: &mut Cx, area: Rect, th: &UiTheme, m: &Metrics) {
        self.hits.clear();
        scene.push_layer();
        scene.fill_rect(area, th.scrim);
        if self.summary.is_some() {
            self.paint_summary(scene, cx, area, th, m);
            scene.pop_layer();
            return;
        }
        let pad = m.px(20.0);
        let wide = self.expanded && self.learn_more.is_some();
        let w = m.px(if wide { 560.0 } else { 440.0 }).min(area.w - m.px(40.0));
        let text_w = w - pad * 2.0;
        let icon_in = if self.level.is_some() { m.px(16.0) + m.px(8.0) } else { 0.0 };
        let (title_fs, title_lh) = (m.px(16.0), m.px(22.0));
        let lh = m.px(20.0);
        let title = wrap_detail(&self.message, text_w - icon_in, |t| cx.text().shape(t, UI_SEMIBOLD, title_fs, th.text_strong).width());
        let body = wrap_detail(&self.detail, text_w, |t| cx.text().shape(t, FontId::UI, m.ui, th.desc_fg).width());
        let note_in = m.px(14.0) + m.px(8.0);
        let notes: Vec<Vec<String>> =
            self.notes.iter().map(|n| wrap_detail(n, text_w - note_in, |t| cx.text().shape(t, FontId::UI, m.ui, th.fg).width())).collect();
        // The Learn more block: `ui.label` lines (16 px), at most 10 shown, its own scroll.
        let (more_lh, more_pad) = (m.px(16.0), m.px(8.0));
        let more_w = text_w - more_pad * 2.0 - m.px(6.0);
        if self.expanded
            && let Some(text) = &self.learn_more
            && self.more_wrap.as_ref().is_none_or(|c| c.0 != more_w as u32)
        {
            let lines = wrap_detail(text, more_w, |t| cx.text().shape(t, FontId::UI, m.px(12.0), th.desc_fg).width());
            self.more_wrap = Some((more_w as u32, lines));
        }
        let more_total = self.more_wrap.as_ref().map_or(0, |c| c.1.len());
        self.more_visible = if self.expanded { more_total.min(10) } else { 0 };
        self.more_scroll = self.more_scroll.min(self.more_max_scroll());
        let mut h = pad + title_lh * title.len().max(1) as f32;
        if !body.is_empty() {
            h += m.px(8.0) + lh * body.len() as f32;
        }
        if !notes.is_empty() {
            h += m.px(8.0) + lh * notes.iter().map(|n| n.len().max(1)).sum::<usize>() as f32;
        }
        if self.learn_more.is_some() {
            h += m.px(8.0) + lh;
            if self.expanded {
                h += m.px(8.0) + more_lh * self.more_visible as f32 + more_pad * 2.0;
            }
        }
        h += m.px(20.0) + m.px(34.0) + pad + self.check_h(m);
        // Top at 30 % of the height (centred there), never above 40 px.
        let y = area.y + (area.h * 0.3 - h * 0.5).max(m.px(40.0));
        let r = Rect::new((area.x + (area.w - w) * 0.5).round(), y.round(), w, h);
        self.rect = r;
        crate::view_kit::popup_box(scene, th, m, r, m.px(14.0), th.surface_raised, th.popup_border, 2);
        let tx = r.x + pad;
        let mut yy = r.y + pad;
        if let Some(level) = self.level {
            let (icon, c) = match level {
                crate::notify::Level::Error => (crate::icons::Icon::Error, th.error_icon),
                crate::notify::Level::Warning => (crate::icons::Icon::Warning, th.warning_icon),
                crate::notify::Level::Info => (crate::icons::Icon::Info, th.info_icon),
            };
            let is = m.px(16.0);
            crate::icons::draw(scene, icon, Rect::new(tx, yy + (title_lh - is) * 0.5, is, is), c);
        }
        scene.push_clip(Rect::new(tx, r.y, text_w, r.h));
        for l in &title {
            let sl = cx.text().shape(l, UI_SEMIBOLD, title_fs, th.text_strong);
            scene.draw_text_line(&sl, Point::new(tx + icon_in, yy), title_lh);
            yy += title_lh;
        }
        if !body.is_empty() {
            yy += m.px(8.0);
            for l in &body {
                let sl = cx.text().shape(l, FontId::UI, m.ui, th.desc_fg);
                scene.draw_text_line(&sl, Point::new(tx, yy), lh);
                yy += lh;
            }
        }
        if !notes.is_empty() {
            yy += m.px(8.0);
            let is = m.px(14.0);
            for lines in &notes {
                crate::icons::draw(scene, crate::icons::Icon::Warning, Rect::new(tx, yy + (lh - is) * 0.5, is, is), th.warning_icon);
                for l in lines {
                    let sl = cx.text().shape(l, FontId::UI, m.ui, th.fg);
                    scene.draw_text_line(&sl, Point::new(tx + note_in, yy), lh);
                    yy += lh;
                }
            }
        }
        scene.pop_clip();
        self.learn_rect = Rect::ZERO;
        self.more_rect = Rect::ZERO;
        if self.learn_more.is_some() {
            yy += m.px(8.0);
            let slot = self.buttons.len();
            let hot = self.hover == Some(slot);
            let ll = cx.text().shape(LEARN_MORE, FontId::UI, m.ui, if hot { th.get("textLink.activeForeground", th.link_fg) } else { th.link_fg });
            let lr = Rect::new(tx, yy, ll.width().ceil(), lh);
            scene.draw_text_line(&ll, Point::new(lr.x, lr.y), lr.h);
            if self.selected == slot {
                crate::view_kit::focus_ring(scene, th, m, lr.inset_xy(-m.px(2.0), 0.0), m.px(4.0));
            }
            self.learn_rect = lr;
            self.hits.push((lr, slot));
            yy += lh;
            if self.expanded {
                yy += m.px(8.0);
                let br = Rect::new(tx, yy, text_w, more_lh * self.more_visible as f32 + more_pad * 2.0);
                self.more_rect = br;
                scene.rect(br, RectStyle { fill: th.editor_bg, border_color: th.popup_border, border_width: 1.0, radius: m.px(8.0) });
                scene.push_clip(br.inset(1.0));
                if let Some((_, lines)) = &self.more_wrap {
                    for (k, l) in lines.iter().skip(self.more_scroll).take(self.more_visible).enumerate() {
                        let sl = cx.text().shape(l, FontId::UI, m.px(12.0), th.desc_fg);
                        scene.draw_text_line(&sl, Point::new(br.x + more_pad, br.y + more_pad + more_lh * k as f32), more_lh);
                    }
                }
                scene.pop_clip();
                let max = self.more_max_scroll();
                if max > 0 {
                    let track = Rect::new(br.right() - m.px(7.0), br.y + m.px(4.0), m.px(4.0), br.h - m.px(8.0));
                    let th_h = (track.h * self.more_visible as f32 / more_total.max(1) as f32).max(m.px(16.0));
                    let ty = track.y + (track.h - th_h) * (self.more_scroll as f32 / max as f32);
                    scene.fill_rounded(Rect::new(track.x, ty, track.w, th_h), track.w * 0.5, th.get("scrollbarSlider.background", th.desc_fg.fade(0.45)));
                }
            }
        }
        self.paint_buttons(scene, cx, r, th, m);
        scene.pop_layer();
    }
}

/// The link of [`Modal::learn_more`].
const LEARN_MORE: &str = "Learn more";

pub use crate::view_kit::wrap_detail;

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

    /// A review list's first button is no focus
    /// stop and answers nothing while disabled; once the list's end was shown it takes the focus
    /// by Tab and answers Enter or Space, past its own guard; Enter on the default cancels.
    #[test]
    fn a_read_first_button_answers_keys_only_when_enabled_focused_and_past_its_guard() {
        let make = || shown(Modal::new("m", "", &["Confirm", "Cancel"], 1, |_, _, _| {}).with_summary(Summary::new(Vec::new(), "", vec![DetailRow::line("a", Tone::Normal)])).after_reading());
        // disabled: Tab never lands on it, nothing answers it
        let mut m = make();
        for _ in 0..4 {
            assert_eq!(chosen_at(&mut m, key(Key::Tab), LATER), None);
            assert_ne!(m.selected, 0, "a disabled Confirm takes no focus");
        }
        assert_eq!(chosen_at(&mut m, key(Key::Left), LATER), None);
        assert_ne!(m.selected, 0);
        // Enter on the default: Cancel
        let mut m = make();
        assert_eq!(chosen_at(&mut m, key(Key::Enter), LATER), Some(1));
        // enabled (the end shown): Tab to it; a key inside its guard answers nothing
        let mut m = make();
        m.summary.as_mut().unwrap().seen_end = true;
        let t = LATER;
        assert_eq!(chosen_at(&mut m, key(Key::Tab), t), None);
        assert_eq!(m.selected, 0, "Tab reaches the enabled Confirm");
        assert_eq!(chosen_at(&mut m, key(Key::Enter), t + Duration::from_millis(100)), None, "inside its guard");
        assert_eq!(chosen_at(&mut m, key(Key::Enter), t + INPUT_GUARD), Some(0));
        let mut m = make();
        m.summary.as_mut().unwrap().seen_end = true;
        assert_eq!(chosen_at(&mut m, key(Key::Tab), t), None);
        assert_eq!(chosen_at(&mut m, key(Key::Space), t + INPUT_GUARD), Some(0), "Space as Enter");
        // enabled but focused by nobody: Enter answers the focused Cancel
        let mut m = make();
        m.summary.as_mut().unwrap().seen_end = true;
        assert_eq!(chosen_at(&mut m, key(Key::Enter), t + INPUT_GUARD), Some(1));
    }

    /// The review's list read at one width is not read at
    /// another. A new wrap width lays the list out again and starts the count again for every
    /// row, and the gated buttons wait again for the list and for their own guard; a paint at
    /// the same wrap width keeps what was read. Everything is read from what is painted.
    #[test]
    fn a_new_width_restarts_the_count_for_every_row() {
        use ferrum_gfx::{Size, TextConfig};
        let mut cx = Cx::offscreen(TextConfig::default(), Size::new(1200.0, 800.0), 1.0);
        let metrics = Metrics::new(0.0, 14.0, &mut cx);
        let th = UiTheme::new(crate::theme::load_theme("Dark+"));
        let rows: Vec<DetailRow> = (0..40).map(|i| DetailRow::line(format!("setting {i}"), Tone::Normal)).collect();
        let mut sum = Summary::new(Vec::new(), "", rows);
        sum.expanded = true;
        let mut m = shown(Modal::new("m", "", &["Confirm", "Restore", "Cancel"], 2, |_, _, _| {}).with_summary(sum).after_reading_for(2));
        // one paint at a dialog area `w` wide; what it painted, as the dump and the buttons say
        let paint = |m: &mut Modal, cx: &mut Cx, w: f32| {
            let mut scene = Scene::new(Size::new(1200.0, 800.0), 1.0);
            m.paint(&mut scene, cx, Rect::new(0.0, 0.0, w, 700.0), &th, &metrics);
            let d = m.summary.as_ref().unwrap().dump();
            (d["seenEnd"].as_bool().unwrap(), d["progress"].clone(), m.button_enabled(0), m.button_enabled(1))
        };
        // read to the end at 800
        let mut last = paint(&mut m, &mut cx, 800.0);
        assert!(!last.0 && !last.2 && !last.3, "a 40-row list does not fit: {last:?}");
        // (the first paint marks the lines it shows: the count is what one window of the list is)
        let first_count = last.1.clone();
        assert_eq!(first_count, "Read to the end to confirm: 18 of 40 settings seen.");
        for _ in 0..80 {
            if last.0 {
                break;
            }
            let s = m.summary.as_mut().unwrap();
            s.scroll = (s.scroll + s.visible).min(s.max_scroll());
            last = paint(&mut m, &mut cx, 800.0);
        }
        assert_eq!(last, (true, serde_json::Value::Null, true, true), "read to the end");
        let center = |m: &Modal, i: usize| {
            let r = m.button_rects()[i];
            Point::new(r[0] + r[2] / 2.0, r[1] + r[3] / 2.0)
        };
        let click = |m: &mut Modal, at: Duration| {
            let p = center(m, 0);
            let down = chosen_at(m, Event::MouseDown { button: MouseButton::Left, pos: p, click_count: 1, mods: Modifiers::NONE }, at);
            let up = chosen_at(m, Event::MouseUp { button: MouseButton::Left, pos: p, mods: Modifiers::NONE }, at);
            (down, up)
        };
        let t1 = LATER;
        assert_eq!(chosen_at(&mut m, Event::MouseMove { pos: Point::new(1.0, 1.0), mods: Modifiers::NONE }, t1), None);
        assert_eq!(click(&mut m, t1 + Duration::from_millis(100)), (None, None), "inside the guard");
        // a paint at the same wrap width (the area is wider, the dialog is as wide) keeps the marks
        let same = paint(&mut m, &mut cx, 1000.0);
        assert_eq!(same, (true, serde_json::Value::Null, true, true), "same wrap width: still read");
        // a new width: nothing of it was read
        let narrower = paint(&mut m, &mut cx, 580.0);
        assert!(!narrower.0 && !narrower.2 && !narrower.3, "the gated buttons are disabled again: {narrower:?}");
        assert_eq!(narrower.1, first_count, "the count starts again: one window of the list, not the whole of it");
        assert_eq!(click(&mut m, t1 + INPUT_GUARD * 2), (None, None), "a disabled Confirm answers nothing");
        // read it again at 580: Confirm waits for its own guard from the first event after
        m.summary.as_mut().unwrap().scroll = 0;
        let mut last = paint(&mut m, &mut cx, 580.0);
        for _ in 0..80 {
            if last.0 {
                break;
            }
            let s = m.summary.as_mut().unwrap();
            s.scroll = (s.scroll + s.visible).min(s.max_scroll());
            last = paint(&mut m, &mut cx, 580.0);
        }
        assert_eq!(last, (true, serde_json::Value::Null, true, true), "read again");
        let t2 = t1 + INPUT_GUARD * 10;
        assert_eq!(chosen_at(&mut m, Event::MouseMove { pos: Point::new(1.0, 1.0), mods: Modifiers::NONE }, t2), None);
        assert_eq!(click(&mut m, t2 + Duration::from_millis(100)), (None, None), "its own guard starts again");
        let (down, up) = click(&mut m, t2 + INPUT_GUARD);
        assert_eq!((down, up), (None, Some(0)), "past it the click answers");
    }

    /// A list that fit at its first paint (its end shown at once, the
    /// dialog's own guard long past) still fits at a new width, but it was laid out and read again
    /// there: the buttons wait their own guard again from the first event after, not the old one.
    #[test]
    fn a_list_that_still_fits_at_a_new_width_waits_its_guard_again() {
        use ferrum_gfx::{Size, TextConfig};
        let mut cx = Cx::offscreen(TextConfig::default(), Size::new(1200.0, 800.0), 1.0);
        let metrics = Metrics::new(0.0, 14.0, &mut cx);
        let th = UiTheme::new(crate::theme::load_theme("Dark+"));
        let rows: Vec<DetailRow> = (0..3).map(|i| DetailRow::line(format!("setting {i}"), Tone::Normal)).collect();
        let mut sum = Summary::new(Vec::new(), "", rows);
        sum.expanded = true;
        let mut m = shown(Modal::new("m", "", &["Confirm", "Cancel"], 1, |_, _, _| {}).with_summary(sum).after_reading());
        let paint = |m: &mut Modal, cx: &mut Cx, w: f32| {
            let mut scene = Scene::new(Size::new(1200.0, 800.0), 1.0);
            m.paint(&mut scene, cx, Rect::new(0.0, 0.0, w, 700.0), &th, &metrics);
            (m.summary.as_ref().unwrap().dump()["seenEnd"].as_bool().unwrap(), m.button_enabled(0))
        };
        let click = |m: &mut Modal, at: Duration| {
            let r = m.button_rects()[0];
            let p = Point::new(r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
            let down = chosen_at(m, Event::MouseDown { button: MouseButton::Left, pos: p, click_count: 1, mods: Modifiers::NONE }, at);
            (down, chosen_at(m, Event::MouseUp { button: MouseButton::Left, pos: p, mods: Modifiers::NONE }, at))
        };
        let away = Event::MouseMove { pos: Point::new(1.0, 1.0), mods: Modifiers::NONE };
        assert_eq!(paint(&mut m, &mut cx, 800.0), (true, true), "the list fits: read at its first paint");
        assert_eq!(chosen_at(&mut m, away.clone(), LATER), None);
        assert_eq!(click(&mut m, LATER).1, Some(0), "past the dialog's own guard Confirm answers");
        // a new width, the list still fits
        assert_eq!(paint(&mut m, &mut cx, 580.0), (true, true), "read again at once");
        let t = LATER * 5;
        assert_eq!(chosen_at(&mut m, away, t), None);
        assert_eq!(click(&mut m, t + Duration::from_millis(100)), (None, None), "inside the new guard");
        assert_eq!(click(&mut m, t + INPUT_GUARD).1, Some(0), "past it");
    }

    /// The focus on a gated button that a new width disabled goes
    /// back to the default; once the list is read again an Enter answers the default, not Confirm.
    #[test]
    fn a_new_width_takes_the_focus_off_a_disabled_button() {
        use ferrum_gfx::{Size, TextConfig};
        let mut cx = Cx::offscreen(TextConfig::default(), Size::new(1200.0, 800.0), 1.0);
        let metrics = Metrics::new(0.0, 14.0, &mut cx);
        let th = UiTheme::new(crate::theme::load_theme("Dark+"));
        let rows: Vec<DetailRow> = (0..40).map(|i| DetailRow::line(format!("setting {i}"), Tone::Normal)).collect();
        let mut sum = Summary::new(Vec::new(), "", rows);
        sum.expanded = true;
        let mut m = shown(Modal::new("m", "", &["Confirm", "Cancel"], 1, |_, _, _| {}).with_summary(sum).after_reading());
        let paint = |m: &mut Modal, cx: &mut Cx, w: f32| {
            let mut scene = Scene::new(Size::new(1200.0, 800.0), 1.0);
            m.paint(&mut scene, cx, Rect::new(0.0, 0.0, w, 700.0), &th, &metrics);
            m.summary.as_ref().unwrap().dump()["seenEnd"].as_bool().unwrap()
        };
        let read = |m: &mut Modal, cx: &mut Cx, w: f32| {
            m.summary.as_mut().unwrap().scroll = 0;
            let mut done = paint(m, cx, w);
            for _ in 0..80 {
                if done {
                    break;
                }
                let s = m.summary.as_mut().unwrap();
                s.scroll = (s.scroll + s.visible).min(s.max_scroll());
                done = paint(m, cx, w);
            }
            assert!(done, "read to the end at {w}");
        };
        read(&mut m, &mut cx, 800.0);
        assert_eq!(chosen_at(&mut m, key(Key::Tab), LATER), None);
        assert_eq!(m.selected, 0, "Tab reached the enabled Confirm");
        assert!(!paint(&mut m, &mut cx, 580.0), "a new width: not read");
        assert_eq!(m.selected, m.default, "the focus left the disabled Confirm");
        read(&mut m, &mut cx, 580.0);
        let t = LATER * 5;
        assert_eq!(chosen_at(&mut m, Event::MouseMove { pos: Point::new(1.0, 1.0), mods: Modifiers::NONE }, t), None);
        assert_eq!(chosen_at(&mut m, key(Key::Enter), t + INPUT_GUARD), Some(1), "Enter answers Cancel, the default, not Confirm");
    }

    /// What the wrap depends on besides the area is the
    /// metrics (zoom scales the font and every pad); a zoom change at the same area is a new
    /// wrap width, so it lays the list out again and the count starts again.
    #[test]
    fn a_zoom_change_at_the_same_area_restarts_the_count() {
        use ferrum_gfx::{Size, TextConfig};
        let mut cx = Cx::offscreen(TextConfig::default(), Size::new(1200.0, 800.0), 1.0);
        let (m0, m1) = (Metrics::new(0.0, 14.0, &mut cx), Metrics::new(1.0, 14.0, &mut cx));
        let th = UiTheme::new(crate::theme::load_theme("Dark+"));
        let rows: Vec<DetailRow> = (0..40).map(|i| DetailRow::line(format!("setting {i}"), Tone::Normal)).collect();
        let mut sum = Summary::new(Vec::new(), "", rows);
        sum.expanded = true;
        let mut m = shown(Modal::new("m", "", &["Confirm", "Cancel"], 1, |_, _, _| {}).with_summary(sum).after_reading());
        let paint = |m: &mut Modal, cx: &mut Cx, mt: &Metrics| {
            let mut scene = Scene::new(Size::new(1200.0, 800.0), 1.0);
            m.paint(&mut scene, cx, Rect::new(0.0, 0.0, 1000.0, 700.0), &th, mt);
            m.summary.as_ref().unwrap().dump()["seenEnd"].as_bool().unwrap()
        };
        let mut done = paint(&mut m, &mut cx, &m0);
        for _ in 0..80 {
            if done {
                break;
            }
            let s = m.summary.as_mut().unwrap();
            s.scroll = (s.scroll + s.visible).min(s.max_scroll());
            done = paint(&mut m, &mut cx, &m0);
        }
        assert!(done && m.button_enabled(0), "read at zoom 0");
        assert!(!paint(&mut m, &mut cx, &m1), "a zoom change: not read");
        assert!(!m.button_enabled(0), "Confirm is disabled again");
    }

    /// Confirm · Restore · Cancel over one list. The
    /// second gated button waits for the list and for its own guard exactly as the first does:
    /// before the list was read, Tab, Left and Right never land on it and a click answers nothing;
    /// once read, Enter, Space and a press inside its guard answer nothing, after it they do.
    #[test]
    fn two_read_first_buttons_each_wait_for_the_list_and_their_guard() {
        let make = || shown(Modal::new("m", "", &["Confirm", "Restore", "Cancel"], 2, |_, _, _| {}).with_summary(Summary::new(Vec::new(), "", vec![DetailRow::line("a", Tone::Normal)])).after_reading_for(2));
        let restore = Rect::new(100.0, 100.0, 80.0, 30.0);
        let at = Point::new(120.0, 110.0);
        let press = Event::MouseDown { button: MouseButton::Left, pos: at, click_count: 1, mods: Modifiers::NONE };
        let release = Event::MouseUp { button: MouseButton::Left, pos: at, mods: Modifiers::NONE };
        // not read: both disabled, Cancel focused
        let mut m = make();
        assert_eq!((m.button_enabled(0), m.button_enabled(1), m.button_enabled(2)), (false, false, true));
        for _ in 0..5 {
            assert_eq!(chosen_at(&mut m, key(Key::Tab), LATER), None);
            assert!(m.selected != 0 && m.selected != 1, "Tab lands on a disabled button: {}", m.selected);
        }
        let mut m = make();
        assert_eq!(chosen_at(&mut m, key(Key::Left), LATER), None);
        assert_eq!(m.selected, 2, "Left skips nothing onto a disabled Restore");
        m.selected = 0;
        assert_eq!(chosen_at(&mut m, key(Key::Right), LATER), None);
        assert_ne!(m.selected, 1, "Right lands on a disabled Restore");
        let mut m = make();
        m.hits.push((restore, 1));
        assert_eq!(chosen_at(&mut m, press.clone(), LATER), None);
        assert_eq!(chosen_at(&mut m, release.clone(), LATER), None, "a click on a disabled Restore");
        // read at LATER: Restore enabled, its guard runs from the first event after
        let read = |m: &mut Modal| m.summary.as_mut().unwrap().seen_end = true;
        let t = LATER;
        let inside = t + Duration::from_millis(100);
        let past = t + INPUT_GUARD;
        let focus_restore = |m: &mut Modal| {
            read(m);
            assert_eq!(chosen_at(m, key(Key::Left), t), None);
            assert_eq!(m.selected, 1, "Left reaches the enabled Restore");
        };
        let mut m = make();
        focus_restore(&mut m);
        assert_eq!(chosen_at(&mut m, key(Key::Enter), inside), None, "Enter inside Restore's guard");
        assert_eq!(chosen_at(&mut m, key(Key::Enter), past), Some(1));
        let mut m = make();
        focus_restore(&mut m);
        assert_eq!(chosen_at(&mut m, key(Key::Space), inside), None, "Space inside Restore's guard");
        assert_eq!(chosen_at(&mut m, key(Key::Space), past), Some(1));
        let mut m = make();
        m.hits.push((restore, 1));
        read(&mut m);
        assert_eq!(chosen_at(&mut m, Event::MouseMove { pos: Point::new(1.0, 1.0), mods: Modifiers::NONE }, t), None);
        assert_eq!(chosen_at(&mut m, press.clone(), inside), None);
        assert_eq!(chosen_at(&mut m, release.clone(), inside), None, "a click inside Restore's guard");
        assert_eq!(chosen_at(&mut m, press.clone(), past), None);
        assert_eq!(chosen_at(&mut m, release.clone(), past), Some(1), "a click after it");
        // Tab reaches both once read: Confirm first, then Restore
        let mut m = make();
        read(&mut m);
        assert_eq!(chosen_at(&mut m, key(Key::Tab), t), None);
        assert_eq!(m.selected, 0);
        assert_eq!(chosen_at(&mut m, key(Key::Tab), t), None);
        assert_eq!(m.selected, 1);
        // Enter on the default answers Cancel, read or not
        let mut m = make();
        read(&mut m);
        assert_eq!(chosen_at(&mut m, key(Key::Enter), past), Some(2));
        // one gated button (after_reading): Restore would answer at once (the control)
        let mut m = shown(Modal::new("m", "", &["Confirm", "Restore", "Cancel"], 2, |_, _, _| {}).with_summary(Summary::new(Vec::new(), "", vec![DetailRow::line("a", Tone::Normal)])).after_reading());
        assert!(m.button_enabled(1));
        assert_eq!(chosen_at(&mut m, key(Key::Left), LATER), None);
        assert_eq!(chosen_at(&mut m, key(Key::Enter), LATER), Some(1));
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

    /// The "Show Details" disclosure: reached with Tab right before the cancel button (Tab
    /// from the default still lands on the first action button), decides nothing, and
    /// expanding re-arms the guard and returns the focus to the safe default.
    #[test]
    fn the_details_disclosure_is_safe_and_rearms_the_guard() {
        let sum = Summary::new(vec![("Not loaded: hooks (1 file)".into(), Tone::Normal)], "Ferrum asks again when these files change.", vec![DetailRow::head("CLAUDE.md", Some(("May be read", Tone::Warning)))]);
        let mk = || shown(Modal::new("q", "full text", &["Start Agent", "Cancel"], 1, |_, _, _| {}).with_summary(sum.clone()));
        let mut m = mk();
        assert_eq!((m.default, m.selected, m.toggle_slot()), (1, 1, Some(2)));
        // Tab from Cancel: Start Agent first (as without a disclosure), then Show Details.
        assert_eq!(chosen(&mut m, key(Key::Tab)), None);
        assert_eq!(m.selected, 0);
        assert_eq!(chosen(&mut m, key(Key::Tab)), None);
        assert_eq!(m.selected, 2);
        // Enter on it expands; nothing is chosen; the guard starts over, focus on Cancel.
        assert_eq!(chosen(&mut m, key(Key::Enter)), None);
        assert!(m.summary.as_ref().unwrap().expanded);
        assert_eq!(m.selected, 1, "focus is back on the safe default");
        assert!(m.guarded(LATER + Duration::from_millis(399)) && !m.guarded(LATER + INPUT_GUARD));
        // inside the new guard nothing is taken: not Tab + Enter onto Start Agent
        assert_eq!(chosen_at(&mut m, key(Key::Tab), LATER + Duration::from_millis(100)), None);
        assert_eq!(chosen_at(&mut m, key(Key::Enter), LATER + Duration::from_millis(200)), None);
        assert_eq!(m.selected, 1);
        // after it: Enter is Cancel; Start Agent still needs the deliberate move
        let after = LATER + INPUT_GUARD;
        let mut m2 = mk();
        chosen(&mut m2, Event::KeyDown { key: Key::Tab, mods: Modifiers::SHIFT, text: None, repeat: false });
        assert_eq!(m2.selected, 2, "Shift+Tab from Cancel reaches the disclosure");
        chosen(&mut m2, key(Key::Enter));
        assert_eq!(chosen_at(&mut m2, key(Key::Enter), after), Some(1));
        assert_eq!(chosen_at(&mut m, key(Key::Tab), after), None);
        assert_eq!(chosen_at(&mut m, key(Key::Enter), after), Some(0));
        // arrows never land on the disclosure; Space never activates it
        let mut m = mk();
        chosen(&mut m, key(Key::Right));
        assert_eq!(m.selected, 1);
        chosen(&mut m, key(Key::Tab));
        chosen(&mut m, key(Key::Tab));
        assert_eq!(chosen(&mut m, key(Key::Space)), None);
        assert!(!m.summary.as_ref().unwrap().expanded);
        // mouse: press + release on the disclosure toggles, a press inside the guard does not
        let mut m = mk();
        let r = Rect::new(10.0, 10.0, 90.0, 20.0);
        m.hits = vec![(r, 2)];
        let at = Point::new(20.0, 20.0);
        let down = Event::MouseDown { button: MouseButton::Left, pos: at, click_count: 1, mods: Modifiers::NONE };
        let up = Event::MouseUp { button: MouseButton::Left, pos: at, mods: Modifiers::NONE };
        assert_eq!(chosen_at(&mut m, down.clone(), Duration::from_millis(50)), None);
        assert_eq!(chosen_at(&mut m, up.clone(), LATER), None);
        assert!(!m.summary.as_ref().unwrap().expanded, "a press inside the guard is not a click");
        m.hits = vec![(r, 2)];
        chosen_at(&mut m, down, LATER);
        assert_eq!(chosen_at(&mut m, up, LATER), None);
        assert!(m.summary.as_ref().unwrap().expanded);
        assert_eq!(m.button_rects().len(), 0, "the disclosure is not a choice");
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

    fn checked_modal() -> (Modal, std::rc::Rc<std::cell::Cell<bool>>) {
        let st = std::rc::Rc::new(std::cell::Cell::new(false));
        let m = shown(Modal::new("Import?", "", &["Import", "Cancel"], 1, |_, _, _| {}).with_check("Replace existing", st.clone()));
        (m, st)
    }

    /// Tab (from the default Cancel the order wraps to the row), Enter toggles, decides
    /// nothing and re-arms the guard.
    #[test]
    fn the_check_row_toggles_with_enter_and_rearms_the_guard() {
        let (mut m, st) = checked_modal();
        assert_eq!(chosen(&mut m, key(Key::Tab)), None);
        assert_eq!(m.selected, m.check_slot().unwrap());
        assert_eq!(chosen(&mut m, key(Key::Enter)), None);
        assert!(st.get());
        assert_eq!(m.selected, 1, "focus is back on the safe default");
        // an Enter right after is swallowed by the guard (it would take Cancel otherwise)
        assert_eq!(chosen_at(&mut m, key(Key::Enter), LATER + Duration::from_millis(100)), None);
        assert!(st.get());
        // Tab order: row before the buttons, after the disclosure when there is one
        let m2 = shown(Modal::new("q", "", &["A", "B"], 1, |_, _, _| {}).with_summary(Summary::new(vec![], "", vec![])).with_check("x", st.clone()));
        let seq = m2.tab_order();
        let (d, c) = (m2.toggle_slot().unwrap(), m2.check_slot().unwrap());
        assert_eq!(seq.iter().position(|i| *i == c), seq.iter().position(|i| *i == d).map(|p| p + 1));
    }

    #[test]
    fn the_check_row_never_chooses_a_button() {
        let (mut m, st) = checked_modal();
        chosen(&mut m, key(Key::Tab));
        let slot = m.check_slot().unwrap();
        assert_eq!(chosen(&mut m, key(Key::Space)), None);
        assert_eq!(chosen(&mut m, key(Key::Char('y'))), None);
        assert_eq!(chosen(&mut m, Event::TextInput("yes".into())), None);
        assert_eq!(m.selected, slot);
        assert!(!st.get());
        assert_eq!(chosen(&mut m, key(Key::Enter)), None, "Enter on the row never picks a button");
    }

    #[test]
    fn a_click_on_the_check_row_toggles_it() {
        let (mut m, st) = checked_modal();
        let slot = m.check_slot().unwrap();
        let r = Rect::new(10.0, 10.0, 200.0, 20.0);
        let at = Point::new(20.0, 20.0);
        let down = Event::MouseDown { button: MouseButton::Left, pos: at, click_count: 1, mods: Modifiers::NONE };
        let up = Event::MouseUp { button: MouseButton::Left, pos: at, mods: Modifiers::NONE };
        m.hits = vec![(r, slot)];
        chosen_at(&mut m, down, LATER);
        assert_eq!(chosen_at(&mut m, up.clone(), LATER), None);
        assert!(st.get());
        // a release without a press on the row does nothing; the guard restarted
        m.hits = vec![(r, slot)];
        assert_eq!(chosen_at(&mut m, up, LATER + Duration::from_millis(10)), None);
        assert!(st.get());
        assert!(m.guarded(LATER + Duration::from_millis(399)));
    }

    #[test]
    fn a_disabled_check_row_is_skipped_by_tab_and_does_not_toggle() {
        let (m, st) = checked_modal();
        let mut m = m.check_enabled(false);
        assert!(!m.tab_order().contains(&m.check_slot().unwrap()));
        chosen(&mut m, key(Key::Tab));
        assert_eq!(m.selected, 0);
        let slot = m.check_slot().unwrap();
        m.selected = slot;
        assert_eq!(chosen(&mut m, key(Key::Enter)), None);
        assert!(!st.get());
        let r = Rect::new(10.0, 10.0, 200.0, 20.0);
        let at = Point::new(20.0, 20.0);
        m.hits = vec![(r, slot)];
        chosen(&mut m, Event::MouseDown { button: MouseButton::Left, pos: at, click_count: 1, mods: Modifiers::NONE });
        chosen(&mut m, Event::MouseUp { button: MouseButton::Left, pos: at, mods: Modifiers::NONE });
        assert!(!st.get());
    }

    type Ticks = (std::rc::Rc<std::cell::Cell<bool>>, std::rc::Rc<std::cell::Cell<bool>>);

    /// A dialog whose details list has two rows with a check box each (the Vault's review of
    /// rows that grant access) and one without.
    /// A list of 100 000 rows wraps only the rows it shows (a paint of a huge
    /// review list costs what its visible part costs), and every row can still be scrolled to.
    #[test]
    fn a_huge_details_list_wraps_only_what_it_shows() {
        let rows: Vec<DetailRow> = (0..100_000).map(|i| DetailRow::line(format!("row {i}"), Tone::Normal)).collect();
        let mut s = Summary::new(vec![], "", rows);
        s.expanded = true;
        let calls = std::cell::Cell::new(0usize);
        // each row wraps to two lines
        let wrap = |i: usize| {
            calls.set(calls.get() + 1);
            vec![format!("row {i}"), "more".to_string()]
        };
        let shown = s.lay_out_visible(500, 18, &wrap);
        assert!(calls.get() <= 18, "only the visible rows were wrapped: {}", calls.get());
        assert_eq!(shown.len(), 18);
        assert_eq!((shown[0].1.as_str(), shown[1].1.as_str(), shown[2].1.as_str()), ("row 0", "more", "row 1"));
        assert!(shown[0].2 && !shown[1].2 && shown[2].2, "first lines are marked");
        // the end is reachable, and what is there is the last row
        for _ in 0..4 {
            s.scroll = s.max_scroll();
            let _ = s.lay_out_visible(500, 18, &wrap);
        }
        s.scroll = s.max_scroll();
        let shown = s.lay_out_visible(500, 18, &wrap);
        assert_eq!(shown.last().map(|l| l.0), Some(99_999), "the last row is shown at the end");
        assert!(calls.get() < 200, "still only what was shown: {}", calls.get());
        // a new width wraps again
        let before = calls.get();
        let _ = s.lay_out_visible(400, 18, &wrap);
        assert!(calls.get() > before);
    }

    /// The list's height and the focus scroll come from the rows as laid out,
    /// in the same paint (no second frame, no timer): a value that wraps is whole on the first
    /// frame, and a focused box far down is drawn where the focus is.
    #[test]
    fn the_first_paint_sizes_the_list_and_the_focus_from_the_wrapped_rows() {
        // a field name and a long value wrapping to three lines: four lines, all shown
        let rows = vec![DetailRow::line("base URL", Tone::Normal), DetailRow::line("was → now", Tone::Normal)];
        let mut s = Summary::new(vec![], "", rows);
        s.expanded = true;
        let wrap = |i: usize| if i == 0 { vec!["base URL".to_string()] } else { vec!["a".to_string(), "b".to_string(), "c".to_string()] };
        let (visible, shown) = s.settle(500, 18, None, &wrap);
        assert_eq!(visible, 4, "the list is as tall as its wrapped lines");
        assert_eq!(shown.iter().map(|l| l.1.as_str()).collect::<Vec<_>>(), ["base URL", "a", "b", "c"]);
        // ten rows of three lines in room for six; the focus goes to the last row at once
        let rows: Vec<DetailRow> = (0..10).map(|i| DetailRow::line(format!("row {i}"), Tone::Normal)).collect();
        let mut s = Summary::new(vec![], "", rows);
        s.expanded = true;
        let wrap = |i: usize| vec![format!("row {i}"), "x".to_string(), "y".to_string()];
        let (visible, shown) = s.settle(500, 6, Some(9), &wrap);
        assert_eq!(visible, 6);
        assert_eq!(shown.len(), 6);
        assert!(shown.iter().any(|l| l.0 == 9 && l.2), "the focused row's first line (its box) is drawn: {shown:?}");
        assert_eq!(shown.last().map(|l| (l.0, l.1.as_str())), Some((9, "y")), "and its whole text");
        // a far focus in a huge list still wraps only about what is shown
        let rows: Vec<DetailRow> = (0..100_000).map(|i| DetailRow::line(format!("row {i}"), Tone::Normal)).collect();
        let mut s = Summary::new(vec![], "", rows);
        s.expanded = true;
        let calls = std::cell::Cell::new(0usize);
        let wrap = |i: usize| {
            calls.set(calls.get() + 1);
            vec![format!("row {i}"), "more".to_string()]
        };
        let (_, shown) = s.settle(500, 18, Some(99_999), &wrap);
        assert!(shown.iter().any(|l| l.0 == 99_999 && l.2), "the last row's box is drawn");
        assert!(calls.get() < 60, "only about what is shown was wrapped: {}", calls.get());
    }

    /// A dialog-sized list (the project-configuration dialog has about 37 lines) knows its
    /// true length at the first paint: Page Down moves a whole page and End reaches the end
    /// at once, even when the rows below the first window wrap to more than one line. (With
    /// the rows not laid out yet counted as one line each, Page Down stopped 4 lines short
    /// and End did not reach the last line.)
    #[test]
    fn a_dialog_sized_list_pages_and_ends_by_its_true_length() {
        let rows: Vec<DetailRow> = (0..30).map(|i| DetailRow::line(format!("row {i}"), Tone::Normal)).collect();
        let mut s = Summary::new(vec![], "", rows);
        s.expanded = true;
        // the first 20 rows are one line, the last 10 three lines: 50 lines
        let wrap = |i: usize| if i < 20 { vec![format!("row {i}")] } else { vec!["a".to_string(), "b".to_string(), "c".to_string()] };
        let (visible, _) = s.settle(500, 18, None, &wrap);
        assert_eq!(visible, 18);
        assert_eq!(s.total_lines(), 50, "every row is laid out at the first paint");
        s.scroll_by(2);
        s.scroll_by(17);
        assert_eq!(s.scroll, 19, "two lines, then a page of 17");
        s.scroll = s.max_scroll();
        let _ = s.settle(500, 18, None, &wrap);
        assert_eq!(s.scroll, 50 - 18, "End shows the last line");
    }

    fn ticked_rows_modal() -> (Modal, Ticks) {
        let (a, b) = (std::rc::Rc::new(std::cell::Cell::new(false)), std::rc::Rc::new(std::cell::Cell::new(false)));
        let rows = vec![DetailRow::head("folder \"/w\": catalogs switch", None).with_check(a.clone()), DetailRow::line("(not confirmed) → on", Tone::Normal), DetailRow::head("folder \"/x\": catalogs switch", None).with_check(b.clone())];
        let mut s = Summary::new(vec![], "", rows);
        s.expanded = true;
        (shown(Modal::new("Confirm?", "", &["Confirm", "Cancel"], 1, |_, _, _| {}).with_summary(s)), (a, b))
    }

    /// Each box is ticked on its own (a focus move to it, then Enter; or a click), never by a
    /// key that is not aimed at it; ticking chooses no button and re-arms the guard.
    #[test]
    fn the_check_boxes_of_the_details_tick_one_at_a_time() {
        let (mut m, (a, b)) = ticked_rows_modal();
        assert!(!a.get() && !b.get(), "unticked by default");
        for k in [Key::Space, Key::Char('a'), Key::Char(' ')] {
            assert_eq!(chosen(&mut m, key(k)), None);
        }
        assert!(!a.get() && !b.get(), "no key ticks them all");
        // Shift+Tab from Cancel: the last box
        let back = Event::KeyDown { key: Key::Tab, mods: Modifiers::SHIFT, text: None, repeat: false };
        assert_eq!(chosen(&mut m, back), None);
        assert_eq!(chosen(&mut m, key(Key::Enter)), None, "Enter on a box ticks it and chooses nothing");
        assert!(b.get() && !a.get(), "only the focused box");
        // the guard starts again: an Enter right after does nothing
        assert_eq!(chosen_at(&mut m, key(Key::Enter), LATER + Duration::from_millis(100)), None);
        assert!(b.get());
        // a click on the other one's box ticks only that one
        let (mut m, (a, b)) = ticked_rows_modal();
        let r = Rect::new(10.0, 10.0, 200.0, 20.0);
        let at = Point::new(20.0, 20.0);
        let slot = m.buttons.len() + 2;
        m.hits = vec![(r, slot)];
        chosen(&mut m, Event::MouseDown { button: MouseButton::Left, pos: at, click_count: 1, mods: Modifiers::NONE });
        assert_eq!(chosen(&mut m, Event::MouseUp { button: MouseButton::Left, pos: at, mods: Modifiers::NONE }), None);
        assert!(a.get() && !b.get());
        assert!(m.guarded(LATER + Duration::from_millis(399)));
        // Confirm still needs its own deliberate move
        assert_eq!(chosen_at(&mut m, key(Key::Enter), LATER * 2), Some(1), "Enter takes Cancel");
        let dump = m.summary.as_ref().unwrap().dump();
        assert_eq!(dump["details"][0]["check"], true);
        assert_eq!(dump["details"][1]["check"], serde_json::Value::Null);
        assert_eq!(dump["details"][2]["check"], false);
    }

    /// A press held on the typed confirmation's
    /// button across an edit of the field answers nothing when it is released (the edit starts
    /// that button's guard again; only a new press after it counts).
    #[test]
    fn an_edit_of_the_typed_phrase_drops_a_held_press() {
        let mut m = shown(Modal::new("q", "", &["Turn On", "Cancel"], 1, |_, _, _| {}).with_phrase("Type yes", "yes"));
        let ch = |c: char| Event::KeyDown { key: Key::Char(c), mods: Modifiers::NONE, text: Some(c.to_string()), repeat: false };
        for c in "yes".chars() {
            assert_eq!(chosen(&mut m, ch(c)), None);
        }
        let r = Rect::new(10.0, 10.0, 80.0, 20.0);
        let at = Point::new(20.0, 20.0);
        let down = Event::MouseDown { button: MouseButton::Left, pos: at, click_count: 1, mods: Modifiers::NONE };
        let up = Event::MouseUp { button: MouseButton::Left, pos: at, mods: Modifiers::NONE };
        m.hits = vec![(r, 0)];
        let t = LATER + INPUT_GUARD;
        assert_eq!(chosen_at(&mut m, down.clone(), t), None);
        assert_eq!(m.pressed, Some(0), "the press counts: the phrase is typed, past its guard");
        // the field edited while the button is held (a character out, then back: the phrase again)
        assert_eq!(chosen_at(&mut m, key(Key::Backspace), t), None);
        assert_eq!(chosen_at(&mut m, ch('s'), t), None);
        assert!(m.phrase_typed());
        assert_eq!(chosen_at(&mut m, up.clone(), t + INPUT_GUARD), None, "the release of a press held across an edit answers nothing");
        // a new press after the edit's guard answers
        assert_eq!(chosen_at(&mut m, down, t + INPUT_GUARD * 2), None);
        assert_eq!(chosen_at(&mut m, up, t + INPUT_GUARD * 2), Some(0));
    }
}
