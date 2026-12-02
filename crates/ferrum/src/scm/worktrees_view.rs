//! The Worktrees section of the Source Control side bar: the texts of a
//! row and of the section header, and their painting.
//!
//! Everything a row says comes from [`row_texts`]; it is called only for rows that are painted
//! (never while the section is collapsed). Names, branches and lock reasons come from git and
//! may hold any character: they are painted as plain text, with control and bidirectional
//! formatting characters shown as spaces.

use ferrum_gfx::{Color, Cx, FontId, Point, Rect, Scene, TextStyle};
use ferrum_workspace::disk_usage::{Sizes, human_bytes};
use ferrum_workspace::git::worktrees::{Badge, Creator, NOTE_FOLDER_MISSING, Row};
use std::collections::HashMap;
use std::path::PathBuf;

use crate::icons::{self, Icon};
use crate::theme::UiTheme;
use crate::view_kit::{self, Glyph};
use crate::workbench::Metrics;

/// The one-line message of a server that cannot manage worktrees.
pub const UNSUPPORTED: &str = "Reconnect to update the Ferrum server to manage worktrees here.";

/// What one row says; line 1 is the mark, `name`, `branch` and `size`, line 2 is the rest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowTexts {
    pub name: String,
    pub branch: String,
    pub creator: &'static str,
    pub activity: String,
    pub size: String,
    pub badge: &'static str,
    pub detail: Option<String>,
}

/// Longest text taken from git for display (a lock reason, a branch name).
const MAX_TEXT: usize = 120;

/// `s` as plain display text: control characters and bidirectional overrides become spaces,
/// and a very long text is cut.
fn clean(s: &str) -> String {
    let mut out: String = s
        .chars()
        .take(MAX_TEXT)
        .map(|c| if c.is_control() || matches!(c, '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}') { ' ' } else { c })
        .collect();
    if s.chars().count() > MAX_TEXT {
        out.push('…');
    }
    out
}

fn branch_text(row: &Row) -> String {
    match (&row.branch, &row.head) {
        (Some(b), _) => clean(b),
        (None, Some(h)) => format!("detached at {}", clean(&h.chars().take(7).collect::<String>())),
        (None, None) => "detached".into(),
    }
}

fn creator_text(c: Creator) -> &'static str {
    match c {
        Creator::Main => "",
        Creator::ClaudeCode => "Claude Code",
        Creator::Codex => "Codex",
        Creator::User => "You",
    }
}

/// "now", "5 min ago", "2 h ago", "3 days ago"; "—" when the activity is unknown. It is as
/// fresh as the last paint: nothing repaints the section just to move this text.
fn activity_text(last_ms: Option<u64>, now_ms: u64) -> String {
    let Some(t) = last_ms else { return "—".into() };
    let secs = now_ms.saturating_sub(t) / 1000;
    match secs {
        0..=59 => "now".into(),
        60..=3599 => format!("{} min ago", secs / 60),
        3600..=86_399 => format!("{} h ago", secs / 3600),
        _ => match secs / 86_400 {
            1 => "1 day ago".into(),
            d => format!("{d} days ago"),
        },
    }
}

fn size_text(sizes: Option<&Sizes>, busy: bool) -> String {
    let Some(s) = sizes else { return if busy { "sizing…".into() } else { "—".into() } };
    let mut parts = vec![format!("code {}", human_bytes(s.code))];
    parts.extend(s.caches.iter().filter(|c| c.bytes > 0).map(|c| format!("{} {}", clean(&c.rel), human_bytes(c.bytes))));
    let lead = if s.partial { "at least " } else { "" };
    format!("{lead}{} ({})", human_bytes(s.total()), parts.join(" · "))
}

fn badge_text(row: &Row) -> &'static str {
    if row.main {
        "Main worktree"
    } else if row.protected {
        "This window"
    } else {
        match row.badge {
            Badge::Safe => "Safe to delete",
            Badge::HasWork => "Has work",
            Badge::InUse => "In use",
            Badge::NotChecked => "Not checked",
            Badge::Missing => "Missing",
        }
    }
}

