//! What changed in a folder during an agent turn, independent of what the agent reported
//! and of what the file watcher happened to watch: a bounded snapshot of the folder before
//! the turn's prompt is sent and another after the turn's grace period, compared.
//!
//! * Every entry (regular file, symlink, directory, other) is recorded by (kind, size,
//!   modification time, status-change time, inode, mode) from one `lstat` (the ctime
//!   catches an in-place rewrite whose mtime was restored and a `chmod`; nothing more is
//!   read); the walk never follows a symlink and never leaves the folder. `.git` is
//!   included like everything else (no path is exempt).
//! * The control locations that make Git or an agent run commands ([`control_reason`],
//!   [`Manifest::control_reason`]) are recorded first, whatever the bound, and reported as
//!   dangerous: every `.git` directory or gitfile at any depth, Git configuration and hooks
//!   (also of submodules under `.git/modules/**`, of worktrees and of nested
//!   repositories), the directories `core.hooksPath` names in any of those configurations
//!   (read with a small bounded parser here; Git is never run), attributes, `.gitmodules`,
//!   editor task / launch configuration, `.envrc`, agent configuration.
//! * Bounded: at most `max_entries` entries; [`Manifest::truncated`] says when the folder
//!   had more (only the first entries in walk order, plus the control files, are compared).
//! * Runs on a background thread (blocking IO); costs nothing while no turn runs.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ferrum_platform::treewatch::{Changes, TreeWatch};

/// Identity of an entry as the file system reports it (one `lstat`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub len: u64,
    /// Nanoseconds since the epoch (`i64`, as the remote wire format carries it: until 2262;
    /// with `i128` times a stamp took 64 bytes instead of 40, in every entry of a snapshot).
    pub mtime_ns: i64,
    /// Status change time: changes with every write, chmod, rename or link count change,
    /// and cannot be set back by the writer.
    pub ctime_ns: i64,
    pub ino: u64,
    /// Permission bits and file type (Unix `st_mode`; 0 elsewhere).
    pub mode: u32,
    /// 'f' regular file, 'l' symlink, 'd' directory, 'o' other.
    pub kind: char,
}

impl Stamp {
    pub fn link(&self) -> bool {
        self.kind == 'l'
    }
}

#[derive(Clone, Debug, Default)]
pub struct Manifest {
    pub entries: HashMap<PathBuf, Stamp>,
    pub truncated: bool,
    /// Absolute directories named by `core.hooksPath` in a Git configuration of the folder.
    pub hook_dirs: Vec<PathBuf>,
    /// A [`Tracker`]'s snapshot: (tracker, walk, snapshot number).
    pub origin: Option<(u64, u64, u64)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Change {
    Created,
    Modified,
    Deleted,
}

impl Change {
    pub fn as_str(self) -> &'static str {
        match self {
            Change::Created => "created",
            Change::Modified => "modified",
            Change::Deleted => "deleted",
        }
    }
}

/// One difference between two manifests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diff {
    pub path: PathBuf,
    pub change: Change,
    /// Why a change of this path is dangerous (Git / agent control files), if it is.
    pub dangerous: Option<&'static str>,
    /// The entry after the change (None: deleted).
    pub after: Option<Stamp>,
}

/// Entries per snapshot.
pub const MAX_ENTRIES: usize = 200_000;
/// Largest Git configuration file read for `core.hooksPath`.
const MAX_CONFIG: u64 = 256 << 10;
/// Git configuration files read per snapshot.
const MAX_CONFIGS: usize = 256;

/// The stamp of one `lstat` result.
pub fn stamp(m: &std::fs::Metadata) -> Stamp {
    let ns = |t: std::io::Result<std::time::SystemTime>| t.ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| i64::try_from(d.as_nanos()).unwrap_or(i64::MAX));
    let ft = m.file_type();
    let kind = if ft.is_symlink() {
        'l'
    } else if ft.is_dir() {
        'd'
    } else if ft.is_file() {
        'f'
    } else {
        'o'
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Stamp { len: if kind == 'd' { 0 } else { m.len() }, mtime_ns: ns(m.modified()), ctime_ns: m.ctime().saturating_mul(1_000_000_000).saturating_add(m.ctime_nsec()), ino: m.ino(), mode: m.mode(), kind }
    }
    #[cfg(not(unix))]
    {
        // Windows: no ctime / mode; the creation time stands in (changes on replace).
        Stamp { len: if kind == 'd' { 0 } else { m.len() }, mtime_ns: ns(m.modified()), ctime_ns: ns(m.created()), ino: 0, mode: u32::from(m.permissions().readonly()), kind }
    }
}

