//! The welcome page of an editor group with no tabs.
//!
//! * **Full page** (no folder open, `workbench.startupEditor` is not `"none"`): the mark
//!   and a greeting, the Start actions whose commands exist, the recent folders (the data
//!   the Open Recent picker uses), the agent card and "Show this page on startup".
//! * **Compact page** (a folder is open, or the user turned the full page off): the
//!   monochrome mark and the six shortcuts of `COMPACT`.
//!
//! Nothing here reads a clock except the greeting, once, when the full page is first
//! painted; nothing arms a timer. Keyboard: Tab / Shift+Tab walk Start rows, Recent rows,
//! More, the agent card and the checkbox; Up / Down move inside a column; Enter or Space
//! activates.

use super::{Hit, UI_MEDIUM, UI_SEMIBOLD, Workbench};
use crate::commands::workbench_cmds::{RecentEntry, recent_entries};
use crate::icons::{self, Icon};
use crate::theme::UiTheme;
use ferrum_gfx::{Color, Cx, FontId, Key, Modifiers, Point, Rect, Scene};
use serde_json::{Value, json};

/// The Start rows: (label, command, icon). A row whose command is not registered is not
/// shown (`git.clone` does not exist, so "Clone a repository…" is hidden).
pub const START: &[(&str, &str, Icon)] = &[
    ("Open folder\u{2026}", "workbench.action.files.openFolder", Icon::FolderOpen),
    // The Agents feature's: the row is there while `ferrum.mode.agent` is.
    ("Switch to Agent Mode", "ferrum.mode.agent", Icon::Chat),
    ("New file", "workbench.action.files.newUntitledFile", Icon::NewFile),
    ("Clone a repository\u{2026}", "git.clone", Icon::Branch),
    // What the status bar's remote item runs.
    ("Connect to WSL, SSH or a container\u{2026}", "workbench.action.remote.showMenu", Icon::Remote),
    ("Join a collaboration session\u{2026}", "ferrum.collab.join", Icon::LiveShare),
];

/// The compact page's shortcuts: (label, command).
pub const COMPACT: &[(&str, &str)] = &[
    ("Show All Commands", "workbench.action.showCommands"),
    ("Go to File", "workbench.action.quickOpen"),
    ("Open Folder", "workbench.action.files.openFolder"),
    ("New File", "workbench.action.files.newUntitledFile"),
    ("Toggle Terminal", "workbench.action.terminal.toggleTerminal"),
    ("Open Settings", "workbench.action.openSettings"),
];

/// Recent folders listed on the page.
const MAX_RECENT: usize = 5;

/// A focusable part of the full page, in Tab order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Item {
    /// A Start row (`START` index).
    Start(usize),
    /// A Recent row (`recent_entries` index).
    Recent(usize),
    More,
    Agent,
    Checkbox,
    /// A segment of "Start in" (0 IDE, 1 Agent mode).
    StartIn(usize),
}

impl Item {
    fn column(self) -> u8 {
        match self {
            Item::Start(_) => 0,
            Item::Recent(_) => 1,
            _ => 2,
        }
    }
}

/// The page's state and what it painted last frame (hit tests, keyboard, dump-state).
#[derive(Clone, Debug, Default)]
pub struct WelcomeState {
    /// Chosen when the full page is first painted, then kept (no timer updates it).
    pub greeting: Option<String>,
    /// The keyboard-focused item (`items` index) and whether it was reached by a key (the
    /// focus ring is drawn only then).
    pub focused: Option<usize>,
    pub key_focus: bool,
    pub scroll: f32,
    /// The full page's items as last painted, in Tab order.
    pub items: Vec<(Item, Rect)>,
    /// The page last painted: `Some(true)` full, `Some(false)` compact, `None` none.
    pub painted: Option<bool>,
    pub group: usize,
    pub start_col: Rect,
    pub recent_col: Rect,
    pub compact_rows: Vec<Rect>,
    /// The scrollable range of the full page.
    max_scroll: f32,
    /// The recent folders as listed (same order as the `Recent` items).
    recent: Vec<RecentEntry>,
}

/// "Good morning" 05–11, "Good afternoon" 12–17, else "Good evening".
pub fn greeting_for_hour(h: u32) -> &'static str {
    match h {
        5..=11 => "Good morning",
        12..=17 => "Good afternoon",
        _ => "Good evening",
    }
}

fn local_hour() -> u32 {
    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
    let (_, hm) = ferrum_agent::handoff::local_time(ms);
    hm.get(..2).and_then(|h| h.parse().ok()).unwrap_or(20)
}

impl Workbench {
    /// Does an empty group show the full page (else the compact one)?
    pub fn welcome_full(&self) -> bool {
        self.workspace.is_none() && self.settings.value("workbench.startupEditor").as_str() != Some("none")
    }

    /// Paint the welcome page of the empty group `gi` in `r`.
    pub(super) fn paint_welcome(&mut self, scene: &mut Scene, cx: &mut Cx, gi: usize, r: Rect) {
        if self.welcome_full() {
            paint_full(self, scene, cx, gi, r);
        } else {
            paint_compact(self, scene, cx, gi, r);
        }
    }
}