fn detail_text(row: &Row) -> Option<String> {
    match row.badge {
        Badge::Missing => Some(row.note.as_deref().map(clean).unwrap_or_else(|| NOTE_FOLDER_MISSING.into())),
        Badge::InUse => {
            if row.note.as_deref() == Some(NOTE_FOLDER_MISSING) {
                return Some(NOTE_FOLDER_MISSING.into());
            }
            if let Some(l) = &row.lock {
                return Some(match (l.pid, l.alive) {
                    (Some(p), Some(false)) => format!("stale lock (pid {p} not running)"),
                    (Some(p), Some(true)) => format!("locked by pid {p} (running)"),
                    (Some(p), None) => format!("locked by pid {p}"),
                    (None, _) if l.reason.trim().is_empty() => "locked".into(),
                    (None, _) => format!("locked: {}", clean(&l.reason)),
                });
            }
            let first = row.holders.first()?;
            Some(match row.holders.len() {
                1 => format!("used by pid {first}"),
                n => format!("used by pid {first} and {} more", n - 1),
            })
        }
        _ => None,
    }
}

/// The texts of `row`. `sizes` is its measured size (None: not measured), `busy` a request is
/// running (a missing size is then "sizing…"), `now_ms` the time for the activity.
pub fn row_texts(row: &Row, sizes: Option<&Sizes>, busy: bool, now_ms: u64) -> RowTexts {
    RowTexts {
        name: clean(&row.name),
        branch: branch_text(row),
        creator: creator_text(row.creator),
        activity: activity_text(row.last_activity_ms, now_ms),
        size: size_text(sizes, busy),
        badge: badge_text(row),
        detail: detail_text(row),
    }
}

