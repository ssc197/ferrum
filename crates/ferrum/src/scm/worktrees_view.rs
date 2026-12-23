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
use crate::modal::{DetailRow, Modal, Summary, Tone};
use crate::notify::Level;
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
        Badge::Missing => {
            let base = row.note.as_deref().map(clean).unwrap_or_else(|| NOTE_FOLDER_MISSING.into());
            Some(match row.lost.len() {
                0 => base,
                n => format!("{base} · {} only in its history", plural(n, "commit", "commits")),
            })
        }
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

// ---- actions and dialogs ---------------------------------------------------------------------

/// The row's name as dialogs and messages show it (plain text).
pub fn display_name(row: &Row) -> String {
    clean(&row.name)
}

/// The text of a refusal for a protected row (the same words as the worker's re-check).
pub fn protected_text(row: &Row) -> String {
    format!("'{}' is the main worktree or this window's folder and is never deleted.", clean(&row.name))
}

/// Which actions a row offers (inline on hover, and in its context menu).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RowActions {
    pub delete_cache: bool,
    pub delete: bool,
    pub unlock: bool,
}

/// Delete Build Cache: the row has measured caches and is not protected, does not contain a
/// worktree, is not in use and not missing. Delete…: Has work and Not checked rows, the same
/// exclusions. Unlock: a stale lock, or a lock whose pid is absent or unknown.
pub fn row_actions(row: &Row, sizes: Option<&Sizes>) -> RowActions {
    RowActions {
        delete_cache: refusal(row, sizes, Act::DeleteCache).is_none(),
        delete: refusal(row, sizes, Act::Delete).is_none(),
        unlock: row.lock.as_ref().is_some_and(|l| l.alive != Some(true)),
    }
}

/// The two actions that delete something from one row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    DeleteCache,
    Delete,
}

/// Why `act` is not offered for `row` (`sizes`: its measured size), in the worker's words
/// where it has them; `None` when it is. Checked by the commands before any dialog or request.
pub fn refusal(row: &Row, sizes: Option<&Sizes>, act: Act) -> Option<String> {
    let n = clean(&row.name);
    if row.main || row.protected {
        return Some(protected_text(row));
    }
    if row.contains_worktree {
        return Some(format!("'{n}' contains another worktree."));
    }
    match row.badge {
        Badge::Missing => return Some(format!("'{n}' is missing; use Prune Stale Entries.")),
        Badge::InUse => return Some(format!("'{n}' is in use.")),
        _ => {}
    }
    match act {
        Act::Delete if !matches!(row.badge, Badge::HasWork | Badge::NotChecked) => Some(format!("'{n}' is safe to delete; use Clean Up Safe Worktrees.")),
        Act::Delete => None,
        Act::DeleteCache => match sizes {
            None => Some(format!("The build caches of '{n}' are not measured yet. Refresh Worktrees to check.")),
            Some(s) if s.cache_total() == 0 => Some(format!("'{n}' has no build caches to delete.")),
            Some(_) => None,
        },
    }
}

/// The rows Clean Up Safe Worktrees removes: Safe, not protected, not containing a worktree.
pub fn is_clean_candidate(row: &Row) -> bool {
    !row.main && !row.protected && !row.contains_worktree && row.badge == Badge::Safe
}

/// At most this many lines of one kind in a dialog's details, then "and N more".
const DIALOG_LINES: usize = 50;

fn more_line(n: usize) -> Option<DetailRow> {
    (n > 0).then(|| DetailRow::line(format!("and {n} more"), Tone::Muted))
}