/// The stamp of `p` now (`lstat`), if it exists.
pub fn stamp_of(p: &Path) -> Option<Stamp> {
    std::fs::symlink_metadata(p).ok().map(|m| stamp(&m))
}

/// Is a change of `rel` (relative to the folder) dangerous, and why? (Locations that do not
/// depend on a configuration's content; see also [`Manifest::control_reason`].)
pub fn control_reason(rel: &Path) -> Option<&'static str> {
    let s = rel.to_string_lossy().replace('\\', "/");
    let parts: Vec<&str> = s.split('/').collect();
    if let Some(i) = parts.iter().position(|p| *p == ".git") {
        let rest = &parts[i + 1..];
        if rest.is_empty() {
            return Some("a Git directory or gitfile: it decides which configuration and hooks Git uses here");
        }
        // inside a Git directory: the configuration, hooks and attributes of it, of its
        // worktrees and of its submodules (modules/<name>[/modules/<name>...])
        let mut r: &[&str] = rest;
        loop {
            match r {
                ["modules", _name, more @ ..] if !more.is_empty() => r = more,
                ["worktrees", _name, more @ ..] if !more.is_empty() => r = more,
                _ => break,
            }
        }
        return match r {
            ["config"] | ["config.worktree"] | ["commondir"] => Some("Git configuration: it can name programs Git runs (core.fsmonitor, core.hooksPath, filters, aliases)"),
            ["hooks", ..] => Some("a Git hook: Git runs it on commit, checkout, merge or push"),
            ["info", "attributes"] => Some("Git attributes: they select filters and diff drivers Git runs"),
            [x] if r.len() == 1 && rest.len() >= 2 && (rest[0] == "modules" || rest[0] == "worktrees") && *x == "gitdir" => Some("Git worktree link: it decides which repository Git uses"),
            _ => None,
        };
    }
    let name = parts.last().copied().unwrap_or("");
    if name == ".gitattributes" {
        return Some("Git attributes: they select filters and diff drivers Git runs");
    }
    if s == ".gitmodules" {
        return Some("Git submodule definitions: they name the repositories and paths Git fetches and checks out");
    }
    if matches!(s.as_str(), ".vscode/tasks.json" | ".vscode/launch.json" | ".vscode/settings.json") {
        return Some("editor configuration: it can name programs an editor runs (tasks, launch, terminal and tool settings)");
    }
    if name == ".envrc" {
        return Some("a direnv script: direnv runs it when a shell enters this folder");
    }
    if crate::project_config::is_agent_config(&s) {
        return Some("agent configuration: it can pre-approve actions, run hooks or start tools for the next agent session");
    }
    None
}

impl Manifest {
    /// [`control_reason`], plus the `core.hooksPath` directories of this snapshot.
    pub fn control_reason(&self, root: &Path, p: &Path) -> Option<&'static str> {
        if self.hook_dirs.iter().any(|d| p.starts_with(d)) {
            return Some("a Git hook (in the directory core.hooksPath names): Git runs it on commit, checkout, merge or push");
        }
        p.strip_prefix(root).ok().and_then(control_reason)
    }
}

/// `core.hooksPath` of a Git configuration file (the last value wins, as in Git). A small
/// bounded parser: sections, `key = value`, quotes and escapes, `#` / `;` comments. Includes
/// are not followed (an `include.path` is reported as a hooks location of its own: Git
/// reads it).
pub fn git_hooks_path(text: &str) -> Option<String> {
    let mut section = String::new();
    let mut found = None;
    for raw in text.lines() {
        let l = raw.trim();
        if l.is_empty() || l.starts_with('#') || l.starts_with(';') {
            continue;
        }
        if l.starts_with('[') {
            let end = l.find(']').unwrap_or(l.len());
            section = l[1..end].split_whitespace().next().unwrap_or("").to_ascii_lowercase();
            let rest = l[end.saturating_add(1).min(l.len())..].trim();
            if rest.is_empty() {
                continue;
            }
            // `[core] hooksPath = x` on one line
            if let Some(v) = key_value(rest, &section) {
                found = Some(v);
            }
            continue;
        }
        if let Some(v) = key_value(l, &section) {
            found = Some(v);
        }
    }
    found
}

