//! Guarded file-system resource operations (create / rename / delete) on behalf of an
//! external party, e.g. LSP `WorkspaceEdit` resource operations. Blocking: run them on a
//! worker thread.
//!
//! Every path must lie strictly inside one of the given roots (after resolving `..` and
//! the symlinks of existing ancestors); the roots themselves can never be renamed or
//! deleted. Options follow the LSP specification (`overwrite` wins over
//! `ignoreIfExists`). Deletes always go to the trash; a failing trash is an error, never a
//! fallback to permanent deletion.

use std::path::{Component, Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResourceOp {
    Create { path: PathBuf, overwrite: bool, ignore_if_exists: bool },
    Rename { from: PathBuf, to: PathBuf, overwrite: bool, ignore_if_exists: bool },
    Delete { path: PathBuf, recursive: bool, ignore_if_not_exists: bool },
}

impl ResourceOp {
    /// Paths the operation touches.
    pub fn paths(&self) -> Vec<&Path> {
        match self {
            ResourceOp::Create { path, .. } | ResourceOp::Delete { path, .. } => vec![path],
            ResourceOp::Rename { from, to, .. } => vec![from, to],
        }
    }

    /// Deletes something, or may replace an existing file.
    pub fn is_destructive(&self) -> bool {
        match self {
            ResourceOp::Delete { .. } => true,
            ResourceOp::Create { path, overwrite, .. } => *overwrite && path.exists(),
            ResourceOp::Rename { to, overwrite, .. } => *overwrite && to.exists(),
        }
    }
}

/// What an operation did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Applied {
    Created(PathBuf),
    Renamed { from: PathBuf, to: PathBuf },
    /// Moved to the trash.
    Deleted(PathBuf),
    /// Nothing to do (`ignoreIfExists` / `ignoreIfNotExists`).
    Skipped,
}

/// Lexically clean `p` (absolute required, `..` resolved) and resolve symlinks of its
/// longest existing ancestor.
pub fn resolve(p: &Path) -> Result<PathBuf, String> {
    if !p.is_absolute() {
        return Err(format!("{} is not an absolute path", p.display()));
    }
    let mut clean = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                if !clean.pop() {
                    return Err(format!("{} escapes the file system root", p.display()));
                }
            }
            Component::CurDir => {}
            other => clean.push(other.as_os_str()),
        }
    }
    let mut existing = clean.clone();
    let mut rest: Vec<std::ffi::OsString> = Vec::new();
    loop {
        // `symlink_metadata`: the final component itself is not followed (a rename /
        // delete acts on the link, not its target).
        let is_last = rest.is_empty();
        let ok = if is_last { existing.symlink_metadata().is_ok() } else { existing.exists() };
        if ok {
            let base = if is_last {
                match (existing.parent(), existing.file_name()) {
                    (Some(par), Some(name)) => {
                        ferrum_platform::paths::canonicalize(par).map(|c| c.join(name)).unwrap_or_else(|_| existing.clone())
                    }
                    _ => ferrum_platform::paths::canonicalize(&existing).unwrap_or_else(|_| existing.clone()),
                }
            } else {
                ferrum_platform::paths::canonicalize(&existing).map_err(|e| format!("{}: {e}", existing.display()))?
            };
            let mut out = base;
            for r in rest.iter().rev() {
                out.push(r);
            }
            return Ok(out);
        }
        match (existing.file_name().map(|n| n.to_os_string()), existing.parent().map(Path::to_path_buf)) {
            (Some(name), Some(par)) => {
                rest.push(name);
                existing = par;
            }
            _ => return Ok(clean),
        }
    }
}

