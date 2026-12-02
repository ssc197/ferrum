//! Row actions (delete, rename, copy reference, ...) and the per-folder switch.

use crate::workbench::Workbench;
use serde_json::Value;

/// `/connections/folder`: the folder's key, the templates turned on for it, and the switch's
/// state (always `enabled` until the switch exists).
pub fn dump_folder(wb: &Workbench) -> Value {
    let key = super::folder_key(wb);
    let on: Vec<String> = match (&key, wb.agent.custom.connections.snap.as_ref()) {
        (Some(k), Some(s)) => s.folders.0.get(k).map(|f| f.on.clone()).unwrap_or_default(),
        _ => Vec::new(),
    };
    serde_json::json!({"key": key, "on": on, "switch": "enabled"})
}

/// Register this part's commands (none yet).
pub fn register(_wb: &mut Workbench) {}

/// This part's dump-state: nothing yet.
pub fn dump(_wb: &Workbench) -> Value {
    Value::Null
}
