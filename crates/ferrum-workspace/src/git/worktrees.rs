//! The agent-worktrees cleanup view's model: parsing `git worktree list --porcelain [-z]`,
//! lock-reason pids, creator inference and build-cache directory names (pure), and listing
//! and classifying the worktrees of a repository ([`scan`], blocking: run it on a worker).

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::UNIX_EPOCH;

use regex::Regex;
use serde::{Deserialize, Serialize};

pub mod actions;
pub mod ops;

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

/// Cache names that are also ordinary source folder names: a directory with one of these
/// names is a cache only when git reports it ignored; untracked and not ignored, it is work.
pub const AMBIGUOUS_CACHE_NAMES: &[&str] = &["build", "out", "dist", "coverage"];

pub fn is_ambiguous_cache_name(name: &str) -> bool {
    AMBIGUOUS_CACHE_NAMES.contains(&name)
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
pub const NOTE_CANCELLED: &str = "cancelled";
pub const NOTE_NOT_A_WORKTREE: &str = "not a worktree any more (.git file missing)";
pub const NOTE_SUBMODULES: &str = "submodules not checked in Restricted Mode";
/// A trusted worktree with submodules: `git worktree remove --force` deletes the submodules'
/// repositories (`<git_dir>/modules`) with commits that may exist nowhere else.
pub const NOTE_SUBMODULES_UNCHECKED: &str = "submodules not checked";
pub const NOTE_PARTIAL_CLONE: &str = "partial clone not checked";
pub const NOTE_NO_HEAD: &str = "no HEAD commit to compare";
/// A row of a light scan ([`scan_light`]) that no full scan has judged yet.
pub const NOTE_NOT_JUDGED: &str = "not checked yet";
/// The start of a Missing row's note when its commits could not be compared (Prune refuses).
pub const NOTE_PRUNE_UNCHECKED: &str = "its commits could not be checked";

/// Why Prune Stale Entries must not forget `row` (None: it may): a Missing row with commits
/// that only its HEAD or HEAD reflog reaches (prune deletes both), or one whose commits could
/// not be compared. Other rows are not pruned.
pub fn prune_blocker(row: &Row) -> Option<String> {
    if row.badge != Badge::Missing || row.main {
        return None;
    }
    if row.note.as_deref() == Some(NOTE_NOT_JUDGED) {
        return Some(format!("'{}' is not checked yet (Refresh Worktrees)", row.name));
    }
    let n = row.lost.len();
    if n > 0 {
        let what = if n == 1 { "1 commit".to_string() } else { format!("{n} commits") };
        return Some(format!("'{}' has {what} not in its branch, the upstream or main", row.name));
    }
    row.note
        .as_deref()
        .is_some_and(|t| t.contains(NOTE_PRUNE_UNCHECKED))
        .then(|| format!("the commits of '{}' could not be checked", row.name))
}

/// The admin directory (`<common git dir>/worktrees/<id>`) of the linked worktree at `path`:
/// the one whose `gitdir` file names `<path>/.git`. `main` is the first listed entry.
fn admin_dir_of(main: &ListEntry, path: &Path) -> Option<PathBuf> {
    let common = if main.bare { main.path.clone() } else { git_dir_of(&main.path)? };
    let entries = std::fs::read_dir(common.join("worktrees")).ok()?;
    for e in entries.flatten() {
        let admin = e.path();
        let Ok(text) = std::fs::read_to_string(admin.join("gitdir")) else { continue };
        let named = PathBuf::from(text.trim_end_matches(['\n', '\r']));
        // `worktree.useRelativePaths`: relative to the admin directory.
        let named = if named.is_absolute() { named } else { lexical(&admin.join(named)) };
        if named.parent().is_some_and(|p| ferrum_platform::paths::eq(p, path)) {
            return Some(admin);
        }
    }
    None
}

/// `p` with `.` and `..` resolved lexically (the folder may not exist).
fn lexical(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c.as_os_str()),
        }
    }
    out
}

/// The commits that forgetting a Missing worktree would lose: those of its listed head and of
/// its HEAD reflog (`<admin>/logs/HEAD`) that no base has, run in `repo` (no folder needed).
/// The row's branch counts as a base, since prune keeps the branch. Never Ok without a
/// comparison: no base, no head with a reflog, a partial clone on old git all fail.
fn judge_missing(
    repo: &Path,
    admin: &Path,
    entry: &ListEntry,
    lazy_fetch_off: bool,
    cancel: &AtomicBool,
) -> Result<Vec<LostCommit>, Stop> {
    check(cancel)?;
    if !lazy_fetch_off && is_promisor(repo).map_err(Stop::Failed)? {
        return Err(Stop::Failed(NOTE_PARTIAL_CLONE.to_string()));
    }
    let mut full: Vec<String> = try_bases(repo, entry.branch.as_deref()).map_err(Stop::Failed)?.into_iter().map(|b| b.full).collect();
    if let Some(b) = entry.branch.as_deref() {
        let r = format!("refs/heads/{b}");
        // An error reads as "no such branch": one base less only finds more commits lost.
        if git_read(repo, &["rev-parse", "--verify", "--quiet", &format!("{r}^{{commit}}")]).is_ok() && !full.contains(&r) {
            full.push(r);
        }
    }
    let bases: Vec<&str> = full.iter().map(String::as_str).collect();
    match entry.head.as_deref() {
        Some(h) => {
            if !is_oid(h) {
                return Err(Stop::Failed(format!("unexpected HEAD: {h}")));
            }
            if bases.is_empty() {
                return Err(Stop::Failed(NOTE_NO_BASE.to_string()));
            }
            lost_commits(repo, admin, h, &bases, cancel)
        }
        None if reflog_oids(admin).map_err(Stop::Failed)?.is_empty() => Ok(Vec::new()),
        None => Err(Stop::Failed(NOTE_NO_HEAD.to_string())),
    }
}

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
    try_bases(repo, branch).unwrap_or_default().into_iter().map(|b| b.display).collect()
}