/// Called before the editor groups are painted.
pub fn begin_frame(wb: &mut Workbench) {
    wb.welcome.painted = None;
    wb.welcome.items.clear();
    wb.welcome.compact_rows.clear();
}

/// Is an overlay (a dialog, a menu, a picker, a dropdown) on top of the page? Nothing under it is hovered.
pub fn covered(wb: &Workbench) -> bool {
    wb.modal.is_some() || wb.menu_open.is_some() || wb.context_menu.is_some() || wb.dropdown.is_some() || wb.quick.is_some()
}

/// Is the hovered thing a row, link or control of the page?
pub fn hover_is_page(h: Option<Hit>) -> bool {
    matches!(h, Some(Hit::Welcome(_) | Hit::WelcomeAction(_)))
}

/// Called after the editor groups are painted: a hover of the page that has nothing to point at (the
/// page closed, or an overlay is on top) ends, with the hand.
pub fn end_frame(wb: &mut Workbench, cx: &mut Cx) {
    if hover_is_page(wb.hover) && (wb.welcome.painted.is_none() || covered(wb)) {
        wb.hover = None;
        cx.set_cursor(ferrum_gfx::CursorIcon::Default);
    }
}

fn shown_start(wb: &Workbench) -> Vec<usize> {
    // The remote menu command is core (it is the way out of a window kept connected), so the row that
    // starts a connection also asks for the switch: a turned-off feature has no entry.
    let remote = wb.features.on(crate::features::Feature::Remote);
    (0..START.len()).filter(|i| wb.commands.get(START[*i].1).is_some() && (remote || START[*i].1 != "workbench.action.remote.showMenu")).collect()
}

/// The watermark's ink and opacity: the theme's `editorWatermark.foreground` (else the editor's
/// text colour), faint like the 8 % mark of the dark themes, and as strong as it takes for the
/// blended mark to stand 1.3 : 1 off the editor background (a light editor needs more of a dark
/// ink than a dark one needs of a light ink).
pub fn watermark_ink(th: &crate::theme::UiTheme) -> ([u8; 3], f32) {
    let ink = th.get("editorWatermark.foreground", th.fg);
    let bg = th.editor_bg;
    let mut opacity = 0.08f32;
    while opacity < 0.3 {
        let mix = |a: f32, b: f32| a * opacity + b * (1.0 - opacity);
        let blended = ferrum_gfx::Color::new(mix(ink.r, bg.r), mix(ink.g, bg.g), mix(ink.b, bg.b), 1.0);
        if crate::theme::contrast(blended, bg) >= 1.3 {
            break;
        }
        opacity += 0.02;
    }
    let [r, g, b, _] = ink.to_u8();
    ([r, g, b], opacity)
}

#[cfg(test)]
mod watermark_tests {
    use super::*;
    use crate::theme::{UiTheme, contrast};
    use ferrum_syntax::Theme;

    /// The mark can be seen in every built-in theme (it was near-white on the light cream editor).
    #[test]
    fn the_watermark_stands_off_the_editor_in_every_builtin_theme() {
        for name in Theme::BUILTIN_NAMES {
            let th = UiTheme::new(Theme::builtin(name).expect("built in"));
            let (ink, opacity) = watermark_ink(&th);
            assert!(opacity <= 0.3, "{name}: {opacity}");
            let ink = ferrum_gfx::Color::rgb(((ink[0] as u32) << 16) | ((ink[1] as u32) << 8) | ink[2] as u32);
            assert!(contrast(ink, th.editor_bg) >= 4.5, "{name}: the ink must be the readable side: {}", contrast(ink, th.editor_bg));
            let mix = |a: f32, b: f32| a * opacity + b * (1.0 - opacity);
            let blended = ferrum_gfx::Color::new(mix(ink.r, th.editor_bg.r), mix(ink.g, th.editor_bg.g), mix(ink.b, th.editor_bg.b), 1.0);
            assert!(contrast(blended, th.editor_bg) >= 1.25, "{name}: the watermark is invisible: {}", contrast(blended, th.editor_bg));
        }
    }
}

