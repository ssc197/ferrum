//! Painting the template form and its hit targets.

use crate::workbench::Workbench;
use serde_json::Value;

/// The template form's view state.
#[derive(Default)]
pub struct FormView {}

/// Register this part's commands (none yet).
pub fn register(_wb: &mut Workbench) {}

/// This part's dump-state: nothing yet.
pub fn dump(_wb: &Workbench) -> Value {
    Value::Null
}
