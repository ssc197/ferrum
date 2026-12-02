//! The agent-worktrees cleanup view's model: parsing `git worktree list --porcelain [-z]`,
//! lock-reason pids, creator inference and build-cache directory names (pure), and listing
//! and classifying the worktrees of a repository ([`scan`], blocking: run it on a worker).

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::UNIX_EPOCH;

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
            // From the raw bytes: a path that is not UTF-8 must still name the folder on disk.
            let raw_val = raw.get(b"worktree ".len()..).unwrap_or(b"");
            let bytes = if !nul && raw_val.starts_with(b"\"") { unquote_bytes(raw_val) } else { None };
            cur = Some(ListEntry {
                path: path_from_bytes(bytes.as_deref().unwrap_or(raw_val)),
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

/// A path from git's output bytes: lossless on Unix, UTF-8 (lossy) elsewhere.
fn path_from_bytes(b: &[u8]) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        PathBuf::from(std::ffi::OsStr::from_bytes(b))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(b).into_owned())
    }
}

/// Undo git's C-style quoting (`"..."` with `\n`, `\t`, `\"`, `\\`, `\ooo` octal escapes).
fn unquote(s: &str) -> Option<String> {
    unquote_bytes(s.as_bytes()).map(|b| String::from_utf8_lossy(&b).into_owned())
}

