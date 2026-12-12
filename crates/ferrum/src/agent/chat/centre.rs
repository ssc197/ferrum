//! The chat in Agent Mode's centre: the Agent header (the chat's
//! title, the project chip, Changes, `···`) instead of the IDE chat panel's tabs, the empty state, and the
//! D5 file-change card whose file rows open the side pane. The IDE paints none of this
//! (its chat is byte for byte D5's).

use std::path::{Path, PathBuf};
use std::rc::Rc;

use ferrum_agent::activity::TurnId;
use ferrum_gfx::{Cx, FontId, Point, Rect, Scene};
use serde_json::{Value, json};

use super::{Act, Btn, ChatView, fit, shape};
use crate::icons::{self, Icon};
use crate::menu::MenuEntry;
use crate::view_kit;
use crate::workbench::Workbench;

/// The empty state's heading.
pub const HEADING: &str = "What are we working on?";
/// The composer's placeholder in Agent Mode.
pub const PLACEHOLDER: &str = "Ask anything \u{b7} @ files \u{b7} / commands \u{b7} paste images";

/// The change card's files of one turn.
pub type Rows = Rc<Vec<ChangeRow>>;

/// One file of the change card.
#[derive(Clone, Debug)]
pub struct ChangeRow {
    pub path: PathBuf,
    pub rel: String,
    pub added: usize,
    pub removed: usize,
}

pub fn is_agent(wb: &Workbench) -> bool {
    crate::agent_mode::is_agent(wb)
}

/// A new chat: no session, no past chat shown, nothing on its way, nothing queued, nothing
/// said about an earlier attempt.
pub fn is_empty(wb: &Workbench) -> bool {
    let sel = &wb.agent.selected;
    wb.agent.current().is_none()
        && crate::agent::history::restored_for(wb, sel).is_none()
        && wb.agent.send.pending_for(sel).is_none()
        && crate::agent::send::queued_for(wb, sel).next().is_none()
        && wb.agent.extras.get(&crate::agent::extras_key(sel, &format!("~{sel}"))).is_none_or(|e| e.is_empty())
}

/// The chat belongs to its folder once its first message was sent.
pub fn chat_fixed(wb: &Workbench) -> bool {
    !is_empty(wb)
}

/// The chat's title: the user's rename, else the index title; "New chat" before there is
/// one.
pub fn chat_title(wb: &mut Workbench) -> String {
    let Some((f, a, i)) = crate::agent_mode::nav::current(wb) else { return "New chat".into() };
    crate::agent::history::index(wb)
        .entries
        .iter()
        .find(|e| e.folder == f && e.agent == a && e.id == i)
        .map(|e| ferrum_agent::policy::reveal(&e.renamed.clone().unwrap_or_else(|| e.title.clone())))
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| "New chat".into())
}

/// The project chip's text: the folder's name ("No project" for a scratch folder or none)
/// and the host tag of a remote folder.
pub fn chip_text(wb: &Workbench) -> (String, Option<String>) {
    let root = wb.workspace.as_ref().map(|w| w.root.clone());
    // (a remote scratch folder: the server said so when it opened, `trust.scratch`)
    let scratch = wb.trust.scratch || crate::agent::root(wb).is_some_and(|r| crate::agent_mode::scratch::is_scratch(&r));
    match root {
        Some(r) if !scratch => (r.file_name().unwrap_or_default(), wb.host.is_remote().then(|| wb.host.label())),
        _ => ("No project".into(), None),
    }
}

/// The project chip: an empty chat picks its project; a started one offers its menu.
pub fn chip_clicked(wb: &mut Workbench, at: Rect) {
    if !chat_fixed(wb) {
        crate::agent_mode::nav::projects_pick(wb);
        return;
    }
    let mut entries = Vec::new();
    if let Some(root) = crate::agent::root(wb) {
        entries.push(MenuEntry::item("Open in Editor", crate::agent_mode::OPEN_IN_EDITOR));
        entries.push(MenuEntry::item("Reveal in File Manager", "ferrum.agentMode.revealProject"));
        entries.push(MenuEntry::with_args("Copy Path", "agent.copyText", json!({"text": root.to_string_lossy()})));
    }
    if !entries.is_empty() {
        wb.open_context_menu(Point::new(at.x, at.bottom() + wb.m.px(4.0)), entries);
    }
}