fn key_value(l: &str, section: &str) -> Option<String> {
    if section != "core" {
        return None;
    }
    let (k, v) = l.split_once('=')?;
    if !k.trim().eq_ignore_ascii_case("hookspath") {
        return None;
    }
    let mut out = String::new();
    let mut q = false;
    let mut it = v.trim().chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '"' => q = !q,
            '\\' => match it.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some(x) => out.push(x),
                None => {}
            },
            '#' | ';' if !q => break,
            c => out.push(c),
        }
    }
    let out = out.trim().to_string();
    (!out.is_empty()).then_some(out)
}

/// Read `config` (bounded) and record the directory its `core.hooksPath` names (relative
/// paths are relative to `worktree`, as Git runs hooks from the top of the working tree).
fn note_hooks_path(m: &mut Manifest, config: &Path, worktree: &Path, home: Option<&Path>, reads: &mut usize) {
    if *reads >= MAX_CONFIGS {
        return;
    }
    let Ok(md) = std::fs::symlink_metadata(config) else { return };
    if !md.is_file() || md.len() > MAX_CONFIG {
        return;
    }
    *reads += 1;
    let Ok(text) = std::fs::read_to_string(config) else { return };
    let Some(v) = git_hooks_path(&text) else { return };
    let p = if let Some(rest) = v.strip_prefix("~/") {
        match home {
            Some(h) => h.join(rest),
            None => return,
        }
    } else if Path::new(&v).is_absolute() {
        PathBuf::from(&v)
    } else {
        worktree.join(&v)
    };
    let p = normalize(&p);
    if !m.hook_dirs.contains(&p) {
        m.hook_dirs.push(p);
    }
}

fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            c => out.push(c),
        }
    }
    out
}

fn record(m: &mut Manifest, p: &Path) -> Option<Stamp> {
    let md = std::fs::symlink_metadata(p).ok()?;
    let s = stamp(&md);
    m.entries.insert(p.to_path_buf(), s);
    Some(s)
}

/// Record a Git directory's control files first (config, hooks, attributes; worktrees and
/// submodules recursively, bounded) and the hooks directory its configuration names.
fn record_git_dir(m: &mut Manifest, gitdir: &Path, worktree: &Path, home: Option<&Path>, budget: &mut usize, reads: &mut usize, depth: usize) {
    if depth > 6 || *budget == 0 {
        return;
    }
    for f in ["config", "config.worktree", "info/attributes", "commondir"] {
        if record(m, &gitdir.join(f)).is_some() {
            *budget = budget.saturating_sub(1);
        }
    }
    note_hooks_path(m, &gitdir.join("config"), worktree, home, reads);
    if let Ok(rd) = std::fs::read_dir(gitdir.join("hooks")) {
        record(m, &gitdir.join("hooks"));
        for e in rd.flatten() {
            if *budget == 0 {
                return;
            }
            record(m, &e.path());
            *budget -= 1;
        }
    }
    for sub in ["modules", "worktrees"] {
        let Ok(rd) = std::fs::read_dir(gitdir.join(sub)) else { continue };
        for e in rd.flatten() {
            if *budget == 0 {
                return;
            }
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                let mut wt = worktree.join(e.file_name());
                // a submodule's own config names its working tree
                if let Ok(t) = std::fs::read_to_string(e.path().join("config"))
                    && let Some(w) = t.lines().map(str::trim).find_map(|l| l.strip_prefix("worktree").and_then(|r| r.trim_start().strip_prefix('=')))
                {
                    wt = normalize(&e.path().join(w.trim().trim_matches('"')));
                }
                record(m, &e.path().join("gitdir"));
                record_git_dir(m, &e.path(), &wt, home, budget, reads, depth + 1);
            }
        }
    }
}

