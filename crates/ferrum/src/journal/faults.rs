//! Test-only crash points (scripted mode: `cmd workbench.test.crashAt {"point": ...}` and
//! the `crash` step). A crash is [`ferrum_platform::private::hard_exit`] with
//! [`CRASH_EXIT`]: no destructor, no close record, no flush — what a kill leaves behind.
//!
//! Points: `save.beforeSavedRecord`, `save.afterSavedRecord` (durable, before the rename),
//! `save.afterRename` (before the UI hears of the save, so before any rotation),
//! `save.beforeCommit` (remote: the saved record is durable, the server has NOT renamed),
//! `journal.midBatch` (half of the next batch is written), `journal.beforeFsync`,
//! `journal.startBeforeFsync` (a new segment written, not yet fsynced),
//! `journal.rotateBeforeRemove` (rotation: successor durable, old one closed, not removed).
//! Faults that are not crashes: `journal.startError` (starting a segment fails),
//! `journal.writeError` (writing a batch fails).

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

/// Exit code of a simulated crash.
pub const CRASH_EXIT: i32 = 99;

static ANY: AtomicBool = AtomicBool::new(false);
static POINT: Mutex<Option<String>> = Mutex::new(None);

/// Arm `point` (None: disarm).
pub fn arm(point: Option<&str>) {
    let mut g = POINT.lock().unwrap_or_else(|e| e.into_inner());
    *g = point.map(str::to_string);
    ANY.store(g.is_some(), Ordering::SeqCst);
}

/// Is `point` armed? (One relaxed load when nothing is armed.)
pub fn armed(point: &str) -> bool {
    ANY.load(Ordering::Relaxed) && POINT.lock().unwrap_or_else(|e| e.into_inner()).as_deref() == Some(point)
}

/// Crash now if `point` is armed.
pub fn hit(point: &str) {
    if armed(point) {
        crash(point);
    }
}

/// Crash now.
pub fn crash(point: &str) -> ! {
    eprintln!("ferrum: simulated crash at {point}");
    ferrum_platform::private::hard_exit(CRASH_EXIT)
}