/// The header's `···`: Rename..., Pin, Start fresh with handoff, Show all chats of
/// this project..., Delete...
pub fn header_menu(wb: &mut Workbench, at: Rect, keyboard: bool) {
    let mut entries = Vec::new();
    if let Some((f, a, i)) = crate::agent_mode::nav::current(wb) {
        let pinned = crate::agent::history::index(wb).entries.iter().any(|e| e.folder == f && e.agent == a && e.id == i && e.pinned);
        let title = chat_title(wb);
        let args = |what: &str| json!({"do": what, "folder": f, "agent": a, "id": i, "title": title});
        entries.push(MenuEntry::with_args("Rename...", crate::agent_mode::nav::CHAT_ACTION, args("rename")));
        entries.push(MenuEntry::with_args(if pinned { "Unpin" } else { "Pin" }, crate::agent_mode::nav::CHAT_ACTION, args(if pinned { "unpin" } else { "pin" })));
    }
    if wb.agent.current().is_some() {
        entries.push(MenuEntry::with_args("Start Fresh with Handoff", "workbench.action.chat.handoff", json!({})));
    }
    entries.push(MenuEntry::item("Show All Chats of This Project...", "workbench.action.chat.history"));
    if let Some((f, a, i)) = crate::agent_mode::nav::current(wb) {
        entries.push(MenuEntry::with_args("Delete...", crate::agent_mode::nav::CHAT_ACTION, json!({"do": "delete", "folder": f, "agent": a, "id": i})));
    }
    wb.open_context_menu(Point::new(at.right() - wb.m.px(200.0), at.bottom() + wb.m.px(4.0)), entries);
    if keyboard && let Some(menu) = wb.context_menu.as_mut() {
        menu.selected = Some(0);
    }
}

/// F2 / a click on the title: rename the chat on screen (the nav's Rename prompt).
pub fn rename(wb: &mut Workbench, cx: &mut Cx) {
    let Some((f, a, i)) = crate::agent_mode::nav::current(wb) else { return };
    let title = chat_title(wb);
    wb.run_command(cx, crate::agent_mode::nav::CHAT_ACTION, &json!({"do": "rename", "folder": f, "agent": a, "id": i, "title": title}));
}

/// The intro lines under the empty composer (`ui.label`, `#9A9186`, centred).
fn intro_lines(wb: &Workbench) -> [String; 2] {
    let sel = wb.agent.selected.clone();
    [crate::agent::intro(wb, &sel), crate::agent::intro_second(wb).to_string()]
}

fn rj(r: Rect) -> Value {
    json!([r.x, r.y, r.w, r.h])
}