fn paint_compact(wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, gi: usize, r: Rect) {
    let th = wb.theme.clone();
    let m = wb.m;
    if wb.welcome.painted.is_some() {
        // One page per frame: a second empty group shows nothing.
        return;
    }
    wb.welcome.painted = Some(false);
    wb.welcome.group = gi;
    let hover = if covered(wb) { None } else { wb.hover };
    let mark = m.px(64.0);
    let row_h = m.px(30.0);
    let block_h = mark + m.px(28.0) + COMPACT.len() as f32 * row_h;
    let mut y = (r.y + (r.h - block_h) * 0.4).max(r.y + m.px(20.0)).round();
    scene.push_clip(r);
    let mr = Rect::new((r.x + (r.w - mark) * 0.5).round(), y, mark, mark);
    let px = (mark * cx.scale_factor()).round().max(1.0) as u32;
    // The monochrome mark over the editor panel, in the theme's own ink (not a fixed near-white).
    let (ink, opacity) = watermark_ink(&th);
    scene.image_with_opacity(mr, &crate::brand::watermark(px, ink), opacity);
    y += mark + m.px(28.0);
    let mid = r.x + r.w * 0.5;
    for (i, (label, cmd)) in COMPACT.iter().enumerate() {
        let rr = Rect::new(mid - m.px(170.0), y, m.px(340.0), row_h);
        // the same rectangle takes the click (clipped to the group) and the hover, painted under the text
        if hover == Some(Hit::WelcomeAction(i)) {
            scene.fill_rounded(rr.intersect(&r), m.px(6.0), th.list_hover_bg);
        }
        let lab = cx.text().shape(label, FontId::UI, m.ui, th.text_subtle);
        scene.draw_text_line(&lab, Point::new(mid - m.px(10.0) - lab.width(), y), row_h);
        if let Some(kb) = wb.keymap.label_for(cmd) {
            let kl = cx.text().shape(&kb, FontId::UI, m.px(12.0), th.fg);
            scene.draw_text_line(&kl, Point::new(mid + m.px(10.0), y), row_h);
        }
        wb.welcome.compact_rows.push(rr);
        // only what is visible takes clicks: in a narrow window the rows are wider than the
        // empty group and would otherwise sit over the chat beside it
        let vis = rr.intersect(&r);
        if !vis.is_empty() {
            wb.hits.push(vis, Hit::WelcomeAction(i));
        }
        y += row_h;
    }
    scene.pop_clip();
}

#[allow(clippy::too_many_arguments)]
fn pill(scene: &mut Scene, cx: &mut Cx, m: &super::Metrics, right: f32, cy: f32, text: &str, fg: Color, bg: Color) -> f32 {
    let l = cx.text().shape(text, FontId::UI, m.px(12.0), fg);
    let h = m.px(24.0);
    let w = l.width().ceil() + m.px(20.0);
    let pr = Rect::new((right - w).round(), (cy - h * 0.5).round(), w, h);
    scene.fill_rounded(pr, h * 0.5, bg);
    scene.draw_text_line(&l, Point::new(pr.x + m.px(10.0), pr.y), pr.h);
    w
}

/// A small tag ("WSL", "SSH"): `ui.small` on its tinted background, radius 4, padding 1 6.
#[allow(clippy::too_many_arguments)]
fn tag(scene: &mut Scene, cx: &mut Cx, m: &super::Metrics, x: f32, cy: f32, text: &str, fg: Color, bg: Color) -> f32 {
    let l = cx.text().shape(text, UI_MEDIUM, m.px(11.0), fg);
    let h = m.px(16.0);
    let w = l.width().ceil() + m.px(12.0);
    let tr = Rect::new(x, (cy - h * 0.5).round(), w, h);
    scene.fill_rounded(tr, m.px(4.0), bg);
    scene.draw_text_line(&l, Point::new(tr.x + m.px(6.0), tr.y), tr.h);
    w
}

/// Has detection run for this window? It never runs without a folder (a probe runs the
/// agent's CLI, which reads configuration: `agent::ensure_detect`), so the full page, which
/// is shown without a folder, usually has nothing detected; then the card names the
/// agents and says what to do, and claims no state.
fn detected(wb: &Workbench) -> bool {
    use crate::agent::Avail;
    wb.agent.avail.values().any(|a| !matches!(a, Avail::Unknown | Avail::Detecting))
}

/// The agents' pills: (agent, label, text colour, background).
fn agent_pills(wb: &Workbench, th: &UiTheme) -> Vec<(String, String, Color, Color)> {
    use crate::agent::welcome::RowState;
    if matches!(crate::agent::unavailable(wb), Some(crate::agent::Unavailable::Off)) {
        return Vec::new();
    }
    let known = detected(wb);
    crate::agent::welcome::rows(wb)
        .into_iter()
        .map(|r| {
            let (label, fg, bg) = match r.state {
                _ if !known => (r.name.clone(), th.desc_fg, th.surface_chip),
                RowState::Ready => (format!("{} ready", r.name), th.state_success, th.tag_success_bg),
                RowState::Checking => ("Checking\u{2026}".to_string(), th.desc_fg, th.surface_chip),
                RowState::SignInNeeded => (format!("{}: sign-in needed", r.name), th.desc_fg, th.surface_chip),
                RowState::NotInstalled => (format!("{} not found", r.name), th.desc_fg, th.surface_chip),
                RowState::NotUsable(_) => (format!("{} not usable here", r.name), th.desc_fg, th.surface_chip),
            };
            (r.name, label, fg, bg)
        })
        .collect()
}