/// A base: the full refname git is given, and the name shown.
struct Base {
    /// `refs/heads/main`, `refs/remotes/origin/main`: what `git cherry` / `git rev-list` get,
    /// so no other ref (`$GIT_DIR/<short>`, a tag) can stand in for it.
    full: String,
    /// Short (`main`, `origin/main`) unless the short name could resolve to another ref (a
    /// local branch named `origin/main`, a tag), then the full refname. Display only.
    display: String,
}

/// `git for-each-ref` over branches, remote-tracking refs and tags: (refname, upstream, symref).
fn ref_listing(repo: &Path) -> Result<String, String> {
    let out = git_read(
        repo,
        &["for-each-ref", "--format=%(refname)%00%(upstream)%00%(symref)", "refs/heads", "refs/remotes", "refs/tags"],
    )?;
    Ok(String::from_utf8_lossy(&out).into_owned())
}

fn ref_rows(text: &str) -> Vec<(&str, &str, &str)> {
    let mut refs: Vec<(&str, &str, &str)> = Vec::new();
    for line in text.lines() {
        let mut f = line.split('\0');
        let (Some(name), up, sym) = (f.next(), f.next().unwrap_or(""), f.next().unwrap_or("")) else { continue };
        refs.push((name, up, sym));
    }
    refs
}

/// The default branch's name: origin/HEAD's target, else `main`, else `master` (local or
/// remote-tracking, whichever exists).
fn default_of<'a>(refs: &[(&'a str, &'a str, &'a str)]) -> Option<&'a str> {
    let exists = |full: &str| refs.iter().any(|(n, _, sym)| *n == full && sym.is_empty());
    let origin_head = refs
        .iter()
        .find(|(n, _, _)| *n == "refs/remotes/origin/HEAD")
        .and_then(|(_, _, sym)| sym.strip_prefix("refs/remotes/origin/"))
        .filter(|d| !d.is_empty());
    let has = |d: &str| exists(&format!("refs/heads/{d}")) || exists(&format!("refs/remotes/origin/{d}"));
    origin_head.or_else(|| ["main", "master"].into_iter().find(|d| has(d)))
}

/// The repository's default branch name ([`default_of`]), with git's error.
fn default_branch(repo: &Path) -> Result<Option<String>, String> {
    let text = ref_listing(repo)?;
    Ok(default_of(&ref_rows(&text)).map(str::to_string))
}

