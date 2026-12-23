//! Agent Mode's side pane and the sign-in task sheet.
//!
//! One pane, one content at a time: a turn's review (the Review view's own painter in pane
//! mode: no header tabs, no Replay, the pane's hunk painter with syntax colours), opened
//! from the file rows of the change card, its Review button, the header's Changes button or
//! "Review Last Turn" — never an editor tab; or a read-only document (the handoff document
//! with its four actions). The pane takes the keyboard only when opened by the keyboard;
//! Escape closes it and returns to the composer. A window too narrow for both shows the
//! pane instead of the chat, with a Back button.
//!
//! The task sheet: while an agent's sign-in command runs (`agent.signin.*`), the bottom of
//! the centre shows that one terminal with a "Sign in to <agent>" header and a close cross;
//! no shell is ever started (the terminal's `user_started` stays false in Agent Mode).

use std::path::PathBuf;

use ferrum_gfx::{Cx, Event, FontId, Key, MouseButton, Point, Rect, Scene};
use serde_json::{Value, json};

use crate::agent::review::ReviewView;
use crate::icons::{self, Icon};
use crate::lsp::markdown;
use crate::theme::UiTheme;
use crate::workbench::views::SidebarView;
use crate::workbench::{Focus, Workbench};

pub const TOGGLE_CHANGES: &str = "ferrum.agentMode.toggleChanges";
pub const CLOSE_PANE: &str = "ferrum.agentMode.closePane";
/// `{"file"?, "turn"?, "focus"?}`: the pane on a turn's review (a file row).
pub const OPEN_CHANGES: &str = "ferrum.agentMode.openChanges";

/// Width limits, logical px.
pub const WIDTH_MIN: f32 = 420.0;
pub const WIDTH_MAX: f32 = 720.0;
/// The centre keeps at least this much next to the pane; below it the pane replaces it.
pub const CENTRE_MIN: f32 = 480.0;
const HEADER_H: f32 = 44.0;
/// The task sheet: height, minimum, header.
const SHEET_H: f32 = 280.0;
const SHEET_MIN: f32 = 160.0;
const SHEET_HEADER: f32 = 32.0;

/// The undo button's tooltip.
pub const UNDO_TOOLTIP: &str = "Restores the files on disk to what they were before this turn. Commands that ran are not undone.";

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    /// The review of the turn under review (`agent.review.selected_turn`), `file` scrolled
    /// to and expanded.
    Review { file: Option<PathBuf> },
    Doc(Doc),
}

/// A read-only document in the pane.
#[derive(Clone, Debug, PartialEq)]
pub struct Doc {
    pub title: String,
    pub text: String,
    /// A file an agent opened (`agent::open_file`): its path; the header's Open in Editor opens it.
    pub file: Option<PathBuf>,
    /// The text is shown as it is, one code block in this language (a file's extension),
    /// never read as Markdown.
    pub code: Option<String>,
    /// The line (1 is the first) the pane scrolls to when the document is shown.
    pub line: Option<u32>,
    /// The handoff document's path: the pane shows its four actions.
    pub handoff: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Btn {
    Back,
    OpenInEditor,
    Close,
    Continue,
    Edit,
    Save,
    Discard,
}

impl Btn {
    fn label(self) -> &'static str {
        match self {
            Btn::Back => "Back",
            Btn::OpenInEditor => "Open in editor",
            Btn::Close => "Close",
            Btn::Continue => "Continue in new chat",
            Btn::Edit => "Edit in editor",
            Btn::Save => "Save to project...",
            Btn::Discard => "Discard",
        }
    }
}

impl Btn {
    /// The tooltip of an icon-only header button (`None`: a button with its own text).
    /// Exhaustive: a new button must say whether it is icon-only.
    fn tip(self) -> Option<&'static str> {
        match self {
            Btn::OpenInEditor => Some("Open in Editor"),
            Btn::Close => Some("Close"),
            Btn::Back | Btn::Continue | Btn::Edit | Btn::Save | Btn::Discard => None,
        }
    }
}