impl ChatView {
    /// The Agent header: 44 high across the panel, divider below, padding 0 16. Left:
    /// the title, 12 px, the project chip; right: `···`, 8 px, Changes with its count.
    pub(super) fn paint_agent_header(&mut self, wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, header: Rect) {
        let th = wb.theme.clone();
        let m = wb.m;
        scene.fill_rect(Rect::new(header.x, header.bottom() - 1.0, header.w, 1.0), th.panel_divider);
        let b = m.px(22.0);
        let y0 = (header.y + (header.h - b) * 0.5).round();
        // right: `···`, then Changes
        let more_r = Rect::new(header.right() - m.px(16.0) - b, y0, b, b);
        let count = crate::agent::review::review_count(wb);
        let changes = (count > 0).then(|| {
            let l = shape(cx, "Changes", m.px(12.0), th.button_secondary_fg);
            let n = cx.text().shape(&count.to_string(), FontId::UI_MEDIUM, m.px(11.0), th.badge_fg);
            let w = m.px(10.0) + l.width() + m.px(6.0) + n.width() + m.px(12.0) + m.px(10.0);
            let h = m.px(26.0);
            (Rect::new(more_r.x - m.px(8.0) - w, (header.y + (header.h - h) * 0.5).round(), w.round(), h), l, n)
        });
        let right_edge = changes.as_ref().map_or(more_r.x, |c| c.0.x) - m.px(12.0);
        // left: the title, then the chip
        let title = chat_title(wb);
        // the chat's agent: its mark, left of the title; the title follows 8 px after it
        let ms = m.px(crate::mark::SIZE);
        let agent = super::header_agent(wb);
        let mark = self.agent_mark(wb, &agent);
        let mark_r = Rect::new(header.x + m.px(16.0), (header.y + (header.h - ms) * 0.5).round(), ms, ms);
        crate::mark::paint_on(scene, cx, &th, &m, mark_r, &mark, &agent, &crate::mark::plain_backgrounds(super::panel_bg(wb)));
        let x0 = mark_r.right() + m.px(8.0);
        let (chip, tag) = chip_text(wb);
        let chip_label = match &tag {
            Some(t) => format!("{chip} \u{b7} {t}"),
            None => chip,
        };
        // `sideBar.foreground`: `descriptionForeground` is 4.28:1 on the chip
        let chip_l = shape(cx, &format!("{chip_label} \u{25be}"), m.px(12.0), th.sidebar_fg);
        let chip_w = (m.px(8.0) + m.px(12.0) + m.px(6.0) + chip_l.width() + m.px(8.0)).ceil();
        let title_max = (right_edge - x0 - m.px(12.0) - chip_w).max(m.px(40.0));
        let tl = view_kit::ellipsize(cx, &title, crate::workbench::UI_SEMIBOLD, m.ui, title_max, th.text_strong);
        let title_r = Rect::new(x0, header.y + m.px(8.0), tl.width().ceil(), header.h - m.px(16.0));
        let ti = self.push(title_r, Act::TitleRename);
        if self.is_focus(ti) {
            view_kit::focus_ring(scene, &th, &m, title_r, m.px(4.0));
        }
        scene.draw_text_line(&tl, Point::new(x0, header.y), header.h - 1.0);
        let ch = m.px(22.0);
        let chip_r = Rect::new((title_r.right() + m.px(12.0)).round(), (header.y + (header.h - ch) * 0.5).round(), chip_w, ch);
        let ci = self.push(chip_r, Act::ProjectChip);
        scene.fill_rounded(chip_r, m.px(6.0), if self.is_hot(ci) { th.surface_chip.lerp(th.fg, 0.06) } else { th.surface_chip });
        if self.is_focus(ci) {
            view_kit::focus_ring(scene, &th, &m, chip_r, m.px(6.0));
        }
        icons::draw(scene, Icon::Folder, Rect::new(chip_r.x + m.px(8.0), chip_r.y + (ch - m.px(12.0)) * 0.5, m.px(12.0), m.px(12.0)), th.desc_fg);
        scene.draw_text_line(&chip_l, Point::new(chip_r.x + m.px(26.0), chip_r.y), ch);
        let mut changes_v = Value::Null;
        if let Some((r, l, n)) = changes {
            let i = self.push(r, Act::Changes);
            let open = matches!(wb.am.pane.kind, Some(crate::agent_mode::pane::Kind::Review { .. }));
            let bg = if self.is_hot(i) || open { th.button_secondary_hover_bg } else { th.button_secondary_bg };
            scene.fill_rounded(r, m.px(8.0), bg);
            if self.is_focus(i) {
                view_kit::focus_ring(scene, &th, &m, r, m.px(8.0));
            }
            scene.draw_text_line(&l, Point::new(r.x + m.px(10.0), r.y), r.h);
            let ph = m.px(16.0);
            let pr = Rect::new(r.x + m.px(10.0) + l.width() + m.px(6.0), (r.y + (r.h - ph) * 0.5).round(), n.width() + m.px(12.0), ph);
            scene.fill_rounded(pr, m.px(8.0), th.badge_bg);
            scene.draw_text_line(&n, Point::new(pr.x + m.px(6.0), pr.y), pr.h);
            changes_v = json!({"rect": rj(r), "count": count, "open": open});
        }
        self.icon_act(scene, wb, more_r, Act::More, false, |s, r, c| {
            let d = (r.w * 0.2).round().max(2.0);
            for k in 0..3 {
                let cx2 = r.x + r.w * (0.15 + 0.35 * k as f32);
                s.fill_rounded(Rect::new((cx2 - d * 0.5).round(), (r.y + (r.h - d) * 0.5).round(), d, d), d * 0.5, c);
            }
        });
        self.painted.more = more_r;
        self.painted.chip = chip_r;
        self.painted.agent_header = Some(json!({
            "title": title,
            "mark": crate::mark::json(&mark, Some(mark_r), &th),
            "titleRect": rj(title_r),
            "projectChip": {"text": chip_label, "tag": tag, "rect": rj(chip_r), "fixed": chat_fixed(wb)},
            "changes": changes_v,
            "more": rj(more_r),
        }));
    }