/// [`bases`], with git's error.
fn try_bases(repo: &Path, branch: Option<&str>) -> Result<Vec<Base>, String> {
    let text = ref_listing(repo)?;
    let refs = ref_rows(&text);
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
    if let Some(d) = default_of(&refs) {
        push(format!("refs/heads/{d}"), &mut full);
        push(format!("refs/remotes/origin/{d}"), &mut full);
    }
    let names: Vec<&str> = refs.iter().map(|(n, _, _)| *n).collect();
    Ok(full.into_iter().map(|r| Base { display: short_ref(&r, &names), full: r }).collect())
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

/// At most this many changes are kept in a row ([`Row::changes`]); the rest are counted.
const CHANGES_LIMIT: usize = 200;
/// At most this many ignored non-cache paths are kept in a row ([`Row::ignored_other`]).
const IGNORED_LIMIT: usize = 50;
/// Oids per `git log --no-walk` call (keeps the command line short on every platform).
const LOG_CHUNK: usize = 200;

impl Row {
    /// FNV-1a 64 over head, each lost oid, each change's code, path, len and mtime_ms,
    /// changes_more, each ignored non-cache path and their count (a `.env` that appears after
    /// the check changes it). Actions compare it with the digest of the row the user saw.
    pub fn digest(&self) -> u64 {
        let mut h = Fnv(0xcbf2_9ce4_8422_2325);
        h.opt_str(self.head.as_deref());
        h.u64(self.lost.len() as u64);
        for l in &self.lost {
            h.str(&l.oid);
        }
        h.u64(self.changes.len() as u64);
        for c in &self.changes {
            h.str(&c.code);
            h.str(&c.path);
            h.opt_u64(c.len);
            h.opt_u64(c.mtime_ms);
        }
        h.u64(self.changes_more as u64);
        h.u64(self.ignored_other.len() as u64);
        for p in &self.ignored_other {
            h.str(p);
        }
        h.u64(self.ignored_other_count as u64);
        h.0
    }
}

/// FNV-1a 64; every field is length- or tag-prefixed so that no two rows share an encoding.
struct Fnv(u64);

impl Fnv {
    fn bytes(&mut self, b: &[u8]) {
        for &x in b {
            self.0 ^= x as u64;
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    fn u64(&mut self, v: u64) {
        self.bytes(&v.to_le_bytes());
    }
    fn str(&mut self, s: &str) {
        self.u64(s.len() as u64);
        self.bytes(s.as_bytes());
    }
    fn opt_str(&mut self, s: Option<&str>) {
        match s {
            None => self.bytes(&[0]),
            Some(s) => {
                self.bytes(&[1]);
                self.str(s);
            }
        }
    }
    fn opt_u64(&mut self, v: Option<u64>) {
        match v {
            None => self.bytes(&[0]),
            Some(v) => {
                self.bytes(&[1]);
                self.u64(v);
            }
        }
    }
}

/// Why judging a row's commits and changes stopped.
enum Stop {
    Cancelled,
    Failed(String),
}

/// What [`judge`] found.
#[derive(Default)]
struct Work {
    lost: Vec<LostCommit>,
    changes: Vec<Change>,
    changes_more: usize,
    ignored_other: Vec<String>,
    ignored_other_count: usize,
}

fn check(cancel: &AtomicBool) -> Result<(), Stop> {
    if cancel.load(Ordering::Relaxed) { Err(Stop::Cancelled) } else { Ok(()) }
}

fn is_oid(s: &str) -> bool {
    (40..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Commits of `head` that no base has: the `+` lines of `git cherry <b> <head>` for
/// EVERY base, plus every merge commit of `git rev-list --merges <head> --not <bases>`
/// (merges are not judged by patch id). Bases are full refnames.
fn lost_commits(
    dir: &Path,
    git_dir: &Path,
    head: &str,
    bases: &[&str],
    cancel: &AtomicBool,
) -> Result<Vec<LostCommit>, Stop> {
    let mut lost: Vec<(String, bool)> = cherry_plus(dir, head, bases, cancel)?.into_iter().map(|o| (o, false)).collect();
    check(cancel)?;
    let mut args = vec!["rev-list", "--merges", head, "--not"];
    args.extend_from_slice(bases);
    let out = git_read(dir, &args).map_err(Stop::Failed)?;
    mark(&mut lost, oids(&out), true);
    reflog_lost(dir, git_dir, head, bases, &mut lost, cancel)?;
    if let Some((bad, _)) = lost.iter().find(|(o, _)| !is_oid(o)) {
        return Err(Stop::Failed(format!("unexpected git output: {bad}")));
    }
    let mut subjects: Vec<(String, String)> = Vec::new();
    for chunk in lost.chunks(LOG_CHUNK) {
        check(cancel)?;
        // `--no-show-signature`: a repository's `log.showSignature` would run its gpg program.
        let mut args = vec!["log", "--no-walk", "--no-show-signature", "--format=%H%x00%s"];
        args.extend(chunk.iter().map(|(o, _)| o.as_str()));
        let out = git_read(dir, &args).map_err(Stop::Failed)?;
        for line in String::from_utf8_lossy(&out).lines() {
            if let Some((o, subj)) = line.split_once('\0') {
                subjects.push((o.to_string(), subj.to_string()));
            }
        }
    }
    Ok(lost
        .into_iter()
        .map(|(oid, merge)| {
            let subject = subjects.iter().find(|(o, _)| *o == oid).map(|(_, s)| s.clone()).unwrap_or_default();
            LostCommit { oid, subject, merge }
        })
        .collect())
}

/// The `+` oids of `git cherry <b> <tip>` for EVERY base `b`, in the first base's order.
fn cherry_plus(dir: &Path, tip: &str, bases: &[&str], cancel: &AtomicBool) -> Result<Vec<String>, Stop> {
    let mut plus: Option<Vec<String>> = None;
    for b in bases {
        check(cancel)?;
        let out = git_read(dir, &["cherry", b, tip]).map_err(Stop::Failed)?;
        let text = String::from_utf8_lossy(&out);
        let mine: Vec<String> = text.lines().filter_map(|l| l.strip_prefix("+ ")).map(|o| o.trim().to_string()).collect();
        plus = Some(match plus {
            None => mine,
            Some(mut prev) => {
                prev.retain(|o| mine.contains(o));
                prev
            }
        });
    }
    Ok(plus.unwrap_or_default())
}

/// The non-empty lines of a `git rev-list` output.
fn oids(out: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(out).lines().map(str::trim).filter(|o| !o.is_empty()).map(str::to_string).collect()
}

/// Add `found` to `lost` (deduplicated); `merge` marks merge commits.
fn mark(lost: &mut Vec<(String, bool)>, found: Vec<String>, merge: bool) {
    for o in found {
        match lost.iter_mut().find(|(x, _)| *x == o) {
            Some(e) => e.1 |= merge,
            None => lost.push((o, merge)),
        }
    }
}

/// Every oid (old and new columns) of the worktree's own HEAD reflog (`<git_dir>/logs/HEAD`,
/// deleted with the worktree), deduplicated; the null oid is left out. Read as a file: no git.
/// Only a missing file means "no reflog"; any other read error is an error (never Safe).
fn reflog_oids(git_dir: &Path) -> Result<Vec<String>, String> {
    let text = match std::fs::read(git_dir.join("logs").join("HEAD")) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("{NOTE_REFLOG_UNREADABLE}: {e}")),
    };
    let mut v: Vec<String> = Vec::new();
    for line in String::from_utf8_lossy(&text).lines() {
        for o in line.split(' ').take(2) {
            if is_oid(o) && o.bytes().any(|b| b != b'0') && !v.iter().any(|x| x == o) {
                v.push(o.to_string());
            }
        }
    }
    Ok(v)
}

/// At most this many abandoned reflog tips are compared patch by patch; more is Not checked.
const REFLOG_TIP_LIMIT: usize = 50;
/// Oids per `git rev-list` call over reflog tips.
const REV_CHUNK: usize = 300;
pub const NOTE_REFLOG_UNREADABLE: &str = "cannot read the worktree's HEAD history";
pub const NOTE_TOO_MANY_REFLOG: &str = "too many abandoned commits in the worktree's history to check";

/// Commits the worktree's HEAD once pointed at (detached work, amended or reset-away commits)
/// that neither HEAD (judged above) nor any base reaches are lost too; as for
/// HEAD, a commit whose patch is in every base is not.
fn reflog_lost(
    dir: &Path,
    git_dir: &Path,
    head: &str,
    bases: &[&str],
    lost: &mut Vec<(String, bool)>,
    cancel: &AtomicBool,
) -> Result<(), Stop> {
    let tips: Vec<String> = reflog_oids(git_dir).map_err(Stop::Failed)?.into_iter().filter(|o| o != head).collect();
    if tips.is_empty() {
        return Ok(());
    }
    // Commits reachable only from the reflog. `--ignore-missing`: an oid that git has
    // collected is gone, not lost here.
    let mut only: Vec<String> = Vec::new();
    for chunk in tips.chunks(REV_CHUNK) {
        check(cancel)?;
        let mut args = vec!["rev-list", "--ignore-missing"];
        args.extend(chunk.iter().map(String::as_str));
        args.extend(["--not", head]);
        args.extend_from_slice(bases);
        let out = git_read(dir, &args).map_err(Stop::Failed)?;
        for o in oids(&out) {
            if !only.contains(&o) {
                only.push(o);
            }
        }
    }
    if only.is_empty() {
        return Ok(());
    }
    // Every such commit is reachable from a tip that is itself such a commit.
    let abandoned: Vec<&str> = tips.iter().map(String::as_str).filter(|t| only.iter().any(|o| o == t)).collect();
    if abandoned.len() > REFLOG_TIP_LIMIT {
        return Err(Stop::Failed(NOTE_TOO_MANY_REFLOG.to_string()));
    }
    for t in &abandoned {
        let plus = cherry_plus(dir, t, bases, cancel)?;
        mark(lost, plus.into_iter().filter(|o| only.contains(o)).collect(), false);
    }
    check(cancel)?;
    let mut args = vec!["rev-list", "--merges"];
    args.extend(abandoned.iter().copied());
    args.extend(["--not", head]);
    args.extend_from_slice(bases);
    let out = git_read(dir, &args).map_err(Stop::Failed)?;
    mark(lost, oids(&out), true);
    Ok(())
}

/// `path` relative to `root`, '/'-separated.
fn rel_slash(path: &Path, root: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    rel.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/")
}

fn last_is_cache(path: &Path) -> bool {
    path.file_name().is_some_and(|n| n.to_str().is_some_and(is_cache_name))
}

fn last_is_ambiguous(path: &Path) -> bool {
    path.file_name().is_some_and(|n| n.to_str().is_some_and(is_ambiguous_cache_name))
}

/// Uncommitted changes and ignored files from one `git status --porcelain=v2 -z
/// --untracked-files=normal --ignored=traditional` in the worktree.
fn changes(dir: &Path, trusted: bool) -> Result<(Vec<Change>, Vec<String>), String> {
    // Trusted: `none`, so that a repository's `submodule.<name>.ignore=all` or
    // `diff.ignoreSubmodules` cannot hide submodule work. Restricted Mode keeps `dirty` (no
    // submodule program runs) and such worktrees are never Safe ([`has_submodules`]).
    let st = super::read_state_submodules(dir, true, trusted, Some(if trusted { "none" } else { "dirty" }))?;
    // `! build/` also means "every file in build/ is ignored": an ambiguous name is a cache
    // only when a pattern matches the folder itself.
    let ambiguous: Vec<String> = st
        .statuses
        .iter()
        .filter(|(abs, s)| {
            s.kind == super::GitStatusKind::Ignored
                && last_is_ambiguous(abs)
                && std::fs::symlink_metadata(abs).is_ok_and(|m| m.is_dir())
        })
        .map(|(abs, _)| rel_slash(abs, &st.root))
        .collect();
    let ignored_dirs = dirs_ignored_themselves(dir, &ambiguous, trusted)?;
    let mut changes = Vec::new();
    let mut ignored = Vec::new();
    for (abs, s) in &st.statuses {
        let md = std::fs::symlink_metadata(abs).ok();
        let is_dir = md.as_ref().is_some_and(|m| m.is_dir());
        let code = match s.kind {
            super::GitStatusKind::Ignored => {
                // Caches are sized and deleted on their own; everything else ignored goes
                // with the worktree, so the confirmations list it.
                let cache = is_dir
                    && last_is_cache(abs)
                    && (!last_is_ambiguous(abs) || ignored_dirs.contains(&rel_slash(abs, &st.root)));
                if !cache {
                    let mut p = rel_slash(abs, &st.root);
                    if is_dir {
                        p.push('/');
                    }
                    ignored.push(p);
                }
                continue;
            }
            // An untracked cache directory is not work; an untracked FILE named
            // `build` is.
            // `build`, `out`, `dist`, `coverage` only when ignored.
            super::GitStatusKind::Untracked if is_dir && last_is_cache(abs) && !last_is_ambiguous(abs) => continue,
            super::GitStatusKind::Untracked => "??",
            super::GitStatusKind::Modified => "M",
            super::GitStatusKind::Added => "A",
            super::GitStatusKind::Deleted => "D",
            super::GitStatusKind::Renamed => "R",
            super::GitStatusKind::Conflicted => "U",
        };
        changes.push(Change {
            code: code.to_string(),
            path: rel_slash(abs, &st.root),
            len: md.as_ref().map(|m| m.len()),
            mtime_ms: md
                .as_ref()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as u64),
        });
    }
    changes.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.code.cmp(&b.code)));
    ignored.sort();
    Ok((changes, ignored))
}

