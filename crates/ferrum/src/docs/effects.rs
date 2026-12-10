//! The effects seam under the document store and the workbench's file operations:
//! the file system, and running work off the UI
//! thread. Production: the operating system and `std::thread` ([`Os`]). The model test
//! (`tests/lane_model.rs`): an in-memory file system and a queue of jobs the test runs in
//! any order ([`Sim`]) — so the test executes the REAL store and the REAL workbench code and
//! only the world below them is simulated.
//!
//! No decision lives here: an implementation performs single operations and nothing else.

use ferrum_platform::vfs::{Meta, Vfs};
use std::path::Path;
use std::sync::{Arc, Mutex};

/// Why a document's file could not be read.
#[derive(Debug)]
pub enum ReadFail {
    TooLarge(u64),
    NotFound,
    Other(String),
}

pub type Job = Box<dyn FnOnce() + Send>;

pub trait Effects: Send + Sync {
    /// The file system documents live on.
    fn fs(&self) -> &dyn Vfs;
    /// Run `job` off the UI thread (it ends by waking the UI thread itself). False: it could
    /// not be started (nothing will answer).
    fn spawn(&self, name: &'static str, job: Job) -> bool;
    /// Run `job`, a short file operation of a script executor (a rename, a delete), whose
    /// result comes back through a channel like a worker's: production runs it at once, on
    /// the calling thread (as before the seam); the simulation queues it like any job — so
    /// the model test also sees an operation that has STARTED but not finished.
    fn run_inline(&self, name: &'static str, job: Job) {
        let _ = name;
        job();
    }
    /// A document's bytes (regular files only, at most `max`), with the stat of the opened
    /// handle right before and right after the read.
    fn read_doc(&self, path: &Path, max: u64) -> Result<(Vec<u8>, Meta, Meta), ReadFail>;
}

/// The operating system.
pub struct Os;

impl Effects for Os {
    fn fs(&self) -> &dyn Vfs {
        &ferrum_platform::vfs::OsFs
    }
    fn spawn(&self, name: &'static str, job: Job) -> bool {
        std::thread::Builder::new().name(name.into()).spawn(job).is_ok()
    }
    fn read_doc(&self, path: &Path, max: u64) -> Result<(Vec<u8>, Meta, Meta), ReadFail> {
        use ferrum_workspace::safe_read::{ReadError, ReadPolicy, Symlinks, read_file_stamped};
        let policy = ReadPolicy { max_bytes: max, symlinks: Symlinks::Follow };
        match read_file_stamped(path, &policy) {
            Ok((b, before, after)) => Ok((b, Meta::of(&before), Meta::of(&after))),
            Err(ReadError::TooLarge { len, .. }) => Err(ReadFail::TooLarge(len)),
            Err(ReadError::NotFound) => Err(ReadFail::NotFound),
            Err(e) => Err(ReadFail::Other(e.to_string())),
        }
    }
}

/// The production effects.
pub fn os() -> Arc<dyn Effects> {
    static OS: std::sync::OnceLock<Arc<dyn Effects>> = std::sync::OnceLock::new();
    OS.get_or_init(|| Arc::new(Os)).clone()
}

/// Simulated effects: an in-memory file system; jobs are queued and run when the test says
/// so, in the order the test chooses (on the test's own thread).
pub struct Sim {
    pub fs: ferrum_platform::vfs::mem::MemFs,
    jobs: Mutex<Vec<(&'static str, Job)>>,
}

impl Default for Sim {
    fn default() -> Self {
        Sim::new()
    }
}

impl Sim {
    pub fn new() -> Sim {
        Sim { fs: ferrum_platform::vfs::mem::MemFs::new(), jobs: Mutex::new(Vec::new()) }
    }
    /// Jobs waiting to run (their names, oldest first).
    pub fn pending(&self) -> Vec<&'static str> {
        self.jobs.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|j| j.0).collect()
    }
    /// Take the `k`-th waiting job out (the caller runs it — without holding any lock).
    pub fn take(&self, k: usize) -> Option<(&'static str, Job)> {
        let mut g = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        (k < g.len()).then(|| g.remove(k))
    }
    /// Forget every waiting job (the "process" died).
    pub fn drop_jobs(&self) -> usize {
        let mut g = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        let n = g.len();
        g.clear();
        n
    }
}

impl Effects for Sim {
    fn fs(&self) -> &dyn Vfs {
        &self.fs
    }
    fn spawn(&self, name: &'static str, job: Job) -> bool {
        self.jobs.lock().unwrap_or_else(|e| e.into_inner()).push((name, job));
        true
    }
    fn run_inline(&self, name: &'static str, job: Job) {
        self.jobs.lock().unwrap_or_else(|e| e.into_inner()).push((name, job));
    }
    fn read_doc(&self, path: &Path, max: u64) -> Result<(Vec<u8>, Meta, Meta), ReadFail> {
        self.fs.read_stamped(path, max).map_err(|e| if e.kind() == std::io::ErrorKind::NotFound { ReadFail::NotFound } else { ReadFail::Other(e.to_string()) })
    }
}