    /// Where the empty state puts the composer: the column's content centred at 38 %
    /// of the panel height: the mark (40), 20, the heading, 24, [the agent choice], the
    /// composer, 12, the intro lines and "Learn more".
    pub(super) fn empty_composer_y(&self, wb: &Workbench, panel: Rect, box_h: f32) -> f32 {
        let m = wb.m;
        let above = m.px(40.0) + m.px(20.0) + m.px(28.0) + m.px(24.0) + self.empty_choice_h;
        let below = m.px(12.0) + m.px(18.0) * 2.0 + m.px(26.0);
        let block = above + box_h + below;
        let top = (panel.y + panel.h * 0.38 - block * 0.5).max(panel.y + m.px(16.0));
        (top + above).round()
    }

    /// The empty state around the composer at `input_box`: the monochrome mark at
    /// 40 px in #FFFFFF14, the heading (`ui.h2`, #F3EDE4), the inline agent choice with two
    /// or more agents, and under the composer the two intro lines centred with Learn more.
    pub(super) fn paint_empty(&mut self, wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, col: Rect, input_box: Rect) {
        let th = wb.theme.clone();
        let m = wb.m;
        let choice_h = self.empty_choice_h;
        let mut y = input_box.y - m.px(24.0) - choice_h - m.px(28.0) - m.px(20.0) - m.px(40.0);
        let mk = m.px(40.0);
        let px = (mk * cx.scale_factor()).round().max(1.0) as u32;
        let mr = Rect::new((col.x + (col.w - mk) * 0.5).round(), y.round(), mk, mk);
        scene.image_with_opacity(mr, &crate::brand::image(crate::brand::Mark::Mono, px), 0.08);
        y += mk + m.px(20.0);
        let hl = cx.text().shape(HEADING, crate::workbench::UI_SEMIBOLD, m.px(20.0), th.text_strong);
        let heading = Rect::new((col.x + (col.w - hl.width()) * 0.5).round(), y, hl.width(), m.px(28.0));
        scene.draw_text_line(&hl, Point::new(heading.x, heading.y), heading.h);
        y += m.px(28.0) + m.px(24.0);
        // the inline "Start a chat with..." choice (two or more agents), unchanged
        let mut new_choice_h = 0.0;
        if let Some(purpose) = wb.agent.choice.clone().filter(|p| *p == crate::agent::ChoicePurpose::NewChat)
            && crate::agent::available_agents(wb).len() > 1
        {
            new_choice_h = self.paint_choice(wb, scene, cx, Point::new(col.x, y), col.w, &purpose) + m.px(12.0);
        }
        if (new_choice_h - choice_h).abs() > 0.5 {
            // its height is known now: the block is placed again in the next frame
            self.empty_choice_h = new_choice_h;
            cx.request_redraw();
        }
        // under the composer: the intro lines, centred, and Learn more
        let mut iy = input_box.bottom() + m.px(12.0);
        let st = crate::lsp::markdown::Style { th: &th, m: &m, fg: th.desc_fg, default_lang: None };
        let mut lines = Vec::new();
        for t in intro_lines(wb) {
            let laid = crate::lsp::markdown::layout(cx, &crate::lsp::markdown::plain(&t), &st, col.w);
            for l in &laid.lines {
                let x = col.x + ((col.w - l.shaped.width()) * 0.5).round();
                scene.draw_text_line(&l.shaped, Point::new(x, iy + l.y), l.h);
            }
            iy += laid.height;
            lines.push(t);
        }
        let ll = shape(cx, "Learn more", m.ui, th.link_fg);
        let lx = col.x + ((col.w - ll.width()) * 0.5).round();
        self.link(scene, cx, wb, Point::new(lx, iy + m.px(4.0)), "Learn more", Act::LearnMore);
        self.painted.empty = Some(json!({
            "heading": HEADING,
            "headingRect": rj(heading),
            "mark": rj(mr),
            "intro": lines,
            "choiceH": self.empty_choice_h,
        }));
    }