/// The tooltip of the pane's icon buttons and the sign-in sheet's cross under `pos`.
pub fn tooltip_at(wb: &Workbench, pos: Point) -> Option<(Rect, &'static str)> {
    let p = &wb.am.pane;
    if p.sheet.is_some() && wb.layout.panel.contains(pos) && p.sheet_close.contains(pos) {
        return Some((p.sheet_close, "Close"));
    }
    if p.kind.is_none() || !wb.layout.pane.contains(pos) {
        return None;
    }
    let (r, b) = p.btns.iter().find(|(r, _)| r.contains(pos))?;
    Some((*r, b.tip()?))
}

/// The running sign-in shown in the task sheet.
#[derive(Clone, Debug)]
pub struct Sheet {
    pub agent: String,
    pub tag: String,
}

#[derive(Default)]
pub struct Pane {
    pub kind: Option<Kind>,
    /// Logical px; 0: the default (46 % of centre + pane).
    pub width: f32,
    review: ReviewView,
    btns: Vec<(Rect, Btn)>,
    hover: Option<usize>,
    /// The focused header button (`None`: the content).
    focus_btn: Option<usize>,
    content: Rect,
    doc_scroll: f32,
    doc_h: f32,
    doc_laid: Option<(String, f32, markdown::Laid)>,
    /// The line to scroll to at the document's next layout ([`Doc::line`]).
    doc_goto: Option<u32>,
    pub sheet: Option<Sheet>,
    sheet_rect: Rect,
    sheet_close: Rect,
}

pub fn is_open(wb: &Workbench) -> bool {
    wb.am.pane.kind.is_some()
}

/// The pane is on screen instead of the chat (a narrow window).
pub fn replaces_centre(wb: &Workbench) -> bool {
    wb.mode == super::WindowMode::Agent && wb.layout.pane.w > 0.0 && wb.layout.aux.w <= 0.0
}

/// Which `Focus` Agent Mode can give: the nav, the centre, the pane while open, the panel
/// while the sign-in sheet shows its terminal.
pub fn focusable(wb: &Workbench, f: Focus) -> bool {
    match f {
        Focus::Sidebar | Focus::Aux => true,
        Focus::Pane => is_open(wb),
        Focus::Panel => wb.am.pane.sheet.is_some(),
        Focus::Editor => false,
    }
}

// ---------------------------------------------------------------------------- layout

/// The pane's place next to `centre`: returns (centre, pane). Default width 46 % of
/// centre + pane, min 420, max 720, the centre keeps 480; narrower: the pane replaces it.
pub fn split(wb: &Workbench, centre: Rect, gap: f32) -> (Rect, Rect) {
    if !is_open(wb) || centre.w <= 0.0 {
        return (centre, Rect::ZERO);
    }
    let m = wb.m;
    let avail = centre.w - gap;
    let want = if wb.am.pane.width > 0.0 { m.px(wb.am.pane.width) } else { (avail * 0.46).round() };
    let pw = want.clamp(m.px(WIDTH_MIN), m.px(WIDTH_MAX)).round();
    if avail - pw >= m.px(CENTRE_MIN) {
        let c = Rect::new(centre.x, centre.y, avail - pw, centre.h);
        (c, Rect::new(c.right() + gap, centre.y, pw, centre.h))
    } else {
        (Rect::ZERO, centre)
    }
}

/// The task sheet's rect at the bottom of the centre panel `centre`.
pub fn sheet_rect(wb: &Workbench, centre: Rect) -> Rect {
    if wb.am.pane.sheet.is_none() || centre.w <= 0.0 {
        return Rect::ZERO;
    }
    let m = wb.m;
    let h = m.px(SHEET_H).min((centre.h - m.px(240.0)).max(m.px(SHEET_MIN))).min(centre.h);
    Rect::new(centre.x, centre.bottom() - h, centre.w, h)
}

/// The sheet's terminal under its header.
pub fn sheet_content(wb: &Workbench, sheet: Rect) -> Rect {
    if sheet.h <= 0.0 {
        return Rect::ZERO;
    }
    let hh = wb.m.px(SHEET_HEADER);
    Rect::new(sheet.x, sheet.y + hh, sheet.w, (sheet.h - hh).max(0.0))
}

