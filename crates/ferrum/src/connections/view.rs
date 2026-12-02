//! Painting the Connections section in the Agent Customizations view.

use crate::workbench::Workbench;
use serde_json::Value;

/// Register this part's commands (none yet).
pub fn register(_wb: &mut Workbench) {}

/// This part's dump-state: nothing yet.
pub fn dump(_wb: &Workbench) -> Value {
    Value::Null
}