/// `git status --porcelain=v2 -z --ignored=traditional --untracked-files=normal` in `wt`: the `!` / `?`
/// entries that end in '/' and whose last component is_cache_name.
///
/// `build`, `out`, `dist` and `coverage` only from a `!` (ignored) entry, never from `?`,
/// and only when a pattern matches the folder itself
/// ([`dirs_ignored_themselves`]). Each entry is also lstat-ed: a link or anything but a real
/// directory is not a cache. Sorted, '/'-separated, relative to `wt`, without the trailing '/'.
/// `--ignore-submodules=all`: submodules hold no `?` / `!` entries of `wt`, so git need not
/// look inside them (and runs nothing there). Blocking: runs git.
pub fn cache_dirs(wt: &Path, trusted: bool) -> Result<Vec<String>, String> {
    let args: Vec<OsString> = [
        "status",
        "--porcelain=v2",
        "-z",
        "--ignored=traditional",
        "--untracked-files=normal",
        "--ignore-submodules=all",
    ]
    .iter()
    .map(|s| super::os(s))
    .collect();
    let out = super::exec(wt, &args, super::Mode::auto(trusted))?;
    let mut dirs = parse_cache_dirs(&out, wt);
    let ambiguous: Vec<String> =
        dirs.iter().filter(|d| d.rsplit('/').next().is_some_and(is_ambiguous_cache_name)).cloned().collect();
    let ignored = dirs_ignored_themselves(wt, &ambiguous, trusted)?;
    dirs.retain(|d| !ambiguous.contains(d) || ignored.contains(d));
    Ok(dirs)
}

