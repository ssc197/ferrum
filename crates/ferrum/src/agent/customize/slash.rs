//! `/` in the chat input: a suggestion list of the chat's agent's
//! slash commands (VS Code's chat suggest widget), and running the ones Ferrum implements.
//!
//! The list, for the CHAT's agent (fixed per chat):
//! * what the agent reports for this chat's session (Claude Code's `initialize` commands
//!   and skills, Codex's skills, an ACP agent's `available_commands_update`): source
//!   "agent" or "skill";
//! * the user's command / skill files the Agent Customizations scan found that load with
//!   the current launch (`state_of` Active: a project item only while the folder's "Load
//!   this project's skills" is on), so the list is there before the agent runs;
//! * the commands Ferrum implements for this agent (`ferrum_agent::slash`): source
//!   "Ferrum"; they replace an agent command of the same name.
//!
//! Names and descriptions from agents and files are untrusted: a name that is not a plain
//! command name is dropped, a description is one line with hidden characters shown. They
//! are display only: what is sent is the user's own text.
//!
//! Up / Down choose, Tab or Enter insert `/<name> `, Escape closes it; a click inserts too.

use crate::workbench::Workbench;
use ferrum_agent::bridge::BridgeKind;
use ferrum_agent::customize::{Agent, Section, State};
use ferrum_agent::registry::AgentKind;
use ferrum_agent::slash::{self as cmd, Run};
use ferrum_gfx::{Cx, FontId, Point, Rect, Scene};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// One suggestion: name (without `/`), description, where it comes from.
#[derive(Clone, Debug, PartialEq)]
pub struct Suggestion {
    pub name: String,
    pub description: String,
    pub source: &'static str,
}

/// The bridge of an agent entry (Ferrum's own Claude Code / Codex bridges), if any.
pub fn bridge_of(wb: &Workbench, id: &str) -> Option<BridgeKind> {
    match wb.agent.entry(id).map(|e| &e.kind) {
        Some(AgentKind::Native { bridge, .. }) => Some(*bridge),
        _ => None,
    }
}

/// The chat's session of `id` and its reported commands.
fn session_commands(wb: &Workbench, id: &str) -> Vec<ferrum_agent::protocol::AgentCommand> {
    let Some(sid) = wb.agent.conns.get(id).and_then(|c| c.session.clone()) else { return Vec::new() };
    wb.agent.rt(id).and_then(|rt| rt.session(&sid)).map(|s| s.commands.clone()).unwrap_or_default()
}

/// The folder's "Load this project's skills" is on (and the folder may load anything).
fn project_skills_on(wb: &Workbench) -> bool {
    let lc = super::launch_ctx(wb);
    lc.project_skills && lc.trusted && !lc.project_off
}

/// Does the chat's session offer a model option (`/model`)?
fn has_model_option(wb: &Workbench, id: &str) -> bool {
    let Some(sid) = wb.agent.conns.get(id).and_then(|c| c.session.clone()) else { return bridge_of(wb, id) == Some(BridgeKind::Claude) };
    wb.agent.rt(id).and_then(|rt| rt.session(&sid)).is_some_and(|s| s.config_options.iter().any(|o| o.id == "model" || o.category.as_deref() == Some("model")))
}

/// The Ferrum command `name` of the chat's agent, if it has one that can run now.
fn ferrum_command(wb: &Workbench, id: &str, name: &str) -> Option<cmd::FerrumCommand> {
    let c = cmd::ferrum_commands(bridge_of(wb, id)).iter().find(|c| c.name == name).copied()?;
    (c.run != Run::Picker || has_model_option(wb, id)).then_some(c)
}

