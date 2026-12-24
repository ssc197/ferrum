//! What a finished turn shows in the chat: its warnings and, when it changed files, one card
//! with the files, how much changed, what Undo cannot undo, and Review / Keep / Undo (the
//! Review tab's own actions).

use std::path::PathBuf;
use std::rc::Rc;

use ferrum_agent::activity::TurnId;
use ferrum_agent::audit::Flag;
use ferrum_gfx::{Color, Cx, Point, Rect, Scene};
use ferrum_text::oplog::GroupId;
use serde_json::{Value, json};

use super::{Act, Btn, ChatView, fit, flag_text, shape};
use crate::icons::{self, Icon};
use crate::workbench::Workbench;

/// The Undo button's tooltip in the IDE (in Agent Mode it saves to disk:
/// [`crate::agent_mode::pane::UNDO_TOOLTIP`]).
pub const UNDO_TOOLTIP_IDE: &str = "Reverts this turn's changes in the editor. The files on disk keep the agent's version until you save. Commands that ran are not undone.";

/// The most lines of what Undo cannot undo that a card lists (the rest are counted).
const NOT_UNDONE_SHOWN: usize = 6;

/// One file of the change card.
#[derive(Clone, Debug)]
pub struct ChangeRow {
    pub path: PathBuf,
    pub rel: String,
    pub added: usize,
    pub removed: usize,
    /// Why its text before the turn is gone (Undo cannot restore it); no counts then.
    pub lost: Option<&'static str>,
}

/// The change card of one turn.
#[derive(Default)]
pub struct CardData {
    /// The turn's edit group (unique across runs, unlike its number).
    pub group: GroupId,
    pub rows: Vec<ChangeRow>,
    /// What Undo does not undo, in the card's lines: what ran, what changed unannounced,
    /// files whose earlier text is gone.
    pub not_undone: Vec<String>,
}

pub type Card = Rc<CardData>;

/// A warning line of a finished turn.
pub struct Warning {
    pub text: String,
    /// The full statement, where the line is a short form of it.
    pub tip: Option<String>,
    pub at: Option<(PathBuf, u32)>,
}

impl ChatView {
    /// The warnings of a finished turn (its flags, then Ferrum's notes), at most six.
    pub(super) fn turn_warnings(&mut self, wb: &Workbench, live: bool, conn: &str, turn: TurnId) -> Vec<Warning> {
        let Some(audit) = wb.agent.audits.get(&(conn.to_string(), turn)) else { return Vec::new() };
        let rt = wb.agent.rt(conn).filter(|_| live);
        let mut out = Vec::new();
        for f in audit.flags.iter().take(6) {
            let claimed = if f.claimed { " (from the agent's reports)" } else { "" };
            let (text, tip) = match f.flag {
                Flag::NoVerification { .. } => {
                    // (a finished turn's checks do not change: looked for once)
                    let checked = rt.and_then(|rt| rt.turn(turn).map(|t| (rt, t.group))).is_some_and(|(rt, group)| *self.turn_checked.entry(group).or_insert_with(|| !ferrum_agent::review::evidence(rt.activity(), turn).is_empty()));
                    let short = if checked { "Not tested since the last change" } else { "Not tested" };
                    (format!("\u{2691} {short}"), Some(format!("This turn {}{claimed}.", flag_text(wb, &f.flag))))
                }
                _ => (format!("\u{2691} {}{claimed}", flag_text(wb, &f.flag)), None),
            };
            let at = f.evidence.first().and_then(|e| rt.and_then(|rt| rt.activity().get(*e))).and_then(|e| e.location.clone()).map(|l| (l.path, l.lines.map_or(1, |r| r.start + 1)));
            out.push(Warning { text, tip, at });
        }
        let room = 6usize.saturating_sub(out.len());
        out.extend(audit.notes.iter().take(room).map(|n| Warning { text: format!("\u{2691} {n}"), tip: None, at: None }));
        out
    }