/// Snapshot `root` (see the module docs). Blocking: call it from a background thread.
pub fn snapshot(root: &Path, max_entries: usize) -> Manifest {
    let mut m = Manifest::default();
    let mut nested = Vec::new();
    walk(&mut m, root, root, max_entries, None, &mut nested, &mut None);
    let c = control(root, &nested);
    m.hook_dirs = c.hook_dirs;
    m.entries.extend(c.entries);
    m
}

/// The control locations of the folder (see the module docs), whatever the bound: the
/// fixed files, the Git directory of the folder and of every nested repository `nested`
/// lists ((Git directory, working tree), in walk order), the `core.hooksPath` directories.
fn control(root: &Path, nested: &[(PathBuf, PathBuf)]) -> Manifest {
    let mut m = Manifest::default();
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from);
    let home = home.as_deref();
    let mut reads = 0usize;
    for rel in [".git", ".gitattributes", ".gitmodules", ".envrc", ".vscode/tasks.json", ".vscode/launch.json", ".vscode/settings.json"].into_iter().map(PathBuf::from).chain(crate::project_config::CONTROL_FILES.iter().map(PathBuf::from)) {
        record(&mut m, &root.join(&rel));
    }
    let mut budget = 4096usize;
    if root.join(".git").is_dir() {
        record_git_dir(&mut m, &root.join(".git"), root, home, &mut budget, &mut reads, 0);
    }
    for (gitdir, worktree) in nested {
        record_git_dir(&mut m, gitdir, worktree, home, &mut budget, &mut reads, 0);
    }
    record_hook_dirs(&mut m, &mut budget);
    m
}

/// List the directory `start` and everything below it into `m` (one `lstat` per entry, from
/// the directory listing: `DirEntry::metadata` never follows a link and, on Windows, costs
/// no call per file: the listing has it). At most `budget` entries (then `m.truncated`).
/// With a `watch` that wants every directory, each one is watched before it is listed (a
/// change after the listing is reported). Nested Git directories are added to `nested`;
/// with `touched`, every recorded path is added to it. Returns whether a watch could not be
/// added.
fn walk(m: &mut Manifest, root: &Path, start: &Path, budget: usize, watch: Option<&TreeWatch>, nested: &mut Vec<(PathBuf, PathBuf)>, touched: &mut Option<&mut Vec<PathBuf>>) -> bool {
    let per_dir = watch.filter(|w| w.per_directory());
    let mut lost = false;
    let mut stack: Vec<(PathBuf, Option<std::fs::Metadata>)> = vec![(start.to_path_buf(), None)];
    let mut seen = 0usize;
    while let Some((dir, md)) = stack.pop() {
        if let Some(w) = per_dir
            && let Some(md) = md.or_else(|| std::fs::symlink_metadata(&dir).ok())
            && !w.add_dir(&dir, &md)
        {
            lost = true;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            seen += 1;
            if seen > budget {
                m.truncated = true;
                return lost;
            }
            let p = e.path();
            let Ok(md) = e.metadata() else { continue };
            let s = stamp(&md);
            m.entries.insert(p.clone(), s);
            if let Some(t) = touched.as_deref_mut() {
                t.push(p.clone());
            }
            if s.kind == 'd' {
                // a nested repository / submodule working tree: its Git directory's control
                // files are recorded whatever the bound
                if e.file_name() == ".git" && dir != root && !nested.iter().any(|(g, _)| *g == p) {
                    nested.push((p.clone(), dir.clone()));
                }
                stack.push((p, Some(md)));
            }
        }
    }
    lost
}