    /// The change card's files of `turn` (from the documents' op logs: the text before the
    /// turn and now), cached until a document of the turn changes.
    pub(super) fn change_rows(&mut self, wb: &Workbench, conn: &str, turn: TurnId) -> Rows {
        let Some(rt) = wb.agent.rt(conn) else { return Rc::default() };
        let Some(t) = rt.turn(turn) else { return Rc::default() };
        let mut sig: u64 = turn.0;
        for p in t.files.keys() {
            let v = crate::agent::hostfs::doc_of(wb, p).and_then(|i| wb.docs.get(i)).map_or(0, |d| d.buffer.version());
            sig = sig.wrapping_mul(31).wrapping_add(v + 1);
        }
        let key = (conn.to_string(), turn.0);
        if let Some((s, rows)) = self.change_cache.get(&key)
            && *s == sig
        {
            return rows.clone();
        }
        let root = crate::agent::hostfs::root_display(wb);
        let mut rows = Vec::new();
        for (p, tf) in &t.files {
            let rel = match root.as_deref().and_then(|r| p.strip_prefix(r).ok()) {
                Some(r) => r.to_string_lossy().replace('\\', "/"),
                None => p.display().to_string(),
            };
            let (mut added, mut removed) = (0, 0);
            if let Some(d) = crate::agent::hostfs::doc_of(wb, p).and_then(|i| wb.docs.get(i))
                && let Some(fc) = ferrum_agent::review::FileChange::from_buffer(p.clone(), rel.clone(), &d.buffer, tf, t.group)
            {
                let before = fc.before.unwrap_or_default();
                let after = fc.after.unwrap_or_default();
                for h in ferrum_agent::diff::line_hunks(&before, &after) {
                    added += h.new.len();
                    removed += h.old.len();
                }
            }
            rows.push(ChangeRow { path: p.clone(), rel, added, removed });
        }
        rows.sort_by(|a, b| a.rel.cmp(&b.rel));
        let rows = Rc::new(rows);
        if self.change_cache.len() > 64 {
            self.change_cache.clear();
        }
        self.change_cache.insert(key, (sig, rows.clone()));
        rows
    }

    /// The card's height for `n` files: header 30, rows 26, padding 6, then 8 and the
    /// buttons (30), 4 below.
    pub(super) fn change_card_height(wb: &Workbench, n: usize) -> f32 {
        let m = wb.m;
        m.px(6.0) + m.px(30.0) + n as f32 * m.px(26.0) + m.px(6.0) + m.px(8.0) + m.px(30.0) + m.px(4.0)
    }