    /// The change card's data of `turn` (from the documents' op logs: the text before the
    /// turn and now), cached until a document of the turn, its activity or the comparison of
    /// the folder changes.
    pub(super) fn turn_card(&mut self, wb: &Workbench, conn: &str, turn: TurnId) -> Card {
        let Some(rt) = wb.agent.rt(conn) else { return Card::default() };
        let Some(t) = rt.turn(turn) else { return Card::default() };
        if t.files.is_empty() {
            return Card::default();
        }
        let key = (conn.to_string(), turn.0);
        let mut sig: u64 = turn.0;
        let mut mix = |v: u64| sig = sig.wrapping_mul(31).wrapping_add(v);
        // (a restarted agent numbers its turns from the start again)
        let mut h = std::hash::DefaultHasher::new();
        std::hash::Hash::hash(&t.group, &mut h);
        mix(std::hash::Hasher::finish(&h));
        for p in t.files.keys() {
            mix(crate::agent::hostfs::doc_of(wb, p).and_then(|i| wb.docs.get(i)).map_or(0, |d| d.buffer.version() + 1));
        }
        mix(rt.activity().entries().len() as u64);
        mix(wb.agent.scans.results.get(&(conn.to_string(), turn)).map_or(0, |r| r.0.len() as u64 + 1));
        mix(wb.agent.saves.len() as u64);
        if let Some((s, card)) = self.change_cache.get(&key)
            && *s == sig
        {
            return card.clone();
        }
        let root = crate::agent::hostfs::root_display(wb);
        let mut rows = Vec::new();
        for (p, tf) in &t.files {
            let rel = crate::agent::review::rel_of(root.as_deref(), p);
            let (mut added, mut removed) = (0, 0);
            let mut lost = None;
            match crate::agent::hostfs::doc_of(wb, p).and_then(|i| wb.docs.get(i)) {
                Some(d) => match ferrum_agent::review::FileChange::from_buffer(p.clone(), rel.clone(), &d.buffer, tf, t.group) {
                    Some(fc) => {
                        for h in ferrum_agent::diff::line_hunks(&fc.before.unwrap_or_default(), &fc.after.unwrap_or_default()) {
                            added += h.new.len();
                            removed += h.old.len();
                        }
                    }
                    None => lost = Some("its earlier text is no longer in memory"),
                },
                None => lost = Some("the document was closed and its history is gone"),
            }
            rows.push(ChangeRow { path: p.clone(), rel, added, removed, lost });
        }
        rows.sort_by(|a, b| a.rel.cmp(&b.rel));
        let ran = ferrum_agent::review::side_effects(rt.activity(), turn);
        let mut not_undone = Vec::new();
        if !ran.is_empty() {
            not_undone.push("Undo will not undo:".to_string());
            not_undone.extend(ran.iter().take(NOT_UNDONE_SHOWN).map(|s| format!("\u{2022} {}", one_line(s))));
            if ran.len() > NOT_UNDONE_SHOWN {
                not_undone.push(format!("\u{2022} and {} more (listed in Review)", ran.len() - NOT_UNDONE_SHOWN));
            }
        }
        not_undone.extend(rows.iter().filter_map(|r| r.lost.map(|why| format!("Undo cannot restore {}: {why}", r.rel))));
        let others = crate::agent::guard::unannounced(wb, conn, turn).map_or(0, |(v, _)| v.iter().filter(|u| u.saved.is_none() && !t.files.contains_key(&u.path)).count());
        if others > 0 {
            not_undone.push(format!("Undo will not undo {others} other change{} in the folder (listed in Review)", if others == 1 { "" } else { "s" }));
        }
        let card = Rc::new(CardData { group: t.group, rows, not_undone });
        if self.change_cache.len() > 1024 {
            self.change_cache.clear();
        }
        self.change_cache.insert(key, (sig, card.clone()));
        card
    }

    /// The card's height: the reason of a turn that did not end well, the title, the warnings,
    /// the files, what Undo cannot undo and the buttons.
    pub(super) fn turn_card_height(wb: &Workbench, card: &CardData, ok: bool, warnings: usize) -> f32 {
        let m = wb.m;
        let reason = if ok { 0.0 } else { m.px(22.0) };
        m.px(6.0) + reason + m.px(30.0) + (warnings + card.not_undone.len()) as f32 * m.px(19.0) + card.rows.len() as f32 * m.px(26.0) + m.px(8.0) + m.px(30.0) + m.px(10.0)
    }

