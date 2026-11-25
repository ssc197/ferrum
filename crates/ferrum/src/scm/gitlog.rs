//! The "Git" output channel (VS Code's Git output: the commands Ferrum's git sync ran and
//! what they printed). A bounded in-memory ring, filled only by network operations and their
//! errors; every line has had its URL credentials stripped before it arrives here
//! (`ferrum_workspace::git::net`), and is stripped again on the way in.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

const CAP: usize = 2000;

static LINES: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
static VERSION: AtomicU64 = AtomicU64::new(0);

/// Append lines (credentials stripped, timestamped like VS Code's log: `HH:MM:SS.mmm`).
pub fn append<I: IntoIterator<Item = String>>(lines: I) {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let ms = now.as_millis() % 86_400_000;
    let stamp = format!("{:02}:{:02}:{:02}.{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000);
    let Ok(mut l) = LINES.lock() else { return };
    for line in lines {
        let line = ferrum_workspace::git::net::strip_credentials(&line);
        if l.len() >= CAP {
            l.pop_front();
        }
        l.push_back(format!("{stamp} [info] {line}"));
    }
    VERSION.fetch_add(1, Ordering::Relaxed);
}

pub fn version() -> u64 {
    VERSION.load(Ordering::Relaxed)
}

pub fn len() -> usize {
    LINES.lock().map(|l| l.len()).unwrap_or(0)
}

pub fn lines(from: usize, to: usize) -> Vec<String> {
    LINES.lock().map(|l| l.iter().skip(from).take(to.saturating_sub(from)).cloned().collect()).unwrap_or_default()
}

/// The newest `n` lines (dump-state).
pub fn tail(n: usize) -> Vec<String> {
    let total = len();
    lines(total.saturating_sub(n), total)
}
