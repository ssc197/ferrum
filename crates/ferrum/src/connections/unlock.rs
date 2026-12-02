//! The vault prompts (set, unlock, change the passphrase, start a new vault) and their
//! state; dumped as `/connections/unlock`.

use crate::workbench::Workbench;
use serde_json::Value;

/// The unlock UI's state (prompts in flight, the test-only counters).
#[derive(Default)]
pub struct UnlockUi {}

/// Register this part's commands (none yet).
pub fn register(_wb: &mut Workbench) {}

/// This part's dump-state: nothing yet.
pub fn dump(_wb: &Workbench) -> Value {
    Value::Null
}

/// The vault banner rows: none yet.
pub fn banner(_wb: &Workbench) -> Vec<super::tree::CRow> {
    Vec::new()
}
