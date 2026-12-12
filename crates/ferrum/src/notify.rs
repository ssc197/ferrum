//! Toast notifications (bottom right, auto-dismiss). Call `wb.notify(Level::Error, msg)`.

use crate::icons::{self, Icon};
use crate::theme::UiTheme;
use crate::workbench::Metrics;
use ferrum_gfx::{Color, Cx, FontId, Point, Rect, Scene};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Info,
    Warning,
    Error,
}

/// A button on a toast: running `command` (with `args`) is what pressing it does.
#[derive(Clone, Debug, PartialEq)]
pub struct ToastAction {
    pub label: String,
    pub command: String,
    pub args: serde_json::Value,
}

impl ToastAction {
    pub fn new(label: &str, command: &str, args: serde_json::Value) -> Self {
        Self { label: label.to_string(), command: command.to_string(), args }
    }
}

#[derive(Clone, Debug)]
pub struct Toast {
    pub id: u64,
    pub level: Level,
    /// A leading mark painted left of the text in place of the level's icon (a terminal
    /// agent's toast carries its agent's mark).
    pub mark: Option<crate::mark::Mark>,
    pub message: String,
    pub expires: Instant,
    /// Identity for update-in-place ([`Notifications::push_keyed`]).
    pub key: Option<String>,
    pub actions: Vec<ToastAction>,
    /// Stays until dismissed (never expires; when the stack is full it is hidden, not lost).
    pub sticky: bool,
    /// A notice that sums up many per-item ones ("300 files have unsaved changes…"): kept
    /// in view while per-item notices come and go ([`Notifications::push_summary`]).
    pub summary: bool,
    /// Drawn as a person's request card (a collaboration join
    /// request). The message stays the accessible name and the dump-state text.
    pub card: Option<Box<JoinCard>>,
    /// "Show more" was activated: the message shows up to [`EXPANDED_LINES`] lines (with
    /// its own scroll) instead of [`COLLAPSED_LINES`] and the link.
    pub expanded: bool,
    /// First line shown while expanded (wheel over the toast).
    pub scroll: usize,
    /// The message wrapped to the toast's text width, and the shaped widths the layout
    /// needs (see [`Notifications::prepare`]).
    pub wrap: Option<ToastWrap>,
}

/// A toast's message wrapped for one text width, with the widths of its button labels and
/// of "Show more" (cached per (message, width, labels) like `modal.rs`'s details).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ToastWrap {
    message: String,
    width: u32,
    labels: Vec<String>,
    pub lines: Vec<String>,
    pub button_w: Vec<f32>,
    pub more_w: f32,
}

/// A message of at most this many lines is shown whole.
pub const FULL_LINES: usize = 4;
/// A longer one shows this many lines and "Show more" ...
pub const COLLAPSED_LINES: usize = 3;
/// ... which expands it to at most this many lines, with its own scroll.
pub const EXPANDED_LINES: usize = 12;

/// The join request card's content.
#[derive(Clone, Debug, PartialEq)]
pub struct JoinCard {
    /// "Ravi wants to join".
    pub title: String,
    pub initials: String,
    /// The colour the participant will get.
    pub color: Color,
    /// "from 100.91.4.22 · Tailscale".
    pub from: String,
    /// "Security code — check it matches Ravi's".
    pub code_label: String,
    /// "482 917".
    pub code: String,
}

/// The card's height (padding 18, a 36 px avatar row, the code block, the buttons; 14 px
/// between rows).
fn card_h(m: &Metrics) -> f32 {
    m.px(18.0) + m.px(36.0) + m.px(14.0) + m.px(46.0) + m.px(14.0) + m.px(34.0) + m.px(18.0)
}

/// Where one toast is drawn / hit-tested (pure function of the toast set, the area and the
/// metrics, so painting, mouse input and scripted tests agree).
#[derive(Clone, Debug)]
pub struct ToastBox {
    pub id: u64,
    pub rect: Rect,
    pub close: Rect,
    /// `(rect, index into Toast::actions)`.
    pub buttons: Vec<(Rect, usize)>,
    /// The "Show more" link, when the message is longer than [`FULL_LINES`] and collapsed.
    pub show_more: Option<Rect>,
    /// The message lines' area and how many lines it shows from `Toast::scroll`.
    pub text: Rect,
    pub visible: usize,
}

/// The toasts in view (at most [`MAX_TOASTS`], oldest first) and the sticky ones pushed out
/// of view by newer ones. Like VS Code's notification toasts: the newest are shown, a sticky
/// notice is never lost to a flood (it is hidden and counted on the status bar bell, and
/// comes back when a slot frees), and a summary notice stays in view.
#[derive(Default)]
pub struct Notifications {
    pub list: Vec<Toast>,
    /// Sticky toasts out of view, oldest first (bounded: [`HIDDEN_MAX`]).
    pub hidden: Vec<Toast>,
    next: u64,
    revision: u64,
    /// The toast with keyboard focus (`notifications.focusToasts`): Enter shows more,
    /// Up / Down move, Escape leaves. Join cards are never focused.
    pub focused: Option<u64>,
    /// The toast and the button or close cross the pointer is over.
    pub hover: Option<(u64, ToastHit)>,
}

