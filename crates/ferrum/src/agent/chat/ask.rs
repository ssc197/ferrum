//! The question card of the chat (an agent's multiple-choice questions): a header chip, the
//! question, radio buttons (single choice) or checkboxes (multiple choice) with their
//! descriptions, an "Other..." free-text choice, Submit (enabled once every question has an
//! answer) and Skip. The agent's text is shown through `reveal`. After the answer the card
//! collapses to what was chosen.
//!
//! Every row is an action of the chat view (focus identity, never a position), so Tab /
//! arrows / Space / Enter work as everywhere in the chat; the 400 ms input guard of
//! permission cards applies to every row and button.

use std::rc::Rc;
use std::time::Duration;

use ferrum_agent::policy::reveal_text;
use ferrum_gfx::{Cx, Point, Rect, Scene};
use serde_json::json;

use super::{Act, ChatView, card_text_laid, fit, shape, shape_bold};
use crate::agent::{Card, CardId};
use crate::lsp::markdown;
use crate::workbench::Workbench;

const ROW_MIN: f32 = 22.0;
const FIELD_H: f32 = 24.0;
const INDENT: f32 = 24.0;

/// One thing a question card shows, with its place inside the card (relative to the first
/// line of content).
enum Item {
    Chip { qi: usize, y: f32 },
    Question { text: Rc<markdown::Laid>, y: f32 },
    Option { qi: usize, oi: usize, label: Rc<markdown::Laid>, desc: Option<Rc<markdown::Laid>>, y: f32, h: f32 },
    Other { qi: usize, y: f32, h: f32 },
    Buttons { y: f32 },
}

struct Layout {
    items: Vec<Item>,
    /// Height of the content (below the title line).
    height: f32,
}

fn layout(cx: &mut Cx, wb: &Workbench, c: &Card, inner: f32) -> Layout {
    let m = wb.m;
    let th = &wb.theme;
    let mut y = 0.0;
    let mut items = Vec::new();
    for (qi, q) in c.prompt.questions.iter().enumerate() {
        if !q.header.trim().is_empty() {
            items.push(Item::Chip { qi, y });
            y += m.px(24.0);
        }
        let text = card_text_laid(cx, wb, &reveal_text(&q.question), th.fg, true, inner);
        let h = text.height;
        items.push(Item::Question { text, y });
        y += h + m.px(4.0);
        for (oi, o) in q.options.iter().enumerate() {
            let label = card_text_laid(cx, wb, &reveal_text(&o.label), th.fg, false, inner - m.px(INDENT));
            let desc = (!o.description.trim().is_empty()).then(|| card_text_laid(cx, wb, &reveal_text(&o.description), th.desc_fg, false, inner - m.px(INDENT)));
            let h = (label.height + desc.as_ref().map_or(0.0, |d| d.height) + m.px(4.0)).max(m.px(ROW_MIN));
            items.push(Item::Option { qi, oi, label, desc, y, h });
            y += h;
        }
        let h = m.px(ROW_MIN).max(if c.q.other_on.get(qi) == Some(&true) { m.px(FIELD_H + 4.0) } else { 0.0 });
        items.push(Item::Other { qi, y, h });
        y += h + m.px(10.0);
    }
    items.push(Item::Buttons { y });
    y += m.px(30.0);
    Layout { items, height: y }
}

/// The height of a question card (answered: collapsed to its summary).
pub fn height(cx: &mut Cx, wb: &Workbench, c: &Card, cw: f32) -> f32 {
    let m = wb.m;
    if c.answer.is_some() {
        let lines = c.q.summary.len().max(1) as f32;
        return m.px(8.0) + m.px(26.0) + lines * m.px(20.0) + m.px(16.0);
    }
    let inner = cw - m.px(20.0);
    m.px(8.0) + m.px(26.0) + layout(cx, wb, c, inner).height + m.px(16.0)
}

/// The question a focused action belongs to (Tab walks question by question).
pub fn group(a: &Act) -> Option<(CardId, usize)> {
    match a {
        Act::QOption(c, qi, _) | Act::QOther(c, qi) => Some((*c, *qi)),
        _ => None,
    }
}

/// Is the press of a question card's row / button after its input guard (and the card still
/// open)?
pub fn guard_ok(wb: &Workbench, pid: CardId, at: Duration) -> bool {
    wb.agent.cards.get(&pid).is_some_and(|c| c.answer.is_none() && c.shown_at.is_some_and(|s| at >= s + crate::modal::INPUT_GUARD))
}

