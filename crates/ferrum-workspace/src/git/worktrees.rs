//! Pure parsing for the agent-worktrees cleanup view: `git worktree list --porcelain [-z]`,
//! lock-reason pids, creator inference and build-cache directory names. No process, no I/O.

use std::path::{Component, Path, PathBuf};

use regex::Regex;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListEntry {
    pub path: PathBuf,
    pub head: Option<String>,
    /// Without `refs/heads/`.
    pub branch: Option<String>,
    pub bare: bool,
    pub detached: bool,
    /// The lock reason; `""` when none was given.
    pub locked: Option<String>,
    pub prunable: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Creator {
    Main,
    ClaudeCode,
    Codex,
    User,
}

/// Names of build-cache directories, in a fixed order.
pub const CACHE_DIR_NAMES: &[&str] = &[
    "target",
    "node_modules",
    ".venv",
    "venv",
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    ".tox",
    ".gradle",
    ".next",
    ".nuxt",
    ".turbo",
    ".parcel-cache",
    ".svelte-kit",
    ".dart_tool",
    ".angular",
    ".terraform",
    "build",
    "dist",
    "out",
    "coverage",
    ".cache",
];

pub fn is_cache_name(name: &str) -> bool {
    CACHE_DIR_NAMES.contains(&name)
}

/// `nul`: output of `--porcelain -z` (fields NUL-terminated, records end with an empty field);
/// else the newline format (records separated by a blank line; a quoted lock reason is unquoted).
pub fn parse_list(out: &[u8], nul: bool) -> Vec<ListEntry> {
    let sep = if nul { 0u8 } else { b'\n' };
    let mut entries = Vec::new();
    let mut cur: Option<ListEntry> = None;
    let mut fields: Vec<&[u8]> = out.split(|&b| b == sep).collect();
    // The final element after the last terminator is empty and carries no information.
    if fields.last().is_some_and(|f| f.is_empty()) {
        fields.pop();
    }
    for raw in fields {
        let raw = if !nul { raw.strip_suffix(b"\r").unwrap_or(raw) } else { raw };
        if raw.is_empty() {
            entries.extend(cur.take());
            continue;
        }
        let line = String::from_utf8_lossy(raw);
        let (key, val) = match line.split_once(' ') {
            Some((k, v)) => (k, Some(v)),
            None => (&*line, None),
        };
        let text = |v: Option<&str>| -> String {
            let v = v.unwrap_or("");
            if !nul && v.starts_with('"') { unquote(v).unwrap_or_else(|| v.to_string()) } else { v.to_string() }
        };
        if key == "worktree" {
            entries.extend(cur.take());
            cur = Some(ListEntry {
                path: PathBuf::from(text(val)),
                head: None,
                branch: None,
                bare: false,
                detached: false,
                locked: None,
                prunable: None,
            });
            continue;
        }
        let Some(e) = cur.as_mut() else { continue };
        match key {
            "HEAD" => e.head = val.map(str::to_string),
            "branch" => {
                e.branch = val.map(|v| v.strip_prefix("refs/heads/").unwrap_or(v).to_string());
            }
            "bare" => e.bare = true,
            "detached" => e.detached = true,
            "locked" => e.locked = Some(text(val)),
            "prunable" => e.prunable = Some(text(val)),
            _ => {}
        }
    }
    entries.extend(cur.take());
    entries
}

/// Undo git's C-style quoting (`"..."` with `\n`, `\t`, `\"`, `\\`, `\ooo` octal escapes).
fn unquote(s: &str) -> Option<String> {
    let inner = s.strip_prefix('"')?.strip_suffix('"')?;
    let b = inner.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'\\' {
            out.push(b[i]);
            i += 1;
            continue;
        }
        i += 1;
        let c = *b.get(i)?;
        i += 1;
        match c {
            b'n' => out.push(b'\n'),
            b't' => out.push(b'\t'),
            b'r' => out.push(b'\r'),
            b'a' => out.push(7),
            b'b' => out.push(8),
            b'f' => out.push(12),
            b'v' => out.push(11),
            b'"' | b'\\' => out.push(c),
            b'0'..=b'3' => {
                let mut v = (c - b'0') as u32;
                for _ in 0..2 {
                    let d = *b.get(i)?;
                    if !(b'0'..=b'7').contains(&d) {
                        return None;
                    }
                    v = v * 8 + (d - b'0') as u32;
                    i += 1;
                }
                out.push(v as u8);
            }
            _ => return None,
        }
    }
    Some(String::from_utf8_lossy(&out).into_owned())
}

/// The pid named in a lock reason: `pid 123`, `pid=123`, `pid:123`, `pid#123` (any case, spaces
/// allowed after the separator), else `(123)`, else a reason that is only digits. 0 and values
/// over u32 give None.
pub fn lock_pid(reason: &str) -> Option<u32> {
    use std::sync::OnceLock;
    static RES: OnceLock<(Regex, Regex)> = OnceLock::new();
    let (named, paren) = RES.get_or_init(|| {
        (
            Regex::new(r"(?i)\bpid(?:\s+|\s*[=:#]\s*)(\d+)").unwrap(),
            Regex::new(r"\((\d+)\)").unwrap(),
        )
    });
    let digits = named
        .captures(reason)
        .or_else(|| paren.captures(reason))
        .map(|c| c.get(1).unwrap().as_str())
        .or_else(|| {
            let t = reason.trim();
            (!t.is_empty() && t.bytes().all(|b| b.is_ascii_digit())).then_some(t)
        })?;
    digits.parse::<u32>().ok().filter(|&p| p != 0)
}

pub fn infer_creator(path: &Path, branch: Option<&str>, is_main: bool, codex_home: Option<&Path>) -> Creator {
    if is_main {
        return Creator::Main;
    }
    let comps: Vec<_> = path.components().filter_map(|c| match c {
        Component::Normal(n) => Some(n),
        _ => None,
    }).collect();
    if comps.windows(2).any(|w| w[0] == ".claude" && w[1] == "worktrees") {
        return Creator::ClaudeCode;
    }
    if let Some(h) = codex_home
        && ferrum_platform::paths::starts_with(path, &h.join("worktrees"))
    {
        return Creator::Codex;
    }
    match branch {
        Some(b) if b.starts_with("claude/") => Creator::ClaudeCode,
        Some(b) if b.starts_with("codex/") => Creator::Codex,
        _ => Creator::User,
    }
}

/// `$CODEX_HOME`, else `<home>/.codex`.
pub fn codex_home() -> Option<PathBuf> {
    match std::env::var_os("CODEX_HOME") {
        Some(v) if !v.is_empty() => Some(PathBuf::from(v)),
        _ => dirs::home_dir().map(|h| h.join(".codex")),
    }
}
