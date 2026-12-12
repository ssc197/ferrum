//! Ferrum workspace model (headless): file tree, fs watcher, file finder,
//! project search, git integration, settings and persisted UI state.
//!
//! Every background component takes a [`Waker`], pushes results onto a channel
//! and calls the waker; the UI thread drains with `poll()`-style methods.

// The built-in settings defaults are one `json!` literal.
#![recursion_limit = "256"]

use std::sync::Arc;

pub mod disk_usage;
pub mod finder;
pub mod fsops;
pub mod git;
pub mod safe_read;
pub mod search;
pub mod settings;
pub mod settings_schema;
pub mod state;
pub mod tree;
pub mod util;
pub mod watcher;

/// Called from background threads after they enqueue a message.
pub type Waker = Arc<dyn Fn() + Send + Sync>;

pub use finder::{FileFinder, Match};
pub use git::{GitService, GitStatus, GitStatusKind, Hunk, HunkKind, UntrackedPolicy, diff_hunks};
pub use search::{FileMatches, FileStamp, LineMatch, Search, SearchHandle, SearchQuery};
pub use settings::Settings;
pub use state::{AppState, StateStore};
pub use tree::{EntryId, EntryKind, FileTree, Row};
pub use watcher::{FsEvent, FsEventKind, Watcher};

#[cfg(test)]
pub(crate) mod testutil {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    /// Polls `f` until it returns true or `secs` elapse.
    pub fn wait_until(secs: u64, mut f: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(secs);
        loop {
            if f() {
                return true;
            }
            if Instant::now() > deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    pub fn counting_waker() -> (crate::Waker, Arc<AtomicUsize>) {
        let n = Arc::new(AtomicUsize::new(0));
        let n2 = n.clone();
        (
            Arc::new(move || {
                n2.fetch_add(1, Ordering::SeqCst);
            }),
            n,
        )
    }

    pub fn noop_waker() -> crate::Waker {
        Arc::new(|| {})
    }
}