/// What of a toast the pointer is over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToastHit {
    Close,
    /// An action button: the index into `Toast::actions`.
    Button(usize),
}

const MAX_TOASTS: usize = 4;
/// A toast with a wide button row grows to at most this wide (before the window's margin).
const MAX_TOAST_W: f32 = 600.0;

/// The button rows of a toast whose inner width is `inner`: `(action index, button width)`
/// in reading order, filled greedily; a button wider than the row is cut to the row (its
/// label is then elided, see [`label_elided`]).
fn button_rows(label_w: &[f32], inner: f32, m: &Metrics) -> Vec<Vec<(usize, f32)>> {
    let (pad, gap) = (m.px(28.0), m.px(8.0));
    let mut rows: Vec<Vec<(usize, f32)>> = Vec::new();
    let mut used = 0.0;
    for (i, lw) in label_w.iter().enumerate() {
        let bw = (lw + pad).min(inner.max(pad + 1.0));
        match rows.last_mut() {
            Some(row) if used + gap + bw <= inner + 0.01 => {
                row.push((i, bw));
                used += gap + bw;
            }
            _ => {
                rows.push(vec![(i, bw)]);
                used = bw;
            }
        }
    }
    rows
}

/// A button that was cut to the toast's width: its label is shown with an ellipsis (and
/// the full label is its tooltip).
pub fn label_elided(button: Rect, label_w: f32, m: &Metrics) -> bool {
    label_w + m.px(28.0) > button.w + 0.5
}

/// The fill and text colour of a toast button: the first is the primary one; a button under
/// the pointer takes the hover fill of its kind.
pub fn button_colors(th: &UiTheme, primary: bool, hot: bool) -> (Color, Color) {
    match (primary, hot) {
        (true, false) => (th.button_bg, th.button_fg),
        (true, true) => (th.button_hover_bg, th.button_fg),
        (false, false) => (th.button_secondary_bg, th.button_secondary_fg),
        (false, true) => (th.button_secondary_hover_bg, th.button_secondary_fg),
    }
}

impl Notifications {
    /// What the pointer at `pos` is over: a toast's close cross or one of its buttons (join
    /// cards included). Anything else of a toast is not.
    pub fn hit_at(&self, area: Rect, m: &Metrics, pos: Point) -> Option<(u64, ToastHit)> {
        let b = self.layout(area, m).into_iter().find(|b| b.rect.contains(pos))?;
        if b.close.contains(pos) {
            return Some((b.id, ToastHit::Close));
        }
        b.buttons.iter().find(|(r, _)| r.contains(pos)).map(|(_, i)| (b.id, ToastHit::Button(*i)))
    }

    /// Set what is hovered; true when it changed (the only time a repaint is due).
    pub fn set_hover(&mut self, hover: Option<(u64, ToastHit)>) -> bool {
        let changed = self.hover != hover;
        self.hover = hover;
        changed
    }

    /// The tooltip of the toast's button at `pos` (one layout for both): the full label of
    /// an action button that shows it elided, or "Clear Notification" on the close button;
    /// the button's rect with it, and whether it is the close cross.
    pub fn button_tip_at(&self, area: Rect, m: &Metrics, pos: Point) -> Option<(Rect, String, bool)> {
        let b = self.layout(area, m).into_iter().find(|b| b.rect.contains(pos))?;
        if b.close.contains(pos) {
            return Some((b.close, "Clear Notification".to_string(), true));
        }
        let t = self.list.iter().find(|t| t.id == b.id)?;
        let (r, i) = b.buttons.iter().find(|(r, _)| r.contains(pos))?;
        let lw = t.wrap.as_ref()?.button_w.get(*i).copied()?;
        label_elided(*r, lw, m).then(|| (*r, t.actions[*i].label.clone(), false))
    }
}

/// Most sticky toasts kept out of view (the oldest go first).
const HIDDEN_MAX: usize = 200;

impl Notifications {
    /// Bumped whenever the visible toast set changes (cheap "did it change" check).
    pub fn version(&self) -> u64 {
        self.revision
    }

    fn ttl(level: Level) -> Duration {
        match level {
            Level::Info => Duration::from_secs(6),
            Level::Warning => Duration::from_secs(10),
            Level::Error => Duration::from_secs(15),
        }
    }

    /// Add a toast; returns its id.
    pub fn push(&mut self, level: Level, message: &str) -> u64 {
        self.next += 1;
        self.revision += 1;
        // Coalesce duplicates.
        self.list.retain(|t| t.key.is_some() || t.message != message);
        self.list.push(Toast {
            id: self.next,
            level,
            mark: None,
            message: message.to_string(),
            expires: Instant::now() + Self::ttl(level),
            key: None,
            actions: Vec::new(),
            sticky: false,
            summary: false,
            card: None,
            expanded: false,
            scroll: 0,
            wrap: None,
        });
        self.evict();
        self.next
    }

    /// Add or update THE toast with `key`: a second call with the same key replaces the
    /// message / level / buttons in place (same slot, same id) instead of stacking another.
    /// Identical content only renews the expiry and is not a visible change.
    pub fn push_keyed(&mut self, key: &str, level: Level, message: &str, actions: Vec<ToastAction>, sticky: bool) -> u64 {
        self.push_keyed_as(key, level, message, actions, sticky, false)
    }