// ---------------------------------------------------------------------------- actions

/// The pane on the review of `turn` (`None`: the last turn that changed files), with `file`
/// scrolled to and expanded. `focus`: opened by the keyboard (the pane takes it).
pub fn open_review(wb: &mut Workbench, cx: &mut Cx, turn: Option<ferrum_agent::activity::TurnId>, file: Option<PathBuf>, focus: bool) {
    // A terminal chat on screen: opening its
    // Changes compares the folder with the chat's snapshot, as opening the Review view does
    if let Some(id) = crate::agent::termchat::shown(wb).map(|c| c.id.clone()) {
        crate::agent::termchat::review::refresh(wb, &id);
    }
    wb.agent.review.selected_turn = turn;
    wb.agent.review.external = None;
    wb.agent.review.invalidate();
    wb.am.pane.review.pane = true;
    wb.am.pane.review.reveal(file.clone());
    wb.am.pane.kind = Some(Kind::Review { file });
    wb.am.pane.focus_btn = None;
    if focus {
        wb.set_focus_pane(cx);
    }
    cx.request_redraw();
}

/// The pane on a read-only document.
pub fn open_doc(wb: &mut Workbench, cx: &mut Cx, doc: Doc) {
    wb.am.pane.doc_goto = doc.line;
    wb.am.pane.kind = Some(Kind::Doc(doc));
    wb.am.pane.doc_scroll = 0.0;
    wb.am.pane.doc_laid = None;
    wb.am.pane.focus_btn = None;
    cx.request_redraw();
}

/// Close the pane; the composer gets the keyboard back when the pane had it.
pub fn close(wb: &mut Workbench, cx: &mut Cx) {
    let had = wb.focus == Focus::Pane;
    wb.am.pane.kind = None;
    wb.am.pane.focus_btn = None;
    if had || replaces_centre(wb) {
        crate::agent::open_chat(wb, cx);
    }
    cx.request_redraw();
}

/// "Changes" / `ferrum.agentMode.toggleChanges`: the review of the last turn, or closed.
pub fn toggle_changes(wb: &mut Workbench, cx: &mut Cx) {
    if matches!(wb.am.pane.kind, Some(Kind::Review { .. })) {
        close(wb, cx);
    } else {
        open_review(wb, cx, None, None, false);
    }
}

/// The handoff document was discarded or continued: its pane goes.
pub fn close_doc_of(wb: &mut Workbench, cx: &mut Cx, path: &std::path::Path) {
    if matches!(&wb.am.pane.kind, Some(Kind::Doc(Doc { handoff: Some(p), .. })) if p == path) {
        close(wb, cx);
    }
}

/// The sign-in task of `agent` started in the terminal: the sheet shows it.
pub fn sheet_started(wb: &mut Workbench, agent: &str, tag: &str) {
    wb.am.pane.sheet = Some(Sheet { agent: agent.to_string(), tag: tag.to_string() });
}

/// A task ended (`tag`): its sheet closes, the keyboard returns to the composer.
pub fn task_ended(wb: &mut Workbench, cx: &mut Cx, tag: &str) {
    if wb.am.pane.sheet.as_ref().is_some_and(|s| s.tag == tag) {
        wb.am.pane.sheet = None;
        if wb.focus == Focus::Panel {
            crate::agent::open_chat(wb, cx);
        }
        cx.request_redraw();
    }
}