/// "Worktrees", then once rows exist "  4 · 61.2 GB": the count and the sum of the sizes
/// measured so far ("at least" when a size is partial; nothing when none is known).
pub fn header_text(rows: &[Row], sizes: &HashMap<PathBuf, (Option<u64>, Sizes)>) -> String {
    let mut s = String::from("Worktrees");
    if rows.is_empty() {
        return s;
    }
    s.push_str(&format!("  {}", rows.len()));
    let known: Vec<&Sizes> = rows.iter().filter_map(|r| sizes.get(&r.path).map(|(_, z)| z)).collect();
    if !known.is_empty() {
        let total: u64 = known.iter().map(|z| z.total()).sum();
        let lead = if known.iter().any(|z| z.partial) { "at least " } else { "" };
        s.push_str(&format!(" · {lead}{}", human_bytes(total)));
    }
    s
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

// ---- painting -------------------------------------------------------------------------------

/// The mark of a row: ✓ safe (success), ● has work (warning), the lock for a protected or in-use
/// row, `?` for the rest; the lock and `?` in the theme's subtle icon colour. No Ember or Rust.
fn paint_mark(scene: &mut Scene, cx: &mut Cx, th: &UiTheme, m: &Metrics, row: &Row, at: Rect, line_h: f32) {
    let box_ = Rect::new(at.x, at.y + (at.h - m.px(14.0)) * 0.5, m.px(14.0), m.px(14.0));
    if row.protected || row.badge == Badge::InUse {
        icons::draw(scene, Icon::Lock, box_, th.icon_subtle);
        return;
    }
    match row.badge {
        Badge::Safe => view_kit::draw_glyph(scene, Glyph::Check, box_, th.state_success),
        Badge::HasWork => {
            let d = m.px(8.0);
            scene.fill_rounded(Rect::new(box_.x + (box_.w - d) * 0.5, box_.y + (box_.h - d) * 0.5, d, d), d * 0.5, th.state_warning);
        }
        _ => {
            let l = cx.text().shape("?", FontId::UI, m.ui_small, th.icon_subtle);
            scene.draw_text_line(&l, Point::new(box_.x + (box_.w - l.width()) * 0.5, at.y), line_h);
        }
    }
}

/// One two-line row inside `rr` (height `2 * m.row_h`). `right` is the right edge for the size.
#[allow(clippy::too_many_arguments)]
pub fn paint_row(
    scene: &mut Scene,
    cx: &mut Cx,
    th: &UiTheme,
    m: &Metrics,
    row: &Row,
    t: &RowTexts,
    rr: Rect,
    name_fg: Color,
) {
    let lh = m.row_h;
    let x = rr.x + m.px(8.0);
    let text_x = x + m.px(22.0);
    let line1 = Rect::new(rr.x, rr.y, rr.w, lh);
    paint_mark(scene, cx, th, m, row, Rect::new(x + m.px(2.0), rr.y, m.px(14.0), lh), lh);
    let right = rr.right() - m.px(8.0);
    let size = cx.text().shape(&t.size, FontId::UI, m.ui_small, th.text_subtle);
    let sx = (right - size.width()).max(text_x);
    let left_clip = Rect::new(text_x, rr.y, (sx - text_x - m.px(8.0)).max(0.0), lh);
    let name = cx.text().shape(&t.name, FontId::UI, m.ui, name_fg);
    scene.push_clip(left_clip);
    scene.draw_text_line(&name, Point::new(text_x, rr.y), lh);
    let branch = cx.text().shape(&t.branch, FontId::UI, m.ui_small, th.text_subtle);
    scene.draw_text_line(&branch, Point::new(text_x + name.width() + m.px(8.0), rr.y), lh);
    scene.pop_clip();
    scene.push_clip(Rect::new(sx, line1.y, (right - sx).max(0.0), lh));
    scene.draw_text_line(&size, Point::new(sx, rr.y), lh);
    scene.pop_clip();
    // Line 2: creator · activity · badge · detail.
    let mut parts: Vec<&str> = Vec::new();
    if !t.creator.is_empty() {
        parts.push(t.creator);
    }
    parts.push(&t.activity);
    parts.push(t.badge);
    if let Some(d) = &t.detail {
        parts.push(d);
    }
    let line2 = parts.join(" · ");
    let l = cx.text().shape(&line2, FontId::UI, m.ui_small, th.text_subtle);
    scene.push_clip(Rect::new(text_x, rr.y + lh, (right - text_x).max(0.0), lh));
    scene.draw_text_line(&l, Point::new(text_x, rr.y + lh), lh);
    scene.pop_clip();
}

/// The section header's text, one shaped line: the title in the section-header colour, the
/// count and sum after it in the subtle colour. Returns the width used.
pub fn paint_header_text(scene: &mut Scene, cx: &mut Cx, th: &UiTheme, m: &Metrics, text: &str, at: Point, h: f32) {
    let title_len = "Worktrees".len().min(text.len());
    let ranges = [
        (0..title_len, TextStyle::color(th.section_header_fg)),
        (title_len..text.len(), TextStyle::color(th.text_subtle)),
    ];
    let l = cx.text().shape_line(text, FontId::UI_SEMIBOLD, m.ui_small, &ranges);
    scene.draw_text_line(&l, at, h);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_workspace::disk_usage::CacheSize;
    use ferrum_workspace::git::worktrees::Lock;

    fn row() -> Row {
        Row {
            path: PathBuf::from("/w/a"),
            name: "a".into(),
            head: Some("1a2b3c4d5e6f".into()),
            branch: Some("claude/fix".into()),
            main: false,
            protected: false,
            contains_worktree: false,
            creator: Creator::ClaudeCode,
            badge: Badge::Safe,
            lock: None,
            holders: Vec::new(),
            bases: Vec::new(),
            lost: Vec::new(),
            changes: Vec::new(),
            changes_more: 0,
            ignored_other: Vec::new(),
            ignored_other_count: 0,
            stamp_ms: None,
            last_activity_ms: None,
            note: None,
            git_dir: None,
        }
    }

    fn sizes(code: u64, target: u64, partial: bool) -> Sizes {
        Sizes { code, caches: vec![CacheSize { rel: "target".into(), bytes: target }], partial, newest_ms: None }
    }

    #[test]
    fn row_texts_branch() {
        let mut r = row();
        assert_eq!(row_texts(&r, None, false, 0).branch, "claude/fix");
        r.branch = None;
        assert_eq!(row_texts(&r, None, false, 0).branch, "detached at 1a2b3c4");
        r.head = None;
        assert_eq!(row_texts(&r, None, false, 0).branch, "detached");
        // Text only: control characters never reach the painter.
        r.branch = Some("a\nb\u{202E}c".into());
        assert_eq!(row_texts(&r, None, false, 0).branch, "a b c");
    }

    #[test]
    fn row_texts_creator() {
        let mut r = row();
        for (c, want) in [(Creator::ClaudeCode, "Claude Code"), (Creator::Codex, "Codex"), (Creator::User, "You"), (Creator::Main, "")] {
            r.creator = c;
            assert_eq!(row_texts(&r, None, false, 0).creator, want);
        }
    }

    #[test]
    fn row_texts_activity() {
        let mut r = row();
        let now = 10_000_000_000u64;
        let at = |ago_s: u64| Some(now - ago_s * 1000);
        for (ago, want) in [(0, "now"), (59, "now"), (60, "1 min ago"), (300, "5 min ago"), (7200, "2 h ago"), (3 * 86_400, "3 days ago"), (86_400, "1 day ago")] {
            r.last_activity_ms = at(ago);
            assert_eq!(row_texts(&r, None, false, now).activity, want, "{ago}");
        }
        r.last_activity_ms = Some(now + 5000);
        assert_eq!(row_texts(&r, None, false, now).activity, "now", "a clock step back");
        r.last_activity_ms = None;
        assert_eq!(row_texts(&r, None, false, now).activity, "—");
    }

    #[test]
    fn row_texts_size() {
        let r = row();
        let s = sizes(41_000_000, 14_200_000_000, false);
        assert_eq!(row_texts(&r, Some(&s), false, 0).size, "14.2 GB (code 41.0 MB · target 14.2 GB)");
        let p = sizes(41_000_000, 14_200_000_000, true);
        assert!(row_texts(&r, Some(&p), false, 0).size.starts_with("at least 14.2 GB ("));
        assert_eq!(row_texts(&r, None, true, 0).size, "sizing…");
        assert_eq!(row_texts(&r, None, false, 0).size, "—");
        // A cache that holds nothing is not listed.
        let z = sizes(512, 0, false);
        assert_eq!(row_texts(&r, Some(&z), false, 0).size, "512 B (code 512 B)");
    }

    #[test]
    fn row_texts_badge() {
        let mut r = row();
        for (b, want) in [
            (Badge::Safe, "Safe to delete"),
            (Badge::HasWork, "Has work"),
            (Badge::InUse, "In use"),
            (Badge::NotChecked, "Not checked"),
            (Badge::Missing, "Missing"),
        ] {
            r.badge = b;
            assert_eq!(row_texts(&r, None, false, 0).badge, want);
        }
        r.protected = true;
        assert_eq!(row_texts(&r, None, false, 0).badge, "This window");
        r.main = true;
        assert_eq!(row_texts(&r, None, false, 0).badge, "Main worktree");
    }

    #[test]
    fn row_texts_detail() {
        let mut r = row();
        assert_eq!(row_texts(&r, None, false, 0).detail, None);
        r.badge = Badge::InUse;
        r.lock = Some(Lock { reason: "pid 4121".into(), pid: Some(4121), alive: Some(true) });
        assert_eq!(row_texts(&r, None, false, 0).detail.as_deref(), Some("locked by pid 4121 (running)"));
        r.lock = Some(Lock { reason: "pid 4121".into(), pid: Some(4121), alive: Some(false) });
        assert_eq!(row_texts(&r, None, false, 0).detail.as_deref(), Some("stale lock (pid 4121 not running)"));
        r.lock = Some(Lock { reason: "keep".into(), pid: None, alive: None });
        assert_eq!(row_texts(&r, None, false, 0).detail.as_deref(), Some("locked: keep"));
        r.lock = Some(Lock { reason: String::new(), pid: None, alive: None });
        assert_eq!(row_texts(&r, None, false, 0).detail.as_deref(), Some("locked"));
        r.lock = None;
        r.holders = vec![77];
        assert_eq!(row_texts(&r, None, false, 0).detail.as_deref(), Some("used by pid 77"));
        r.holders = vec![77, 78, 79];
        assert_eq!(row_texts(&r, None, false, 0).detail.as_deref(), Some("used by pid 77 and 2 more"));
        r.note = Some(NOTE_FOLDER_MISSING.into());
        r.lock = Some(Lock { reason: "keep".into(), pid: None, alive: None });
        assert_eq!(row_texts(&r, None, false, 0).detail.as_deref(), Some("folder missing"));
        r.badge = Badge::Missing;
        r.lock = None;
        assert_eq!(row_texts(&r, None, false, 0).detail.as_deref(), Some("folder missing"));
        r.note = None;
        assert_eq!(row_texts(&r, None, false, 0).detail.as_deref(), Some("folder missing"));
    }

    #[test]
    fn header_text_counts_and_sums() {
        assert_eq!(header_text(&[], &HashMap::new()), "Worktrees");
        let (mut a, mut b) = (row(), row());
        a.path = PathBuf::from("/w/a");
        b.path = PathBuf::from("/w/b");
        let rows = [a, b];
        assert_eq!(header_text(&rows, &HashMap::new()), "Worktrees  2");
        let mut m = HashMap::new();
        m.insert(PathBuf::from("/w/a"), (None, sizes(1_000_000, 59_000_000, false)));
        m.insert(PathBuf::from("/w/b"), (None, sizes(1_100_000_000, 60_000_000_000, false)));
        assert_eq!(header_text(&rows, &m), "Worktrees  2 · 61.2 GB");
        m.get_mut(&PathBuf::from("/w/a")).unwrap().1.partial = true;
        assert_eq!(header_text(&rows, &m), "Worktrees  2 · at least 61.2 GB");
    }
}