/// Those of `rels` (folders, '/'-separated, relative to `dir`) that an ignore pattern matches
/// as folders themselves. `--ignored=traditional` reports `! build/` also when only every file
/// inside is ignored (`*.env`), which does not make `build/` a cache; one `git status
/// --ignored=matching -- <rels>` tells them apart: it shows `! build/` only for a folder that
/// matches a pattern, else the ignored files inside. (`git check-ignore` rejects
/// `--literal-pathspecs`, which every git run carries.) No git run for an empty `rels`.
fn dirs_ignored_themselves(dir: &Path, rels: &[String], trusted: bool) -> Result<HashSet<String>, String> {
    if rels.is_empty() {
        return Ok(HashSet::new());
    }
    let mut args: Vec<OsString> = [
        "status",
        "--porcelain=v2",
        "-z",
        "--ignored=matching",
        "--untracked-files=normal",
        "--ignore-submodules=all",
        "--",
    ]
    .iter()
    .map(|s| super::os(s))
    .collect();
    args.extend(rels.iter().map(OsString::from));
    let out = super::exec(dir, &args, super::Mode::auto(trusted))?;
    Ok(out
        .split(|&b| b == 0)
        .filter_map(|rec| rec.strip_prefix(b"! "))
        .filter_map(|p| std::str::from_utf8(p).ok()?.strip_suffix('/'))
        .filter(|p| rels.iter().any(|r| r == p))
        .map(str::to_string)
        .collect())
}

/// The cache directories among the records of `git status --porcelain=v2 -z` output.
fn parse_cache_dirs(out: &[u8], wt: &Path) -> Vec<String> {
    let mut dirs = Vec::new();
    let mut recs = out.split(|&b| b == 0);
    while let Some(rec) = recs.next() {
        // A rename record (`2 ...`) is followed by its original path: skip that field.
        if rec.starts_with(b"2 ") {
            recs.next();
            continue;
        }
        let ignored = match rec.get(..2) {
            Some(b"! ") => true,
            Some(b"? ") => false,
            _ => continue,
        };
        let Ok(path) = std::str::from_utf8(&rec[2..]) else { continue };
        let Some(rel) = path.strip_suffix('/') else { continue };
        let Some(name) = rel.rsplit('/').next() else { continue };
        if !is_cache_name(name) || (is_ambiguous_cache_name(name) && !ignored) {
            continue;
        }
        if rel.split('/').any(|c| c.is_empty() || c == "." || c == "..") {
            continue;
        }
        let abs = rel.split('/').fold(wt.to_path_buf(), |p, c| p.join(c));
        if std::fs::symlink_metadata(&abs).is_ok_and(|m| m.is_dir()) {
            dirs.push(rel.to_string());
        }
    }
    dirs.sort();
    dirs.dedup();
    dirs
}

