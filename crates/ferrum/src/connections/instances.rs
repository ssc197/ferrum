//! Adding an environment's keys and editing them (Replace Keys).

use crate::workbench::Workbench;
use ferrum_gfx::Cx;
use serde_json::Value;

/// Open the keys form of the instance `key` (a reference).
pub fn edit(_wb: &mut Workbench, _cx: &mut Cx, _key: &str) {}

/// Register this part's commands (none yet).
pub fn register(_wb: &mut Workbench) {}

/// This part's dump-state: nothing yet.
pub fn dump(_wb: &Workbench) -> Value {
    Value::Null
}
