
use ferrum_agent::activity::TurnId;
use ferrum_gfx::Cx;
use serde_json::{Value, json};

use crate::workbench::Workbench;

#[derive(Default)]
pub struct InlineState {
    pub visible: bool,
    pub has_proposal: bool,
}

pub fn start(_wb: &mut Workbench, _cx: &mut Cx) {}
pub fn accept(_wb: &mut Workbench, _cx: &mut Cx) {}
pub fn discard(_wb: &mut Workbench, _cx: &mut Cx) {}
pub fn regenerate(_wb: &mut Workbench, _cx: &mut Cx) {}
pub fn poll(_wb: &mut Workbench, _cx: &mut Cx) {}
pub fn session_ready(_wb: &mut Workbench, _conn: &str, _session: &str) {}
pub fn failed(_wb: &mut Workbench, _conn: &str, _why: &str) {}
pub fn turn_ended(_wb: &mut Workbench, _conn: &str, _session: &str, _turn: TurnId, _error: Option<String>) {}

pub fn dump(wb: &Workbench) -> Value {
    json!({ "visible": wb.agent.inline.visible })
}
