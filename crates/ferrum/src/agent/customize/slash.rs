//! `/` in the chat input: a suggestion list of the agent's slash commands and skills (VS
//! Code's chat suggest widget), from what the running agent advertises (Claude Code's
//! `initialize` commands with descriptions) and the command / skill files the Agent
//! Customizations scan found. Up / Down choose, Tab or Enter insert `/<name> `, Escape
//! closes it; a click inserts too. `@` keeps attaching files.

use crate::workbench::Workbench;
use ferrum_agent::customize::{Agent, Section};
use ferrum_gfx::{Cx, FontId, Point, Rect, Scene};
use std::collections::BTreeMap;

/// One suggestion: name (without `/`), description, where it comes from.
#[derive(Clone, Debug, PartialEq)]
pub struct Suggestion {
    pub name: String,
    pub description: String,
    pub source: &'static str,
}

/// Everything `/` can complete for the selected agent.
pub fn suggestions(wb: &Workbench) -> Vec<Suggestion> {
    let mut m: BTreeMap<String, Suggestion> = BTreeMap::new();
    let sel = wb.agent.selected.clone();
    let agent = if sel.contains("codex") { Agent::Codex } else { Agent::Claude };
    if let Some(inv) = &wb.agent.custom.inv {
        for it in inv.items.iter().filter(|i| i.agent == agent && matches!(i.section, Section::Commands | Section::Skills)) {
            let source = if it.section == Section::Skills { "skill" } else { "command" };
            m.insert(it.name.clone(), Suggestion { name: it.name.clone(), description: it.description.clone(), source });
        }
    }
    if let Some(rt) = wb.agent.rt(&sel) {
        for s in rt.sessions() {
            for c in &s.commands {
                let e = m.entry(c.name.clone()).or_insert_with(|| Suggestion { name: c.name.clone(), description: String::new(), source: "agent" });
                if e.description.is_empty() {
                    e.description = c.description.clone();
                }
            }
        }
    }
    m.into_values().collect()
}

/// The suggestions for the input text (only while it is `/` + a word, no space yet).
pub fn matching(wb: &Workbench, text: &str) -> Vec<Suggestion> {
    let Some(q) = text.strip_prefix('/') else { return Vec::new() };
    if q.contains(char::is_whitespace) {
        return Vec::new();
    }
    let q = q.to_lowercase();
    let mut v: Vec<Suggestion> = suggestions(wb).into_iter().filter(|s| s.name.to_lowercase().contains(&q)).collect();
    v.sort_by_key(|s| (!s.name.to_lowercase().starts_with(&q), s.name.clone()));
    v.truncate(50);
    v
}

/// State of the widget in the chat view.
#[derive(Default)]
pub struct Slash {
    pub selected: usize,
    /// Escape closed it for this text.
    pub dismissed: Option<String>,
    pub hits: Vec<(Rect, usize)>,
    pub shown: Vec<Suggestion>,
}

impl Slash {
    /// Visible for this text.
    pub fn open(&self, text: &str) -> bool {
        !self.shown.is_empty() && self.dismissed.as_deref() != Some(text)
    }

    /// Paint above `anchor` (the input box); at most 8 rows.
    pub fn paint(&mut self, wb: &Workbench, scene: &mut Scene, cx: &mut Cx, anchor: Rect, text: &str) {
        self.hits.clear();
        self.shown = if self.dismissed.as_deref() == Some(text) { Vec::new() } else { matching(wb, text) };
        if self.shown.is_empty() {
            self.selected = 0;
            return;
        }
        self.selected = self.selected.min(self.shown.len() - 1);
        let m = wb.m;
        let th = &wb.theme;
        let row = m.px(24.0);
        let n = self.shown.len().min(8);
        let first = self.selected.saturating_sub(n - 1);
        let h = n as f32 * row + m.px(4.0);
        let r = Rect::new(anchor.x, anchor.y - h - m.px(2.0), anchor.w, h);
        scene.fill_rounded(r, 4.0, th.get("editorSuggestWidget.background", th.input_bg));
        scene.border(r, 1.0, 4.0, th.get("editorSuggestWidget.border", th.input_border));
        for (k, s) in self.shown.iter().enumerate().skip(first).take(n) {
            let y = r.y + m.px(2.0) + (k - first) as f32 * row;
            let rr = Rect::new(r.x + 1.0, y, r.w - 2.0, row);
            if k == self.selected {
                scene.fill_rect(rr, th.get("editorSuggestWidget.selectedBackground", th.list_active_bg));
            }
            let name = format!("/{}", s.name);
            let l = cx.text().shape(&name, FontId::UI, m.ui, if k == self.selected { th.list_active_fg } else { th.fg });
            scene.draw_text_line(&l, Point::new(rr.x + m.px(8.0), y), row);
            let tag = cx.text().shape(s.source, FontId::UI, m.ui_small, th.desc_fg);
            let tx = rr.right() - tag.width() - m.px(8.0);
            scene.draw_text_line(&tag, Point::new(tx, y), row);
            let dx = rr.x + m.px(16.0) + l.width();
            if !s.description.is_empty() && dx < tx - m.px(8.0) {
                let d = cx.text().shape(&s.description, FontId::UI, m.ui_small, th.desc_fg);
                scene.push_clip(Rect::new(dx, y, tx - dx - m.px(8.0), row));
                scene.draw_text_line(&d, Point::new(dx, y), row);
                scene.pop_clip();
            }
            self.hits.push((rr, k));
        }
    }

    /// The text that accepting the selection gives.
    pub fn accept(&self) -> Option<String> {
        self.shown.get(self.selected).map(|s| format!("/{} ", s.name))
    }

    pub fn dump(&self) -> serde_json::Value {
        serde_json::json!({ "items": self.shown.iter().map(|s| serde_json::json!({"name": s.name, "description": s.description, "source": s.source})).collect::<Vec<_>>(), "selected": self.selected })
    }
}
