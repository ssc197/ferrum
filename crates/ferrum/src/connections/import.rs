//! Importing a key file: the source, the preview, Apply; dumped as `/connections/import`.

use crate::workbench::Workbench;
use ferrum_gfx::Cx;
use serde_json::Value;

/// The import UI's state.
#[derive(Default)]
pub struct ImportUi {}

/// Start an import (into this template, or ask which).
pub fn start(_wb: &mut Workbench, _cx: &mut Cx, _template: Option<&str>) {}

/// Register this part's commands (none yet).
pub fn register(_wb: &mut Workbench) {}

/// This part's dump-state: nothing yet.
pub fn dump(_wb: &Workbench) -> Value {
    Value::Null
}
