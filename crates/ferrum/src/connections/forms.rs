//! The template form's model (add and edit a connection template); dumped as
//! `/connections/form`.

use crate::workbench::Workbench;
use serde_json::Value;

/// An open template form.
#[derive(Default)]
pub struct TemplateForm {}

/// Register this part's commands (none yet).
pub fn register(_wb: &mut Workbench) {}

/// This part's dump-state: nothing yet.
pub fn dump(_wb: &Workbench) -> Value {
    Value::Null
}