/// A folder's snapshots, each one the previous one updated with what the file system
/// reported changed since ([`TreeWatch`]): an unchanged folder costs the control-file
/// `lstat`s per snapshot instead of one per entry. The first snapshot, every snapshot after
/// changes were lost (an overflow, a watch that could not be added), and every snapshot
/// where the platform / file system cannot report every change walk the whole folder.
///
/// Every snapshot is a complete [`Manifest`] of the folder as it is when it is taken (the
/// change set is read with a barrier: every change made before is in it), so comparing two
/// of them gives what [`snapshot`] twice gives. Blocking: call it from a background thread.
pub struct Tracker {
    root: PathBuf,
    max_entries: usize,
    watch: Option<TreeWatch>,
    /// The watch was set up once (or found impossible): not tried again.
    tried: bool,
    base: Option<Arc<Manifest>>,
    nested: Vec<(PathBuf, PathBuf)>,
    /// The paths the last control pass recorded.
    ctrl: HashSet<PathBuf>,
    id: u64,
    epoch: u64,
    seq: u64,
    /// The paths each update touched (by snapshot number), for [`Tracker::diff`].
    log: VecDeque<(u64, Vec<PathBuf>)>,
    log_paths: usize,
    /// Whole-folder walks made (tests, diagnostics).
    pub walks: u64,
    /// Snapshots updated from reported changes (tests, diagnostics).
    pub updates: u64,
    /// The last snapshot's wall time and the paths it recorded (tests, diagnostics).
    pub last_us: u64,
    pub last_paths: usize,
    /// Tests: every whole-folder walk takes at least this long (a slow file system).
    walk_delay: std::time::Duration,
}

/// The regular files of a snapshot ([`Tracker::paths`]), without the Git directories the
/// snapshot also records.
#[derive(Clone, Debug)]
pub struct Paths(pub Arc<Manifest>);

impl Paths {
    pub fn files(&self) -> impl Iterator<Item = &Path> {
        self.0.entries.iter().filter(|(p, s)| s.kind == 'f' && !p.components().any(|c| c.as_os_str() == ".git")).map(|(p, _)| p.as_path())
    }
}

/// One snapshot of a [`Tracker`] and the paths it recorded anew (`None`: the whole folder
/// was walked).
pub struct Taken {
    pub manifest: Arc<Manifest>,
    pub fresh: Option<Vec<PathBuf>>,
}

const LOG_SEQS: usize = 64;
const LOG_PATHS: usize = 400_000;

impl std::fmt::Debug for Tracker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tracker").field("root", &self.root).field("watch", &self.watch).field("walks", &self.walks).field("updates", &self.updates).finish()
    }
}

impl Tracker {
    pub fn new(root: &Path, max_entries: usize) -> Tracker {
        static IDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Tracker {
            root: root.to_path_buf(),
            max_entries,
            watch: None,
            tried: false,
            base: None,
            nested: Vec::new(),
            ctrl: HashSet::new(),
            id: IDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            epoch: 0,
            seq: 0,
            log: VecDeque::new(),
            log_paths: 0,
            walks: 0,
            updates: 0,
            last_us: 0,
            last_paths: 0,
            walk_delay: std::time::Duration::ZERO,
        }
    }

    /// Tests: a file system that reports no change (a WSL share, a network drive) and whose
    /// whole-folder walk takes at least `walk_delay`.
    pub fn unwatched_for_test(mut self, walk_delay: std::time::Duration) -> Tracker {
        self.tried = true;
        self.walk_delay = walk_delay;
        self
    }

    /// The file system does not report this folder's changes (known after the first
    /// snapshot): every [`Tracker::snapshot`] walks the whole folder.
    pub fn unwatched(&self) -> bool {
        self.tried && self.watch.is_none()
    }

    /// The last snapshot taken, if any.
    pub fn last(&self) -> Option<Arc<Manifest>> {
        self.base.clone()
    }

