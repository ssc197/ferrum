//! Review of a terminal chat by folder snapshot:
//! (the snapshot before the program starts, the list of what changed after it ended); until then
//! they do nothing.

use crate::workbench::Workbench;

/// The program of terminal chat `chat` was started (`termchat::spawn`).
pub fn started(wb: &mut Workbench, chat: &str) {
    let _ = (wb, chat);
}

/// The program of terminal chat `chat` ended: it exited, was stopped, or its session was lost.
pub fn ended(wb: &mut Workbench, chat: &str) {
    let _ = (wb, chat);
}