    /// One warning line in `rr`: a place in a file is a click target; a short form says the
    /// whole sentence on hover.
    pub(super) fn paint_warning(&mut self, wb: &Workbench, scene: &mut Scene, cx: &mut Cx, rr: Rect, w: &Warning) -> Value {
        let th = &wb.theme;
        let m = wb.m;
        let l = fit(cx, &w.text, m.ui_small, th.warning_icon, rr.w - m.px(4.0));
        if let Some((path, line)) = w.at.as_ref().filter(|a| self.link_allowed(wb, &a.0)) {
            let k = self.push(rr, Act::Open(path.clone(), *line));
            if self.is_hot(k) || self.is_focus(k) {
                scene.fill_rect(rr, th.list_hover_bg);
            }
        }
        scene.draw_text_line(&l, Point::new(rr.x, rr.y), rr.h);
        if let Some(t) = &w.tip {
            self.result_tips.push((rr, t.clone()));
        }
        json!({"text": w.text, "tip": w.tip, "rect": rj(rr)})
    }

    /// The card (radius 10, `textCodeBlock.background`, 1 px divider) of turn `turn`, which
    /// ended with `reason` (shown when it did not end well).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn paint_turn_card(&mut self, wb: &Workbench, scene: &mut Scene, cx: &mut Cx, r: Rect, turn: TurnId, data: &CardData, reason: &str, ok: bool, warnings: &[Warning]) {
        let th = wb.theme.clone();
        let m = wb.m;
        let card = Rect::new(r.x, r.y + m.px(2.0), r.w, Self::turn_card_height(wb, data, ok, warnings.len()) - m.px(4.0));
        scene.fill_rounded(card, m.px(10.0), th.get("textCodeBlock.background", th.editor_bg.lerp(th.fg, 0.04)));
        scene.border(card, 1.0, m.px(10.0), th.panel_divider);
        let (x, inner) = (card.x + m.px(12.0), card.w - m.px(24.0));
        let mut y = card.y + m.px(4.0);
        if !ok {
            let l = fit(cx, reason, m.ui_small + 1.0, th.warning_icon, inner);
            scene.draw_text_line(&l, Point::new(x, y), m.px(22.0));
            self.result_tips.push((Rect::new(x, y, inner, m.px(22.0)), reason.to_string()));
            y += m.px(22.0);
        }
        let n = data.rows.len();
        let (ta, td): (usize, usize) = (data.rows.iter().map(|x| x.added).sum(), data.rows.iter().map(|x| x.removed).sum());
        let title = format!("{n} file{} changed", if n == 1 { "" } else { "s" });
        let hl = shape(cx, &title, m.ui, th.text_strong);
        scene.draw_text_line(&hl, Point::new(x, y), m.px(30.0));
        let mut tx = x + hl.width() + m.px(10.0);
        for (t, c) in [(format!("+{ta}"), th.state_success), (format!(" \u{2212}{td}"), th.state_danger)] {
            let l = shape(cx, &t, m.px(12.0), c);
            scene.draw_text_line(&l, Point::new(tx, y), m.px(30.0));
            tx += l.width();
        }
        y += m.px(30.0);
        let mut warning_v = Vec::new();
        for w in warnings {
            warning_v.push(self.paint_warning(wb, scene, cx, Rect::new(x, y, inner, m.px(19.0)), w));
            y += m.px(19.0);
        }
        let mut row_v = Vec::new();
        for row in &data.rows {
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
            let counts: Vec<(String, Color)> = match row.lost {
                Some(_) => Vec::new(),
                None => vec![(format!("+{}", row.added), th.state_success), (format!(" \u{2212}{}", row.removed), th.state_danger)],
            };
            let shaped: Vec<_> = counts.iter().map(|(t, c)| shape(cx, t, m.px(12.0), *c)).collect();
            let cw: f32 = shaped.iter().map(|l| l.width()).sum();
            let status = wb.agent.review.decided_in_turn(data.group, &row.path).map(|w| w.split(' ').next().unwrap_or("").to_string());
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
        for t in &data.not_undone {
            let rr = Rect::new(x, y, inner, m.px(19.0));
            let l = fit(cx, t, m.ui_small, th.fg, inner);
            scene.draw_text_line(&l, Point::new(x, y), m.px(19.0));
            self.result_tips.push((rr, t.clone()));
            y += m.px(19.0);
        }
        let by = y + m.px(8.0);
        let bh = m.px(30.0);
        let mut bx = x;
        let mut buttons = serde_json::Map::new();
        // what was decided about the whole turn takes the place of the buttons it answers
        let of = |row: &ChangeRow| wb.agent.review.decided_in_turn(data.group, &row.path).unwrap_or("").to_string();
        let undone = |row: &ChangeRow| of(row).starts_with("reverted") && row.added + row.removed == 0;
        let all_undone = !data.rows.is_empty() && data.rows.iter().all(undone);
        let all_kept = !all_undone && !data.rows.is_empty() && data.rows.iter().all(|r| undone(r) || of(r) == "kept");
        let state = if all_undone { Some("Undone") } else { all_kept.then_some("Kept") };
        for (label, act, kind, key) in [("Review", Act::ReviewTurn(turn), Btn::Secondary, "review"), ("Keep", Act::KeepAll(turn), Btn::Primary, "keep"), ("Undo", Act::Undo(turn), Btn::Ghost, "undo")] {
            if all_undone && key != "review" {
                continue;
            }
            if all_kept && key == "keep" {
                continue;
            }
            let w = (shape(cx, label, m.ui, th.fg).width() + m.px(28.0)).ceil();
            let br = Rect::new(bx, by, w, bh);
            self.button(scene, cx, wb, br, label, act, kind, true);
            buttons.insert(key.into(), rj(br));
            bx += w + m.px(8.0);
        }
        if let Some(s) = state {
            let c = if all_undone { th.desc_fg } else { th.state_success };
            let l = shape(cx, s, m.ui, c);
            scene.draw_text_line(&l, Point::new(bx + m.px(6.0), by), bh);
        }
        self.painted.changes.push(json!({
            "decided": state,
            "turn": turn.0,
            "title": title,
            "reason": (!ok).then_some(reason),
            "rect": rj(card),
            "warnings": warning_v,
            "rows": row_v,
            "notUndone": data.not_undone,
            "buttons": buttons,
            "undoTooltip": undo_tooltip(wb),
        }));
    }