    /// [`push_keyed`](Self::push_keyed) of a sticky notice that sums up per-item notices:
    /// when the stack is full, the per-item ones leave the view first (they are hidden, not
    /// lost); a summary is hidden only by another summary.
    pub fn push_summary(&mut self, key: &str, level: Level, message: &str, actions: Vec<ToastAction>) -> u64 {
        self.push_keyed_as(key, level, message, actions, true, true)
    }

    fn push_keyed_as(&mut self, key: &str, level: Level, message: &str, actions: Vec<ToastAction>, sticky: bool, summary: bool) -> u64 {
        let expires = Instant::now() + Self::ttl(level);
        let visible = self.list.iter().any(|t| t.key.as_deref() == Some(key));
        if let Some(t) = self.list.iter_mut().chain(self.hidden.iter_mut()).find(|t| t.key.as_deref() == Some(key)) {
            let same = t.level == level && t.message == message && t.actions == actions && t.sticky == sticky && t.summary == summary;
            t.level = level;
            t.message = message.to_string();
            t.actions = actions;
            t.sticky = sticky;
            t.summary = summary;
            t.expires = expires;
            let id = t.id;
            if !same && visible {
                self.revision += 1;
            }
            if !visible && !sticky {
                // a hidden notice that is not sticky any more: back in view (newest)
                if let Some(i) = self.hidden.iter().position(|t| t.id == id) {
                    let t = self.hidden.remove(i);
                    self.list.push(t);
                    self.revision += 1;
                    self.evict();
                }
            }
            return id;
        }
        self.next += 1;
        self.revision += 1;
        self.list.push(Toast {
            id: self.next,
            level,
            mark: None,
            message: message.to_string(),
            expires,
            key: Some(key.to_string()),
            actions,
            sticky,
            summary,
            card: None,
            expanded: false,
            scroll: 0,
            wrap: None,
        });
        self.evict();
        self.next
    }

    /// Keep at most [`MAX_TOASTS`] in view: the oldest non-sticky toast goes first (gone);
    /// then the oldest sticky one that is not a summary, then the oldest summary (hidden,
    /// see [`Notifications::hidden`]).
    fn evict(&mut self) {
        while self.list.len() > MAX_TOASTS {
            if let Some(i) = self.list.iter().position(|t| !t.sticky) {
                self.list.remove(i);
                continue;
            }
            let i = self.list.iter().position(|t| !t.summary).unwrap_or(0);
            let t = self.list.remove(i);
            // hidden in the order they were pushed (an older one goes before a newer one)
            let at = self.hidden.iter().position(|h| h.id > t.id).unwrap_or(self.hidden.len());
            self.hidden.insert(at, t);
            if self.hidden.len() > HIDDEN_MAX {
                self.hidden.remove(0);
            }
        }
    }

    /// A slot in view freed: the newest hidden toast comes back (as the oldest in view).
    fn refill(&mut self) {
        while self.list.len() < MAX_TOASTS
            && let Some(t) = self.hidden.pop()
        {
            self.list.insert(0, t);
            self.revision += 1;
        }
    }

    /// No toast in view or hidden.
    pub fn is_empty(&self) -> bool {
        self.list.is_empty() && self.hidden.is_empty()
    }

    /// Sticky toasts out of view (the status bar bell counts them).
    pub fn hidden_count(&self) -> usize {
        self.hidden.len()
    }

    /// Drop expired toasts (sticky ones stay); returns the time until the next expiry.
    pub fn expire(&mut self, now: Instant) -> Option<Duration> {
        let before = self.list.len();
        self.list.retain(|t| t.sticky || t.expires > now);
        if self.list.len() != before {
            self.revision += 1;
            self.refill();
        }
        self.list.iter().filter(|t| !t.sticky).map(|t| t.expires - now).min()
    }

    pub fn dismiss(&mut self, id: u64) {
        let before = self.list.len();
        self.list.retain(|t| t.id != id);
        self.hidden.retain(|t| t.id != id);
        if self.hover.is_some_and(|(h, _)| h == id) {
            self.hover = None;
        }
        if self.list.len() != before {
            self.revision += 1;
            self.refill();
        }
    }

    /// Give the toast `id` the leading mark `mark` (a change in view is a visible change).
    pub fn set_mark(&mut self, id: u64, mark: Option<crate::mark::Mark>) {
        let visible = self.list.iter().any(|t| t.id == id);
        if let Some(t) = self.list.iter_mut().chain(self.hidden.iter_mut()).find(|t| t.id == id)
            && t.mark != mark
        {
            t.mark = mark;
            if visible {
                self.revision += 1;
            }
        }
    }

    /// Remove the toast with `key`, if any (in view or hidden).
    pub fn dismiss_key(&mut self, key: &str) {
        let before = self.list.len();
        self.list.retain(|t| t.key.as_deref() != Some(key));
        let hidden = self.hidden.len();
        self.hidden.retain(|t| t.key.as_deref() != Some(key));
        if self.hidden.len() != hidden {
            self.revision += 1;
        }
        if self.list.len() != before {
            self.revision += 1;
            self.refill();
        }
    }