impl ChatView {
    pub(super) fn paint_question_card(&mut self, wb: &Workbench, scene: &mut Scene, cx: &mut Cx, r: Rect, c: &Card, now: Duration) {
        let th = &wb.theme;
        let m = wb.m;
        let card = Rect::new(r.x, r.y + m.px(4.0), r.w, r.h - m.px(8.0));
        scene.fill_rounded(card, 4.0, th.widget_bg);
        scene.border(card, 1.0, 4.0, if c.answer.is_none() { th.focus_border } else { th.widget_border });
        let inner = card.w - m.px(20.0);
        let x = card.x + m.px(10.0);
        let mut y = card.y + m.px(8.0);
        let title = shape_bold(cx, &ferrum_agent::policy::reveal(&if c.answer.is_some() { format!("{} asked you a question", wb.agent.display_name(&c.conn)) } else { c.prompt.title.clone() }), m.ui, th.fg);
        scene.draw_text_line(&title, Point::new(x, y), m.px(22.0));
        y += m.px(26.0);
        let pid = crate::agent::card_id(wb, &c.conn, c.prompt.id);
        if let Some(a) = &c.answer {
            if c.q.summary.is_empty() {
                let l = fit(cx, a, m.ui_small + 1.0, th.desc_fg, inner);
                scene.draw_text_line(&l, Point::new(x, y), m.px(22.0));
            }
            for (q, ans) in &c.q.summary {
                let l = fit(cx, &format!("{}: {}", ferrum_agent::policy::reveal(q), ferrum_agent::policy::reveal(ans)), m.ui_small + 1.0, th.desc_fg, inner);
                scene.draw_text_line(&l, Point::new(x, y), m.px(20.0));
                y += m.px(20.0);
            }
            self.shown_cards.push(json!({"id": c.prompt.id.0, "answer": a, "summary": c.q.summary}));
            return;
        }
        let guarded = c.shown_at.is_none_or(|s| now < s + crate::modal::INPUT_GUARD);
        let lay = layout(cx, wb, c, inner);
        let qs = &c.prompt.questions;
        for item in &lay.items {
            match item {
                Item::Chip { qi, y: iy } => {
                    let h = &ferrum_agent::policy::reveal(&qs[*qi].header);
                    let l = shape(cx, h, m.ui_small, th.badge_fg);
                    let rr = Rect::new(x, y + iy + m.px(2.0), (l.width() + m.px(14.0)).min(inner), m.px(18.0));
                    scene.fill_rounded(rr, 9.0, th.badge_bg);
                    scene.draw_text_line(&l, Point::new(rr.x + m.px(7.0), rr.y), rr.h);
                }
                Item::Question { text, y: iy } => markdown::paint(scene, text, Point::new(x, y + iy), 0.0, card),
                Item::Option { qi, oi, label, desc, y: iy, h } => {
                    let rr = Rect::new(x, y + iy, inner, *h);
                    let i = self.push(rr, Act::QOption(pid, *qi, *oi));
                    if self.is_hot(i) {
                        scene.fill_rounded(rr, 3.0, th.list_hover_bg);
                    }
                    if self.is_focus(i) {
                        scene.border(rr, 1.0, 3.0, th.focus_border);
                    }
                    glyph(scene, cx, wb, Rect::new(rr.x + m.px(4.0), rr.y + m.px(4.0), m.px(14.0), m.px(14.0)), qs[*qi].multi, c.q.picked[*qi][*oi]);
                    markdown::paint(scene, label, Point::new(rr.x + m.px(INDENT), rr.y + m.px(2.0)), 0.0, card);
                    if let Some(d) = desc {
                        markdown::paint(scene, d, Point::new(rr.x + m.px(INDENT), rr.y + m.px(2.0) + label.height), 0.0, card);
                    }
                }
                Item::Other { qi, y: iy, h } => {
                    let rr = Rect::new(x, y + iy, inner, *h);
                    let i = self.push(rr, Act::QOther(pid, *qi));
                    if self.is_hot(i) && c.q.other_on[*qi] {
                        // the field has its own frame
                    } else if self.is_hot(i) {
                        scene.fill_rounded(rr, 3.0, th.list_hover_bg);
                    }
                    let on = c.q.other_on[*qi];
                    glyph(scene, cx, wb, Rect::new(rr.x + m.px(4.0), rr.y + m.px(4.0), m.px(14.0), m.px(14.0)), qs[*qi].multi, on);
                    if on {
                        let fr = Rect::new(rr.x + m.px(INDENT), rr.y, rr.w - m.px(INDENT), m.px(FIELD_H));
                        scene.fill_rounded(fr, 2.0, th.input_bg);
                        scene.border(fr, 1.0, 2.0, if self.is_focus(i) { th.focus_border } else { th.input_border });
                        let typed = &c.q.other[*qi];
                        let shown = if typed.is_empty() { "Type your own answer".to_string() } else { ferrum_agent::policy::reveal(typed) };
                        let col = if typed.is_empty() { th.input_placeholder } else { th.input_fg };
                        // the end of the text stays visible: the line is cut from the front
                        let text = if self.is_focus(i) && !typed.is_empty() { format!("{shown}|") } else { shown };
                        let l = tail_fit(cx, &text, m.ui, col, fr.w - m.px(12.0));
                        scene.draw_text_line(&l, Point::new(fr.x + m.px(6.0), fr.y), fr.h);
                    } else {
                        if self.is_focus(i) {
                            scene.border(rr, 1.0, 3.0, th.focus_border);
                        }
                        let l = shape(cx, "Other\u{2026}", m.ui, th.fg);
                        scene.draw_text_line(&l, Point::new(rr.x + m.px(INDENT), rr.y), m.px(ROW_MIN));
                    }
                }
                Item::Buttons { y: iy } => {
                    let by = y + iy;
                    let bh = m.px(26.0);
                    let ok = c.q.complete(qs);
                    let sw = shape(cx, "Submit", m.ui, th.fg).width() + m.px(24.0);
                    self.button(scene, cx, wb, Rect::new(x, by, sw, bh), "Submit", Act::QSubmit(pid), super::Btn::Secondary, ok && !guarded);
                    let kw = shape(cx, "Skip", m.ui, th.fg).width() + m.px(24.0);
                    self.button(scene, cx, wb, Rect::new(x + sw + m.px(6.0), by, kw, bh), "Skip", Act::Card(pid, ferrum_agent::runtime::Choice::Deny), super::Btn::Ghost, !guarded);
                    if !ok {
                        let hint = fit(cx, "Answer every question to submit", m.ui_small, th.desc_fg, inner - sw - kw - m.px(18.0));
                        scene.draw_text_line(&hint, Point::new(x + sw + kw + m.px(16.0), by + m.px(2.0)), m.px(22.0));
                    }
                }
            }
        }
        let rows: Vec<serde_json::Value> = qs
            .iter()
            .enumerate()
            .map(|(qi, q)| json!({"question": q.question, "header": q.header, "multi": q.multi, "options": q.options.iter().map(|o| o.label.clone()).collect::<Vec<_>>(), "picked": c.q.picked[qi], "other_on": c.q.other_on[qi], "other": c.q.other[qi]}))
            .collect();
        self.shown_cards.push(json!({"id": c.prompt.id.0, "questions": rows, "complete": c.q.complete(qs), "guarded": guarded}));
    }
}

