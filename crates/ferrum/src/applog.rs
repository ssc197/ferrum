//! Application logger: writes to stderr and keeps a bounded in-memory ring that the
//! Output panel shows. No external logging crate needed.

use std::collections::VecDeque;
use std::io::Write as _;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

const RING_CAP: usize = 4000;

struct Ring {
    lines: VecDeque<String>,
}

static RING: Mutex<Ring> = Mutex::new(Ring {
    lines: VecDeque::new(),
});
static VERSION: AtomicU64 = AtomicU64::new(0);
static START: Mutex<Option<Instant>> = Mutex::new(None);

struct AppLogger {
    level: log::LevelFilter,
    stderr: bool,
}

impl log::Log for AppLogger {
    /// Fail closed by allowlist (`ferrum_platform::logfilter`): only Ferrum's own targets follow
    /// FERRUM_LOG; every other library (the noisy GPU, window and file-watch crates of before, the
    /// HTTP client that logs the bytes it sends, which hold a key, at TRACE) stays at Warn.
    fn enabled(&self, m: &log::Metadata) -> bool {
        ferrum_platform::logfilter::allowed(m.target(), m.level(), self.level)
    }

    fn log(&self, record: &log::Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let t = START
            .lock()
            .ok()
            .and_then(|s| *s)
            .map(|s| s.elapsed().as_secs_f64())
            .unwrap_or(0.0);
        let line = format!(
            "[{t:>8.3}] {:<5} {}: {}",
            record.level(),
            record.target(),
            record.args()
        );
        if self.stderr {
            let _ = writeln!(std::io::stderr(), "{line}");
        }
        if let Ok(mut r) = RING.lock() {
            if r.lines.len() >= RING_CAP {
                r.lines.pop_front();
            }
            r.lines.push_back(line);
            VERSION.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn flush(&self) {}
}

/// Install the logger. Level from `FERRUM_LOG` (error/warn/info/debug/trace), default info.
pub fn init(stderr: bool) {
    if let Ok(mut s) = START.lock() {
        *s = Some(Instant::now());
    }
    let level = match std::env::var("FERRUM_LOG").as_deref() {
        Ok("error") => log::LevelFilter::Error,
        Ok("warn") => log::LevelFilter::Warn,
        Ok("debug") => log::LevelFilter::Debug,
        Ok("trace") => log::LevelFilter::Trace,
        Ok("off") => log::LevelFilter::Off,
        _ => log::LevelFilter::Info,
    };
    let logger = Box::new(AppLogger { level, stderr });
    if log::set_boxed_logger(logger).is_ok() {
        log::set_max_level(log::LevelFilter::Trace);
    }
}

/// Time since the logger was installed (process start, in practice).
pub fn since_start() -> std::time::Duration {
    START.lock().ok().and_then(|s| *s).map(|s| s.elapsed()).unwrap_or_default()
}

/// Append `line` to the Output panel whatever the log level (output a user command asked
/// for, e.g. "Developer: Inspect Edit Attribution"); also logged at info level to stderr.
pub fn append(line: &str) {
    let t = since_start().as_secs_f64();
    if let Ok(mut r) = RING.lock() {
        if r.lines.len() >= RING_CAP {
            r.lines.pop_front();
        }
        r.lines.push_back(format!("[{t:>8.3}] INFO  {line}"));
        VERSION.fetch_add(1, Ordering::Relaxed);
    }
}

/// Bumped whenever a line is appended.
pub fn version() -> u64 {
    VERSION.load(Ordering::Relaxed)
}

/// Number of lines currently held.
pub fn len() -> usize {
    RING.lock().map(|r| r.lines.len()).unwrap_or(0)
}

/// Copy lines `range` (clamped) out of the ring.
pub fn lines(start: usize, end: usize) -> Vec<String> {
    match RING.lock() {
        Ok(r) => {
            let end = end.min(r.lines.len());
            let start = start.min(end);
            r.lines.range(start..end).cloned().collect()
        }
        Err(_) => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use log::Log as _;

    fn on(level: log::LevelFilter, target: &str, at: log::Level) -> bool {
        AppLogger { level, stderr: false }.enabled(&log::Metadata::builder().target(target).level(at).build())
    }

    /// A third-party library (here the HTTP client's
    /// protocol crate, which logs the bytes it sends at TRACE) never logs below Warn, whatever
    /// FERRUM_LOG says; Ferrum's own targets follow the level.
    #[test]
    fn third_party_targets_never_log_below_warn() {
        for t in ["ureq_proto::util", "ureq", "rustls::conn", "some_future_crate"] {
            for at in [log::Level::Trace, log::Level::Debug, log::Level::Info] {
                assert!(!on(log::LevelFilter::Trace, t, at), "{t} {at}");
            }
            assert!(on(log::LevelFilter::Trace, t, log::Level::Warn), "{t}");
            assert!(on(log::LevelFilter::Trace, t, log::Level::Error), "{t}");
        }
        assert!(on(log::LevelFilter::Trace, "ferrum_vault::service", log::Level::Trace));
        assert!(!on(log::LevelFilter::Info, "ferrum_vault::service", log::Level::Trace));
        assert!(on(log::LevelFilter::Info, "ferrum_vault::service", log::Level::Info));
        assert!(on(log::LevelFilter::Debug, "ferrum::vault", log::Level::Debug));
        assert!(on(log::LevelFilter::Debug, "lsp", log::Level::Debug), "the LSP trace target is Ferrum's");
        // a name that only starts like a workspace crate is not one
        assert!(!on(log::LevelFilter::Trace, "ferrumite", log::Level::Trace));
        assert!(!on(log::LevelFilter::Trace, "ferrum_vaultx::a", log::Level::Trace));
    }

    fn at(target: &str, level: log::Level) -> bool {
        let l = AppLogger { level: log::LevelFilter::Trace, stderr: false };
        log::Log::enabled(&l, &log::Metadata::builder().target(target).level(level).build())
    }

    /// Terminal agents: the terminal parser logs an unknown OSC with its
    /// payload at debug level; its targets are capped at Warn even under `FERRUM_LOG=trace`.
    #[test]
    fn terminal_parser_targets_are_capped_at_warn() {
        for t in ["vte", "vte::ansi", "alacritty_terminal", "alacritty_terminal::term"] {
            for level in [log::Level::Info, log::Level::Debug, log::Level::Trace] {
                assert!(!at(t, level), "{t} at {level}");
            }
            assert!(at(t, log::Level::Warn) && at(t, log::Level::Error), "{t}");
        }
        assert!(at("ferrum::agent", log::Level::Trace), "other targets keep the chosen level");
        // the canary: the parser's unhandled-OSC line never reaches the Output panel's ring
        let l = AppLogger { level: log::LevelFilter::Trace, stderr: false };
        log::Log::log(
            &l,
            &log::Record::builder()
                .target("vte::ansi")
                .level(log::Level::Debug)
                .args(format_args!("[unhandled osc_dispatch]: [['9'],['z','q','7']] zq7canary-screen"))
                .build(),
        );
        assert!(!lines(0, len()).iter().any(|x| x.contains("zq7canary-screen")));
    }
}