    /// The toast with `key` (in view or hidden).
    pub fn by_key(&self, key: &str) -> Option<&Toast> {
        self.list.iter().chain(self.hidden.iter()).find(|t| t.key.as_deref() == Some(key))
    }

    /// Clear All Notifications: the ones in view and the hidden ones.
    pub fn clear(&mut self) {
        if !self.list.is_empty() || !self.hidden.is_empty() {
            self.revision += 1;
        }
        self.list.clear();
        self.hidden.clear();
        self.hover = None;
    }

    /// The text width of a plain toast `w` wide (padding 16, the 16 px icon and 12 px, the
    /// close box and 8 px).
    fn text_w(w: f32, m: &Metrics) -> f32 {
        w - m.px(16.0) * 2.0 - m.px(16.0) - m.px(12.0) - m.px(16.0) - m.px(8.0)
    }

    fn toast_w(area: Rect, m: &Metrics) -> f32 {
        m.px(400.0).min(area.w - m.px(28.0)).max(m.px(160.0))
    }

    /// The width of a toast with buttons whose labels are `label_w` wide: the usual width,
    /// or wider when the button row needs it (padding 14 around each label, 8 px apart,
    /// 16 px padding), at most [`MAX_TOAST_W`] and never past the window's usual margin.
    /// A row that still does not fit wraps in [`button_rows`].
    fn width_for(label_w: &[f32], area: Rect, m: &Metrics) -> f32 {
        let base = Self::toast_w(area, m);
        if label_w.is_empty() {
            return base;
        }
        let row: f32 = label_w.iter().map(|w| w + m.px(28.0)).sum::<f32>() + m.px(8.0) * (label_w.len() as f32 - 1.0);
        let cap = m.px(MAX_TOAST_W).min(area.w - m.px(28.0)).max(base);
        base.max((row + m.px(16.0) * 2.0).min(cap))
    }

    /// Wrap every visible toast's message for the current width and shape its button
    /// labels (cached; recomputed only when the message, width or labels change). Painting
    /// calls it, and so does anything that lays toasts out with a `Cx` at hand.
    pub fn prepare(&mut self, cx: &mut Cx, area: Rect, m: &Metrics) {
        for t in &mut self.list {
            if t.card.is_some() {
                continue;
            }
            let labels: Vec<String> = t.actions.iter().map(|a| a.label.clone()).collect();
            // The label widths depend on the labels only; the toast's width on them.
            let button_w: Vec<f32> = match &t.wrap {
                Some(w) if w.labels == labels => w.button_w.clone(),
                _ => labels.iter().map(|l| cx.text().shape(l, FontId::UI, m.ui, Color::WHITE).width().ceil()).collect(),
            };
            let tw = Self::text_w(Self::width_for(&button_w, area, m), m);
            if t.wrap.as_ref().is_some_and(|w| w.message == t.message && w.width == tw as u32 && w.labels == labels) {
                continue;
            }
            let mut measure = |s: &str| cx.text().shape(s, FontId::UI, m.ui, Color::WHITE).width();
            let lines = crate::view_kit::wrap_detail(&t.message, tw, &mut measure);
            let more_w = cx.text().shape(SHOW_MORE, FontId::UI, m.ui, Color::WHITE).width().ceil();
            t.wrap = Some(ToastWrap { message: t.message.clone(), width: tw as u32, labels, lines, button_w, more_w });
            t.scroll = 0;
        }
    }

