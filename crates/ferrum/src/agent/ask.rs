//! The agent's multiple-choice questions (Claude Code's `AskUserQuestion`): what the
//! question card has selected so far, and answering it.
//!
//! The card is a [`super::Card`] whose prompt carries the questions. An answer is bound to
//! the exact card content (the prompt's signature), like a permission answer; Skip is the
//! prompt's Deny. Nothing is ever pre-selected or filled in.

use ferrum_agent::protocol::{AskedQuestion, QuestionAnswer};

use super::CardId;
use crate::workbench::Workbench;

/// The longest "Other" text the card takes.
pub const MAX_OTHER: usize = 1000;

/// What the user has selected so far on a question card.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct QState {
    /// Per question, per option: ticked.
    pub picked: Vec<Vec<bool>>,
    /// Per question: the "Other" choice is selected.
    pub other_on: Vec<bool>,
    /// Per question: the user's own text.
    pub other: Vec<String>,
    /// After the answer: `(question, what was answered)` for the collapsed card.
    pub summary: Vec<(String, String)>,
}

impl QState {
    pub fn new(qs: &[AskedQuestion]) -> QState {
        QState { picked: qs.iter().map(|q| vec![false; q.options.len()]).collect(), other_on: vec![false; qs.len()], other: vec![String::new(); qs.len()], summary: Vec::new() }
    }

    /// Option `oi` of question `qi`: a single-choice question takes it alone, a multiple
    /// choice one toggles it.
    pub fn pick(&mut self, qs: &[AskedQuestion], qi: usize, oi: usize) {
        let Some(q) = qs.get(qi) else { return };
        let Some(row) = self.picked.get_mut(qi) else { return };
        if oi >= row.len() {
            return;
        }
        if q.multi {
            row[oi] = !row[oi];
        } else {
            row.iter_mut().for_each(|p| *p = false);
            row[oi] = true;
            self.other_on[qi] = false;
        }
    }

    /// "Other" of question `qi` selected (a single-choice question drops its option).
    pub fn pick_other(&mut self, qs: &[AskedQuestion], qi: usize) {
        let Some(q) = qs.get(qi) else { return };
        if qi >= self.other_on.len() {
            return;
        }
        if !q.multi {
            self.picked[qi].iter_mut().for_each(|p| *p = false);
        }
        self.other_on[qi] = true;
    }

    pub fn type_other(&mut self, qi: usize, text: &str) {
        if let Some(t) = self.other.get_mut(qi) {
            for c in text.chars().filter(|c| !c.is_control()) {
                if t.chars().count() < MAX_OTHER {
                    t.push(c);
                }
            }
        }
    }

    pub fn backspace_other(&mut self, qi: usize) {
        if let Some(t) = self.other.get_mut(qi) {
            t.pop();
        }
    }

    fn other_text(&self, qi: usize) -> Option<&str> {
        let t = self.other.get(qi)?.trim();
        (self.other_on.get(qi) == Some(&true) && !t.is_empty()).then_some(t)
    }

    /// Question `qi` has an answer.
    pub fn answered(&self, qi: usize) -> bool {
        self.picked.get(qi).is_some_and(|r| r.iter().any(|p| *p)) || self.other_text(qi).is_some()
    }

    /// Every question has an answer (Submit is enabled).
    pub fn complete(&self, qs: &[AskedQuestion]) -> bool {
        !qs.is_empty() && (0..qs.len()).all(|i| self.answered(i))
    }

    /// The selections as the runtime takes them.
    pub fn answers(&self, qs: &[AskedQuestion]) -> Vec<QuestionAnswer> {
        qs.iter()
            .enumerate()
            .map(|(qi, q)| QuestionAnswer {
                selected: q.options.iter().zip(&self.picked[qi]).filter(|(_, p)| **p).map(|(o, _)| o.label.clone()).collect(),
                other: self.other_text(qi).map(str::to_string),
            })
            .collect()
    }

    /// What the collapsed card says per question.
    fn summarize(&mut self, qs: &[AskedQuestion]) {
        let ans = self.answers(qs);
        self.summary = qs
            .iter()
            .zip(ans)
            .map(|(q, a)| {
                let mut parts = a.selected;
                parts.extend(a.other);
                (if q.header.trim().is_empty() { q.question.clone() } else { q.header.clone() }, parts.join(", "))
            })
            .collect();
    }
}

/// Submit question card `id`: refused (nothing sent) unless every question has an answer;
/// the answer is bound to the card's content signature.
pub fn submit(wb: &mut Workbench, id: CardId) {
    let Some(card) = wb.agent.cards.get(&id).cloned() else { return };
    if wb.agent.conns.get(&card.conn).map(|c| c.seq) != Some(id.conn) || card.prompt.session != card.session || card.answer.is_some() {
        return;
    }
    let qs = &card.prompt.questions;
    if !card.q.complete(qs) {
        return;
    }
    let answers = card.q.answers(qs);
    let sig = card.prompt.sig;
    let ok = super::with_rt(wb, &card.conn, |rt, _| rt.answer_questions(id.prompt, &answers, sig)).unwrap_or(false);
    if !ok {
        return;
    }
    if let Some(c) = wb.agent.cards.get_mut(&id) {
        c.q.summarize(qs);
        c.answer = Some("Answered".into());
    }
    wb.toasts.dismiss_key(&id.toast_key());
    wb.agent.chat_dirty = true;
}

/// Option `oi` of question `qi` of card `id` (the view enforced the input guard).
pub fn pick(wb: &mut Workbench, id: CardId, qi: usize, oi: usize) {
    if let Some(c) = wb.agent.cards.get_mut(&id).filter(|c| c.answer.is_none()) {
        let qs = c.prompt.questions.clone();
        c.q.pick(&qs, qi, oi);
        wb.agent.chat_dirty = true;
    }
}

/// The "Other" choice of question `qi` of card `id`.
pub fn pick_other(wb: &mut Workbench, id: CardId, qi: usize) {
    if let Some(c) = wb.agent.cards.get_mut(&id).filter(|c| c.answer.is_none()) {
        let qs = c.prompt.questions.clone();
        c.q.pick_other(&qs, qi);
        wb.agent.chat_dirty = true;
    }
}

/// Text typed into the "Other" field (`Some`), or a Backspace (`None`).
pub fn edit_other(wb: &mut Workbench, id: CardId, qi: usize, text: Option<&str>) {
    if let Some(c) = wb.agent.cards.get_mut(&id).filter(|c| c.answer.is_none() && c.q.other_on.get(qi) == Some(&true)) {
        match text {
            Some(t) => c.q.type_other(qi, t),
            None => c.q.backspace_other(qi),
        }
        wb.agent.chat_dirty = true;
    }
}