    /// The regular files the last snapshot holds (up to its bound), as a cheap `Arc` of it:
    /// Agent Mode's `@` lists them instead of the finder's.
    pub fn paths(&self) -> Option<Paths> {
        self.base.clone().map(Paths)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Whether the file system reports this folder's changes (known after the first
    /// snapshot).
    pub fn watched(&self) -> bool {
        self.watch.is_some()
    }

    /// Whether a walk of the whole folder done now would spare the next snapshot that walk:
    /// no snapshot yet, or the reported changes were lost. (Not when the file system cannot
    /// report changes: every snapshot walks there anyway.)
    pub fn walk_due(&self) -> bool {
        match (&self.base, &self.watch) {
            (None, _) => true,
            (Some(_), Some(w)) => w.lost(),
            (Some(_), None) => false,
        }
    }

    /// The folder as it is now (see the type's docs).
    pub fn snapshot(&mut self) -> Taken {
        let t0 = std::time::Instant::now();
        let changes = match (&self.watch, &self.base) {
            (Some(w), Some(_)) => w.take(),
            _ => None,
        };
        let r = match changes {
            Some(c) => {
                let (manifest, touched) = self.update(c);
                self.updates += 1;
                self.last_paths = touched.len();
                Taken { manifest, fresh: Some(touched) }
            }
            None => {
                let manifest = self.full();
                self.last_paths = manifest.entries.len();
                Taken { manifest, fresh: None }
            }
        };
        self.last_us = t0.elapsed().as_micros() as u64;
        r
    }

    fn full(&mut self) -> Arc<Manifest> {
        if !self.tried {
            self.tried = true;
            self.watch = TreeWatch::new(&self.root);
        }
        // a new change set starts now: what changes during the walk is read again next time
        if let Some(w) = &self.watch {
            let _ = w.take();
        }
        let mut m = Manifest::default();
        let mut nested = Vec::new();
        if !self.walk_delay.is_zero() {
            std::thread::sleep(self.walk_delay);
        }
        if walk(&mut m, &self.root, &self.root, self.max_entries, self.watch.as_ref(), &mut nested, &mut None) {
            log::info!("folder snapshots of {}: a change watch could not be added; every snapshot walks the folder", self.root.display());
            self.watch = None;
        }
        let c = control(&self.root, &nested);
        self.ctrl = c.entries.keys().cloned().collect();
        m.hook_dirs = c.hook_dirs;
        m.entries.extend(c.entries);
        self.nested = nested;
        self.epoch += 1;
        self.seq += 1;
        self.log.clear();
        self.log_paths = 0;
        self.walks += 1;
        m.origin = Some((self.id, self.epoch, self.seq));
        let m = Arc::new(m);
        self.base = Some(m.clone());
        m
    }

    /// The previous snapshot with every reported change applied; the paths it touched.
    fn update(&mut self, changes: Changes) -> (Arc<Manifest>, Vec<PathBuf>) {
        let root = self.root.clone();
        let mut base = self.base.take().unwrap_or_default();
        let m = Arc::make_mut(&mut base);
        let mut touched = Vec::new();
        let mut paths: Vec<(PathBuf, bool)> = changes.into_iter().filter(|(p, _)| p.starts_with(&root) && *p != root).collect();
        paths.sort();
        // directories gone or replaced (what was below them goes), directories to list
        let mut prefixes: Vec<PathBuf> = Vec::new();
        let mut lists: Vec<PathBuf> = Vec::new();
        for (p, structural) in paths {
            let old = m.entries.get(&p).copied();
            let was_dir = old.is_some_and(|o| o.kind == 'd');
            match std::fs::symlink_metadata(&p) {
                Err(_) => {
                    if old.is_some() {
                        m.entries.remove(&p);
                        touched.push(p.clone());
                    }
                    if was_dir || structural {
                        prefixes.push(p);
                    }
                }
                Ok(md) => {
                    let s = stamp(&md);
                    if old != Some(s) {
                        m.entries.insert(p.clone(), s);
                        touched.push(p.clone());
                    }
                    if s.kind == 'd' {
                        // the same directory (on Windows the creation time tells a new one)
                        let same = old.is_some_and(|o| o.kind == 'd' && o.ino == s.ino && (cfg!(unix) || o.ctime_ns == s.ctime_ns));
                        if structural || !same {
                            if was_dir {
                                prefixes.push(p.clone());
                            }
                            lists.push(p);
                        }
                    } else if was_dir {
                        prefixes.push(p);
                    }
                }
            }
        }
        if !prefixes.is_empty() {
            prefixes.sort();
            if let Some(w) = &self.watch {
                for pre in &prefixes {
                    w.forget_under(pre);
                }
            }
            let under = |k: &Path| -> bool { k.ancestors().skip(1).any(|a| prefixes.binary_search_by(|x| x.as_path().cmp(a)).is_ok()) };
            let mut gone = Vec::new();
            m.entries.retain(|k, _| {
                let u = under(k);
                if u {
                    gone.push(k.clone());
                }
                !u
            });
            touched.extend(gone);
            self.nested.retain(|(g, _)| !under(g));
        }
        // list what was created, moved in or replaced (each directory once)
        lists.sort();
        let mut listed: Vec<PathBuf> = Vec::new();
        let mut lost = false;
        for d in lists {
            if listed.iter().any(|l| d.starts_with(l)) {
                continue;
            }
            let budget = self.max_entries.saturating_sub(m.entries.len());
            lost |= walk(m, &root, &d, budget, self.watch.as_ref(), &mut self.nested, &mut Some(&mut touched));
            listed.push(d);
        }
        if lost {
            log::info!("folder snapshots of {}: a change watch could not be added; the next snapshot walks the folder", root.display());
            self.watch = None;
        }
        // the control locations, read again every time (some are outside the folder)
        self.nested.retain(|(g, _)| std::fs::symlink_metadata(g).is_ok_and(|m| m.is_dir()));
        let c = control(&root, &self.nested);
        let now: HashSet<PathBuf> = c.entries.keys().cloned().collect();
        for p in self.ctrl.difference(&now) {
            if (!p.starts_with(&root) || std::fs::symlink_metadata(p).is_err()) && m.entries.remove(p).is_some() {
                touched.push(p.clone());
            }
        }
        for (p, s) in c.entries {
            if m.entries.get(&p) != Some(&s) {
                m.entries.insert(p.clone(), s);
                touched.push(p);
            }
        }
        m.hook_dirs = c.hook_dirs;
        self.ctrl = now;
        self.seq += 1;
        m.origin = Some((self.id, self.epoch, self.seq));
        self.log_paths += touched.len();
        self.log.push_back((self.seq, touched.clone()));
        while self.log.len() > LOG_SEQS || (self.log_paths > LOG_PATHS && self.log.len() > 1) {
            if let Some((_, v)) = self.log.pop_front() {
                self.log_paths -= v.len();
            }
        }
        self.base = Some(base.clone());
        (base, touched)
    }

    /// [`diff`] of two snapshots: when both are this tracker's and it knows every path
    /// touched between them, only those are compared (the result is the same).
    pub fn diff(&self, before: &Manifest, after: &Manifest) -> Vec<Diff> {
        if let (Some((i1, e1, s1)), Some((i2, e2, s2))) = (before.origin, after.origin)
            && i1 == self.id
            && i2 == self.id
            && e1 == e2
            && s1 <= s2
            && (s1 == s2 || (self.log.front().is_some_and(|(s, _)| *s <= s1 + 1) && self.log.back().is_some_and(|(s, _)| *s >= s2)))
        {
            let mut paths: HashSet<&Path> = HashSet::new();
            for (s, v) in &self.log {
                if *s > s1 && *s <= s2 {
                    paths.extend(v.iter().map(PathBuf::as_path));
                }
            }
            return diff_paths(&self.root, before, after, paths);
        }
        diff(&self.root, before, after)
    }
}

/// The entries of the `core.hooksPath` directories inside the walk that were not walked
/// (bounded by `budget`).
fn record_hook_dirs(m: &mut Manifest, budget: &mut usize) {
    let dirs = m.hook_dirs.clone();
    for d in dirs {
        record(m, &d);
        if let Ok(rd) = std::fs::read_dir(&d) {
            for e in rd.flatten() {
                if *budget == 0 {
                    return;
                }
                record(m, &e.path());
                *budget -= 1;
            }
        }
    }
}

/// What changed from `before` to `after`, dangerous ones first, then by path.
pub fn diff(root: &Path, before: &Manifest, after: &Manifest) -> Vec<Diff> {
    let mut out = Vec::new();
    for (p, a) in &after.entries {
        if let Some(d) = compare(root, before, after, p, before.entries.get(p), Some(a)) {
            out.push(d);
        }
    }
    for (p, b) in &before.entries {
        if !after.entries.contains_key(p)
            && let Some(d) = compare(root, before, after, p, Some(b), None)
        {
            out.push(d);
        }
    }
    out.sort_by(|a, b| (a.dangerous.is_none(), &a.path).cmp(&(b.dangerous.is_none(), &b.path)));
    out
}

/// [`diff`] restricted to `paths` (every path whose entry may differ).
fn diff_paths<'a>(root: &Path, before: &Manifest, after: &Manifest, paths: impl IntoIterator<Item = &'a Path>) -> Vec<Diff> {
    let mut out: Vec<Diff> = paths.into_iter().filter_map(|p| compare(root, before, after, p, before.entries.get(p), after.entries.get(p))).collect();
    out.sort_by(|a, b| (a.dangerous.is_none(), &a.path).cmp(&(b.dangerous.is_none(), &b.path)));
    out
}

