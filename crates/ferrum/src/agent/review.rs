//! The Review surface. See the module docs once implemented.

use ferrum_gfx::Cx;
use serde_json::{Value, json};

use crate::workbench::Workbench;

#[derive(Default)]
pub struct ReviewState {
    pub selected_turn: Option<ferrum_agent::activity::TurnId>,
    generation: u64,
}

impl ReviewState {
    pub fn invalidate(&mut self) {
        self.generation += 1;
    }
}

pub fn open_last(wb: &mut Workbench, cx: &mut Cx) {
    super::open_chat(wb, cx);
}

pub fn revert_turn_cmd(_wb: &mut Workbench, _cx: &mut Cx, _a: &Value) {}
pub fn keep_turn_cmd(_wb: &mut Workbench, _cx: &mut Cx, _a: &Value) {}
pub fn replay_cmd(_wb: &mut Workbench, _cx: &mut Cx, _a: &Value) {}

pub fn dump(wb: &Workbench) -> Value {
    json!({ "generation": wb.agent.review.generation })
}
