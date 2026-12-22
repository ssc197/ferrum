//! The per-connection call log: `log/<template>.jsonl`, one
//! JSON object per call, newest last; 4 MiB per file, one older file kept
//! (`<template>.old.jsonl`). Method, path, status, time, size, who and why. Query values
//! are replaced by `…` (names kept) unless the template keeps them; never a body; never a
//! secret (every text in an entry is masked by the engine before it is written).

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// One call.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogEntry {
    /// UTC, `2026-12-01T14:32:07Z`.
    pub at: String,
    /// The reference: `loremapi/catalog/stage`.
    pub connection: String,
    pub method: String,
    /// Path and query as logged (query values elided, masked).
    pub path: String,
    pub status: Option<u16>,
    /// `ok`, or the error code (`denied`, `secret_in_request`, `timeout`, ...).
    pub outcome: String,
    pub ms: Option<u64>,
    pub bytes: Option<u64>,
    /// Matches the masker replaced in the response.
    #[serde(default)]
    pub masked: usize,
    pub who: String,
    pub why: String,
}

/// The log of what concerns the Vault terminals and no single key, beside the templates' own. No
/// template can have this name.
pub const TERMINALS: &str = "vault_terminals";

/// The default size of one log file.
pub const MAX_FILE_BYTES: u64 = 4 << 20;

/// The log directory.
#[derive(Clone, Debug)]
pub struct CallLog {
    dir: PathBuf,
    max_bytes: u64,
}

impl CallLog {
    pub fn new(dir: PathBuf) -> CallLog {
        CallLog { dir, max_bytes: MAX_FILE_BYTES }
    }
    /// A log whose files rotate at `max_bytes` (tests).
    pub fn with_max_bytes(dir: PathBuf, max_bytes: u64) -> CallLog {
        CallLog { dir, max_bytes }
    }
    pub fn dir(&self) -> &Path {
        &self.dir
    }
    /// The current file of a template.
    pub fn path(&self, template: &str) -> io::Result<PathBuf> {
        if !valid_template(template) && template != TERMINALS {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a template name"));
        }
        Ok(self.dir.join(format!("{template}.jsonl")))
    }

    fn old_path(&self, template: &str) -> io::Result<PathBuf> {
        self.path(template)?;
        Ok(self.dir.join(format!("{template}.old.jsonl")))
    }

    /// Append one entry; rotates first when the file would pass the size.
    pub fn append(&self, template: &str, e: &LogEntry) -> io::Result<()> {
        use std::io::Write;
        let path = self.path(template)?;
        // Only the log folder itself is made, never its parent (the vault folder): a vault
        // folder another Ferrum moved away must not come back. Then
        // the line is dropped.
        ferrum_platform::private::ensure_private_dir(&self.dir)?;
        let mut line = serde_json::to_vec(e).map_err(io::Error::other)?;
        line.push(b'\n');
        let mut file = match std::fs::symlink_metadata(&path) {
            Ok(m) if !m.is_file() => {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "the log is not a plain file"));
            }
            Ok(m) => {
                if m.len() + line.len() as u64 > self.max_bytes {
                    std::fs::rename(&path, self.old_path(template)?)?;
                    ferrum_platform::private::create_new_private(&path)?
                } else {
                    std::fs::OpenOptions::new().append(true).open(&path)?
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => ferrum_platform::private::create_new_private(&path)?,
            Err(err) => return Err(err),
        };
        file.write_all(&line)
    }

    /// The log directory is there and a plain directory (false: not there). A link (or
    /// anything else) in its place is refused, never followed: append refuses
    /// it the same way (`ensure_private_dir`).
    fn dir_here(&self) -> io::Result<bool> {
        match std::fs::symlink_metadata(&self.dir) {
            Ok(m) if m.is_dir() && !m.file_type().is_symlink() => Ok(true),
            Ok(_) => Err(io::Error::new(io::ErrorKind::InvalidInput, "the log folder is not a plain directory")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Every entry of a template, the older file first; unreadable lines are skipped.
    pub fn read(&self, template: &str) -> io::Result<Vec<LogEntry>> {
        let mut out = Vec::new();
        if !self.dir_here()? {
            self.path(template)?;
            return Ok(out);
        }
        for p in [self.old_path(template)?, self.path(template)?] {
            let text = match std::fs::read(&p) {
                Ok(t) => t,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            for line in text.split(|&b| b == b'\n') {
                if let Ok(e) = serde_json::from_slice::<LogEntry>(line) {
                    out.push(e);
                }
            }
        }
        Ok(out)
    }

    /// Clear Log: remove both files.
    pub fn clear(&self, template: &str) -> io::Result<()> {
        if !self.dir_here()? {
            self.path(template)?;
            return Ok(());
        }
        for p in [self.old_path(template)?, self.path(template)?] {
            match std::fs::remove_file(&p) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

/// `[a-z][a-z0-9-]{0,31}`: also what keeps a file name inside the directory.
fn valid_template(t: &str) -> bool {
    let b = t.as_bytes();
    !b.is_empty()
        && b.len() <= 32
        && b[0].is_ascii_lowercase()
        && b.iter().all(|&c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

/// The path for the log: the query's values replaced by `…` unless `keep_values`.
pub fn log_path(path_and_query: &str, keep_values: bool) -> String {
    let Some((path, query)) = path_and_query.split_once('?') else {
        return path_and_query.to_string();
    };
    if keep_values {
        return path_and_query.to_string();
    }
    let elided: Vec<String> = query
        .split('&')
        .map(|kv| match kv.split_once('=') {
            Some((k, _)) => format!("{k}=…"),
            None => kv.to_string(),
        })
        .collect();
    format!("{path}?{}", elided.join("&"))
}

fn size_text(n: u64) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1 << 20 {
        format!("{:.1} KiB", n as f64 / 1024.0)
    } else {
        format!("{:.1} MiB", n as f64 / (1 << 20) as f64)
    }
}

/// One entry as the log tab shows it.
pub fn format_line(e: &LogEntry) -> String {
    let at = e.at.trim_end_matches('Z').replacen('T', " ", 1);
    let mut parts = vec![at, e.connection.clone(), format!("{:<4}", e.method), e.path.clone()];
    parts.push(match e.status {
        Some(s) => s.to_string(),
        None => format!("{:<3}", "—"),
    });
    if e.outcome != "ok" {
        parts.push(e.outcome.clone());
    }
    if let Some(ms) = e.ms {
        parts.push(format!("{ms} ms"));
    }
    if let Some(b) = e.bytes {
        parts.push(size_text(b));
    }
    if e.masked > 0 {
        parts.push(format!("{} masked", e.masked));
    }
    let mut tail = e.who.clone();
    if !e.why.is_empty() {
        if !tail.is_empty() {
            tail.push_str(" · ");
        }
        tail.push_str(&e.why);
    }
    parts.push(tail);
    parts.join("  ")
}

/// Seconds since the Unix epoch as `YYYY-MM-DDTHH:MM:SSZ`.
pub fn format_utc(secs: u64) -> String {
    // Days to civil date (H. Hinnant's algorithm).
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// Now, as [`format_utc`].
pub fn now_utc() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    format_utc(secs)
}