    /// Positions of every toast, newest at the bottom right of `area`
    /// (14 px from the right edge and from the bottom, 8 px apart). Uses the wrapping of the
    /// last [`prepare`](Self::prepare) (one line until then).
    pub fn layout(&self, area: Rect, m: &Metrics) -> Vec<ToastBox> {
        let right = area.right() - m.px(14.0);
        let mut y = area.bottom() - m.px(14.0);
        let mut out = Vec::new();
        let (pad_x, pad_y, lh) = (m.px(16.0), m.px(14.0), m.px(20.0));
        for t in self.list.iter().rev() {
            if t.card.is_some() {
                // Width 400, the buttons in one row (the first grows with the
                // second, the last is a ghost button sized to its label).
                let cw = m.px(400.0).min(area.w - m.px(28.0));
                let h = card_h(m);
                y -= h;
                let r = Rect::new(right - cw, y, cw, h);
                let close = Rect::new(r.right() - m.px(30.0), r.y + m.px(8.0), m.px(22.0), m.px(22.0));
                let by = r.bottom() - m.px(18.0) - m.px(34.0);
                let inner = cw - m.px(36.0);
                let n = t.actions.len();
                let ghost = m.px(72.0);
                let grow = if n > 1 { (inner - ghost - m.px(8.0) * (n as f32 - 1.0)) / (n as f32 - 1.0) } else { inner };
                let mut bx = r.x + m.px(18.0);
                let mut buttons = Vec::new();
                for i in 0..n {
                    let bw = if i + 1 == n && n > 1 { ghost } else { grow };
                    buttons.push((Rect::new(bx, by, bw, m.px(34.0)), i));
                    bx += bw + m.px(8.0);
                }
                out.push(ToastBox { id: t.id, rect: r, close, buttons, show_more: None, text: Rect::ZERO, visible: 0 });
                y -= m.px(8.0);
                continue;
            }
            let label_w: Vec<f32> = (0..t.actions.len())
                .map(|i| t.wrap.as_ref().and_then(|w| w.button_w.get(i).copied()).unwrap_or(t.actions[i].label.chars().count() as f32 * m.px(7.0)))
                .collect();
            let w = Self::width_for(&label_w, area, m);
            let rows = button_rows(&label_w, w - pad_x * 2.0, m);
            let n = t.wrap.as_ref().map_or(1, |w| w.lines.len().max(1));
            let (visible, more) = if n <= FULL_LINES {
                (n, false)
            } else if t.expanded {
                (n.min(EXPANDED_LINES), false)
            } else {
                (COLLAPSED_LINES, true)
            };
            let text_h = lh * (visible + usize::from(more)) as f32;
            let (bh, row_gap) = (m.px(30.0), m.px(8.0));
            let rows_h = rows.len() as f32 * bh + rows.len().saturating_sub(1) as f32 * row_gap;
            let buttons_h = if t.actions.is_empty() { 0.0 } else { m.px(12.0) + rows_h };
            let h = pad_y + text_h + buttons_h + pad_y;
            y -= h;
            let r = Rect::new(right - w, y, w, h);
            let close = Rect::new(r.right() - pad_x - m.px(19.0), r.y + pad_y - m.px(1.0), m.px(22.0), m.px(22.0));
            let tx = r.x + pad_x + m.px(16.0) + m.px(12.0);
            let text = Rect::new(tx, r.y + pad_y, Self::text_w(w, m), lh * visible as f32);
            let show_more = more.then(|| {
                let mw = t.wrap.as_ref().map_or(m.px(70.0), |w| w.more_w);
                Rect::new(tx, text.bottom(), mw, lh)
            });
            // Rows of buttons, each right-aligned, the first action first in reading order.
            let mut buttons = Vec::new();
            let top = r.bottom() - pad_y - rows_h;
            for (k, row) in rows.iter().enumerate() {
                let total: f32 = row.iter().map(|(_, bw)| bw).sum::<f32>() + m.px(8.0) * (row.len() as f32 - 1.0);
                let mut bx = r.right() - pad_x - total;
                for (i, bw) in row {
                    buttons.push((Rect::new(bx, top + k as f32 * (bh + row_gap), *bw, bh), *i));
                    bx += bw + m.px(8.0);
                }
            }
            out.push(ToastBox { id: t.id, rect: r, close, buttons, show_more, text, visible });
            y -= m.px(8.0);
        }
        out
    }

    /// "Show more" (or Enter on the focused toast): expand the message to at most
    /// [`EXPANDED_LINES`] lines in place; again: collapse it. Only a message longer than
    /// [`FULL_LINES`] lines has the link.
    pub fn toggle_expanded(&mut self, id: u64) -> bool {
        let Some(t) = self.list.iter_mut().find(|t| t.id == id) else { return false };
        if t.wrap.as_ref().is_none_or(|w| w.lines.len() <= FULL_LINES) {
            return false;
        }
        t.expanded = !t.expanded;
        t.scroll = 0;
        self.revision += 1;
        true
    }

    /// Wheel over an expanded toast: scroll its lines.
    pub fn scroll_toast(&mut self, id: u64, lines: i64) -> bool {
        let Some(t) = self.list.iter_mut().find(|t| t.id == id && t.expanded) else { return false };
        let n = t.wrap.as_ref().map_or(0, |w| w.lines.len());
        let max = n.saturating_sub(EXPANDED_LINES) as i64;
        let to = (t.scroll as i64 + lines).clamp(0, max) as usize;
        let moved = to != t.scroll;
        t.scroll = to;
        moved
    }

    /// The toasts keyboard focus can visit, newest first (join cards never take focus).
    pub fn focusable(&self) -> Vec<u64> {
        self.list.iter().rev().filter(|t| t.card.is_none()).map(|t| t.id).collect()
    }

