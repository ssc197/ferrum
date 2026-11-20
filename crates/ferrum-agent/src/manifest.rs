//! What changed in a folder during an agent turn, independent of what the agent reported
//! and of what the file watcher happened to watch: a bounded snapshot of the folder before
//! the turn's prompt is sent and another after the turn's grace period, compared.
//!
//! * Every regular file and symlink is recorded by (size, modification time, inode); the
//!   walk never follows a symlink and never leaves the folder. `.git` is included like
//!   everything else (no path is exempt).
//! * The control files that make Git or an agent run commands ([`control_reason`]) are
//!   always recorded first, whatever the bound, and reported as dangerous.
//! * Bounded: at most `max_entries` entries; [`Manifest::truncated`] says when the folder
//!   had more (only the first entries in walk order, plus the control files, are compared).
//! * Runs on a background thread (blocking IO); costs nothing while no turn runs.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Identity of a file's content as the file system reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub len: u64,
    pub mtime_ns: i128,
    pub ino: u64,
    pub link: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Manifest {
    pub entries: HashMap<PathBuf, Stamp>,
    pub truncated: bool,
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
}

/// Entries per snapshot.
pub const MAX_ENTRIES: usize = 200_000;

fn stamp(m: &std::fs::Metadata) -> Stamp {
    let mtime_ns = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos() as i128);
    #[cfg(unix)]
    let ino = std::os::unix::fs::MetadataExt::ino(m);
    #[cfg(not(unix))]
    let ino = 0;
    Stamp { len: m.len(), mtime_ns, ino, link: m.file_type().is_symlink() }
}

/// Is a change of `rel` (relative to the folder) dangerous, and why?
pub fn control_reason(rel: &Path) -> Option<&'static str> {
    let s = rel.to_string_lossy().replace('\\', "/");
    if s == ".git/config" || (s.starts_with(".git/worktrees/") && s.ends_with("/config")) {
        return Some("Git configuration: it can name programs Git runs (core.fsmonitor, core.hooksPath, filters, aliases)");
    }
    if s.starts_with(".git/hooks/") {
        return Some("a Git hook: Git runs it on commit, checkout, merge or push");
    }
    if s == ".git/info/attributes" || s == ".gitattributes" {
        return Some("Git attributes: they select filters and diff drivers Git runs");
    }
    if crate::project_config::is_agent_config(&s) {
        return Some("agent configuration: it can pre-approve actions, run hooks or start tools for the next agent session");
    }
    None
}

/// Snapshot `root` (see the module docs). Blocking: call it from a background thread.
pub fn snapshot(root: &Path, max_entries: usize) -> Manifest {
    let mut m = Manifest::default();
    // control files first, whatever the bound
    for rel in [".git/config", ".git/info/attributes", ".gitattributes"].into_iter().map(PathBuf::from).chain(crate::project_config::CONTROL_FILES.iter().map(PathBuf::from)) {
        let p = root.join(&rel);
        if let Ok(md) = std::fs::symlink_metadata(&p)
            && !md.is_dir()
        {
            m.entries.insert(p, stamp(&md));
        }
    }
    if let Ok(rd) = std::fs::read_dir(root.join(".git/hooks")) {
        for e in rd.flatten().take(256) {
            if let Ok(md) = e.metadata()
                && !md.is_dir()
            {
                m.entries.insert(e.path(), stamp(&md));
            }
        }
    }
    let mut stack = vec![root.to_path_buf()];
    let mut seen = 0usize;
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            seen += 1;
            if seen > max_entries {
                m.truncated = true;
                return m;
            }
            let Ok(ft) = e.file_type() else { continue };
            let p = e.path();
            if ft.is_dir() {
                stack.push(p);
            } else if let Ok(md) = std::fs::symlink_metadata(&p) {
                m.entries.insert(p, stamp(&md));
            }
        }
    }
    m
}

/// What changed from `before` to `after`, dangerous ones first, then by path.
pub fn diff(root: &Path, before: &Manifest, after: &Manifest) -> Vec<Diff> {
    let mut out = Vec::new();
    let reason = |p: &Path| p.strip_prefix(root).ok().and_then(control_reason);
    for (p, a) in &after.entries {
        match before.entries.get(p) {
            None if !before.truncated || reason(p).is_some() => out.push(Diff { path: p.clone(), change: Change::Created, dangerous: reason(p) }),
            None => {}
            Some(b) if b != a => out.push(Diff { path: p.clone(), change: Change::Modified, dangerous: reason(p) }),
            _ => {}
        }
    }
    for p in before.entries.keys() {
        if !after.entries.contains_key(p) && (!after.truncated || reason(p).is_some()) {
            out.push(Diff { path: p.clone(), change: Change::Deleted, dangerous: reason(p) });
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