/// Lost commits (when there is a head and a base), changes and ignored files of a present
/// worktree whose `.git` resolves to its own git directory.
fn judge(
    dir: &Path,
    git_dir: &Path,
    head: Option<&str>,
    bases: &[&str],
    trusted: bool,
    lazy_fetch_off: bool,
    cancel: &AtomicBool,
) -> Result<Work, Stop> {
    check(cancel)?;
    if !lazy_fetch_off && is_promisor(dir).map_err(Stop::Failed)? {
        return Err(Stop::Failed(NOTE_PARTIAL_CLONE.to_string()));
    }
    let lost = match head {
        Some(h) if !bases.is_empty() => {
            if !is_oid(h) {
                return Err(Stop::Failed(format!("unexpected HEAD: {h}")));
            }
            lost_commits(dir, git_dir, h, bases, cancel)?
        }
        // Without a base the row is Not checked anyway; with one, no head means the commits
        // were not compared.
        None if !bases.is_empty() => return Err(Stop::Failed(NOTE_NO_HEAD.to_string())),
        _ => Vec::new(),
    };
    check(cancel)?;
    let (mut changes, mut ignored) = changes(dir, trusted).map_err(Stop::Failed)?;
    let changes_more = changes.len().saturating_sub(CHANGES_LIMIT);
    changes.truncate(CHANGES_LIMIT);
    let ignored_other_count = ignored.len();
    ignored.truncate(IGNORED_LIMIT);
    Ok(Work { lost, changes, changes_more, ignored_other: ignored, ignored_other_count })
}

/// `git version` output → (major, minor).
fn parse_git_version(out: &str) -> Option<(u32, u32)> {
    let v = out.trim().strip_prefix("git version ")?;
    let mut it = v.split(|c: char| !c.is_ascii_digit());
    Some((it.next()?.parse().ok()?, it.next()?.parse().ok()?))
}

/// The installed git honours `GIT_NO_LAZY_FETCH` (2.44 and later), which `super::base_command`
/// sets: a partial clone then never fetches (and never runs the repository's
/// `core.sshCommand` / `remote.<name>.uploadpack`) during a scan. Unknown = no.
fn lazy_fetch_off(cwd: &Path) -> bool {
    git_read(cwd, &["version"])
        .ok()
        .and_then(|o| parse_git_version(&String::from_utf8_lossy(&o)))
        .is_some_and(|v| v >= (2, 44))
}

/// `git config --list -z` names a partial clone or a promisor remote (any value: unsure is yes).
fn promisor_in_listing(listing: &[u8]) -> bool {
    listing.split(|&b| b == 0).any(|kv| {
        let kv = String::from_utf8_lossy(kv);
        let key = kv.split('\n').next().unwrap_or("").to_ascii_lowercase();
        key == "extensions.partialclone" || (key.starts_with("remote.") && key.ends_with(".promisor"))
    })
}

/// Old git: the repository can lazily fetch. `git config` runs no program.
fn is_promisor(dir: &Path) -> Result<bool, String> {
    git_read(dir, &["config", "--list", "-z"]).map(|o| promisor_in_listing(&o))
}

/// A `.gitmodules` file, or a gitlink (mode 160000) in the index, which needs no
/// `.gitmodules`.
fn has_submodules(dir: &Path) -> Result<bool, String> {
    if std::fs::symlink_metadata(dir.join(".gitmodules")).is_ok() {
        return Ok(true);
    }
    let out = git_read(dir, &["ls-files", "--stage", "-z"])?;
    Ok(out.split(|&b| b == 0).any(|e| e.starts_with(b"160000 ")))
}

/// `<git_dir>/modules` exists and is not empty: submodule repositories that removing the
/// worktree would delete. A missing directory is none; any other read error is an error.
fn modules_in_use(git_dir: &Path) -> Result<bool, String> {
    match std::fs::read_dir(git_dir.join("modules")) {
        Ok(mut it) => Ok(it.next().is_some()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("cannot read the worktree's submodules: {e}")),
    }
}

/// Classify one listed worktree (`all` = the whole listing, for `contains_worktree`): identity,
/// protection, creator, lock, holders, bases, stamps, lost commits, changes, ignored files and
/// the badge. Blocking: runs git.
pub fn classify(entry: &ListEntry, is_main: bool, all: &[ListEntry], cx: &Context) -> Row {
    let lazy_off = lazy_fetch_off(&entry.path);
    classify_with(entry, is_main, all, cx, lazy_off, &AtomicBool::new(false))
}