    /// Paint stacked toasts at the bottom right of `area` (on a top layer).
    pub fn paint(&mut self, scene: &mut Scene, cx: &mut Cx, area: Rect, th: &UiTheme, m: &Metrics) {
        if self.list.is_empty() {
            return;
        }
        self.prepare(cx, area, m);
        if self.focused.is_some_and(|f| !self.list.iter().any(|t| t.id == f)) {
            self.focused = None;
        }
        let boxes = self.layout(area, m);
        scene.push_layer();
        let lh = m.px(20.0);
        for b in &boxes {
            let Some(t) = self.list.iter().find(|t| t.id == b.id) else { continue };
            if let Some(card) = &t.card {
                paint_card(scene, cx, b, t, card, self.hover, th, m);
                continue;
            }
            let r = b.rect;
            // A toast that waits for an answer (actions and sticky) gets the attention border.
            let border = if needs_answer(t) { th.attention_border } else { th.notification_border };
            crate::view_kit::popup_box(scene, th, m, r, m.px(14.0), th.notification_bg, border, 1);
            if self.focused == Some(t.id) {
                scene.border(r.inset(1.0), 1.0, m.px(13.0), th.focus_border);
            }
            let (icon, c) = match t.level {
                Level::Info => (Icon::Info, th.info_icon),
                Level::Warning => (Icon::Warning, th.warning_icon),
                Level::Error => (Icon::Error, th.error_icon),
            };
            let is = m.px(16.0);
            match &t.mark {
                // the agent's mark, 14 px, centred in the icon's place
                Some(mark) => {
                    let ms = m.px(crate::mark::SIZE);
                    crate::mark::paint(scene, cx, th, m, mark_rect(r, b, m, ms), mark, "");
                }
                None => icons::draw(scene, icon, Rect::new(r.x + m.px(16.0), b.text.y + (lh - is) * 0.5, is, is), c),
            }
            let lines: &[String] = t.wrap.as_ref().map_or(&[], |w| &w.lines);
            scene.push_clip(Rect::new(b.text.x, b.text.y, b.text.w + m.px(4.0), b.text.h));
            for (k, l) in lines.iter().skip(t.scroll).take(b.visible).enumerate() {
                let sl = cx.text().shape(l, FontId::UI, m.ui, th.notification_fg);
                scene.draw_text_line(&sl, Point::new(b.text.x, b.text.y + lh * k as f32), lh);
            }
            if lines.is_empty() {
                let sl = cx.text().shape(&t.message, FontId::UI, m.ui, th.notification_fg);
                scene.draw_text_line(&sl, Point::new(b.text.x, b.text.y), lh);
            }
            scene.pop_clip();
            if let Some(sm) = b.show_more {
                let sl = cx.text().shape(SHOW_MORE, FontId::UI, m.ui, th.link_fg);
                scene.draw_text_line(&sl, Point::new(sm.x, sm.y), sm.h);
            }
            // An expanded message with more lines than fit: a thin scroll bar at its right.
            let n = lines.len();
            if t.expanded && n > b.visible && b.visible > 0 {
                let track = Rect::new(b.text.right() + m.px(2.0), b.text.y, m.px(3.0), b.text.h);
                let th_h = (track.h * b.visible as f32 / n as f32).max(m.px(16.0));
                let max = (n - b.visible) as f32;
                let ty = track.y + (track.h - th_h) * (t.scroll as f32 / max).min(1.0);
                scene.fill_rounded(Rect::new(track.x, ty, track.w, th_h), track.w * 0.5, th.get("scrollbarSlider.background", th.desc_fg.fade(0.3)));
            }
            let close_hot = self.hover == Some((t.id, ToastHit::Close));
            crate::view_kit::icon_button(scene, th, b.close, close_hot, |sc, _, _| {
                icons::draw(sc, Icon::Close, b.close.inset(m.px(6.0)), if close_hot { th.icon_fg } else { th.icon_subtle })
            });
            for (i, (br, ai)) in b.buttons.iter().enumerate() {
                let Some(a) = t.actions.get(*ai) else { continue };
                // The first button is the primary (filled) one.
                let (bg, fg) = button_colors(th, i == 0, self.hover == Some((t.id, ToastHit::Button(*ai))));
                scene.fill_rounded(*br, m.px(8.0), bg);
                let lw = t.wrap.as_ref().and_then(|w| w.button_w.get(*ai).copied()).unwrap_or(0.0);
                let l = if label_elided(*br, lw, m) {
                    crate::view_kit::ellipsize(cx, &a.label, FontId::UI, m.ui, br.w - m.px(28.0), fg)
                } else {
                    cx.text().shape(&a.label, FontId::UI, m.ui, fg)
                };
                scene.draw_text_line(&l, Point::new((br.x + (br.w - l.width()) * 0.5).round(), br.y), br.h);
            }
        }
        scene.pop_layer();
    }

    /// dump-state's `/toasts`: each toast with its wrapped lines,
    /// whether it is expanded, and its rects.
    pub fn dump(&self, area: Rect, m: &Metrics, th: &UiTheme) -> Vec<serde_json::Value> {
        let boxes = self.layout(area, m);
        let j = |r: Rect| serde_json::json!([r.x, r.y, r.w, r.h]);
        self.list
            .iter()
            .map(|t| {
                let b = boxes.iter().find(|b| b.id == t.id);
                serde_json::json!({
                    "id": t.id,
                    "key": t.key, "level": format!("{:?}", t.level), "message": t.message, "sticky": t.sticky,
                    "mark": t.mark.as_ref().map(|mk| crate::mark::json(mk, b.map(|b| mark_rect(b.rect, b, m, m.px(crate::mark::SIZE))), th)),
                    "buttons": t.actions.iter().map(|a| a.label.clone()).collect::<Vec<_>>(),
                    "lines": t.wrap.as_ref().map(|w| w.lines.clone()),
                    "visibleLines": b.map(|b| b.visible),
                    "expanded": t.expanded,
                    "scroll": t.scroll,
                    "attention": needs_answer(t),
                    "focused": self.focused == Some(t.id),
                    "rect": b.map(|b| j(b.rect)),
                    "close": b.map(|b| j(b.close)),
                    "showMore": b.and_then(|b| b.show_more).map(j),
                    "text": b.map(|b| j(b.text)),
                    "hover": match self.hover {
                        Some((id, ToastHit::Close)) if id == t.id => serde_json::json!("close"),
                        Some((id, ToastHit::Button(i))) if id == t.id => serde_json::json!({ "button": i }),
                        _ => serde_json::Value::Null,
                    },
                    "buttonRects": b.map(|b| b.buttons.iter().map(|(r, _)| j(*r)).collect::<Vec<_>>()),
                    "buttonLabelW": t.wrap.as_ref().map(|w| w.button_w.clone()),
                })
            })
            .collect()
    }
}