fn activate(wb: &mut Workbench, cx: &mut Cx, b: Btn) {
    match b {
        Btn::Back | Btn::Close => close(wb, cx),
        Btn::OpenInEditor => match wb.am.pane.kind.clone() {
            // the path as it is, never a lossy spelling of it
            Some(Kind::Review { file: Some(f) }) | Some(Kind::Doc(Doc { file: Some(f), .. })) => super::open_path_in_editor(wb, cx, &f, Default::default()),
            _ => {}
        },
        Btn::Continue => {
            wb.run_command(cx, "workbench.action.chat.continueHandoff", &json!({}));
        }
        Btn::Edit => {
            if let Some(Kind::Doc(Doc { handoff: Some(p), .. })) = wb.am.pane.kind.clone() {
                super::open_path_in_editor(wb, cx, &p, Default::default());
            }
        }
        Btn::Save => {
            wb.run_command(cx, "workbench.action.chat.saveHandoff", &json!({}));
        }
        Btn::Discard => {
            wb.run_command(cx, "workbench.action.chat.discardHandoff", &json!({}));
            close(wb, cx);
        }
    }
    cx.request_redraw();
}

// ---------------------------------------------------------------------------- paint

#[allow(clippy::too_many_arguments)]
fn header_button(scene: &mut Scene, cx: &mut Cx, wb: &Workbench, r: Rect, label: &str, hot: bool, focused: bool, primary: bool) {
    let th = &wb.theme;
    let m = wb.m;
    // no Ember in the pane: the primary action is the secondary colour, the others ghost
    let (bg, fg) = if primary {
        (if hot { th.button_secondary_hover_bg } else { th.button_secondary_bg }, th.button_secondary_fg)
    } else {
        (if hot { th.button_secondary_bg } else { ferrum_gfx::Color::TRANSPARENT }, if hot { th.button_secondary_fg } else { th.desc_fg })
    };
    let rad = m.px(8.0);
    if bg.a > 0.0 {
        scene.fill_rounded(r, rad, bg);
    }
    if focused {
        crate::view_kit::focus_ring(scene, th, &m, r, rad);
    }
    let l = cx.text().shape(label, FontId::UI, m.ui, fg);
    scene.draw_text_line(&l, Point::new((r.x + (r.w - l.width()) * 0.5).round(), r.y), r.h);
}

fn icon_button(scene: &mut Scene, wb: &Workbench, r: Rect, icon: Icon, hot: bool, focused: bool) {
    let th = &wb.theme;
    let m = wb.m;
    if hot {
        scene.fill_rounded(r, m.px(6.0), crate::workbench::paint::toolbar_hover(th));
    }
    if focused {
        crate::view_kit::focus_ring(scene, th, &m, r, m.px(6.0));
    }
    icons::draw(scene, icon, r.inset(m.px(4.0)), if hot { th.fg } else { th.icon_subtle });
}

/// The turn's "N files · +A −D" (Review header).
fn review_stats(wb: &Workbench) -> Option<(usize, usize, usize)> {
    let c = wb.agent.review.cache.as_ref()?;
    let (mut a, mut d) = (0, 0);
    for f in &c.review.files {
        for h in &f.hunks {
            a += h.new_text.lines().count();
            d += h.old_text.lines().count();
        }
    }
    Some((c.review.files.len(), a, d))
}

