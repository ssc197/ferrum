//! The Connections section's rows (templates, projects, environments) and the selection;
//! dumped as `/connections/tree`.

use crate::workbench::Workbench;
use serde_json::Value;

/// The tree's state.
#[derive(Default)]
pub struct Tree {
    /// The selected row's key (`template`, `template/project` or a reference).
    pub selected: Option<String>,
}

/// Register this part's commands (none yet).
pub fn register(_wb: &mut Workbench) {}

/// This part's dump-state: nothing yet.
pub fn dump(_wb: &Workbench) -> Value {
    Value::Null
}