fn ignored_lines(row: &Row, prefix: &str) -> Vec<DetailRow> {
    let mut v: Vec<DetailRow> = row.ignored_other.iter().take(DIALOG_LINES).map(|p| DetailRow::line(format!("{prefix}{}", clean(p)), Tone::Warning)).collect();
    v.extend(more_line(row.ignored_other_count.saturating_sub(v.len())));
    v
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// The details as plain text (the dialog's `detail`, for a reader of the full text).
fn details_text(rows: &[DetailRow], footer: &str) -> String {
    let mut s: Vec<String> = rows.iter().map(|r| if r.strong { r.text.clone() } else { format!("  {}", r.text) }).collect();
    if !footer.is_empty() {
        s.push(footer.to_string());
    }
    s.join("\n")
}

/// Clean Up Safe Worktrees: "Clean up 5 worktrees?", what it frees ("at least" when a row's
/// size is partial or not measured), one line per row and the ignored files that go with them. Not irreversible (nothing in it is unique); Cancel is the
/// default. The caller sets the action with [`Modal::with_result`].
pub fn clean_dialog(rows: &[&Row], freed: u64, at_least: bool) -> Modal {
    let title = format!("Clean up {}?", plural(rows.len(), "worktree", "worktrees"));
    let body = if freed > 0 {
        let lead = if at_least { "at least" } else { "about" };
        format!("Frees {lead} {}. Their commits are all in the upstream or main.", human_bytes(freed))
    } else {
        "Their commits are all in the upstream or main.".to_string()
    };
    let mut details: Vec<DetailRow> = rows
        .iter()
        .map(|r| DetailRow::line(format!("{}  {}", clean(&r.name), branch_text(r)), Tone::Normal))
        .collect();
    if rows.iter().any(|r| !r.ignored_other.is_empty()) {
        details.push(DetailRow::head("Ignored files that will be deleted", None));
        for r in rows.iter().filter(|r| !r.ignored_other.is_empty()) {
            details.extend(ignored_lines(r, &format!("{}/", clean(&r.name))));
        }
    }
    let detail = format!("{body}\n{}", details_text(&details, ""));
    Modal::new(&title, &detail, &["Clean Up", "Cancel"], 1, |_, _, _| {}).with_summary(Summary::new(Vec::new(), &body, details))
}

/// The label of the section's clean-up button: what [`clean_dialog`] would say it frees, or the
/// number of worktrees when no size is known.
pub fn clean_button_text(rows: usize, freed: u64, at_least: bool) -> String {
    if freed > 0 {
        let lead = if at_least { "at least " } else { "" };
        format!("Free up {lead}{}", human_bytes(freed))
    } else {
        format!("Clean up {}", plural(rows, "worktree", "worktrees"))
    }
}

/// Delete…: a wide warning dialog listing exactly what is lost: the commits that are not in
/// the upstream or main, the uncommitted changes, the ignored files and the branch. The
/// delete button is irreversible; Cancel is the default and has the focus.
pub fn delete_dialog(row: &Row, sizes: Option<&Sizes>) -> Modal {
    let name = clean(&row.name);
    let title = format!("Delete '{name}' and its work?");
    let mut bullets: Vec<(String, Tone)> = Vec::new();
    let mut details: Vec<DetailRow> = Vec::new();
    // Not checked: the commits and changes were never listed; nothing below can be read as
    // "nothing to lose".
    if row.badge == Badge::NotChecked {
        let why = row.note.as_deref().map(clean).unwrap_or_else(|| "the check did not finish".into());
        // A note that ends with its own period (a git message) must not end "..".
        let why = why.trim_end().trim_end_matches('.');
        let line = format!("Not checked: {why}. Commits and changes in it are not listed and will be lost.");
        bullets.push((line.clone(), Tone::Warning));
        details.push(DetailRow::head("Not checked", None));
        details.push(DetailRow::line(line, Tone::Warning));
    }
    if !row.lost.is_empty() {
        bullets.push((format!("{} not in the upstream or main", plural(row.lost.len(), "commit", "commits")), Tone::Warning));
        details.push(DetailRow::head("Commits not in the upstream or main", None));
        for c in row.lost.iter().take(DIALOG_LINES) {
            let oid: String = c.oid.chars().take(7).collect();
            details.push(DetailRow::line(format!("{}  {}", clean(&oid), clean(&c.subject)), Tone::Warning));
        }
        details.extend(more_line(row.lost.len().saturating_sub(DIALOG_LINES)));
    }
    if !row.changes.is_empty() {
        let n = row.changes.len() + row.changes_more;
        bullets.push((plural(n, "uncommitted change", "uncommitted changes"), Tone::Warning));
        details.push(DetailRow::head("Uncommitted changes", None));
        for c in row.changes.iter().take(DIALOG_LINES) {
            details.push(DetailRow::line(format!("{:<2} {}", clean(&c.code), clean(&c.path)), Tone::Warning));
        }
        details.extend(more_line(n.saturating_sub(DIALOG_LINES.min(row.changes.len()))));
    }
    if !row.ignored_other.is_empty() {
        bullets.push((plural(row.ignored_other_count.max(row.ignored_other.len()), "ignored file", "ignored files"), Tone::Warning));
        details.push(DetailRow::head("Ignored files", None));
        details.extend(ignored_lines(row, ""));
    }
    if let Some(b) = &row.branch {
        details.push(DetailRow::head("Branch", None));
        // The worker never deletes the default branch, main or master.
        let fate = if matches!(b.as_str(), "main" | "master") { "kept" } else { "deleted" };
        details.push(DetailRow::line(format!("{} ({fate})", clean(b)), Tone::Normal));
    }
    if let Some(s) = sizes {
        let lead = if s.partial { "at least " } else { "" };
        bullets.push((format!("Frees {lead}{}", human_bytes(s.total())), Tone::Normal));
    }
    let footer = "This cannot be undone.";
    let detail = details_text(&details, footer);
    Modal::new(&title, &detail, &["Delete Worktree and Branch", "Cancel"], 1, |_, _, _| {})
        .irreversible(0)
        .with_level(Level::Warning)
        .with_summary(Summary::new(bullets.into_iter().take(3).collect(), footer, details))
}

/// Prune Stale Entries: "Prune 2 stale entries?", one line per entry (name and path). Git
/// forgets the records; the rows were judged to lose no commits. Cancel is the default.
pub fn prune_dialog(rows: &[&Row]) -> Modal {
    let title = format!("Prune {}?", plural(rows.len(), "stale entry", "stale entries"));
    let body = "Git forgets these worktrees. Their folders are gone, and their commits are in a branch, the upstream or main.";
    let details: Vec<DetailRow> = rows
        .iter()
        .map(|r| DetailRow::line(format!("{}  {}", clean(&r.name), clean(&r.path.display().to_string())), Tone::Normal))
        .collect();
    let detail = format!("{body}\n{}", details_text(&details, ""));
    Modal::new(&title, &detail, &["Prune", "Cancel"], 1, |_, _, _| {}).with_summary(Summary::new(Vec::new(), body, details))
}

/// Unlock: no dialog for a stale lock (its pid is known to be gone); a confirmation for a lock
/// without a pid or whose pid's liveness is unknown. (A lock held by a running pid offers no
/// Unlock at all.)
pub fn unlock_dialog(row: &Row) -> Option<Modal> {
    let lock = row.lock.as_ref()?;
    if lock.stale() {
        return None;
    }
    let title = format!("Unlock '{}'?", clean(&row.name));
    Some(Modal::new(
        &title,
        "Ferrum cannot tell whether a program still uses it. Unlock only if no agent works there.",
        &["Unlock", "Cancel"],
        1,
        |_, _, _| {},
    ))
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

/// One two-line row inside `rr` (height `2 * m.row_h`); the size is right-aligned 8 px inside it.
/// `reserve` is the width kept free at the right of the second line (the inline actions).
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
    reserve: f32,
) {
    let lh = m.row_h;
    let x = rr.x + m.px(8.0);
    let text_x = x + m.px(22.0);
    paint_mark(scene, cx, th, m, row, Rect::new(x + m.px(2.0), rr.y, m.px(14.0), lh), lh);
    let right = rr.right() - m.px(8.0);
    let avail = (right - text_x).max(0.0);
    let gap = m.px(8.0);
    // Line 1: the name always wins. The total size (right-aligned) and the branch give way,
    // the branch first; a name that cannot fit even alone is ellipsized.
    let (total, breakdown) = split_size(&t.size);
    let size = cx.text().shape(total, FontId::UI, m.ui_small, th.text_subtle);
    let name = cx.text().shape(&t.name, FontId::UI, m.ui, name_fg);
    let with_size = size.width() + gap;
    let (name_max, show_size) = if name.width() + with_size <= avail { (avail - with_size, true) } else { (avail, false) };
    let name_line = if name.width() <= name_max { Some(name) } else { fit(cx, &t.name, FontId::UI, m.ui, name_fg, name_max) };
    let mut used = 0.0;
    if let Some(l) = name_line {
        used = l.width();
        scene.draw_text_line(&l, Point::new(text_x, rr.y), lh);
    }
    if show_size {
        scene.draw_text_line(&size, Point::new(right - size.width(), rr.y), lh);
        let room = avail - with_size - used - gap;
        if room >= m.px(36.0)
            && let Some(l) = fit(cx, &t.branch, FontId::UI, m.ui_small, th.text_subtle, room)
        {
            scene.draw_text_line(&l, Point::new(text_x + used + gap, rr.y), lh);
        }
    }
    // Line 2: creator, activity, badge, detail, then the size breakdown; cut with "…".
    let mut parts: Vec<&str> = Vec::new();
    if !t.creator.is_empty() {
        parts.push(t.creator);
    }
    parts.push(&t.activity);
    parts.push(t.badge);
    if let Some(d) = &t.detail {
        parts.push(d);
    }
    let mut line2 = parts.join(" · ");
    if let Some(b) = breakdown {
        line2.push_str(" · ");
        line2.push_str(b);
    }
    if let Some(l) = fit(cx, &line2, FontId::UI, m.ui_small, th.text_subtle, (avail - reserve).max(0.0)) {
        scene.draw_text_line(&l, Point::new(text_x, rr.y + lh), lh);
    }
}

/// The clean-up button in `r`: a secondary button (no accent fill in the side bar) whose label
/// is cut with "…" in a narrow side bar; `key_focus` draws the list's focus outline.
#[allow(clippy::too_many_arguments)]
pub fn paint_clean_button(scene: &mut Scene, cx: &mut Cx, th: &UiTheme, m: &Metrics, r: Rect, label: &str, hover: bool, key_focus: bool) {
    let radius = m.px(8.0);
    scene.fill_rounded(r, radius, if hover { th.button_secondary_hover_bg } else { th.button_secondary_bg });
    if key_focus {
        scene.border(r, 1.0, radius, th.list_focus_outline);
    }
    if let Some(l) = fit(cx, label, FontId::UI, m.ui_small, th.button_secondary_fg, (r.w - m.px(16.0)).max(0.0)) {
        scene.draw_text_line(&l, Point::new(r.x + (r.w - l.width()) * 0.5, r.y), r.h);
    }
}

/// "3.2 MB (code 20.5 KB · target 3.1 MB)" as ("3.2 MB", Some("(code 20.5 KB · target 3.1 MB)")).
fn split_size(s: &str) -> (&str, Option<&str>) {
    match s.find(" (") {
        Some(i) => (&s[..i], Some(&s[i + 1..])),
        None => (s, None),
    }
}

/// `text` shaped to fit `max` px: whole when it fits, else the longest prefix followed by "…";
/// None when not even the "…" fits.
fn fit(cx: &mut Cx, text: &str, font: FontId, size: f32, color: Color, max: f32) -> Option<std::sync::Arc<ferrum_gfx::ShapedLine>> {
    let whole = cx.text().shape(text, font, size, color);
    if whole.width() <= max {
        return Some(whole);
    }
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let cut = chars[mid - 1].0 + chars[mid - 1].1.len_utf8();
        let w = cx.text().shape(&format!("{}…", text[..cut].trim_end()), font, size, color).width();
        if w <= max {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    if lo == 0 {
        let dots = cx.text().shape("…", font, size, color);
        return (dots.width() <= max).then_some(dots);
    }
    let cut = chars[lo - 1].0 + chars[lo - 1].1.len_utf8();
    Some(cx.text().shape(&format!("{}…", text[..cut].trim_end()), font, size, color))
}

/// The section header's text, one shaped line: the title in the section-header colour, the
/// count and sum after it in the subtle colour.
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

    fn texts(m: &Modal) -> Vec<String> {
        m.summary.as_ref().unwrap().details.iter().map(|d| d.text.clone()).collect()
    }

    #[test]
    fn the_clean_dialog_lists_rows_and_ignored_files() {
        let (mut a, mut b) = (row(), row());
        b.name = "b".into();
        b.branch = Some("claude/b".into());
        b.ignored_other = vec![".env".into()];
        b.ignored_other_count = 3;
        a.ignored_other = Vec::new();
        let m = clean_dialog(&[&a, &b], 48_200_000_000, false);
        assert_eq!(m.message, "Clean up 2 worktrees?");
        let sum = m.summary.as_ref().unwrap();
        assert_eq!(sum.footer, "Frees about 48.2 GB. Their commits are all in the upstream or main.");
        assert_eq!(texts(&m), vec!["a  claude/fix", "b  claude/b", "Ignored files that will be deleted", "b/.env", "and 2 more"]);
        assert_eq!(m.buttons, vec!["Clean Up", "Cancel"]);
        assert_eq!((m.default, m.selected, m.cancel), (1, 1, 1));
        assert!(!m.is_irreversible(0));
        let m = clean_dialog(&[&a], 0, false);
        assert_eq!(m.message, "Clean up 1 worktree?");
        assert_eq!(m.summary.as_ref().unwrap().footer, "Their commits are all in the upstream or main.");
        assert!(!texts(&m).iter().any(|t| t.starts_with("Ignored")));
    }

    #[test]
    fn the_delete_dialog_lists_what_is_lost() {
        use ferrum_workspace::git::worktrees::{Change, LostCommit};
        let mut r = row();
        r.name = "x".into();
        r.branch = Some("claude/x".into());
        r.badge = Badge::HasWork;
        r.lost = vec![LostCommit { oid: "1a2b3c4d5e".into(), subject: "add parser".into(), merge: false }];
        r.changes = vec![Change { code: "M".into(), path: "README.md".into(), len: None, mtime_ms: None }, Change { code: "??".into(), path: "notes.txt".into(), len: None, mtime_ms: None }];
        r.changes_more = 4;
        r.ignored_other = vec![".env".into()];
        r.ignored_other_count = 1;
        let m = delete_dialog(&r, Some(&sizes(1_000, 2_000, false)));
        assert_eq!(m.message, "Delete 'x' and its work?");
        assert_eq!(
            texts(&m),
            vec![
                "Commits not in the upstream or main",
                "1a2b3c4  add parser",
                "Uncommitted changes",
                "M  README.md",
                "?? notes.txt",
                "and 4 more",
                "Ignored files",
                ".env",
                "Branch",
                "claude/x (deleted)",
            ]
        );
        assert_eq!(m.summary.as_ref().unwrap().footer, "This cannot be undone.");
        assert_eq!(m.buttons, vec!["Delete Worktree and Branch", "Cancel"]);
        assert!(m.is_irreversible(0));
        assert_eq!((m.default, m.selected), (1, 1));
        assert_eq!(m.level, Some(Level::Warning));
        assert!(m.detail.contains("This cannot be undone."));
    }

    #[test]
    fn a_not_checked_row_says_its_work_is_not_listed() {
        let mut r = row();
        r.name = "x".into();
        r.branch = Some("claude/x".into());
        r.badge = Badge::NotChecked;
        r.note = Some("git timed out".into());
        let m = delete_dialog(&r, None);
        let sum = m.summary.as_ref().unwrap();
        let want = "Not checked: git timed out. Commits and changes in it are not listed and will be lost.";
        assert_eq!(sum.bullets.first().map(|b| (b.0.as_str(), b.1)), Some((want, Tone::Warning)));
        assert_eq!(texts(&m)[..2], ["Not checked".to_string(), want.to_string()]);
        // A note that ends with its own period (a git message) never gives "..".
        r.note = Some("git timed out.".into());
        assert_eq!(texts(&delete_dialog(&r, None))[1], want);
        r.note = None;
        let m = delete_dialog(&r, None);
        assert!(texts(&m).iter().any(|t| t == "Not checked: the check did not finish. Commits and changes in it are not listed and will be lost."), "{:?}", texts(&m));
    }

    #[test]
    fn clean_up_says_at_least_when_a_size_is_not_exact() {
        let a = row();
        assert_eq!(clean_dialog(&[&a], 48_200_000_000, true).summary.unwrap().footer, "Frees at least 48.2 GB. Their commits are all in the upstream or main.");
        assert_eq!(clean_dialog(&[&a], 48_200_000_000, false).summary.unwrap().footer, "Frees about 48.2 GB. Their commits are all in the upstream or main.");
    }

    #[test]
    fn an_ineligible_row_is_refused_with_the_workers_words() {
        let with = sizes(10, 20, false);
        let none = sizes(10, 0, false);
        let mut r = row();
        r.badge = Badge::HasWork;
        assert_eq!(refusal(&r, Some(&with), Act::Delete), None);
        assert_eq!(refusal(&r, Some(&with), Act::DeleteCache), None);
        assert_eq!(refusal(&r, Some(&none), Act::DeleteCache).as_deref(), Some("'a' has no build caches to delete."));
        assert_eq!(refusal(&r, None, Act::DeleteCache).as_deref(), Some("The build caches of 'a' are not measured yet. Refresh Worktrees to check."));
        r.badge = Badge::Safe;
        assert_eq!(refusal(&r, Some(&with), Act::Delete).as_deref(), Some("'a' is safe to delete; use Clean Up Safe Worktrees."));
        r.badge = Badge::InUse;
        assert_eq!(refusal(&r, Some(&with), Act::Delete).as_deref(), Some("'a' is in use."));
        r.badge = Badge::Missing;
        assert_eq!(refusal(&r, Some(&with), Act::DeleteCache).as_deref(), Some("'a' is missing; use Prune Stale Entries."));
        r.contains_worktree = true;
        assert_eq!(refusal(&r, Some(&with), Act::Delete).as_deref(), Some("'a' contains another worktree."));
        r.protected = true;
        assert_eq!(refusal(&r, Some(&with), Act::Delete).as_deref(), Some("'a' is the main worktree or this window's folder and is never deleted."));
    }

    #[test]
    fn the_prune_dialog_lists_the_entries_and_defaults_to_cancel() {
        let (mut a, mut b) = (row(), row());
        a.badge = Badge::Missing;
        b.badge = Badge::Missing;
        b.name = "b".into();
        b.path = PathBuf::from("/w/b");
        let m = prune_dialog(&[&a, &b]);
        assert_eq!(m.message, "Prune 2 stale entries?");
        assert_eq!(texts(&m), vec!["a  /w/a".to_string(), "b  /w/b".to_string()]);
        assert_eq!(m.default, 1);
        assert_eq!(prune_dialog(&[&a]).message, "Prune 1 stale entry?");
        // A Missing row lists the commits only its history has.
        a.lost = vec![ferrum_workspace::git::worktrees::LostCommit { oid: "1".repeat(40), subject: "x".into(), merge: false }];
        assert_eq!(row_texts(&a, None, false, 0).detail.as_deref(), Some("folder missing · 1 commit only in its history"));
    }

    #[test]
    fn unlock_asks_only_when_ferrum_cannot_tell() {
        let mut r = row();
        assert!(unlock_dialog(&r).is_none(), "not locked");
        r.lock = Some(Lock { reason: "pid 7".into(), pid: Some(7), alive: Some(false) });
        assert!(unlock_dialog(&r).is_none(), "a stale lock: no dialog");
        r.lock = Some(Lock { reason: "keep".into(), pid: None, alive: None });
        let m = unlock_dialog(&r).unwrap();
        assert_eq!(m.message, "Unlock 'a'?");
        assert_eq!(m.detail, "Ferrum cannot tell whether a program still uses it. Unlock only if no agent works there.");
        assert_eq!(m.default, 1);
        r.lock = Some(Lock { reason: "pid 7".into(), pid: Some(7), alive: None });
        assert!(unlock_dialog(&r).is_some(), "an unknown pid");
    }

    #[test]
    fn row_actions_follow_the_badge() {
        let mut r = row();
        let with = sizes(10, 20, false);
        let none = sizes(10, 0, false);
        let a = |r: &Row, s: Option<&Sizes>| row_actions(r, s);
        assert_eq!(a(&r, Some(&with)), RowActions { delete_cache: true, delete: false, unlock: false });
        assert_eq!(a(&r, Some(&none)), RowActions::default());
        r.badge = Badge::HasWork;
        assert_eq!(a(&r, None), RowActions { delete_cache: false, delete: true, unlock: false });
        r.badge = Badge::NotChecked;
        assert!(a(&r, None).delete);
        for (main, protected, contains) in [(true, true, false), (false, true, false), (false, false, true)] {
            let mut p = r.clone();
            (p.main, p.protected, p.contains_worktree) = (main, protected, contains);
            assert_eq!(a(&p, Some(&with)), RowActions::default());
        }
        r.badge = Badge::InUse;
        r.lock = Some(Lock { reason: "pid 7".into(), pid: Some(7), alive: Some(true) });
        assert_eq!(a(&r, Some(&with)), RowActions::default(), "held by a running process");
        r.lock = Some(Lock { reason: "pid 7".into(), pid: Some(7), alive: Some(false) });
        assert_eq!(a(&r, Some(&with)), RowActions { delete_cache: false, delete: false, unlock: true });
        r.badge = Badge::Missing;
        r.lock = None;
        assert_eq!(a(&r, Some(&with)), RowActions::default());
        assert_eq!(protected_text(&r), "'a' is the main worktree or this window's folder and is never deleted.");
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