pub fn paint(wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, th: &UiTheme) {
    let r = wb.layout.pane;
    wb.am.pane.btns.clear();
    if r.w <= 0.0 || r.h <= 0.0 {
        return;
    }
    let Some(kind) = wb.am.pane.kind.clone() else { return };
    let m = wb.m;
    crate::view_kit::panel(scene, r, th.sidebar_bg);
    let focused = wb.focus == Focus::Pane && wb.quick.is_none() && wb.modal.is_none();
    // header: 44 high; the title, the stats; right: Open in editor (a file), the cross
    let head = Rect::new(r.x, r.y, r.w, m.px(HEADER_H));
    scene.fill_rect(Rect::new(head.x, head.bottom() - 1.0, head.w, 1.0), th.panel_divider);
    let b = m.px(22.0);
    let by = (head.y + (head.h - b) * 0.5).round();
    let mut right = head.right() - m.px(12.0);
    let mut btns: Vec<(Rect, Btn)> = Vec::new();
    let close_r = Rect::new(right - b, by, b, b);
    right = close_r.x - m.px(4.0);
    let mut left = head.x + m.px(16.0);
    if replaces_centre(wb) {
        let l = cx.text().shape("Back", FontId::UI, m.ui, th.fg);
        let br = Rect::new(head.x + m.px(8.0), by, l.width() + m.px(30.0), b);
        btns.push((br, Btn::Back));
        left = br.right() + m.px(8.0);
    }
    let (title, file) = match &kind {
        Kind::Review { file } => (file.as_ref().and_then(|f| f.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "Changes".into()), file.clone()),
        Kind::Doc(d) => (d.title.clone(), d.file.clone()),
    };
    if file.is_some() {
        let r2 = Rect::new(right - b, by, b, b);
        right = r2.x - m.px(4.0);
        btns.push((r2, Btn::OpenInEditor));
    }
    btns.push((close_r, Btn::Close));
    let tl = crate::view_kit::ellipsize(cx, &title, crate::workbench::UI_SEMIBOLD, m.ui, (right - left).max(0.0), th.text_strong);
    scene.draw_text_line(&tl, Point::new(left, head.y), head.h);
    if let (Kind::Review { .. }, Some((n, a, d))) = (&kind, review_stats(wb)) {
        let mut x = left + tl.width() + m.px(10.0);
        let parts = [(format!("{n} file{} \u{b7} ", if n == 1 { "" } else { "s" }), th.desc_fg), (format!("+{a}"), th.state_success), (format!(" \u{2212}{d}"), th.state_danger)];
        for (t, c) in parts {
            let l = cx.text().shape(&t, FontId::UI, m.px(12.0), c);
            if x + l.width() > right {
                break;
            }
            scene.draw_text_line(&l, Point::new(x, head.y), head.h);
            x += l.width();
        }
    }
    // the handoff document's actions: a second header row
    let mut top = head.bottom();
    if let Kind::Doc(Doc { handoff: Some(_), .. }) = &kind {
        let row_h = m.px(44.0);
        let mut x = r.x + m.px(16.0);
        let y = (top + (row_h - m.px(30.0)) * 0.5).round();
        for bt in [Btn::Continue, Btn::Edit, Btn::Save, Btn::Discard] {
            let l = cx.text().shape(bt.label(), FontId::UI, m.ui, th.fg);
            let br = Rect::new(x, y, l.width() + m.px(28.0), m.px(30.0));
            btns.push((br, bt));
            x = br.right() + m.px(8.0);
        }
        top += row_h;
        scene.fill_rect(Rect::new(r.x, top - 1.0, r.w, 1.0), th.panel_divider);
    }
    for (i, (br, bt)) in btns.iter().enumerate() {
        let hot = wb.am.pane.hover == Some(i);
        let foc = focused && wb.am.pane.focus_btn == Some(i);
        match bt {
            Btn::Close => icon_button(scene, wb, *br, Icon::Close, hot, foc),
            Btn::OpenInEditor => icon_button(scene, wb, *br, Icon::File, hot, foc),
            Btn::Back => {
                if hot {
                    scene.fill_rounded(*br, m.px(6.0), crate::workbench::paint::toolbar_hover(th));
                }
                if foc {
                    crate::view_kit::focus_ring(scene, th, &m, *br, m.px(6.0));
                }
                // a left chevron, 8 px
                let (cx0, cy0) = (br.x + m.px(12.0), br.y + br.h * 0.5);
                let w = m.px(1.5);
                scene.line(Point::new(cx0 + m.px(3.0), cy0 - m.px(4.0)), Point::new(cx0 - m.px(1.0), cy0), w, th.icon_subtle);
                scene.line(Point::new(cx0 - m.px(1.0), cy0), Point::new(cx0 + m.px(3.0), cy0 + m.px(4.0)), w, th.icon_subtle);
                let l = cx.text().shape("Back", FontId::UI, m.ui, th.fg);
                scene.draw_text_line(&l, Point::new(br.x + m.px(22.0), br.y), br.h);
            }
            other => header_button(scene, cx, wb, *br, other.label(), hot, foc, *other == Btn::Continue),
        }
    }
    wb.am.pane.btns = btns;
    let content = Rect::new(r.x, top, r.w, (r.bottom() - top).max(0.0));
    wb.am.pane.content = content;
    match kind {
        Kind::Review { .. } => {
            let mut v = std::mem::take(&mut wb.am.pane.review);
            v.pane = true;
            scene.push_clip(content);
            v.paint(wb, scene, cx, content, focused && wb.am.pane.focus_btn.is_none());
            scene.pop_clip();
            wb.am.pane.review = v;
        }
        Kind::Doc(d) => paint_doc(wb, scene, cx, content, &d),
    }
    crate::view_kit::panel_finish(scene, r, m.px(crate::workbench::paint::PANEL_RADIUS), th.frame_bg, th.panel_outline);
}

