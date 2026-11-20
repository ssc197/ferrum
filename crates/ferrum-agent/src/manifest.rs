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

use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Identity of an entry as the file system reports it (one `lstat`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub len: u64,
    pub mtime_ns: i128,
    /// Status change time: changes with every write, chmod, rename or link count change,
    /// and cannot be set back by the writer.
    pub ctime_ns: i128,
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
    let ns = |t: std::io::Result<std::time::SystemTime>| t.ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos() as i128);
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
        Stamp { len: if kind == 'd' { 0 } else { m.len() }, mtime_ns: ns(m.modified()), ctime_ns: m.ctime() as i128 * 1_000_000_000 + m.ctime_nsec() as i128, ino: m.ino(), mode: m.mode(), kind }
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
            section = l[1..end].trim().split_whitespace().next().unwrap_or("").to_ascii_lowercase();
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
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from);
    let home = home.as_deref();
    let mut reads = 0usize;
    // control files first, whatever the bound
    for rel in [".git", ".gitattributes", ".gitmodules", ".envrc", ".vscode/tasks.json", ".vscode/launch.json", ".vscode/settings.json"].into_iter().map(PathBuf::from).chain(crate::project_config::CONTROL_FILES.iter().map(PathBuf::from)) {
        record(&mut m, &root.join(&rel));
    }
    let mut budget = 4096usize;
    if root.join(".git").is_dir() {
        record_git_dir(&mut m, &root.join(".git"), root, home, &mut budget, &mut reads, 0);
    }
    let mut stack = vec![root.to_path_buf()];
    let mut seen = 0usize;
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            seen += 1;
            if seen > max_entries {
                m.truncated = true;
                // the hooks directories found so far are recorded whatever the bound
                record_hook_dirs(&mut m, &mut budget);
                return m;
            }
            let p = e.path();
            let Ok(md) = std::fs::symlink_metadata(&p) else { continue };
            let s = stamp(&md);
            m.entries.insert(p.clone(), s);
            if s.kind == 'd' {
                // a nested repository / submodule working tree: its Git directory's control
                // files are recorded at once (whatever the bound)
                if e.file_name() == ".git" && dir != root {
                    record_git_dir(&mut m, &p, &dir, home, &mut budget, &mut reads, 0);
                }
                stack.push(p);
            }
        }
    }
    record_hook_dirs(&mut m, &mut budget);
    m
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
    let reason = |p: &Path| after.control_reason(root, p).or_else(|| before.control_reason(root, p));
    for (p, a) in &after.entries {
        match before.entries.get(p) {
            None if !before.truncated || reason(p).is_some() => out.push(Diff { path: p.clone(), change: Change::Created, dangerous: reason(p), after: Some(*a) }),
            None => {}
            // a directory's own times change with its entries: only its kind / mode / inode count
            Some(b) if b.kind == 'd' && a.kind == 'd' => {
                if (b.mode, b.ino) != (a.mode, a.ino) {
                    out.push(Diff { path: p.clone(), change: Change::Modified, dangerous: reason(p), after: Some(*a) });
                }
            }
            Some(b) if b != a => out.push(Diff { path: p.clone(), change: Change::Modified, dangerous: reason(p), after: Some(*a) }),
            _ => {}
        }
    }
    for p in before.entries.keys() {
        if !after.entries.contains_key(p) && (!after.truncated || reason(p).is_some()) {
            out.push(Diff { path: p.clone(), change: Change::Deleted, dangerous: reason(p), after: None });
        }
    }
    out.sort_by(|a, b| (a.dangerous.is_none(), &a.path).cmp(&(b.dangerous.is_none(), &b.path)));
    out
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
}
