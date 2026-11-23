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
/// Tests (`FERRUM_TEST_SYNC_MARKS=<folder>`): after every fsync of a journal file the writer
/// publishes the length that is DURABLE now (a small file named like the journal, replaced
/// atomically). The power-loss harness cuts journals only at or above it.
/// One `OnceLock` load when unset.
pub fn sync_mark(journal: &std::path::Path, file: &std::fs::File) {
    static DIR: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
    let Some(dir) = DIR.get_or_init(|| std::env::var_os("FERRUM_TEST_SYNC_MARKS").map(std::path::PathBuf::from)) else { return };
    let (Some(name), Ok(len)) = (journal.file_name(), file.metadata().map(|m| m.len())) else { return };
    let _ = std::fs::create_dir_all(dir);
    let tmp = dir.join(format!(".{}.tmp", name.to_string_lossy()));
    if std::fs::write(&tmp, len.to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, dir.join(name));
    }
}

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