/// A read-only document: Markdown rendered with the chat's layout (`lsp::markdown`).
fn paint_doc(wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, content: Rect, d: &Doc) {
    let th = wb.theme.clone();
    let m = wb.m;
    let pad = m.px(16.0);
    let w = (content.w - pad * 2.0).max(m.px(40.0));
    let fresh = wb.am.pane.doc_laid.as_ref().is_none_or(|(t, lw, _)| *t != d.text || (*lw - w).abs() > 0.5);
    if fresh {
        let st = markdown::Style { th: &th, m: &m, fg: th.editor_fg, default_lang: None };
        // a file is its text as it is (one code block), never Markdown
        let blocks = match &d.code {
            Some(lang) => vec![markdown::Block::Code { lang: lang.clone(), text: d.text.clone() }],
            None => markdown::parse(&d.text),
        };
        let laid = markdown::layout(cx, &blocks, &st, w);
        wb.am.pane.doc_laid = Some((d.text.clone(), w, laid));
    }
    let Some((_, _, laid)) = wb.am.pane.doc_laid.as_ref() else { return };
    let h = laid.height + pad * 2.0;
    wb.am.pane.doc_h = h;
    let max = (h - content.h).max(0.0);
    // the line asked for, once: its row near the top
    if let Some(n) = wb.am.pane.doc_goto.take()
        && let Some(l) = laid.lines.get((n as usize).saturating_sub(1))
    {
        wb.am.pane.doc_scroll = (l.y - m.px(24.0)).max(0.0);
    }
    wb.am.pane.doc_scroll = wb.am.pane.doc_scroll.clamp(0.0, max);
    markdown::paint(scene, laid, Point::new(content.x + pad, content.y + pad - wb.am.pane.doc_scroll), 0.0, content);
}

fn sheet_title(wb: &Workbench, sheet: &Sheet) -> String {
    let name = wb.agent.display_name(&sheet.agent);
    if sheet.tag.starts_with(crate::agent::update::TAG) { format!("Update {name}") } else { format!("Sign in to {name}") }
}

/// The task sheet: a 32 px header ("Sign in to <agent>", "Update <agent>") with a close cross over the
/// terminal of the sign-in command, at the bottom of the centre panel.
pub fn paint_sheet(wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, th: &UiTheme) {
    let r = wb.layout.panel;
    wb.am.pane.sheet_rect = r;
    wb.am.pane.sheet_close = Rect::ZERO;
    let Some(sheet) = wb.am.pane.sheet.clone() else { return };
    if r.h <= 0.0 {
        return;
    }
    let m = wb.m;
    scene.fill_rect(r, th.sidebar_bg);
    scene.fill_rect(Rect::new(r.x, r.y, r.w, 1.0), th.panel_divider);
    let hh = m.px(SHEET_HEADER);
    let l = cx.text().shape(&sheet_title(wb, &sheet), crate::workbench::UI_SEMIBOLD, m.ui, th.text_strong);
    scene.draw_text_line(&l, Point::new(r.x + m.px(16.0), r.y), hh);
    let b = m.px(22.0);
    let close = Rect::new(r.right() - m.px(12.0) - b, r.y + ((hh - b) * 0.5).round(), b, b);
    icon_button(scene, wb, close, Icon::Close, wb.pointer.is_some_and(|p| close.contains(p)), false);
    wb.am.pane.sheet_close = close;
    let content = wb.layout.panel_content;
    if let Some(i) = wb.panel.index_of(crate::terminal::ID) {
        let focused = wb.focus == Focus::Panel && wb.quick.is_none();
        scene.push_clip(content);
        crate::workbench::views::with_panel(wb, i, |v, wb| v.paint(wb, scene, cx, content, focused));
        scene.pop_clip();
    }
}

