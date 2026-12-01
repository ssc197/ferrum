//! Toast notifications (bottom right, auto-dismiss). Call `wb.notify(Level::Error, msg)`.

use crate::icons::{self, Icon};
use crate::theme::UiTheme;
use crate::workbench::Metrics;
use ferrum_gfx::{Color, Cx, FontId, Point, Rect, RectStyle, Scene};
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
}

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
}

const MAX_TOASTS: usize = 4;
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
            message: message.to_string(),
            expires: Instant::now() + Self::ttl(level),
            key: None,
            actions: Vec::new(),
            sticky: false,
            summary: false,
            card: None,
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
            message: message.to_string(),
            expires,
            key: Some(key.to_string()),
            actions,
            sticky,
            summary,
            card: None,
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
        if self.list.len() != before {
            self.revision += 1;
            self.refill();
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
    }

    /// Positions of every toast, newest at the bottom right of `area`.
    pub fn layout(&self, area: Rect, m: &Metrics) -> Vec<ToastBox> {
        let w = m.px(420.0).min(area.w - m.px(20.0));
        let mut y = area.bottom() - m.px(10.0);
        let mut out = Vec::new();
        for t in self.list.iter().rev() {
            if t.card.is_some() {
                // second, the last is a ghost button sized to its label).
                let cw = m.px(400.0).min(area.w - m.px(20.0));
                let h = card_h(m);
                y -= h;
                let r = Rect::new(area.right() - cw - m.px(10.0), y, cw, h);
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
                out.push(ToastBox { id: t.id, rect: r, close, buttons });
                y -= m.px(8.0);
                continue;
            }
            let h = m.px(46.0) + if t.actions.is_empty() { 0.0 } else { m.px(32.0) };
            y -= h;
            let r = Rect::new(area.right() - w - m.px(10.0), y, w, h);
            let close = Rect::new(r.right() - m.px(30.0), r.y + (m.px(46.0) - m.px(22.0)) * 0.5, m.px(22.0), m.px(22.0));
            let mut buttons = Vec::new();
            let mut bx = r.x + m.px(38.0);
            for (i, a) in t.actions.iter().enumerate() {
                let bw = a.label.chars().count() as f32 * m.px(7.0) + m.px(22.0);
                buttons.push((Rect::new(bx, r.y + m.px(44.0), bw, m.px(24.0)), i));
                bx += bw + m.px(8.0);
            }
            out.push(ToastBox { id: t.id, rect: r, close, buttons });
            y -= m.px(8.0);
        }
        out
    }

    /// Paint stacked toasts at the bottom right of `area` (on a top layer).
    pub fn paint(&mut self, scene: &mut Scene, cx: &mut Cx, area: Rect, th: &UiTheme, m: &Metrics) {
        if self.list.is_empty() {
            return;
        }
        let boxes = self.layout(area, m);
        scene.push_layer();
        for b in &boxes {
            let Some(t) = self.list.iter().find(|t| t.id == b.id) else { continue };
            if let Some(card) = &t.card {
                paint_card(scene, cx, b, t, card, th, m);
                continue;
            }
            let r = b.rect;
            let h = m.px(46.0);
            scene.shadow_rounded(r.translate(Point::new(0.0, 2.0)), 4.0, m.px(10.0), th.shadow);
            scene.rect(
                r,
                RectStyle {
                    fill: th.notification_bg,
                    border_color: th.notification_border,
                    border_width: 1.0,
                    radius: 4.0,
                },
            );
            let (icon, c) = match t.level {
                Level::Info => (Icon::Info, th.info_icon),
                Level::Warning => (Icon::Warning, th.warning_icon),
                Level::Error => (Icon::Error, th.error_icon),
            };
            let is = m.px(16.0);
            icons::draw(scene, icon, Rect::new(r.x + m.px(12.0), r.y + (h - is) * 0.5, is, is), c);
            let tx = r.x + m.px(38.0);
            let maxw = b.close.x - tx - m.px(6.0);
            let mut msg = t.message.replace('\n', " ");
            let mut line = cx.text().shape(&msg, FontId::UI, m.ui, th.notification_fg);
            while line.width() > maxw && msg.chars().count() > 4 {
                let keep = msg.chars().count() * 9 / 10;
                msg = msg.chars().take(keep.saturating_sub(1)).collect::<String>();
                msg.push('…');
                line = cx.text().shape(&msg, FontId::UI, m.ui, th.notification_fg);
            }
            scene.draw_text_line(&line, Point::new(tx, r.y), h);
            icons::draw(scene, Icon::Close, b.close.inset(m.px(5.0)), th.icon_fg);
            for (i, (br, ai)) in b.buttons.iter().enumerate() {
                let Some(a) = t.actions.get(*ai) else { continue };
                // The first button is the primary (filled) one.
                let (bg, fg) = if i == 0 { (th.button_bg, th.button_fg) } else { (th.button_secondary_bg, th.button_secondary_fg) };
                scene.fill_rounded(*br, 2.0, bg);
                let l = cx.text().shape(&a.label, FontId::UI, m.ui, fg);
                scene.draw_text_line(&l, Point::new(br.x + (br.w - l.width()) * 0.5, br.y), br.h);
            }
        }
        scene.pop_layer();
    }
}

/// The join request card: attention border, elevation 2, the avatar and the
/// request, the security code block, the buttons (primary, secondary, ghost).
fn paint_card(scene: &mut Scene, cx: &mut Cx, b: &ToastBox, t: &Toast, card: &JoinCard, th: &UiTheme, m: &Metrics) {
    let r = b.rect;
    let pad = m.px(18.0);
    scene.shadow_rounded(r.inset(m.px(4.0)).translate(Point::new(0.0, m.px(18.0))), 0.0, m.px(48.0), th.shadow);
    scene.rect(r, RectStyle { fill: th.surface_raised, border_color: th.attention_border, border_width: 1.0, radius: m.px(14.0) });
    let a = Rect::new(r.x + pad, r.y + pad, m.px(36.0), m.px(36.0));
    crate::collab::ui::avatar(scene, cx, a, card.color, &card.initials, m.px(14.0));
    let tx = a.right() + m.px(12.0);
    let tw = b.close.x - tx - m.px(6.0);
    let title = crate::view_kit::ellipsize(cx, &card.title, crate::workbench::UI_SEMIBOLD, m.ui, tw, th.text_strong);
    scene.draw_text_line(&title, Point::new(tx, a.y), m.px(20.0));
    let from = crate::view_kit::ellipsize(cx, &card.from, FontId::UI, m.px(12.0), tw, th.desc_fg);
    scene.draw_text_line(&from, Point::new(tx, a.y + m.px(20.0)), m.px(16.0));
    icons::draw(scene, Icon::Close, b.close.inset(m.px(5.0)), th.icon_subtle);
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
        let (bg, fg) = if i == 0 {
            (Some(th.button_bg), th.button_fg)
        } else if i + 1 == n && n > 1 {
            (None, th.desc_fg)
        } else {
            (Some(th.button_secondary_bg), th.button_secondary_fg)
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
