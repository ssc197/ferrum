//! Test runs: one connection, a bulk run, its progress and Cancel; dumped as
//! `/connections/tests`.

use crate::workbench::Workbench;
use serde_json::Value;

/// The test runs' state.
#[derive(Default)]
pub struct Tests {}

/// A run's progress (`Event::TestProgress`); `run` is the id of the command that started it.
pub fn on_progress(_wb: &mut Workbench, _run: u64, _done: usize, _total: usize, _failed: usize) {}

/// Register this part's commands (none yet).
pub fn register(_wb: &mut Workbench) {}

/// This part's dump-state: nothing yet.
pub fn dump(_wb: &Workbench) -> Value {
    Value::Null
}

/// The progress row of a running test: none yet.
pub fn progress_row(_wb: &Workbench) -> Option<super::tree::CRow> {
    None
}