/// [`classify`]; once `cancel` is set, commits and changes are no longer looked at and the
/// row is Not checked ("cancelled") unless Missing or In use. Never Safe without a judgement.
fn classify_with(
    entry: &ListEntry,
    is_main: bool,
    all: &[ListEntry],
    cx: &Context,
    lazy_fetch_off: bool,
    cancel: &AtomicBool,
) -> Row {
    let path = entry.path.clone();
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string());
    let lock = entry.locked.as_ref().map(|reason| {
        let pid = lock_pid(reason);
        Lock { reason: reason.clone(), pid, alive: pid.and_then(ferrum_platform::process::pid_alive) }
    });
    let gone = folder_gone(&path);
    let present = matches!(gone, Ok(false));
    // `prunable` alone does not mean the folder is gone: git also says so when the folder is
    // there but its `.git` file is gone (`not_a_worktree` below).
    let missing = matches!(gone, Ok(true)) || (entry.prunable.is_some() && !present);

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
    // Without its own `.git` (file gone, or naming a directory that is gone) git would walk
    // up from the folder into an enclosing repository (the main worktree's) and report that
    // one's state: no git runs there at all. Such a row is Missing (Prune only: prune
    // forgets git's record and never deletes files).
    let usable = present && !entry.bare && git_dir.as_ref().is_some_and(|g| g.is_dir());
    let not_a_worktree = present && !entry.bare && !usable;
    let mut cancelled = false;
    let bases = if !usable || git_error.is_some() {
        Vec::new()
    } else if cancel.load(Ordering::Relaxed) {
        cancelled = true;
        Vec::new()
    } else {
        match try_bases(&path, entry.branch.as_deref()) {
            Ok(b) => b,
            Err(e) => {
                git_error.get_or_insert(e);
                Vec::new()
            }
        }
    };

    let mut work = Work::default();
    if let Some(gd) = git_dir.as_deref().filter(|_| usable && git_error.is_none() && !cancelled) {
        let full: Vec<&str> = bases.iter().map(|b| b.full.as_str()).collect();
        match judge(&path, gd, entry.head.as_deref(), &full, cx.trusted, lazy_fetch_off, cancel) {
            Ok(w) => work = w,
            Err(Stop::Cancelled) => cancelled = true,
            Err(Stop::Failed(e)) => git_error = Some(e),
        }
    }

    // A Missing row is for Prune, which deletes its admin directory (HEAD, reflog): judged
    // from there, in the main worktree. A locked one is kept by git.
    let mut prune_note: Option<String> = None;
    if (missing || not_a_worktree) && lock.is_none() && !is_main && !entry.bare {
        let r = match all.first().and_then(|m| admin_dir_of(m, &path)) {
            None => Err(Stop::Failed("its git record was not found".to_string())),
            Some(admin) => judge_missing(&all[0].path, &admin, entry, lazy_fetch_off, cancel),
        };
        match r {
            Ok(l) => work.lost = l,
            Err(Stop::Cancelled) => prune_note = Some(format!("{NOTE_PRUNE_UNCHECKED}: {NOTE_CANCELLED}")),
            Err(Stop::Failed(e)) => prune_note = Some(format!("{NOTE_PRUNE_UNCHECKED}: {e}")),
        }
    }

    let (badge, note) = if (missing || not_a_worktree) && lock.is_none() {
        let note = match (not_a_worktree, prune_note) {
            (true, Some(p)) => Some(format!("{NOTE_NOT_A_WORKTREE}; {p}")),
            (true, None) => Some(NOTE_NOT_A_WORKTREE.to_string()),
            (false, p) => p,
        };
        (Badge::Missing, note)
    } else if let Some(l) = &lock {
        (Badge::InUse, Some(lock_note(l, missing, not_a_worktree)))
    } else if !holders.is_empty() {
        (Badge::InUse, None)
    } else if let Some(e) = git_error {
        (Badge::NotChecked, Some(e))
    } else if cancelled {
        (Badge::NotChecked, Some(NOTE_CANCELLED.to_string()))
    } else if bases.is_empty() {
        (Badge::NotChecked, Some(NOTE_NO_BASE.to_string()))
    } else if !usable {
        // Unreachable today (no bases without a usable folder); kept so that no path can
        // reach Safe without a judgement.
        (Badge::NotChecked, Some(NOTE_NOT_A_WORKTREE.to_string()))
    } else if !work.lost.is_empty() || !work.changes.is_empty() || work.changes_more > 0 {
        (Badge::HasWork, None)
    } else {
        // Never Safe with submodules. Restricted Mode runs status with
        // `--ignore-submodules=dirty`: edits inside a submodule are not seen. Trusted or not,
        // `git worktree remove --force` deletes the submodules' repositories
        // (`<git_dir>/modules`) and the commits that exist only there.
        let modules = git_dir.as_deref().map(modules_in_use).unwrap_or(Ok(false));
        match modules.and_then(|m| if m { Ok(true) } else { has_submodules(&path) }) {
            Ok(false) => (Badge::Safe, None),
            Ok(true) if cx.trusted => (Badge::NotChecked, Some(NOTE_SUBMODULES_UNCHECKED.to_string())),
            Ok(true) => (Badge::NotChecked, Some(NOTE_SUBMODULES.to_string())),
            Err(e) => (Badge::NotChecked, Some(e)),
        }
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
        bases: bases.into_iter().map(|b| b.display).collect(),
        lost: work.lost,
        changes: work.changes,
        changes_more: work.changes_more,
        ignored_other: work.ignored_other,
        ignored_other_count: work.ignored_other_count,
        stamp_ms,
        last_activity_ms: stamp_ms,
        note,
        git_dir,
        path,
    }
}