/// `p` resolved, if it lies strictly inside one of `roots` (which are resolved too).
pub fn inside_roots(p: &Path, roots: &[PathBuf]) -> Result<PathBuf, String> {
    use ferrum_platform::paths;
    // Windows: device names, `\\.\` paths, pipes and streams are never workspace files,
    // and a path on another drive / share is refused before anything touches it.
    if let Some(why) = paths::io_refusal(p) {
        return Err(why);
    }
    if !paths::same_volume_as_any(p, roots) {
        return Err(format!("{} is outside the workspace", p.display()));
    }
    let rp = resolve(p)?;
    for r in roots {
        let rr = paths::canonicalize(r).unwrap_or_else(|_| r.clone());
        if paths::starts_with(&rp, &rr) && !paths::eq(&rp, &rr) {
            return Ok(rp);
        }
    }
    Err(format!("{} is outside the workspace", p.display()))
}

/// Apply one operation (blocking).
pub fn apply(op: &ResourceOp, roots: &[PathBuf]) -> Result<Applied, String> {
    match op {
        ResourceOp::Create { path, overwrite, ignore_if_exists } => {
            let mut p = inside_roots(path, roots)?;
            if let Ok(md) = p.symlink_metadata() {
                if md.is_dir() {
                    return Err(format!("{} is a directory", p.display()));
                }
                if *overwrite {
                    // Never write through the existing entry (it may be a symlink leading out
                    // of the workspace): move it — the link itself, or the file — to the
                    // trash so it can be recovered, then create a new empty file.
                    trash::delete(&p).map_err(|e| format!("cannot move {} to the trash: {e}", p.display()))?;
                    // Containment again, at the moment of the write.
                    p = inside_roots(path, roots)?;
                } else if *ignore_if_exists {
                    return Ok(Applied::Skipped);
                } else {
                    return Err(format!("{} already exists", p.display()));
                }
            }
            if let Some(dir) = p.parent() {
                std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            }
            // `create_new` (O_EXCL) never follows a symlink planted at the path meanwhile.
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&p)
                .map_err(|e| format!("{}: {e}", p.display()))?;
            Ok(Applied::Created(p))
        }
        ResourceOp::Rename { from, to, overwrite, ignore_if_exists } => {
            let a = inside_roots(from, roots)?;
            let b = inside_roots(to, roots)?;
            if a.symlink_metadata().is_err() {
                return Err(format!("{} does not exist", a.display()));
            }
            if a == b {
                return Ok(Applied::Skipped);
            }
            // Windows: a case-only rename (`Foo.rs` -> `foo.rs`) names the same file; it
            // must not be treated as "the destination exists" (overwrite would trash it).
            let case_only = cfg!(windows) && ferrum_platform::paths::eq(&a, &b);
            if !case_only && b.symlink_metadata().is_ok() {
                if *overwrite {
                    // Replace through the trash so the overwritten file can be recovered.
                    trash::delete(&b).map_err(|e| format!("cannot move {} to the trash: {e}", b.display()))?;
                } else if *ignore_if_exists {
                    return Ok(Applied::Skipped);
                } else {
                    return Err(format!("{} already exists", b.display()));
                }
            }
            if let Some(dir) = b.parent() {
                std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            }
            // Containment again, at the moment of the rename (a parent swapped for a
            // symlink since the first check would move the file out).
            let b = inside_roots(to, roots)?;
            std::fs::rename(&a, &b).map_err(|e| format!("rename {} -> {}: {e}", a.display(), b.display()))?;
            Ok(Applied::Renamed { from: a, to: b })
        }
        ResourceOp::Delete { path, recursive, ignore_if_not_exists } => {
            let p = inside_roots(path, roots)?;
            let Ok(md) = p.symlink_metadata() else {
                if *ignore_if_not_exists {
                    return Ok(Applied::Skipped);
                }
                return Err(format!("{} does not exist", p.display()));
            };
            if md.is_dir() && !*recursive && std::fs::read_dir(&p).map(|mut d| d.next().is_some()).unwrap_or(true) {
                return Err(format!("{} is a non-empty directory (recursive delete not requested)", p.display()));
            }
            trash::delete(&p).map_err(|e| format!("cannot move {} to the trash: {e}", p.display()))?;
            Ok(Applied::Deleted(p))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn paths_outside_the_roots_are_refused() {
        let d = tempfile::tempdir().unwrap();
        let base = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        let ws = base.join("ws");
        let outside = base.join("outside");
        fs::create_dir_all(&ws).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("keep.txt"), "x").unwrap();
        let roots = vec![ws.clone()];
        for p in [outside.join("keep.txt"), ws.join("../outside/keep.txt"), outside.clone(), ws.clone()] {
            let r = apply(&ResourceOp::Delete { path: p.clone(), recursive: true, ignore_if_not_exists: false }, &roots);
            assert!(r.is_err(), "{p:?} must be refused: {r:?}");
        }
        assert!(outside.join("keep.txt").exists());
        // A symlink inside the workspace pointing outside does not make its target "inside".
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, ws.join("link")).unwrap();
            let r = apply(&ResourceOp::Create { path: ws.join("link/new.txt"), overwrite: false, ignore_if_exists: false }, &roots);
            assert!(r.is_err(), "{r:?}");
            assert!(!outside.join("new.txt").exists());
        }
        let r = apply(&ResourceOp::Rename { from: ws.join("a"), to: outside.join("a"), overwrite: false, ignore_if_exists: false }, &roots);
        assert!(r.is_err());
    }

    #[test]
    fn create_and_rename_honour_their_options() {
        let d = tempfile::tempdir().unwrap();
        let ws = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        let roots = vec![ws.clone()];
        let a = ws.join("sub/a.txt");
        assert_eq!(apply(&ResourceOp::Create { path: a.clone(), overwrite: false, ignore_if_exists: false }, &roots), Ok(Applied::Created(a.clone())));
        fs::write(&a, "keep").unwrap();
        assert!(apply(&ResourceOp::Create { path: a.clone(), overwrite: false, ignore_if_exists: false }, &roots).is_err());
        assert_eq!(apply(&ResourceOp::Create { path: a.clone(), overwrite: false, ignore_if_exists: true }, &roots), Ok(Applied::Skipped));
        assert_eq!(fs::read_to_string(&a).unwrap(), "keep");
        let b = ws.join("b.txt");
        fs::write(&b, "target").unwrap();
        // overwrite: false must not clobber the target.
        assert!(apply(&ResourceOp::Rename { from: a.clone(), to: b.clone(), overwrite: false, ignore_if_exists: false }, &roots).is_err());
        assert_eq!(apply(&ResourceOp::Rename { from: a.clone(), to: b.clone(), overwrite: false, ignore_if_exists: true }, &roots), Ok(Applied::Skipped));
        assert_eq!(fs::read_to_string(&b).unwrap(), "target");
        assert!(a.exists());
        let c = ws.join("c/c.txt");
        assert_eq!(
            apply(&ResourceOp::Rename { from: a.clone(), to: c.clone(), overwrite: false, ignore_if_exists: false }, &roots),
            Ok(Applied::Renamed { from: a.clone(), to: c.clone() })
        );
        assert!(!a.exists() && fs::read_to_string(&c).unwrap() == "keep");
    }

    #[test]
    fn delete_options() {
        let d = tempfile::tempdir().unwrap();
        let ws = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        let roots = vec![ws.clone()];
        assert_eq!(apply(&ResourceOp::Delete { path: ws.join("nope"), recursive: false, ignore_if_not_exists: true }, &roots), Ok(Applied::Skipped));
        assert!(apply(&ResourceOp::Delete { path: ws.join("nope"), recursive: false, ignore_if_not_exists: false }, &roots).is_err());
        fs::create_dir_all(ws.join("dir")).unwrap();
        fs::write(ws.join("dir/f"), "x").unwrap();
        assert!(apply(&ResourceOp::Delete { path: ws.join("dir"), recursive: false, ignore_if_not_exists: false }, &roots).is_err());
        assert!(ws.join("dir/f").exists());
    }
}
