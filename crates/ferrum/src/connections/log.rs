//! The call log: the selected row's last lines, Show Log, Clear Log; dumped as
//! `/connections/log`.

use crate::workbench::Workbench;
use serde_json::Value;

/// The log UI's state.
#[derive(Default)]
pub struct LogUi {}

/// The last log lines of the row `key` (shown under the selected row).
pub fn tail(_wb: &Workbench, _key: &str) -> Vec<String> {
    Vec::new()
}

/// The selected row changed (None: nothing selected).
pub fn selection_changed(_wb: &mut Workbench, _key: Option<&str>) {}

/// Register this part's commands (none yet).
pub fn register(_wb: &mut Workbench) {}

/// This part's dump-state: nothing yet.
pub fn dump(_wb: &Workbench) -> Value {
    Value::Null
}