/// The note of a locked row (In use).
fn lock_note(l: &Lock, missing: bool, not_a_worktree: bool) -> String {
    if missing {
        NOTE_FOLDER_MISSING.to_string()
    } else if not_a_worktree {
        NOTE_NOT_A_WORKTREE.to_string()
    } else if l.stale() {
        NOTE_STALE_LOCK.to_string()
    } else if l.reason.is_empty() {
        "locked".to_string()
    } else {
        format!("locked: {}", l.reason)
    }
}

/// A row from the listing and a few `stat`s only: identity, protection,
/// creator, lock, stamp; Missing or In use when the listing says so, else Not checked
/// ([`NOTE_NOT_JUDGED`]). Runs no git and reads no `/proc` beyond the lock's own pid.
fn classify_light(entry: &ListEntry, is_main: bool, all: &[ListEntry], cx: &Context) -> Row {
    let path = entry.path.clone();
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string());
    let lock = entry.locked.as_ref().map(|reason| {
        let pid = lock_pid(reason);
        Lock { reason: reason.clone(), pid, alive: pid.and_then(ferrum_platform::process::pid_alive) }
    });
    let gone = folder_gone(&path);
    let present = matches!(gone, Ok(false));
    let missing = matches!(gone, Ok(true)) || (entry.prunable.is_some() && !present);
    let git_dir = if present { git_dir_of(&path) } else { None };
    let stamp_ms =
        git_dir.as_ref().and_then(|g| [g.join("index"), g.join("logs").join("HEAD")].iter().filter_map(|p| mtime_ms(p)).max());
    let not_a_worktree = present && !entry.bare && !git_dir.as_ref().is_some_and(|g| g.is_dir());
    // A Missing row's commits are not judged either: Prune refuses it until a full scan.
    let (badge, note) = if (missing || not_a_worktree) && lock.is_none() {
        (Badge::Missing, Some(NOTE_NOT_JUDGED.to_string()))
    } else if let Some(l) = &lock {
        (Badge::InUse, Some(lock_note(l, missing, not_a_worktree)))
    } else {
        (Badge::NotChecked, Some(NOTE_NOT_JUDGED.to_string()))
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
        holders: Vec::new(),
        bases: Vec::new(),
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

/// Blocking: list the worktrees of `repo` and build each row without judging it
/// ([`classify_light`]): one `git worktree list`, no other git process. A failed listing is
/// an error.
pub fn scan_light(repo: &Path, cx: &Context) -> Result<Vec<Row>, String> {
    let all = list(repo)?;
    Ok(all.iter().enumerate().map(|(i, e)| classify_light(e, i == 0, &all, cx)).collect())
}

/// Blocking: list the worktrees of `repo` (any of its worktrees) and classify each; the first
/// row is the main worktree. Listing is never cancelled and every listed row is returned; once
/// `cancel` is set, the rows not yet judged are Not checked ("cancelled"), never Safe. A
/// failed listing is an error.
pub fn scan(repo: &Path, cx: &Context, cancel: &AtomicBool) -> Result<Vec<Row>, String> {
    let all = list(repo)?;
    let lazy_off = lazy_fetch_off(repo);
    Ok(all.iter().enumerate().map(|(i, e)| classify_with(e, i == 0, &all, cx, lazy_off, cancel)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_versions_parse() {
        assert_eq!(parse_git_version("git version 2.52.0\n"), Some((2, 52)));
        assert_eq!(parse_git_version("git version 2.43.0.windows.1"), Some((2, 43)));
        assert_eq!(parse_git_version("git version 2.44.0-rc1"), Some((2, 44)));
        assert_eq!(parse_git_version("hub version 2.14"), None);
        assert_eq!(parse_git_version(""), None);
    }

    #[test]
    fn no_head_with_a_base_is_not_judged() {
        // Returns before any git runs (the folder is never used).
        let cancel = AtomicBool::new(false);
        let r = judge(Path::new("/nonexistent"), Path::new("/nonexistent/.git"), None, &["refs/heads/main"], false, true, &cancel);
        assert!(matches!(r, Err(Stop::Failed(ref e)) if e == NOTE_NO_HEAD));
    }

    #[test]
    fn a_promisor_listing_is_seen() {
        assert!(promisor_in_listing(b"core.bare\nfalse\0extensions.partialclone\norigin\0"));
        assert!(promisor_in_listing(b"remote.origin.url\nx\0remote.Origin.Promisor\ntrue\0"));
        assert!(!promisor_in_listing(b"remote.origin.url\nx\0core.bare\nfalse\0"));
        assert!(!promisor_in_listing(b""));
    }
}

#[cfg(test)]
mod reflog_tests {
    use super::*;

    #[test]
    fn reflog_oids_take_both_columns_once_without_the_null_oid() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("logs")).unwrap();
        let (z, a, b) = ("0".repeat(40), "a".repeat(40), "b".repeat(40));
        let text = format!("{z} {a} F <f@x> 1 +0000\tclone\n{a} {b} F <f@x> 2 +0000\tcommit\n{b} {a} F <f@x> 3 +0000\treset\n");
        std::fs::write(dir.path().join("logs/HEAD"), text).unwrap();
        assert_eq!(reflog_oids(dir.path()), Ok(vec![a, b]));
        assert_eq!(reflog_oids(&dir.path().join("none")), Ok(Vec::new()));
    }
}