// ---------------------------------------------------------------------------- input

pub fn pointer(wb: &mut Workbench, ev: &Event, cx: &mut Cx) -> bool {
    let Some(pos) = ev.pos() else { return false };
    if !is_open(wb) {
        return false;
    }
    let hit = wb.am.pane.btns.iter().position(|(r, _)| r.contains(pos));
    match ev {
        Event::MouseMove { .. } => {
            if hit != wb.am.pane.hover {
                wb.am.pane.hover = hit;
                cx.request_redraw();
            }
        }
        Event::MouseDown { button: MouseButton::Left, .. } if hit.is_some() => {
            let b = wb.am.pane.btns[hit.unwrap_or(0)].1;
            activate(wb, cx, b);
            return true;
        }
        _ => {}
    }
    let content = wb.am.pane.content;
    match wb.am.pane.kind.clone() {
        Some(Kind::Review { .. }) if content.contains(pos) || matches!(ev, Event::MouseMove { .. } | Event::MouseUp { .. }) => {
            let mut v = std::mem::take(&mut wb.am.pane.review);
            let used = v.event(wb, ev, cx, content);
            wb.am.pane.review = v;
            used
        }
        Some(Kind::Doc(_)) => {
            if let Event::Scroll { delta, .. } = ev {
                let max = (wb.am.pane.doc_h - content.h).max(0.0);
                wb.am.pane.doc_scroll = (wb.am.pane.doc_scroll + delta.y).clamp(0.0, max);
                cx.request_redraw();
            }
            true
        }
        _ => false,
    }
}

/// A click in the task sheet's header (its close cross). True when taken.
pub fn sheet_pointer(wb: &mut Workbench, pos: Point, cx: &mut Cx) -> bool {
    let Some(tag) = wb.am.pane.sheet.as_ref().map(|s| s.tag.clone()) else { return false };
    if !wb.am.pane.sheet_close.contains(pos) {
        return false;
    }
    // counts as ended, as a closed terminal tab does (directly: the terminal commands are
    // not Agent Mode's)
    crate::terminal::close_task(wb, cx, &tag);
    true
}

/// A key while the pane has the keyboard: Escape closes; Tab walks the header
/// buttons, then the content (Review's own order).
pub fn key(wb: &mut Workbench, ev: &Event, cx: &mut Cx) {
    cx.request_redraw();
    if let Event::KeyDown { key, mods, .. } = ev {
        let n = wb.am.pane.btns.len();
        match key {
            Key::Escape => {
                close(wb, cx);
                return;
            }
            Key::Tab if !mods.shift => {
                match wb.am.pane.focus_btn {
                    Some(i) if i + 1 < n => wb.am.pane.focus_btn = Some(i + 1),
                    Some(_) => wb.am.pane.focus_btn = None,
                    None if n > 0 && !matches!(wb.am.pane.kind, Some(Kind::Review { .. })) => wb.am.pane.focus_btn = Some(0),
                    None => {}
                }
                if wb.am.pane.focus_btn.is_some() {
                    return;
                }
            }
            Key::Enter | Key::Char(' ') | Key::Space if wb.am.pane.focus_btn.is_some() => {
                if let Some((_, b)) = wb.am.pane.focus_btn.and_then(|i| wb.am.pane.btns.get(i)).copied() {
                    activate(wb, cx, b);
                }
                return;
            }
            _ => {}
        }
    }
    if matches!(wb.am.pane.kind, Some(Kind::Review { .. })) {
        let content = wb.am.pane.content;
        let mut v = std::mem::take(&mut wb.am.pane.review);
        v.event(wb, ev, cx, content);
        wb.am.pane.review = v;
    }
}