/// The agent card's line, from detection.
fn agent_line(wb: &Workbench) -> String {
    use crate::agent::welcome::RowState;
    let rows = crate::agent::welcome::rows(wb);
    let key = wb.keymap.label_for("workbench.action.chat.open").map(|k| k.replace('+', " ")).unwrap_or_else(|| "Ctrl Alt I".into());
    let ready: Vec<&str> = rows.iter().filter(|r| r.state == RowState::Ready).map(|r| r.name.as_str()).collect();
    let all: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
    let join = |v: &[&str]| match v {
        [] => "Agents".to_string(),
        [a] => a.to_string(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    };
    let then = if wb.workspace.is_some() { format!("Press {key} to start a chat.") } else { format!("Open a folder, then press {key} to start a chat.") };
    match crate::agent::unavailable(wb) {
        Some(crate::agent::Unavailable::NoFolder) if !detected(wb) => return format!("{} work in the folder you open. {then}", join(&all)),
        Some(crate::agent::Unavailable::NoFolder) | None => {}
        Some(_) => return crate::agent::unavailable_reason(wb).unwrap_or_default(),
    }
    if !ready.is_empty() {
        let verb = if ready.len() == 1 { "is" } else { "are" };
        format!("{} {verb} ready. {then}", join(&ready))
    } else if rows.iter().any(|r| r.state == RowState::Checking) {
        format!("Looking for {} on this computer\u{2026}", join(&all))
    } else {
        format!("No agent is ready yet. Install or sign in to {}, then press {key} to start a chat.", join(&all))
    }
}

fn paint_full(wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, gi: usize, r: Rect) {
    if wb.welcome.painted.is_some() {
        return;
    }
    let th = wb.theme.clone();
    let m = wb.m;
    wb.welcome.painted = Some(true);
    wb.welcome.group = gi;
    if wb.welcome.greeting.is_none() {
        let hour = if wb.start.test_mode { 20 } else { local_hour() };
        wb.welcome.greeting = Some(greeting_for_hour(hour).to_string());
    }
    let recent: Vec<RecentEntry> = recent_entries(wb).into_iter().take(MAX_RECENT).collect();
    let focused = if wb.welcome.key_focus { wb.welcome.focused } else { None };
    let hover = if covered(wb) { None } else { wb.hover };
    let mut items: Vec<(Item, Rect)> = Vec::new();
    // Focus and hover refer to the item index in Tab order; it is stable between frames.
    let is_focus = |n: usize| focused == Some(n);
    let is_hover = |n: usize| hover == Some(Hit::Welcome(n));

    scene.push_clip(r);
    let col_w = m.px(960.0).min(r.w - m.px(64.0)).max(m.px(160.0)).round();
    let left = (r.x + (r.w - col_w) * 0.5).round();
    let top_margin = if r.h < m.px(640.0) { m.px(32.0) } else { m.px(96.0) };
    let top = (r.y + top_margin - wb.welcome.scroll).round();
    let mut y = top;

    // 1. Header: the mark at 56 px, 20 px, greeting over the line.
    let logo = Rect::new(left, y, m.px(56.0), m.px(56.0));
    let px = (logo.w * cx.scale_factor()).round().max(1.0) as u32;
    scene.image(logo, &crate::brand::image(crate::brand::Mark::Full, px));
    let greet = cx.text().shape(wb.welcome.greeting.as_deref().unwrap_or("Welcome"), UI_SEMIBOLD, m.px(34.0), th.text_strong);
    let text_room = (left + col_w - logo.right() - m.px(20.0)).max(0.0);
    let sub = crate::view_kit::ellipsize(cx, "Pick up where you left off, or start something new.", FontId::UI, m.px(15.0), text_room, th.desc_fg);
    let gh = m.px(40.0);
    let sh = m.px(20.0);
    let ty = (y + (logo.h - gh - sh) * 0.5).round();
    let tx = logo.right() + m.px(20.0);
    scene.draw_text_line(&greet, Point::new(tx, ty), gh);
    scene.draw_text_line(&sub, Point::new(tx, ty + gh), sh);
    y += logo.h + m.px(48.0);

    // 2. Start and Recent, 72 px apart; stacked below 720 px of content width.
    let narrow = col_w < m.px(720.0);
    let cw = if narrow { col_w } else { ((col_w - m.px(72.0)) * 0.5).floor() };
    let row_h = m.px(40.0);
    let row_gap = m.px(6.0);
    let head_h = m.px(16.0);
    let heading = |scene: &mut Scene, cx: &mut Cx, text: &str, x: f32, y: f32| {
        let l = cx.text().shape(text, UI_SEMIBOLD, m.px(12.0), th.desc_fg);
        scene.draw_text_line(&l, Point::new(x, y), head_h);
    };
    let ring = |scene: &mut Scene, rr: Rect, radius: f32| crate::view_kit::focus_ring(scene, &th, &m, rr, radius);

    // Start.
    let start_top = y;
    heading(scene, cx, "Start", left, y);
    let mut ry = y + head_h + m.px(12.0);
    for (k, si) in shown_start(wb).into_iter().enumerate() {
        let (label, cmd, icon) = START[si];
        let n = items.len();
        let rr = Rect::new(left, ry, cw, row_h);
        if is_hover(n) {
            scene.fill_rounded(rr, m.px(8.0), th.list_hover_bg);
        } else if is_focus(n) {
            scene.fill_rounded(rr, m.px(8.0), th.tab_active_bg);
        }
        let ic = m.px(16.0);
        let icon_c = if k == 0 { th.link_fg } else { th.desc_fg };
        icons::draw(scene, icon, Rect::new(rr.x + m.px(12.0), (rr.y + (rr.h - ic) * 0.5).round(), ic, ic), icon_c);
        let kb = wb.keymap.label_for(cmd).map(|k| cx.text().shape(&k, FontId::UI, m.px(12.0), th.text_subtle));
        let kw = kb.as_ref().map(|k| k.width() + m.px(12.0)).unwrap_or(0.0);
        let lx = rr.x + m.px(40.0);
        let lab = crate::view_kit::ellipsize(cx, label, FontId::UI, m.ui, (rr.right() - m.px(12.0) - kw - lx).max(0.0), th.fg);
        scene.draw_text_line(&lab, Point::new(lx, rr.y), rr.h);
        if let Some(k) = kb {
            scene.draw_text_line(&k, Point::new(rr.right() - m.px(12.0) - k.width(), rr.y), rr.h);
        }
        if is_focus(n) {
            ring(scene, rr, m.px(8.0));
        }
        items.push((Item::Start(si), rr));
        ry += row_h + row_gap;
    }
    let start_col = Rect::new(left, start_top, cw, (ry - row_gap - start_top).max(head_h));

    // Recent.
    let (rx, rtop) = if narrow { (left, start_col.bottom() + m.px(32.0)) } else { (left + cw + m.px(72.0), start_top) };
    heading(scene, cx, "Recent", rx, rtop);
    let more_l = cx.text().shape("More\u{2026}", FontId::UI, m.px(12.0), th.link_fg);
    let mut ry = rtop + head_h + m.px(12.0);
    let mut recent_items = Vec::new();
    if recent.is_empty() {
        let l = cx.text().shape("No recent folders yet.", FontId::UI, m.ui, th.text_subtle);
        scene.draw_text_line(&l, Point::new(rx, ry), row_h);
        ry += row_h + row_gap;
    }
    for (i, e) in recent.iter().enumerate() {
        let n = items.len() + recent_items.len();
        let rr = Rect::new(rx, ry, cw, row_h);
        if is_hover(n) {
            scene.fill_rounded(rr, m.px(8.0), th.list_hover_bg);
        } else if is_focus(n) {
            scene.fill_rounded(rr, m.px(8.0), th.tab_active_bg);
        }
        let cy = rr.y + rr.h * 0.5;
        let mut x = rr.x + m.px(12.0);
        if let Some(t) = e.tag {
            let (fg, bg) = if t == "WSL" { (th.state_success, th.tag_success_bg) } else { (th.state_info, th.tag_info_bg) };
            x += tag(scene, cx, &m, x, cy, t, fg, bg) + m.px(8.0);
        }
        let name = crate::view_kit::ellipsize(cx, &e.name, FontId::UI, m.ui, (rr.right() - m.px(12.0) - x).max(0.0) * 0.6, th.fg);
        scene.draw_text_line(&name, Point::new(x, rr.y), rr.h);
        let px_left = x + name.width() + m.px(16.0);
        let avail = (rr.right() - m.px(12.0) - px_left).max(0.0);
        if avail > m.px(24.0) {
            // Middle-elided: the start and the end of a path say the most.
            let mut chars = e.parent.chars().count();
            let mut p = e.parent.clone();
            let mut pl = cx.text().shape(&p, FontId::UI, m.px(12.0), th.text_subtle);
            while pl.width() > avail && chars > 4 {
                chars = chars * 4 / 5;
                p = crate::pathfmt::middle(&e.parent, chars);
                pl = cx.text().shape(&p, FontId::UI, m.px(12.0), th.text_subtle);
            }
            if pl.width() <= avail {
                scene.draw_text_line(&pl, Point::new(rr.right() - m.px(12.0) - pl.width(), rr.y), rr.h);
            }
        }
        if is_focus(n) {
            ring(scene, rr, m.px(8.0));
        }
        recent_items.push((Item::Recent(i), rr));
        ry += row_h + row_gap;
    }
    items.extend(recent_items);
    // "More…" at the right of the heading (a 22 px high target).
    let more_r = Rect::new((rx + cw - more_l.width() - m.px(4.0)).round(), (rtop + (head_h - m.px(22.0)) * 0.5).round(), more_l.width() + m.px(8.0), m.px(22.0));
    let n_more = items.len();
    let more_l = if is_hover(n_more) { cx.text().shape("More\u{2026}", FontId::UI, m.px(12.0), th.get("textLink.activeForeground", th.link_fg)) } else { more_l };
    scene.draw_text_line(&more_l, Point::new(more_r.x + m.px(4.0), more_r.y), more_r.h);
    if is_hover(n_more) {
        // a link underlines when hovered, as the chat's links do
        scene.fill_rect(Rect::new(more_r.x + m.px(4.0), more_r.bottom() - m.px(4.0), more_l.width(), 1.0), th.get("textLink.activeForeground", th.link_fg));
    }
    if is_focus(n_more) {
        ring(scene, more_r, m.px(4.0));
    }
    items.push((Item::More, more_r));
    let recent_col = Rect::new(rx, rtop, cw, (ry - row_gap - rtop).max(head_h));
    y = start_col.bottom().max(recent_col.bottom()) + m.px(48.0);

    // 3. The agent card: one click target, opens the chat. The pills sit at the right, or
    // under the text when that would leave the line less than 260 px.
    // (With Agents off there is no card: its click would run a command that does not exist.)
    if wb.features.on(crate::features::Feature::Agents) {
        let pad_v = m.px(22.0);
        let pills = agent_pills(wb, &th);
        let pill_ws: Vec<f32> = pills.iter().map(|(_, l, _, _)| cx.text().shape(l, FontId::UI, m.px(12.0), th.desc_fg).width().ceil() + m.px(20.0)).collect();
        let pills_w: f32 = pill_ws.iter().map(|w| w + m.px(8.0)).sum();
        let ic = m.px(28.0);
        let tx = left + m.px(24.0) + ic + m.px(20.0);
        let pills_below = !pills.is_empty() && left + col_w - m.px(24.0) - pills_w - m.px(16.0) - tx < m.px(260.0);
        let extra = if pills_below { m.px(36.0) } else { 0.0 };
        let card = Rect::new(left, y, col_w, pad_v * 2.0 + m.px(44.0) + extra);
        let n_agent = items.len();
        let card_bg = if is_hover(n_agent) { th.list_hover_bg } else { th.surface_raised };
        scene.rect(card, ferrum_gfx::RectStyle { fill: card_bg, border_color: th.input_border, border_width: 1.0, radius: m.px(14.0) });
        let text_cy = card.y + pad_v + m.px(22.0);
        icons::draw(scene, Icon::Chat, Rect::new(card.x + m.px(24.0), (text_cy - ic * 0.5).round(), ic, ic), th.link_fg);
        let mut right = card.right() - m.px(24.0);
        if pills_below {
            let mut x = tx;
            let cy = card.bottom() - pad_v - m.px(12.0);
            for ((_, label, fg, bg), w) in pills.iter().zip(&pill_ws) {
                pill(scene, cx, &m, x + w, cy, label, *fg, *bg);
                x += w + m.px(8.0);
            }
        } else {
            for (_, label, fg, bg) in pills.iter().rev() {
                let w = pill(scene, cx, &m, right, text_cy, label, *fg, *bg);
                right -= w + m.px(8.0);
            }
        }
        let text_w = (right - m.px(16.0) - tx).max(0.0);
        let title = crate::view_kit::ellipsize(cx, "Work with an agent", UI_SEMIBOLD, m.px(15.0), text_w, th.text_strong);
        let line = crate::view_kit::ellipsize(cx, &agent_line(wb), FontId::UI, m.ui, text_w, th.desc_fg);
        scene.draw_text_line(&title, Point::new(tx, card.y + pad_v), m.px(22.0));
        scene.draw_text_line(&line, Point::new(tx, card.y + pad_v + m.px(22.0)), m.px(22.0));
        if is_focus(n_agent) {
            ring(scene, card, m.px(14.0));
        }
        items.push((Item::Agent, card));
        y = card.bottom() + m.px(24.0);

    }

    // 4. "Show this page on startup".
    let checked = wb.settings.value("workbench.startupEditor").as_str() != Some("none");
    let bx = m.px(16.0);
    let row = m.px(22.0);
    let boxr = Rect::new(left, (y + (row - bx) * 0.5).round(), bx, bx);
    let lab = cx.text().shape("Show this page on startup", FontId::UI, m.px(12.0), th.text_subtle);
    let check_r = Rect::new(left, y, bx + m.px(8.0) + lab.width().ceil(), row);
    let n_check = items.len();
    if is_hover(n_check) {
        // the list hover fill over the rectangle that takes the click, under the box and the label
        scene.fill_rounded(check_r, m.px(4.0), th.list_hover_bg);
    }
    if checked {
        scene.fill_rounded(boxr, m.px(4.0), th.fg);
        crate::view_kit::draw_glyph(scene, crate::view_kit::Glyph::Check, boxr.inset(m.px(2.0)), th.editor_bg);
    } else {
        scene.border(boxr, 1.0, m.px(4.0), th.switch_off_border);
    }
    scene.draw_text_line(&lab, Point::new(boxr.right() + m.px(8.0), y), row);
    if is_focus(n_check) {
        ring(scene, check_r, m.px(4.0));
    }
    items.push((Item::Checkbox, check_r));
    y += row;

    // 5. "Start in": Ask · IDE · Agent mode, 12 px below; writes the user
    // setting `ferrum.startupMode` ("ask", "ide", "agent"; unset is "ask"). With Agents off there is
    // nothing to ask or choose: only IDE, selected.
    y += m.px(12.0);
    let start_in = start_in_labels(wb);
    let sl = cx.text().shape("Start in", FontId::UI, m.px(12.0), th.text_subtle);
    let seg_h = m.px(28.0);
    scene.draw_text_line(&sl, Point::new(left, y), seg_h);
    let seg_r = Rect::new((left + sl.width().ceil() + m.px(12.0)).round(), y, crate::view_kit::segmented_width(cx, &m, &start_in), seg_h);
    let selected = start_in_selected(wb);
    let segs = crate::view_kit::paint_segmented(scene, cx, &th, &m, seg_r, &start_in, selected, &[]);
    for (i, sr) in segs.into_iter().enumerate() {
        let n = items.len();
        if is_focus(n) {
            ring(scene, sr, m.px(6.0));
        } else if is_hover(n) && i != selected {
            scene.fill_rounded(sr, m.px(6.0), th.list_active_bg.fade(0.4));
        }
        items.push((Item::StartIn(i), sr));
    }
    y += seg_h;
    scene.pop_clip();

    let content_h = y + wb.welcome.scroll - (r.y + top_margin) + m.px(32.0);
    wb.welcome.max_scroll = (content_h + top_margin - r.h).max(0.0);
    for (n, (_, rr)) in items.iter().enumerate() {
        let vis = rr.intersect(&r);
        if !vis.is_empty() {
            wb.hits.push(vis, Hit::Welcome(n));
        }
    }
    wb.welcome.items = items;
    wb.welcome.start_col = start_col;
    wb.welcome.recent_col = recent_col;
    wb.welcome.recent = recent;
    if wb.welcome.focused.is_some_and(|f| f >= wb.welcome.items.len()) {
        wb.welcome.focused = None;
    }
}

/// The segments of "Start in" with the `ferrum.startupMode` value each writes: Ask and Agent mode
/// are offered while Agents is on.
fn start_in_values(wb: &Workbench) -> Vec<(&'static str, &'static str)> {
    if wb.features.on(crate::features::Feature::Agents) { vec![("Ask", "ask"), ("IDE", "ide"), ("Agent mode", "agent")] } else { vec![("IDE", "ide")] }
}

fn start_in_labels(wb: &Workbench) -> Vec<&'static str> {
    start_in_values(wb).into_iter().map(|(l, _)| l).collect()
}