    /// Review (and a file row) of the card: Agent Mode's side pane, else the Review tab.
    pub(super) fn open_turn_review(&mut self, wb: &mut Workbench, cx: &mut Cx, turn: TurnId, file: Option<PathBuf>, focus: bool) {
        if crate::agent_mode::is_agent(wb) {
            return crate::agent_mode::pane::open_review(wb, cx, Some(turn), file, focus);
        }
        wb.agent.review.selected_turn = Some(turn);
        wb.agent.review.external = None;
        crate::workbench::views::with_aux_of::<crate::agent::review::ReviewView, _>(wb, crate::agent::review::REVIEW_ID, |v, _| v.reveal(file));
        crate::agent::review::show(wb, cx);
    }
}

pub fn undo_tooltip(wb: &Workbench) -> &'static str {
    if crate::agent_mode::is_agent(wb) { crate::agent_mode::pane::UNDO_TOOLTIP } else { UNDO_TOOLTIP_IDE }
}

fn rj(r: Rect) -> Value {
    json!([r.x, r.y, r.w, r.h])
}

/// A command of several lines as one line: a line break or tab is a space (the painted line has
/// no room for one and would show a box).
fn one_line(s: &str) -> String {
    s.split(['\n', '\r', '\t']).map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod line_tests {
    #[test]
    fn a_command_of_several_lines_is_shown_as_one() {
        assert_eq!(super::one_line("python3 - <<'PY'\r\n\timport sys\n\nprint(1)\nPY"), "python3 - <<'PY' import sys print(1) PY");
    }
}