pub fn register(wb: &mut Workbench) {
    use crate::commands::Command;
    let c = &mut wb.commands;
    c.register(Command::new(TOGGLE_CHANGES, "Show or Hide Changes", |wb, cx, _| toggle_changes(wb, cx)).category("Ferrum"));
    c.register(Command::new(CLOSE_PANE, "Close Side Pane", |wb, cx, _| close(wb, cx)).category("Ferrum"));
    c.register(
        Command::new("ferrum.agentMode.revealProject", "Reveal Project in File Manager", |wb, _cx, _| {
            let Some(root) = crate::agent::root(wb).filter(|_| !wb.host.is_remote()) else { return };
            if let Err(e) = ferrum_platform::open::open_folder(&root) {
                wb.notify(crate::notify::Level::Error, &format!("Could not open the file manager: {e}"));
            }
        })
        .category("Ferrum"),
    );
    c.register(
        Command::new(OPEN_CHANGES, "Show Changes of a File", |wb, cx, a| {
            let file = a.get("file").and_then(Value::as_str).map(PathBuf::from);
            let turn = a.get("turn").and_then(Value::as_u64).map(ferrum_agent::activity::TurnId);
            let focus = a.get("focus").and_then(Value::as_bool).unwrap_or(false);
            open_review(wb, cx, turn, file, focus);
        })
        .category("Ferrum")
        .hidden(),
    );
}

fn rect_json(r: Rect) -> Value {
    json!([r.x, r.y, r.w, r.h])
}

/// dump-state `/agentMode/pane`.
pub fn dump(wb: &Workbench) -> Value {
    let p = &wb.am.pane;
    let Some(kind) = &p.kind else { return Value::Null };
    let btn = |b: Btn| p.btns.iter().find(|(_, x)| *x == b).map(|(r, _)| rect_json(*r));
    let stats = review_stats(wb).map(|(n, a, d)| format!("{n} file{} \u{b7} +{a} \u{2212}{d}", if n == 1 { "" } else { "s" }));
    let (k, title, file, text) = match kind {
        Kind::Review { file } => ("review", "Changes".to_string(), file.as_ref().map(|f| f.display().to_string()), None),
        Kind::Doc(d) => ("doc", d.title.clone(), d.file.as_ref().map(|f| f.display().to_string()), Some(d.text.clone())),
    };
    let line = match kind {
        Kind::Doc(d) => d.line,
        Kind::Review { .. } => None,
    };
    json!({
        "kind": k,
        "title": title,
        "file": file,
        "text": text,
        // a document is never edited in the pane
        "readOnly": matches!(kind, Kind::Doc(_)),
        "line": line,
        "scroll": p.doc_scroll,
        "rect": rect_json(wb.layout.pane),
        "width": wb.layout.pane.w,
        "replacesCentre": replaces_centre(wb),
        "focused": wb.focus == Focus::Pane,
        "stats": stats,
        "back": btn(Btn::Back),
        "close": btn(Btn::Close),
        "openInEditor": btn(Btn::OpenInEditor),
        "buttons": p.btns.iter().filter(|(_, b)| matches!(b, Btn::Continue | Btn::Edit | Btn::Save | Btn::Discard)).map(|(r, b)| json!({"label": b.label(), "rect": rect_json(*r)})).collect::<Vec<_>>(),
        // a terminal chat's section of the Review list as painted in the pane
        "terminal": p.review.term_dump(),
        "hunks": p.review.painted_hunks,
        "highlighted": p.review.painted_highlighted,
        "pendingHighlight": p.review.painted_pending,
        "replay": false,
    })
}

/// dump-state `/agentMode/sheet`.
pub fn dump_sheet(wb: &mut Workbench) -> Value {
    let Some(s) = wb.am.pane.sheet.clone() else { return Value::Null };
    let shells = crate::terminal::shell_count(wb);
    json!({
        "title": sheet_title(wb, &s),
        "tag": s.tag,
        "rect": rect_json(wb.am.pane.sheet_rect),
        "close": rect_json(wb.am.pane.sheet_close),
        "shells": shells,
    })
}