/// The selected segment: the stored value, "ask" when there is none (the default); with Agents
/// off the window always starts in the IDE.
fn start_in_selected(wb: &Workbench) -> usize {
    let values = start_in_values(wb);
    let current = crate::agent_mode::firstrun::user_setting(&wb.settings);
    let want = if values.len() == 1 { "ide" } else { current.as_deref().filter(|v| matches!(*v, "ide" | "agent")).unwrap_or("ask") };
    values.iter().position(|(_, v)| *v == want).unwrap_or(usize::MAX)
}

/// Run item `n` of the page as last painted.
pub fn activate(wb: &mut Workbench, cx: &mut Cx, n: usize) {
    let Some((item, _)) = wb.welcome.items.get(n).copied() else { return };
    match item {
        Item::Start(i) => {
            let cmd = START[i].1;
            wb.run_command(cx, cmd, &Value::Null);
        }
        Item::Recent(i) => {
            if let Some(id) = wb.welcome.recent.get(i).map(|e| e.id.clone()) {
                crate::commands::workbench_cmds::open_recent(wb, cx, &id);
            }
        }
        Item::More => {
            wb.run_command(cx, "workbench.action.openRecent", &Value::Null);
        }
        Item::Agent => {
            wb.run_command(cx, "workbench.action.chat.open", &Value::Null);
        }
        Item::StartIn(i) => {
            if let Some((_, v)) = start_in_values(wb).get(i).copied() {
                crate::agent_mode::firstrun::write_setting(wb, cx, v);
            }
        }
        Item::Checkbox => {
            let on = wb.settings.value("workbench.startupEditor").as_str() != Some("none");
            let next = if on { "none" } else { "welcomePage" };
            if let Err(e) = wb.settings.set_user("workbench.startupEditor", Value::String(next.into())) {
                wb.notify(crate::notify::Level::Error, &format!("Could not save settings: {e:#}"));
            }
        }
    }
    cx.request_redraw();
}