/// Everything `/` can complete for the chat's agent.
pub fn suggestions(wb: &Workbench) -> Vec<Suggestion> {
    let id = crate::agent::chat::chat_agent(wb);
    let kind = bridge_of(wb, &id);
    let projects = project_skills_on(wb);
    let mut m: BTreeMap<String, Suggestion> = BTreeMap::new();
    let put = |m: &mut BTreeMap<String, Suggestion>, name: &str, description: &str, source: &'static str| {
        let Some(n) = cmd::sanitize_name(name) else { return };
        if cmd::hidden(kind, &n) {
            return;
        }
        let e = m.entry(n.clone()).or_insert_with(|| Suggestion { name: n, description: String::new(), source });
        if e.description.is_empty() {
            e.description = cmd::sanitize_text(description, 160);
        }
    };
    // the agent's own report for this chat first: it is what the agent will run
    for c in session_commands(wb, &id) {
        if c.project && !projects {
            continue;
        }
        put(&mut m, &c.name, &c.description, if c.skill { "skill" } else { "agent" });
    }
    // files that load with the current launch (before the agent runs, too)
    let agent = match kind {
        Some(BridgeKind::Codex) => Some(Agent::Codex),
        Some(BridgeKind::Claude) => Some(Agent::Claude),
        None => None,
    };
    if let (Some(agent), Some(inv)) = (agent, &wb.agent.custom.inv) {
        let ctx = super::launch_ctx(wb);
        for it in inv.items.iter().filter(|i| i.agent == agent && matches!(i.section, Section::Commands | Section::Skills)) {
            if ferrum_agent::customize::state_of(inv, it, &ctx) != State::Active {
                continue;
            }
            put(&mut m, &it.name, &it.description, if it.section == Section::Skills { "skill" } else { "agent" });
        }
    }
    // Ferrum's own: they replace an agent command of the same name
    for c in cmd::ferrum_commands(kind) {
        if ferrum_command(wb, &id, c.name).is_some() {
            m.insert(c.name.to_string(), Suggestion { name: c.name.to_string(), description: c.description.to_string(), source: "Ferrum" });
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
    // Ferrum's few commands first (a long list of skills never hides them), then names
    // that start with what was typed
    v.sort_by_key(|s| (!s.name.to_lowercase().starts_with(&q), s.source != "Ferrum", s.name.clone()));
    v.truncate(200);
    v
}

// ---------------------------------------------------------------- running Ferrum's commands

/// Ferrum commands waiting for their bridge's answer: (agent, request id, command).
#[derive(Default)]
pub struct Requests {
    pending: Vec<(String, i64, String)>,
    /// Cards shown (tests, dump-state).
    pub cards: u64,
    /// Ferrum commands run.
    pub runs: u64,
}

impl Requests {
    pub fn dump(&self) -> Value {
        json!({ "pending": self.pending.len(), "cards": self.cards, "runs": self.runs })
    }
}

/// `text` is a Ferrum command of `id`'s chat and the chat's session runs: run it now.
/// `false`: not one, or the agent is not running yet (the message then starts it, and
/// [`run_in_session`] runs it once the session is there).
pub fn run_now(wb: &mut Workbench, id: &str, text: &str) -> bool {
    let Some((name, _)) = cmd::parse(text) else { return false };
    let Some(c) = ferrum_command(wb, id, &name) else { return false };
    if c.run == Run::Prompt {
        return false;
    }
    let ready = wb.agent.conns.get(id).is_some_and(|c| c.ready && c.exited.is_none() && c.session.is_some());
    let Some(sid) = wb.agent.conns.get(id).and_then(|c| c.session.clone()).filter(|_| ready) else {
        // `/model` before the agent runs: nothing to choose from yet
        if c.run == Run::Picker {
            let name = wb.agent.display_name(id);
            crate::agent::push_extra(wb, id, crate::agent::Extra::Notice(format!("{name} offers its models once it runs in this chat: send a message first.")));
            return true;
        }
        return false;
    };
    run_in_session(wb, id, &sid, text)
}

/// Run the Ferrum command `text` in the session `sid` of `id` (`false`: not one).
pub fn run_in_session(wb: &mut Workbench, id: &str, sid: &str, text: &str) -> bool {
    let Some((name, rest)) = cmd::parse(text) else { return false };
    let Some(c) = ferrum_command(wb, id, &name) else { return false };
    match c.run {
        Run::Prompt => false,
        Run::Card => {
            let params = json!({ "sessionId": sid, "command": c.name });
            let Some(req) = crate::agent::with_rt(wb, id, |rt, _| rt.ext_request(cmd::COMMAND_METHOD, params)) else { return false };
            wb.agent.slash.pending.push((id.to_string(), req.0, c.name.to_string()));
            wb.agent.slash.runs += 1;
            wb.agent.chat_dirty = true;
            true
        }
        Run::Picker => {
            wb.agent.slash.runs += 1;
            set_model(wb, id, sid, &rest);
            true
        }
    }
}

/// `/model`: the chat's model picker; `/model <name>`: that model (its id or its name).
fn set_model(wb: &mut Workbench, id: &str, sid: &str, want: &str) {
    if want.is_empty() {
        crate::agent::chat::open_model_pick(wb);
        return;
    }
    let opt = wb.agent.rt(id).and_then(|rt| rt.session(sid)).and_then(|s| s.config_options.iter().find(|o| o.id == "model" || o.category.as_deref() == Some("model")).cloned());
    let Some(o) = opt else { return };
    let w = want.to_lowercase();
    match o.values.iter().find(|(v, n)| v.to_lowercase() == w || n.to_lowercase() == w) {
        Some((v, _)) => {
            let (oid, v) = (o.id.clone(), v.clone());
            crate::agent::with_rt(wb, id, |rt, _| rt.set_config_option(sid, &oid, &v));
        }
        None => {
            let names: Vec<String> = o.values.iter().map(|(v, _)| cmd::sanitize_text(v, 40)).collect();
            crate::agent::push_extra(wb, id, crate::agent::Extra::Notice(format!("No model `{}`. Models: {}.", cmd::sanitize_text(want, 60), names.join(", "))));
        }
    }
}

/// The answer of a Ferrum command (`true`: it was one).
pub fn ext_done(wb: &mut Workbench, id: &str, req: i64, result: &Result<Value, String>) -> bool {
    let Some(i) = wb.agent.slash.pending.iter().position(|(a, r, _)| a == id && *r == req) else { return false };
    let (_, _, name) = wb.agent.slash.pending.remove(i);
    match result {
        Ok(v) => {
            let card = cmd::Card::from_json(v);
            wb.agent.slash.cards += 1;
            crate::agent::push_extra(wb, id, crate::agent::Extra::Command(Box::new(card)));
        }
        Err(e) => crate::agent::push_extra(wb, id, crate::agent::Extra::Error(format!("/{name}: {}", cmd::sanitize_text(e, 400)))),
    }
    wb.agent.chat_dirty = true;
    true
}

// ---------------------------------------------------------------- the widget

/// State of the widget in the chat view.
#[derive(Default)]
pub struct Slash {
    pub selected: usize,
    /// Escape closed it for this text.
    pub dismissed: Option<String>,
    pub hits: Vec<(Rect, usize)>,
    pub shown: Vec<Suggestion>,
    /// The popup's box as last painted (`None` while it is not shown).
    pub rect: Option<Rect>,
}

impl Slash {
    /// Visible for this text.
    pub fn open(&self, text: &str) -> bool {
        !self.shown.is_empty() && self.dismissed.as_deref() != Some(text)
    }

    /// Paint above `anchor` (the input box); at most 8 rows.
    pub fn paint(&mut self, wb: &Workbench, scene: &mut Scene, cx: &mut Cx, anchor: Rect, text: &str) {
        self.hits.clear();
        self.rect = None;
        if self.dismissed.as_deref().is_some_and(|d| d != text) {
            // a new text: Escape's dismissal was for the old one
            self.dismissed = None;
        }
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
        // a layer of its own above everything painted so far, an opaque box: nothing of the
        // conversation behind it shows through
        scene.push_layer();
        crate::view_kit::popup_box(scene, th, &m, r, m.px(6.0), th.menu_bg, th.menu_border, 1);
        self.rect = Some(r);
        for (k, s) in self.shown.iter().enumerate().skip(first).take(n) {
            let y = r.y + m.px(2.0) + (k - first) as f32 * row;
            let rr = Rect::new(r.x + 1.0, y, r.w - 2.0, row);
            if k == self.selected {
                scene.fill_rect(rr, th.get("editorSuggestWidget.selectedBackground", th.list_active_bg));
            }
            let name = format!("/{}", s.name);
            let l = cx.text().shape(&name, FontId::UI, m.ui, if k == self.selected { th.list_active_fg } else { th.fg });
            scene.draw_text_line(&l, Point::new(rr.x + m.px(8.0), y), row);
            let tag = cx.text().shape(s.source, FontId::UI, m.ui_small, if s.source == "Ferrum" { th.link_fg } else { th.desc_fg });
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
        scene.pop_layer();
    }

    /// The text that accepting the selection gives.
    pub fn accept(&self) -> Option<String> {
        self.shown.get(self.selected).map(|s| format!("/{} ", s.name))
    }

    pub fn dump(&self) -> Value {
        let j = |r: Rect| json!([r.x, r.y, r.w, r.h]);
        json!({
            "items": self.shown.iter().map(|s| json!({"name": s.name, "description": s.description, "source": s.source})).collect::<Vec<_>>(),
            "selected": self.selected,
            "rect": self.rect.map(j),
            "rows": self.hits.iter().map(|(r, k)| json!({"rect": j(*r), "index": k})).collect::<Vec<_>>(),
        })
    }
}
