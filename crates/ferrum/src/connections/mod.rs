//! The Connections section of the Agent Customizations view: the UI
//! on top of `ferrum-connections`. Nothing here runs, reads or creates anything until the
//! section is first used.

use crate::workbench::Workbench;
use serde_json::{Value, json};

/// The section's state.
#[derive(Default)]
pub struct Conn {
    /// The section was used in this window (the vault opened, a file read).
    pub started: bool,
}

pub fn st(wb: &mut Workbench) -> &mut Conn {
    &mut wb.agent.custom.connections
}

/// The section's part of dump-state (`/connections`).
pub fn dump(wb: &Workbench) -> Value {
    json!({ "started": wb.agent.custom.connections.started })
}