/// Where a toast's leading mark is painted: the level icon's place, `size` square.
fn mark_rect(r: Rect, b: &ToastBox, m: &Metrics, size: f32) -> Rect {
    let (is, lh) = (m.px(16.0), m.px(20.0));
    Rect::new(r.x + m.px(16.0) + (is - size) * 0.5, b.text.y + (lh - size) * 0.5, size, size)
}

/// The link under a long message.
const SHOW_MORE: &str = "Show more";

/// A toast that waits for the user: it has buttons and stays until answered.
fn needs_answer(t: &Toast) -> bool {
    !t.actions.is_empty() && t.sticky
}

/// The join request card: attention border, elevation 2, the avatar and the
/// request, the security code block, the buttons (primary, secondary, ghost).
#[allow(clippy::too_many_arguments)]
fn paint_card(scene: &mut Scene, cx: &mut Cx, b: &ToastBox, t: &Toast, card: &JoinCard, hover: Option<(u64, ToastHit)>, th: &UiTheme, m: &Metrics) {
    let r = b.rect;
    let pad = m.px(18.0);
    crate::view_kit::popup_box(scene, th, m, r, m.px(14.0), th.surface_raised, th.attention_border, 2);
    let a = Rect::new(r.x + pad, r.y + pad, m.px(36.0), m.px(36.0));
    crate::collab::ui::avatar(scene, cx, a, card.color, &card.initials, m.px(14.0));
    let tx = a.right() + m.px(12.0);
    let tw = b.close.x - tx - m.px(6.0);
    let title = crate::view_kit::ellipsize(cx, &card.title, crate::workbench::UI_SEMIBOLD, m.ui, tw, th.text_strong);
    scene.draw_text_line(&title, Point::new(tx, a.y), m.px(20.0));
    let from = crate::view_kit::ellipsize(cx, &card.from, FontId::UI, m.px(12.0), tw, th.desc_fg);
    scene.draw_text_line(&from, Point::new(tx, a.y + m.px(20.0)), m.px(16.0));
    let close_hot = hover == Some((t.id, ToastHit::Close));
    crate::view_kit::icon_button(scene, th, b.close, close_hot, |sc, _, _| {
        icons::draw(sc, Icon::Close, b.close.inset(m.px(5.0)), if close_hot { th.icon_fg } else { th.icon_subtle })
    });
    // The code block: radius 10, padding 10 12, the code right-aligned in the mono face.
    let blk = Rect::new(r.x + pad, a.bottom() + m.px(14.0), r.w - pad * 2.0, m.px(46.0));
    scene.fill_rounded(blk, m.px(10.0), th.editor_bg);
    let code = cx.text().shape(&card.code, FontId::MONO, m.px(18.0), th.text_strong);
    scene.draw_text_line(&code, Point::new(blk.right() - m.px(12.0) - code.width(), blk.y), blk.h);
    let lw = blk.w - m.px(36.0) - code.width();
    let label = crate::view_kit::ellipsize(cx, &card.code_label, FontId::UI, m.px(12.0), lw, th.desc_fg);
    scene.draw_text_line(&label, Point::new(blk.x + m.px(12.0), blk.y), blk.h);
    let n = b.buttons.len();
    for (i, (br, ai)) in b.buttons.iter().enumerate() {
        let Some(act) = t.actions.get(*ai) else { continue };
        let hot = hover == Some((t.id, ToastHit::Button(*ai)));
        let (bg, fg) = if i + 1 == n && n > 1 && i != 0 {
            // the ghost button: no fill until the pointer is over it
            (hot.then(|| th.list_hover_bg.lerp(th.fg, 0.12)), if hot { th.fg } else { th.desc_fg })
        } else {
            let (bg, fg) = button_colors(th, i == 0, hot);
            (Some(bg), fg)
        };
        if let Some(bg) = bg {
            scene.fill_rounded(*br, m.px(8.0), bg);
        }
        let font = if i == 0 { crate::workbench::UI_MEDIUM } else { FontId::UI };
        let l = cx.text().shape(&act.label, font, m.ui, fg);
        scene.draw_text_line(&l, Point::new((br.x + (br.w - l.width()) * 0.5).round(), br.y), br.h);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hovered_button_takes_the_hover_fill_of_its_kind_in_every_theme() {
        for name in ferrum_syntax::Theme::BUILTIN_NAMES {
            let th = UiTheme::new(ferrum_syntax::Theme::builtin(name).expect("built in"));
            let (rest, _) = button_colors(&th, true, false);
            let (hot, fg) = button_colors(&th, true, true);
            assert_eq!(rest, th.button_bg, "{name}");
            assert_eq!(hot, th.button_hover_bg, "{name}");
            assert_ne!(rest, hot, "{name}: the primary button shows no hover");
            assert_eq!(fg, th.button_fg, "{name}");
            let (rest, _) = button_colors(&th, false, false);
            let (hot, _) = button_colors(&th, false, true);
            assert_eq!(rest, th.button_secondary_bg, "{name}");
            assert_eq!(hot, th.button_secondary_hover_bg, "{name}");
            assert_ne!(rest, hot, "{name}: the secondary button shows no hover");
        }
    }

    fn keys(n: &Notifications) -> Vec<String> {
        n.list.iter().map(|t| t.key.clone().unwrap_or_else(|| t.message.clone())).collect()
    }

    /// The journal's leftovers: ONE summary ("N files have unsaved changes…", the only
    /// Review…), then per-file sticky notices (a restored file that cannot be reached), in
    /// that order (a loaded machine delivers the per-file ones later). The summary stays in
    /// view; the per-file ones beyond the stack are hidden, counted, and come back as slots
    /// free.
    #[test]
    fn a_summary_stays_in_view_when_per_item_notices_follow_it() {
        let mut n = Notifications::default();
        n.push_summary("journal.leftovers", Level::Info, "300 files have unsaved changes from a previous session.", vec![ToastAction::new("Review…", "x", serde_json::json!({}))]);
        for i in 0..150 {
            n.push_keyed(&format!("journal.restore.{i}"), Level::Warning, &format!("Unsaved changes for 'f{i}.txt' … kept untouched"), Vec::new(), true);
        }
        assert_eq!(n.list.len(), MAX_TOASTS);
        assert_eq!(n.list.iter().filter(|t| t.key.as_deref() == Some("journal.leftovers")).count(), 1, "{:?}", keys(&n));
        // the newest per-file notices are in view, the rest hidden (not lost)
        assert_eq!(keys(&n)[1..], ["journal.restore.147", "journal.restore.148", "journal.restore.149"]);
        assert_eq!(n.hidden_count(), 147);
        assert!(n.by_key("journal.restore.0").is_some());
        // dismissing one in view brings back the newest hidden one
        let id = n.list[3].id;
        n.dismiss(id);
        assert_eq!(keys(&n), ["journal.restore.146", "journal.leftovers", "journal.restore.147", "journal.restore.148"]);
        assert_eq!(n.hidden_count(), 146);
        // dismissing a hidden one by key, and Clear All
        n.dismiss_key("journal.restore.0");
        assert_eq!(n.hidden_count(), 145);
        n.clear();
        assert_eq!((n.list.len(), n.hidden_count()), (0, 0));
    }

    /// The other order (per-file notices first, then the summary) keeps it too.
    #[test]
    fn a_summary_pushed_after_per_item_notices_stays_in_view() {
        let mut n = Notifications::default();
        for i in 0..10 {
            n.push_keyed(&format!("p{i}"), Level::Warning, &format!("p{i}"), Vec::new(), true);
        }
        n.push_summary("sum", Level::Info, "sum", Vec::new());
        for i in 10..20 {
            n.push_keyed(&format!("p{i}"), Level::Warning, &format!("p{i}"), Vec::new(), true);
        }
        assert!(keys(&n).contains(&"sum".to_string()), "{:?}", keys(&n));
        assert_eq!(n.hidden_count(), 20 - (MAX_TOASTS - 1));
    }

    /// Transient (non-sticky) toasts still go first, and are gone (not hidden); a sticky one
    /// pushed out of view by other sticky ones is hidden, never dropped.
    #[test]
    fn eviction_drops_transient_toasts_first_and_hides_sticky_ones() {
        let mut n = Notifications::default();
        n.push_keyed("s0", Level::Error, "s0", Vec::new(), true);
        n.push(Level::Info, "i0");
        for i in 1..4 {
            n.push_keyed(&format!("s{i}"), Level::Error, &format!("s{i}"), Vec::new(), true);
        }
        assert_eq!(keys(&n), ["s0", "s1", "s2", "s3"]);
        assert_eq!(n.hidden_count(), 0);
        n.push_keyed("s4", Level::Error, "s4", Vec::new(), true);
        assert_eq!(keys(&n), ["s1", "s2", "s3", "s4"]);
        assert_eq!(n.hidden.iter().map(|t| t.key.clone().unwrap()).collect::<Vec<_>>(), ["s0"]);
        // updating a hidden keyed toast keeps it hidden (one notice per key)
        n.push_keyed("s0", Level::Error, "s0 again", Vec::new(), true);
        assert_eq!(n.hidden[0].message, "s0 again");
        assert_eq!(n.list.len(), MAX_TOASTS);
        // bounded
        for i in 5..(5 + HIDDEN_MAX + 10) {
            n.push_keyed(&format!("s{i}"), Level::Error, "x", Vec::new(), true);
        }
        assert_eq!(n.hidden_count(), HIDDEN_MAX);
    }
}