/// A mouse press on item `n`: the keyboard ring goes, the item runs.
pub fn clicked(wb: &mut Workbench, cx: &mut Cx, n: usize) {
    wb.welcome.focused = Some(n);
    wb.welcome.key_focus = false;
    activate(wb, cx, n);
}

/// A key for the full page of the focused empty group; true when it was used.
pub fn key(wb: &mut Workbench, cx: &mut Cx, key: Key, mods: Modifiers) -> bool {
    if wb.welcome.painted != Some(true) || wb.welcome.group != wb.active_group || wb.welcome.items.is_empty() {
        return false;
    }
    let n = wb.welcome.items.len();
    let cur = wb.welcome.focused;
    let next = match key {
        Key::Tab if mods.shift => Some(match cur {
            None | Some(0) => n - 1,
            Some(i) => i - 1,
        }),
        Key::Tab => Some(match cur {
            None => 0,
            Some(i) => (i + 1) % n,
        }),
        Key::Down | Key::Up => {
            let down = key == Key::Down;
            match cur {
                None => Some(0),
                Some(i) => {
                    let col = wb.welcome.items[i].0.column();
                    let same: Vec<usize> = (0..n).filter(|j| wb.welcome.items[*j].0.column() == col).collect();
                    let p = same.iter().position(|j| *j == i).unwrap_or(0);
                    let q = if down { (p + 1).min(same.len() - 1) } else { p.saturating_sub(1) };
                    Some(same[q])
                }
            }
        }
        Key::Enter | Key::Space => {
            if let Some(i) = cur {
                activate(wb, cx, i);
                return true;
            }
            return false;
        }
        Key::Escape if cur.is_some() => {
            wb.welcome.focused = None;
            cx.request_redraw();
            return true;
        }
        _ => return false,
    };
    wb.welcome.focused = next;
    wb.welcome.key_focus = true;
    cx.request_redraw();
    true
}