/// The difference at one path, if any.
fn compare(root: &Path, before: &Manifest, after: &Manifest, p: &Path, b: Option<&Stamp>, a: Option<&Stamp>) -> Option<Diff> {
    let reason = |p: &Path| after.control_reason(root, p).or_else(|| before.control_reason(root, p));
    let change = match (b, a) {
        (None, None) => return None,
        (None, Some(_)) if !before.truncated || reason(p).is_some() => Change::Created,
        (None, Some(_)) => return None,
        (Some(_), None) if !after.truncated || reason(p).is_some() => Change::Deleted,
        (Some(_), None) => return None,
        // a directory's own times change with its entries: only its kind / mode / inode count
        (Some(b), Some(a)) if b.kind == 'd' && a.kind == 'd' => {
            if (b.mode, b.ino) == (a.mode, a.ino) {
                return None;
            }
            Change::Modified
        }
        (Some(b), Some(a)) if b != a => Change::Modified,
        _ => return None,
    };
    Some(Diff { path: p.to_path_buf(), change, dangerous: reason(p), after: a.copied() })
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_change_is_seen_and_control_files_are_dangerous_and_first() {
        let dir = std::env::temp_dir().join(format!("ferrum-manifest-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join(".git/hooks")).unwrap();
        std::fs::write(dir.join("src/a.rs"), "a").unwrap();
        std::fs::write(dir.join("src/gone.rs"), "g").unwrap();
        std::fs::write(dir.join(".git/config"), "[core]\n").unwrap();
        let before = snapshot(&dir, MAX_ENTRIES);
        std::fs::write(dir.join("src/a.rs"), "changed!").unwrap();
        std::fs::remove_file(dir.join("src/gone.rs")).unwrap();
        std::fs::write(dir.join("src/new.rs"), "n").unwrap();
        std::fs::write(dir.join(".git/config"), "[core]\n\tfsmonitor = x\n").unwrap();
        std::fs::write(dir.join(".git/hooks/pre-commit"), "#!/bin/sh\n").unwrap();
        std::fs::create_dir_all(dir.join(".claude")).unwrap();
        std::fs::write(dir.join(".claude/settings.json"), "{}").unwrap();
        let after = snapshot(&dir, MAX_ENTRIES);
        let d = diff(&dir, &before, &after);
        let find = |rel: &str| d.iter().find(|x| x.path == dir.join(rel)).cloned();
        assert_eq!(find("src/a.rs").unwrap().change, Change::Modified);
        assert_eq!(find("src/gone.rs").unwrap().change, Change::Deleted);
        assert_eq!(find("src/new.rs").unwrap().change, Change::Created);
        assert!(find(".git/config").unwrap().dangerous.is_some());
        assert!(find(".git/hooks/pre-commit").unwrap().dangerous.is_some());
        assert!(find(".claude/settings.json").unwrap().dangerous.is_some());
        assert!(d[0].dangerous.is_some() && d[2].dangerous.is_some() && d.last().unwrap().dangerous.is_none(), "{d:?}");
        // bounded: control files are still compared
        let small = snapshot(&dir, 1);
        assert!(small.truncated && small.entries.contains_key(&dir.join(".git/config")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn paths_lists_the_regular_files_of_the_last_snapshot() {
        let dir = std::env::temp_dir().join(format!("ferrum-manifest-paths-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src/deep")).unwrap();
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::write(dir.join("src/a.rs"), "a").unwrap();
        std::fs::write(dir.join("src/deep/z.md"), "z").unwrap();
        std::fs::write(dir.join(".git/config"), "[core]\n").unwrap();
        let mut t = Tracker::new(&dir, MAX_ENTRIES);
        assert!(t.paths().is_none(), "nothing before the first snapshot");
        let _ = t.snapshot();
        let p = t.paths().unwrap();
        let mut files: Vec<PathBuf> = p.files().map(Path::to_path_buf).collect();
        files.sort();
        assert_eq!(files, vec![dir.join("src/a.rs"), dir.join("src/deep/z.md")]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