fn unquote_bytes(s: &[u8]) -> Option<Vec<u8>> {
    let b = s.strip_prefix(b"\"")?.strip_suffix(b"\"")?;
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
    Some(out)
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

// ---- Classification ----------------------------------------------------------------------

/// A row's badge. Precedence: Missing (and not locked) > InUse > NotChecked >
/// HasWork > Safe.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Badge {
    Safe,
    HasWork,
    InUse,
    NotChecked,
    Missing,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Lock {
    /// `""` when the lock gave no reason.
    pub reason: String,
    /// The pid the reason names ([`lock_pid`]).
    pub pid: Option<u32>,
    /// [`ferrum_platform::process::pid_alive`] of `pid`; None without a pid or when unknown.
    pub alive: Option<bool>,
}

impl Lock {
    /// The named pid is known to be gone. A lock without a pid, or whose pid's liveness cannot
    /// be read, is never stale.
    pub fn stale(&self) -> bool {
        self.alive == Some(false)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LostCommit {
    pub oid: String,
    pub subject: String,
    pub merge: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Change {
    /// "M", "A", "D", "R", "U", "??".
    pub code: String,
    /// Relative to the worktree, '/'-separated.
    pub path: String,
    pub len: Option<u64>,
    pub mtime_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Row {
    pub path: PathBuf,
    /// The folder name.
    pub name: String,
    pub head: Option<String>,
    pub branch: Option<String>,
    pub main: bool,
    pub protected: bool,
    /// Another listed worktree lies strictly inside this one.
    pub contains_worktree: bool,
    pub creator: Creator,
    pub badge: Badge,
    pub lock: Option<Lock>,
    /// Pids (other than this process) whose current directory is inside the worktree.
    pub holders: Vec<u32>,
    pub bases: Vec<String>,
    pub lost: Vec<LostCommit>,
    /// At most 200.
    pub changes: Vec<Change>,
    pub changes_more: usize,
    /// At most 50.
    pub ignored_other: Vec<String>,
    pub ignored_other_count: usize,
    /// Max mtime (ms) of the worktree's git `index` and `logs/HEAD`: the sizing cache's stamp
    pub stamp_ms: Option<u64>,
    pub last_activity_ms: Option<u64>,
    pub note: Option<String>,
    pub git_dir: Option<PathBuf>,
}

/// What a scan needs from the window.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Context {
    /// The workspace is trusted (Restricted Mode off).
    pub trusted: bool,
    /// The window's folder(s): a worktree equal to one, or containing one, is protected.
    pub protect: Vec<PathBuf>,
    pub codex_home: Option<PathBuf>,
}

pub const NOTE_NO_BASE: &str = "no upstream or main branch to compare with";
pub const NOTE_STALE_LOCK: &str = "stale lock";
pub const NOTE_FOLDER_MISSING: &str = "folder missing";

/// Bound on the `/proc` entries examined per worktree for holders.
const HOLDER_PID_LIMIT: usize = 4096;

fn git_read(cwd: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let a: Vec<OsString> = args.iter().map(|s| super::os(s)).collect();
    // Untrusted and without hooks: listing and ref reads run no repository program.
    super::exec(cwd, &a, super::Mode::AUTO)
}

/// `git worktree list --porcelain -z` (falls back to the newline format when git rejects `-z`).
pub fn list(repo: &Path) -> Result<Vec<ListEntry>, String> {
    match git_read(repo, &["worktree", "list", "--porcelain", "-z"]) {
        Ok(out) => Ok(parse_list(&out, true)),
        // git < 2.36 has no `-z`; any other failure repeats itself below and is reported.
        Err(_) => git_read(repo, &["worktree", "list", "--porcelain"]).map(|out| parse_list(&out, false)),
    }
}

/// Upstream of `branch` (if any), then the default branch (origin/HEAD's target, else `main`, else `master`)
/// as local and remote-tracking refs that exist.
pub fn bases(repo: &Path, branch: Option<&str>) -> Vec<String> {
    try_bases(repo, branch).unwrap_or_default()
}

/// [`bases`], with git's error. Names are short (`main`, `origin/main`) unless the short name
/// could resolve to another ref (a local branch named `origin/main`, a tag), then the full refname.
fn try_bases(repo: &Path, branch: Option<&str>) -> Result<Vec<String>, String> {
    let out = git_read(
        repo,
        &["for-each-ref", "--format=%(refname)%00%(upstream)%00%(symref)", "refs/heads", "refs/remotes", "refs/tags"],
    )?;
    let text = String::from_utf8_lossy(&out);
    let mut refs: Vec<(&str, &str, &str)> = Vec::new();
    for line in text.lines() {
        let mut f = line.split('\0');
        let (Some(name), up, sym) = (f.next(), f.next().unwrap_or(""), f.next().unwrap_or("")) else { continue };
        refs.push((name, up, sym));
    }
    let exists = |full: &str| refs.iter().any(|(n, _, sym)| *n == full && sym.is_empty());
    let mut full: Vec<String> = Vec::new();
    let push = |r: String, full: &mut Vec<String>| {
        if exists(&r) && !full.contains(&r) {
            full.push(r);
        }
    };
    if let Some(b) = branch
        && let Some((_, up, _)) = refs.iter().find(|(n, _, _)| n.strip_prefix("refs/heads/") == Some(b))
        && !up.is_empty()
    {
        push(up.to_string(), &mut full);
    }
    let origin_head = refs
        .iter()
        .find(|(n, _, _)| *n == "refs/remotes/origin/HEAD")
        .and_then(|(_, _, sym)| sym.strip_prefix("refs/remotes/origin/"))
        .filter(|d| !d.is_empty());
    let has = |d: &str| exists(&format!("refs/heads/{d}")) || exists(&format!("refs/remotes/origin/{d}"));
    let default = origin_head.or_else(|| ["main", "master"].into_iter().find(|d| has(d)));
    if let Some(d) = default {
        push(format!("refs/heads/{d}"), &mut full);
        push(format!("refs/remotes/origin/{d}"), &mut full);
    }
    let names: Vec<&str> = refs.iter().map(|(n, _, _)| *n).collect();
    Ok(full.iter().map(|r| short_ref(r, &names)).collect())
}

/// `refs/heads/x` → `x`, `refs/remotes/o/x` → `o/x`, unless that short name is also the short
/// name of another listed ref or names a ref directly (`refs/<short>` , `<short>` itself).
fn short_ref(full: &str, names: &[&str]) -> String {
    let short_of = |r: &str| -> Option<String> {
        ["refs/heads/", "refs/remotes/", "refs/tags/"].iter().find_map(|p| r.strip_prefix(p)).map(str::to_string)
    };
    let Some(short) = short_of(full) else { return full.to_string() };
    let clash = names.iter().any(|n| {
        *n != full && (short_of(n).as_deref() == Some(short.as_str()) || *n == format!("refs/{short}") || *n == short)
    });
    if clash { full.to_string() } else { short }
}

fn canon_or_raw(p: &Path) -> PathBuf {
    ferrum_platform::paths::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

/// The protection rule: true iff `is_main`, or `path` equals a `protect` entry, or contains one.
/// A path strictly inside a `protect` entry is NOT protected.
pub fn is_protected(path: &Path, is_main: bool, protect: &[PathBuf]) -> bool {
    if is_main {
        return true;
    }
    // Compared both as spelled and after canonicalisation; either one matching protects (a
    // false "protected" only hides a delete action, a false "not protected" could lose work).
    let pc = canon_or_raw(path);
    protect.iter().any(|f| {
        let fc = canon_or_raw(f);
        [(path, f.as_path()), (pc.as_path(), fc.as_path())].iter().any(|(p, f)| ferrum_platform::paths::starts_with(f, p))
    })
}

/// `other` lies strictly inside `path` (as spelled or canonicalised).
fn strictly_inside(other: &Path, path: &Path) -> bool {
    let (oc, pc) = (canon_or_raw(other), canon_or_raw(path));
    [(other, path), (oc.as_path(), pc.as_path())]
        .iter()
        .any(|(o, p)| ferrum_platform::paths::starts_with(o, p) && !ferrum_platform::paths::eq(o, p))
}

/// The worktree's git directory, from its `.git` (a directory for the main worktree, a
/// `gitdir: <path>` file for a linked one). None when the folder or the file is gone.
fn git_dir_of(path: &Path) -> Option<PathBuf> {
    let dot = path.join(".git");
    let md = std::fs::symlink_metadata(&dot).ok()?;
    if md.is_dir() {
        return Some(dot);
    }
    let text = std::fs::read_to_string(&dot).ok()?;
    let rel = text.lines().next()?.strip_prefix("gitdir:")?.trim();
    (!rel.is_empty()).then(|| path.join(rel))
}

fn mtime_ms(p: &Path) -> Option<u64> {
    let m = std::fs::metadata(p).ok()?.modified().ok()?;
    m.duration_since(UNIX_EPOCH).ok().map(|d| d.as_millis() as u64)
}

/// The folder is gone: `Ok(true)` not found (or not a directory), `Ok(false)` present,
/// `Err` when it cannot be told (e.g. permission denied).
fn folder_gone(path: &Path) -> Result<bool, String> {
    match std::fs::metadata(path) {
        Ok(m) => Ok(!m.is_dir()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(format!("cannot read the folder: {e}")),
    }
}

/// Classify one listed worktree (`all` = the whole listing, for `contains_worktree`).
/// This fills identity, protection, creator, lock, holders, bases and stamps, and the
/// Missing / InUse / NotChecked badges; any other row is Safe here (commits and changes are
/// judged on top of this).
pub fn classify(entry: &ListEntry, is_main: bool, all: &[ListEntry], cx: &Context) -> Row {
    let path = entry.path.clone();
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string());
    let lock = entry.locked.as_ref().map(|reason| {
        let pid = lock_pid(reason);
        Lock { reason: reason.clone(), pid, alive: pid.and_then(ferrum_platform::process::pid_alive) }
    });
    let gone = folder_gone(&path);
    let present = matches!(gone, Ok(false));
    let missing = entry.prunable.is_some() || matches!(gone, Ok(true));

    // An empty result is "no evidence" only (no /proc, unreadable entries, a folder that
    // cannot be canonicalised): it never proves that nothing holds the folder. Only a
    // non-empty result is used, to mark the row In use.
    let me = std::process::id();
    let holders: Vec<u32> = if present {
        ferrum_platform::process::pids_with_cwd_under(&path, HOLDER_PID_LIMIT).into_iter().filter(|&p| p != me).collect()
    } else {
        Vec::new()
    };

    let git_dir = if present { git_dir_of(&path) } else { None };
    let stamp_ms =
        git_dir.as_ref().and_then(|g| [g.join("index"), g.join("logs").join("HEAD")].iter().filter_map(|p| mtime_ms(p)).max());

    let mut git_error: Option<String> = gone.err();
    let bases = if present && !entry.bare {
        match try_bases(&path, entry.branch.as_deref()) {
            Ok(b) => b,
            Err(e) => {
                git_error.get_or_insert(e);
                Vec::new()
            }
        }
    } else {
        Vec::new()
    };

    let (badge, note) = if missing && lock.is_none() {
        (Badge::Missing, None)
    } else if let Some(l) = &lock {
        let note = if missing {
            NOTE_FOLDER_MISSING.to_string()
        } else if l.stale() {
            NOTE_STALE_LOCK.to_string()
        } else if l.reason.is_empty() {
            "locked".to_string()
        } else {
            format!("locked: {}", l.reason)
        };
        (Badge::InUse, Some(note))
    } else if !holders.is_empty() {
        (Badge::InUse, None)
    } else if let Some(e) = git_error {
        (Badge::NotChecked, Some(e))
    } else if bases.is_empty() {
        (Badge::NotChecked, Some(NOTE_NO_BASE.to_string()))
    } else {
        (Badge::Safe, None)
    };

    Row {
        name,
        head: entry.head.clone(),
        branch: entry.branch.clone(),
        main: is_main,
        protected: is_protected(&path, is_main || entry.bare, &cx.protect),
        contains_worktree: all.iter().any(|o| strictly_inside(&o.path, &path)),
        creator: infer_creator(&path, entry.branch.as_deref(), is_main, cx.codex_home.as_deref()),
        badge,
        lock,
        holders,
        bases,
        lost: Vec::new(),
        changes: Vec::new(),
        changes_more: 0,
        ignored_other: Vec::new(),
        ignored_other_count: 0,
        stamp_ms,
        last_activity_ms: stamp_ms,
        note,
        git_dir,
        path,
    }
}

/// Blocking: list the worktrees of `repo` (any of its worktrees) and classify each; the first
/// row is the main worktree. Listing is never cancelled; a failed listing is an error.
pub fn scan(repo: &Path, cx: &Context, cancel: &AtomicBool) -> Result<Vec<Row>, String> {
    let _ = cancel;
    let all = list(repo)?;
    Ok(all.iter().enumerate().map(|(i, e)| classify(e, i == 0, &all, cx)).collect())
}