/// A radio button (single choice) or a checkbox (multiple choice).
fn glyph(scene: &mut Scene, cx: &mut Cx, wb: &Workbench, r: Rect, multi: bool, on: bool) {
    let th = &wb.theme;
    let radius = if multi { 3.0 } else { r.w * 0.5 };
    scene.fill_rounded(r, radius, th.input_bg);
    scene.border(r, 1.0, radius, if on { th.button_bg } else { th.desc_fg });
    if on {
        if multi {
            scene.fill_rounded(r, radius, th.button_bg);
            let l = shape(cx, "\u{2713}", wb.m.ui_small, th.button_fg);
            scene.draw_text_line(&l, Point::new(r.x + (r.w - l.width()) * 0.5, r.y), r.h);
        } else {
            scene.fill_rounded(r.inset(r.w * 0.28), r.w, th.button_bg);
        }
    }
}

/// `t` cut from the front with an ellipsis until it fits `w`.
fn tail_fit(cx: &mut Cx, t: &str, size: f32, c: ferrum_gfx::Color, w: f32) -> std::sync::Arc<ferrum_gfx::ShapedLine> {
    let l = shape(cx, t, size, c);
    if l.width() <= w {
        return l;
    }
    let chars: Vec<char> = t.chars().collect();
    let mut keep = chars.len();
    while keep > 1 {
        keep = keep * 9 / 10;
        let s: String = std::iter::once('\u{2026}').chain(chars[chars.len() - keep..].iter().copied()).collect();
        let l = shape(cx, &s, size, c);
        if l.width() <= w {
            return l;
        }
    }
    shape(cx, "\u{2026}", size, c)
}