    /// The D5 file-change card (radius 10, `textCodeBlock.background`, 1 px divider):
    /// "N files changed" and the totals, one row per file (a click target that opens the
    /// side pane on it), then Keep all (primary), Review (secondary), Undo (ghost).
    pub(super) fn paint_change_card(&mut self, wb: &Workbench, scene: &mut Scene, cx: &mut Cx, r: Rect, turn: TurnId, rows: &[ChangeRow]) {
        let th = wb.theme.clone();
        let m = wb.m;
        let card_h = m.px(6.0) + m.px(30.0) + rows.len() as f32 * m.px(26.0) + m.px(6.0);
        let card = Rect::new(r.x, r.y, r.w, card_h);
        scene.fill_rounded(card, m.px(10.0), th.get("textCodeBlock.background", th.editor_bg.lerp(th.fg, 0.04)));
        scene.border(card, 1.0, m.px(10.0), th.panel_divider);
        let n = rows.len();
        let (ta, td): (usize, usize) = (rows.iter().map(|x| x.added).sum(), rows.iter().map(|x| x.removed).sum());
        let title = format!("{n} file{} changed", if n == 1 { "" } else { "s" });
        let hy = card.y + m.px(6.0);
        let hl = shape(cx, &title, m.ui, th.text_strong);
        scene.draw_text_line(&hl, Point::new(card.x + m.px(12.0), hy), m.px(30.0));
        let mut x = card.x + m.px(12.0) + hl.width() + m.px(10.0);
        for (t, c) in [(format!("+{ta}"), th.state_success), (format!(" \u{2212}{td}"), th.state_danger)] {
            let l = shape(cx, &t, m.px(12.0), c);
            scene.draw_text_line(&l, Point::new(x, hy), m.px(30.0));
            x += l.width();
        }
        let mut row_v = Vec::new();
        let mut y = hy + m.px(30.0);
        let decided = &wb.agent.review.decisions;
        for row in rows {
            let rr = Rect::new(card.x + m.px(6.0), y, card.w - m.px(12.0), m.px(26.0));
            let i = self.push(rr, Act::ChangeFile(turn, row.path.clone()));
            if self.is_hot(i) {
                scene.fill_rounded(rr, m.px(6.0), th.list_hover_bg);
            }
            if self.is_focus(i) {
                scene.border(rr, 1.0, m.px(6.0), th.get("list.focusOutline", th.focus_border));
            }
            icons::draw(scene, Icon::File, Rect::new(rr.x + m.px(6.0), rr.y + (rr.h - m.px(14.0)) * 0.5, m.px(14.0), m.px(14.0)), th.icon_subtle);
            // the counts at the right; what the user decided about the file before them
            let counts = [(format!("+{}", row.added), th.state_success), (format!(" \u{2212}{}", row.removed), th.state_danger)];
            let shaped: Vec<_> = counts.iter().map(|(t, c)| shape(cx, t, m.px(12.0), *c)).collect();
            let cw: f32 = shaped.iter().map(|l| l.width()).sum();
            let status = decided.iter().find(|(p, _)| Path::new(p) == row.path).map(|(_, w)| w.split(' ').next().unwrap_or("").to_string());
            let sl = status.as_deref().map(|s| shape(cx, s, m.px(12.0), th.desc_fg));
            let sw = sl.as_ref().map_or(0.0, |l| l.width() + m.px(10.0));
            let mut cx0 = rr.right() - m.px(8.0) - cw;
            let name_w = (cx0 - sw - (rr.x + m.px(26.0)) - m.px(8.0)).max(m.px(20.0));
            let nl = fit(cx, &row.rel, m.px(12.0), th.sidebar_fg, name_w);
            scene.draw_text_line(&nl, Point::new(rr.x + m.px(26.0), rr.y), rr.h);
            if let Some(l) = sl {
                scene.draw_text_line(&l, Point::new(cx0 - sw, rr.y), rr.h);
            }
            for l in shaped {
                scene.draw_text_line(&l, Point::new(cx0, rr.y), rr.h);
                cx0 += l.width();
            }
            row_v.push(json!({"path": row.path.display().to_string(), "rel": row.rel, "added": row.added, "removed": row.removed, "status": status, "rect": rj(rr)}));
            y += m.px(26.0);
        }
        // the buttons under the card
        let by = card.bottom() + m.px(8.0);
        let bh = m.px(30.0);
        let bw = |cx: &mut Cx, t: &str| (shape(cx, t, m.ui, th.fg).width() + m.px(28.0)).ceil();
        let mut bx = card.x;
        let mut buttons = serde_json::Map::new();
        for (label, act, kind, key) in [("Keep all", Act::KeepAll(turn), Btn::Primary, "keepAll"), ("Review", Act::ReviewTurn(turn), Btn::Secondary, "review"), ("Undo", Act::Undo(turn), Btn::Ghost, "undo")] {
            let w = bw(cx, label);
            let br = Rect::new(bx, by, w, bh);
            self.button(scene, cx, wb, br, label, act, kind, true);
            buttons.insert(key.into(), rj(br));
            bx += w + m.px(8.0);
        }
        self.painted.changes.push(json!({
            "turn": turn.0,
            "title": title,
            "rect": rj(card),
            "rows": row_v,
            "buttons": buttons,
            "undoTooltip": crate::agent_mode::pane::UNDO_TOOLTIP,
        }));
    }
}