/// Wheel over the full page.
pub fn scroll(wb: &mut Workbench, cx: &mut Cx, dy: f32) {
    let s = (wb.welcome.scroll + dy).clamp(0.0, wb.welcome.max_scroll);
    if s != wb.welcome.scroll {
        wb.welcome.scroll = s;
        cx.request_redraw();
    }
}

/// The name dump-state gives an item (`focused`, `hover`).
fn item_name(wb: &Workbench, it: Item) -> String {
    let w = &wb.welcome;
    match it {
        Item::Start(i) => START[i].0.to_string(),
        Item::Recent(i) => w.recent.get(i).map(|e| e.name.clone()).unwrap_or_default(),
        Item::More => "More".into(),
        Item::Agent => "Agent".into(),
        Item::Checkbox => "Show on startup".into(),
        Item::StartIn(i) => format!("Start in {}", start_in_labels(wb).get(i).copied().unwrap_or("")),
    }
}

/// dump-state `/welcome`: `null` while no group shows the page.
pub fn dump(wb: &Workbench) -> Value {
    let w = &wb.welcome;
    let rect = |r: Rect| json!([r.x, r.y, r.w, r.h]);
    match w.painted {
        None => Value::Null,
        Some(false) => json!({
            "mode": "compact",
            "group": w.group,
            "showOnStartup": wb.settings.value("workbench.startupEditor").as_str() != Some("none"),
            "actions": COMPACT.iter().map(|(l, _)| *l).collect::<Vec<_>>(),
            "commands": COMPACT.iter().map(|(_, c)| *c).collect::<Vec<_>>(),
            "rows": w.compact_rows.iter().map(|r| rect(*r)).collect::<Vec<_>>(),
            "hover": match wb.hover {
                Some(Hit::WelcomeAction(i)) => COMPACT.get(i).map(|(l, _)| *l),
                _ => None,
            },
        }),
        Some(true) => {
            let find = |it: Item| w.items.iter().find(|(i, _)| *i == it).map(|(_, r)| rect(*r));
            let start: Vec<Value> = w
                .items
                .iter()
                .filter_map(|(it, r)| match it {
                    Item::Start(i) => Some(json!({ "label": START[*i].0, "command": START[*i].1, "key": wb.keymap.label_for(START[*i].1), "rect": rect(*r) })),
                    _ => None,
                })
                .collect();
            let recent: Vec<Value> = w
                .items
                .iter()
                .filter_map(|(it, r)| match it {
                    Item::Recent(i) => w.recent.get(*i).map(|e| json!({ "name": e.name, "parent": e.parent, "tag": e.tag, "rect": rect(*r) })),
                    _ => None,
                })
                .collect();
            let agents: Vec<Value> = agent_pills(wb, &wb.theme).into_iter().filter(|_| wb.features.on(crate::features::Feature::Agents)).map(|(name, label, _, _)| json!({ "name": name, "pill": label })).collect();
            json!({
                "mode": "full",
                "group": w.group,
                "greeting": w.greeting,
                "start": start,
                "recent": recent,
                "more": find(Item::More),
                "agentCard": find(Item::Agent),
                "agentLine": if wb.features.on(crate::features::Feature::Agents) { Value::from(agent_line(wb)) } else { Value::Null },
                "agents": agents,
                "checkbox": find(Item::Checkbox),
                "startIn": w
                    .items
                    .iter()
                    .filter_map(|(it, r)| match it {
                        Item::StartIn(i) => Some(json!({ "label": start_in_labels(wb).get(*i).copied().unwrap_or(""), "rect": rect(*r), "value": start_in_values(wb).get(*i).map(|(_, v)| *v), "selected": start_in_selected(wb) == *i })),
                        _ => None,
                    })
                    .collect::<Vec<_>>(),
                "showOnStartup": wb.settings.value("workbench.startupEditor").as_str() != Some("none"),
                "startColumn": rect(w.start_col),
                "recentColumn": rect(w.recent_col),
                "focused": w.focused.and_then(|f| w.items.get(f)).map(|(it, _)| item_name(wb, *it)),
                "hover": match wb.hover {
                    Some(Hit::Welcome(n)) => w.items.get(n).map(|(it, _)| item_name(wb, *it)),
                    _ => None,
                },
                "scroll": w.scroll,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn greeting_follows_the_hour() {
        assert_eq!(greeting_for_hour(4), "Good evening");
        assert_eq!(greeting_for_hour(5), "Good morning");
        assert_eq!(greeting_for_hour(11), "Good morning");
        assert_eq!(greeting_for_hour(12), "Good afternoon");
        assert_eq!(greeting_for_hour(17), "Good afternoon");
        assert_eq!(greeting_for_hour(18), "Good evening");
        assert_eq!(greeting_for_hour(0), "Good evening");
    }
}
