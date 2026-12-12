//! The scratch folders of Agent Mode, headless and
//! host-agnostic: every function takes the scratch root and works on the file system of
//! the machine it runs on. The app calls it for this machine; the Ferrum server can call
//! the same functions on a remote host (a scratch folder in a WSL distribution).
//!
//! * One folder per chat: `<root>/<yyyymmdd>-<6 hex>`, root and folder 0700 and owned by
//!   the user ([`create_in`]).
//! * "Is this a scratch folder?" is computed from the path, never recorded and never taken
//!   from a file ([`is_scratch_in`]): the canonical path's parent is the canonical root; the
//!   name matches the pattern; root and folder are real directories (`lstat`, no link),
//!   owned by the current user and, on Unix, mode 0700. Nothing a repository or an agent
//!   writes can make another folder a scratch folder.

use std::path::{Path, PathBuf};

/// The name of a scratch folder: `yyyymmdd-xxxxxx` (eight digits, a dash, six lowercase
/// hexadecimal digits).
pub fn is_scratch_name(name: &str) -> bool {
    let b = name.as_bytes();
    b.len() == 15 && b[..8].iter().all(u8::is_ascii_digit) && b[8] == b'-' && b[9..].iter().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(c))
}

/// The folder name for local date `yyyymmdd` and 24 random bits.
pub fn folder_name(yyyymmdd: &str, random: u32) -> String {
    format!("{yyyymmdd}-{:06x}", random & 0x00ff_ffff)
}

/// The scratch root of a host from its environment, as the Ferrum server uses it on a
/// remote host: `$FERRUM_SCRATCH_DIR`, else `$XDG_DATA_HOME/ferrum/scratch`, else
/// `$HOME/.local/share/ferrum/scratch`; only absolute paths. `editor_dirs`: the host's
/// Ferrum folders the root may not be in or contain ([`check_root`]).
pub fn host_root(env: &dyn Fn(&str) -> Option<std::ffi::OsString>, editor_dirs: &[PathBuf]) -> Result<PathBuf, String> {
    let abs = |k: &str| env(k).filter(|v| !v.is_empty()).map(PathBuf::from).filter(|p| p.is_absolute());
    let root = match abs("FERRUM_SCRATCH_DIR") {
        Some(r) => r,
        None => match abs("XDG_DATA_HOME").or_else(|| abs("HOME").map(|h| h.join(".local/share"))) {
            Some(d) => d.join("ferrum").join("scratch"),
            None => return Err("No scratch folder can be made on this host (no home folder)".into()),
        },
    };
    check_root(&root, editor_dirs)?;
    Ok(root)
}

/// Is `root` inside (or equal to) one of the editor's own config / state / journal folders?
/// The agent's read policy denies those, so a scratch folder there could not be used.
/// `Err` names the folder.
pub fn check_root(root: &Path, editor_dirs: &[PathBuf]) -> Result<(), String> {
    use ferrum_platform::paths;
    let r = resolve(root);
    for d in editor_dirs {
        let d = resolve(d);
        if paths::starts_with(&r, &d) {
            return Err(format!("The scratch folder {} is inside Ferrum's own folder {}, which agents may not read", root.display(), d.display()));
        }
        if paths::starts_with(&d, &r) {
            return Err(format!("The scratch folder {} contains Ferrum's own folder {}", root.display(), d.display()));
        }
    }
    Ok(())
}

/// The canonical spelling of `p`: its longest existing ancestor canonicalized (links
/// resolved), the rest appended as written.
fn resolve(p: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut cur = p.to_path_buf();
    loop {
        if let Ok(mut out) = ferrum_platform::paths::canonicalize(&cur) {
            for part in rest.iter().rev() {
                out.push(part);
            }
            return out;
        }
        match (cur.file_name().map(|n| n.to_os_string()), cur.parent().map(Path::to_path_buf)) {
            (Some(n), Some(parent)) => {
                rest.push(n);
                cur = parent;
            }
            _ => return p.to_path_buf(),
        }
    }
}

/// `lstat` of `p`: a real directory (not a link) owned by `uid` with mode 0700 (Unix).
fn private_dir(p: &Path, uid: Option<u32>) -> Result<(), String> {
    let m = std::fs::symlink_metadata(p).map_err(|e| format!("{}: {e}", p.display()))?;
    if m.file_type().is_symlink() || !m.is_dir() {
        return Err(format!("{} is not a plain folder", p.display()));
    }
    #[cfg(unix)]
    if let Some(uid) = uid {
        use std::os::unix::fs::MetadataExt;
        if m.uid() != uid {
            return Err(format!("{} belongs to another user", p.display()));
        }
        if m.mode() & 0o777 != 0o700 {
            return Err(format!("{} is not private (mode {:o}, not 700)", p.display(), m.mode() & 0o777));
        }
    }
    #[cfg(not(unix))]
    let _ = uid;
    Ok(())
}

/// Create the folder `p` (its parent exists) with mode 0700 whatever the umask.
/// `Err(AlreadyExists)` when anything is there (a link included: never followed).
fn mkdir_private(p: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        std::fs::DirBuilder::new().mode(0o700).create(p)?;
        // the umask can only take bits away; we made it, so it gets exactly 0700
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o700))
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir(p)
    }
}

/// Create (if missing) the scratch root: a real directory owned by the user, mode 0700
/// (its parents are created as usual). An existing root must already be all of that.
/// Returns its canonical path.
pub fn ensure_root(root: &Path) -> Result<PathBuf, String> {
    if let Some(parent) = root.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|e| format!("Cannot create {}: {e}", parent.display()))?;
    }
    match mkdir_private(root) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(format!("Cannot create {}: {e}", root.display())),
    }
    private_dir(root, current_uid()).map_err(|e| format!("The scratch folder cannot be used: {e}"))?;
    ferrum_platform::paths::canonicalize(root).map_err(|e| format!("{}: {e}", root.display()))
}

/// Create a new scratch folder under `root` for the local date `yyyymmdd`: a fresh name
/// (a collision retries), created 0700. Returns its canonical path.
pub fn create_in(root: &Path, yyyymmdd: &str) -> Result<PathBuf, String> {
    let root = ensure_root(root)?;
    for _ in 0..32 {
        let f = root.join(folder_name(yyyymmdd, random24()));
        match mkdir_private(&f) {
            Ok(()) if is_scratch_in(&root, &f) => return Ok(f),
            Ok(()) => return Err(format!("{} could not be made a private scratch folder", f.display())),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("Cannot create a scratch folder in {}: {e}", root.display())),
        }
    }
    Err(format!("Cannot create a scratch folder in {}: every name tried exists", root.display()))
}

/// Is `path` a scratch folder of `root`? See the module docs.
pub fn is_scratch_in(root: &Path, path: &Path) -> bool {
    is_scratch_as(root, path, current_uid())
}

#[cfg(unix)]
fn current_uid() -> Option<u32> {
    // SAFETY: geteuid has no preconditions and never fails.
    Some(unsafe { libc::geteuid() })
}

#[cfg(not(unix))]
fn current_uid() -> Option<u32> {
    None
}

/// [`is_scratch_in`] for the user `uid` (Unix; `None`: no owner / mode check, Windows,
/// where the per-user profile's ACL keeps other users out).
fn is_scratch_as(root: &Path, path: &Path, uid: Option<u32>) -> bool {
    use ferrum_platform::paths;
    // the root and the folder as named: real directories (not links), the user's, private
    if private_dir(root, uid).is_err() || private_dir(path, uid).is_err() {
        return false;
    }
    let (Ok(croot), Ok(cpath)) = (paths::canonicalize(root), paths::canonicalize(path)) else { return false };
    if !cpath.parent().is_some_and(|parent| paths::eq(parent, &croot)) {
        return false;
    }
    if !cpath.file_name().and_then(|n| n.to_str()).is_some_and(is_scratch_name) {
        return false;
    }
    // the canonical folder too (a `..` spelling reaches it through other folders)
    private_dir(&cpath, uid).is_ok()
}

/// "Remove from list" of a scratch chat: the folder is removed when it is an empty scratch
/// folder of `root` (`rmdir`, never a recursive delete). `Ok(true)`: removed; `Ok(false)`:
/// not empty, kept.
pub fn remove_if_empty(root: &Path, folder: &Path) -> Result<bool, String> {
    if !is_scratch_in(root, folder) {
        return Err(format!("{} is not a scratch folder", folder.display()));
    }
    match std::fs::read_dir(folder).map(|mut d| d.next().is_some()) {
        Ok(true) => return Ok(false),
        Ok(false) => {}
        Err(e) => return Err(format!("{}: {e}", folder.display())),
    }
    std::fs::remove_dir(folder).map(|()| true).map_err(|e| format!("{}: {e}", folder.display()))
}

/// How many files are in `folder` (folders not counted, links not followed); at most `cap`
/// entries are looked at: `(count, more)`.
pub fn count_files(folder: &Path, cap: usize) -> (usize, bool) {
    let mut stack = vec![folder.to_path_buf()];
    let (mut files, mut seen) = (0usize, 0usize);
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            if seen >= cap {
                return (files, true);
            }
            seen += 1;
            match e.file_type() {
                Ok(t) if t.is_dir() => stack.push(e.path()),
                Ok(_) => files += 1,
                Err(_) => {}
            }
        }
    }
    (files, false)
}

/// 24 random bits from the operating system (`RandomState`'s keys are seeded by it).
pub fn random24() -> u32 {
    use std::hash::{BuildHasher, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};
    static CALLS: AtomicU64 = AtomicU64::new(0);
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u64(CALLS.fetch_add(1, Ordering::Relaxed));
    (h.finish() & 0x00ff_ffff) as u32
}

/// Today's local date as `yyyymmdd`.
pub fn today() -> String {
    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    crate::handoff::local_time(ms).0.replace('-', "")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hosts_root_comes_from_its_environment() {
        let env = |vars: &'static [(&'static str, &'static str)]| move |k: &str| vars.iter().find(|(n, _)| *n == k).map(|(_, v)| std::ffi::OsString::from(v));
        let dirs = [PathBuf::from("/home/u/.ferrum-server")];
        assert_eq!(host_root(&env(&[("HOME", "/home/u")]), &dirs), Ok(PathBuf::from("/home/u/.local/share/ferrum/scratch")));
        assert_eq!(host_root(&env(&[("HOME", "/home/u"), ("XDG_DATA_HOME", "/d")]), &dirs), Ok(PathBuf::from("/d/ferrum/scratch")));
        assert_eq!(host_root(&env(&[("HOME", "/home/u"), ("XDG_DATA_HOME", "rel"), ("FERRUM_SCRATCH_DIR", "/s")]), &dirs), Ok(PathBuf::from("/s")));
        assert_eq!(host_root(&env(&[("HOME", "/home/u"), ("XDG_DATA_HOME", "rel")]), &dirs), Ok(PathBuf::from("/home/u/.local/share/ferrum/scratch")), "a relative XDG_DATA_HOME is ignored");
        assert!(host_root(&env(&[("FERRUM_SCRATCH_DIR", "/home/u/.ferrum-server/s")]), &dirs).is_err(), "never inside the server's own folder");
        assert!(host_root(&env(&[]), &dirs).is_err());
    }

    fn base() -> (tempfile::TempDir, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let p = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        (d, p)
    }

    #[cfg(unix)]
    fn mode(p: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777
    }

    #[cfg(unix)]
    fn chmod(p: &Path, m: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
    }

    #[test]
    fn names() {
        assert!(is_scratch_name("20261201-0a9fbe"));
        assert_eq!(folder_name("20261201", 0x0a9fbe), "20261201-0a9fbe");
        assert_eq!(folder_name("20261201", 0xff00_0001), "20261201-000001");
        for bad in ["20261201-0A9FBE", "20261201_0a9fbe", "2026121-0a9fbe0", "20261201-0a9fb", "20261201-0a9fbeg", "x20261201-0a9fbe", "", "20261201-0a9fbz", "../20261201-0a9f"] {
            assert!(!is_scratch_name(bad), "{bad}");
        }
        assert!(is_scratch_name(&folder_name(&today(), random24())));
        assert_eq!(today().len(), 8);
    }

    #[test]
    fn create_makes_a_private_folder_under_the_root() {
        let (_d, b) = base();
        let root = b.join("share/ferrum/scratch");
        let f = create_in(&root, "20261201").unwrap();
        assert_eq!(f.parent(), Some(root.as_path()));
        assert!(f.file_name().unwrap().to_str().unwrap().starts_with("20261201-"));
        assert!(is_scratch_in(&root, &f));
        #[cfg(unix)]
        {
            assert_eq!(mode(&root), 0o700);
            assert_eq!(mode(&f), 0o700);
        }
        // a second chat gets another folder
        let g = create_in(&root, "20261201").unwrap();
        assert_ne!(f, g);
        assert!(is_scratch_in(&root, &g));
        // the root is not a scratch folder; a file inside is not one
        assert!(!is_scratch_in(&root, &root));
        std::fs::write(f.join("a.txt"), "x").unwrap();
        assert!(!is_scratch_in(&root, &f.join("a.txt")));
    }

    #[cfg(unix)]
    #[test]
    fn create_is_private_whatever_the_umask() {
        let (_d, b) = base();
        let old = ferrum_platform::private::set_umask(0o002);
        let f = create_in(&b.join("scratch"), "20261201");
        ferrum_platform::private::set_umask(old);
        let f = f.unwrap();
        assert_eq!(mode(&f), 0o700);
        assert_eq!(mode(&b.join("scratch")), 0o700);
    }

    /// Security: only a folder made by [`create_in`] (or one exactly like it) counts.
    #[test]
    fn look_alikes_are_not_scratch() {
        let (_d, b) = base();
        let root = b.join("scratch");
        let real = create_in(&root, "20261201").unwrap();
        // a sibling of the root with a scratch-like name
        let sibling = b.join("20261201-abcdef");
        std::fs::create_dir(&sibling).unwrap();
        #[cfg(unix)]
        chmod(&sibling, 0o700);
        assert!(!is_scratch_in(&root, &sibling), "outside the root");
        // a folder below a scratch folder
        let nested = real.join("20261201-abcdef");
        std::fs::create_dir(&nested).unwrap();
        #[cfg(unix)]
        chmod(&nested, 0o700);
        assert!(!is_scratch_in(&root, &nested), "nested");
        // a folder in the root whose name does not match
        let other = root.join("project");
        std::fs::create_dir(&other).unwrap();
        #[cfg(unix)]
        chmod(&other, 0o700);
        assert!(!is_scratch_in(&root, &other), "name");
        // a path that does not exist
        assert!(!is_scratch_in(&root, &root.join("20261201-000000")), "missing");
        // a `..` spelling of a folder outside
        assert!(!is_scratch_in(&root, &root.join("..").join("20261201-abcdef")), "dot-dot");
        // the real one through a `..` spelling is still the real one
        assert!(is_scratch_in(&root, &real.join("..").join(real.file_name().unwrap())));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_never_scratch() {
        let (_d, b) = base();
        let root = b.join("scratch");
        let real = create_in(&root, "20261201").unwrap();
        // a link in the root, named like a scratch folder, to a project elsewhere
        let project = b.join("project");
        std::fs::create_dir(&project).unwrap();
        chmod(&project, 0o700);
        let link = root.join("20261201-abcdef");
        std::os::unix::fs::symlink(&project, &link).unwrap();
        assert!(!is_scratch_in(&root, &link), "a link to a project");
        // a link elsewhere to the real scratch folder IS that folder (canonical path); but a
        // link in the root to a real scratch folder is a link
        let link2 = root.join("20261201-fedcba");
        std::os::unix::fs::symlink(&real, &link2).unwrap();
        assert!(!is_scratch_in(&root, &link2), "a link in the root");
        // the same without the owner / mode check (Windows has none): the link check alone
        assert!(!is_scratch_as(&root, &link2, None), "a link in the root, no mode check");
        assert!(is_scratch_as(&root, &real, None));
        // the project itself, opened through its own path, is not scratch
        assert!(!is_scratch_in(&root, &project));
        // a scratch root that is a link: nothing below it is scratch
        let elsewhere = b.join("elsewhere");
        let f = create_in(&elsewhere, "20261201").unwrap();
        let linked_root = b.join("linked-root");
        std::os::unix::fs::symlink(&elsewhere, &linked_root).unwrap();
        assert!(!is_scratch_in(&linked_root, &linked_root.join(f.file_name().unwrap())), "the root is a link");
        assert!(!is_scratch_as(&linked_root, &linked_root.join(f.file_name().unwrap()), None), "the root is a link, no mode check");
        // and creating under a root that is a link is refused
        assert!(create_in(&linked_root, "20261201").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn another_users_or_a_shared_folder_is_not_scratch() {
        let (_d, b) = base();
        let root = b.join("scratch");
        let f = create_in(&root, "20261201").unwrap();
        let me = current_uid().unwrap();
        assert!(is_scratch_as(&root, &f, Some(me)));
        // made by another user (the owner check is against the current user)
        assert!(!is_scratch_as(&root, &f, Some(me.wrapping_add(1))), "another owner");
        // group / world access on the folder or the root
        chmod(&f, 0o750);
        assert!(!is_scratch_in(&root, &f), "group-readable folder");
        chmod(&f, 0o700);
        chmod(&root, 0o777);
        assert!(!is_scratch_in(&root, &f), "world-writable root");
        // creating refuses a root that another user could write
        assert!(create_in(&root, "20261201").is_err(), "a shared root is refused");
        chmod(&root, 0o700);
        assert!(is_scratch_in(&root, &f));
    }

    #[test]
    fn a_root_inside_the_editors_folders_is_refused() {
        let (_d, b) = base();
        let cfg = b.join("cfg");
        std::fs::create_dir(&cfg).unwrap();
        let dirs = vec![cfg.clone(), b.join("state")];
        assert!(check_root(&cfg.join("scratch"), &dirs).is_err());
        assert!(check_root(&cfg, &dirs).is_err());
        assert!(check_root(&b.join("state/x/y"), &dirs).is_err(), "a state dir that does not exist yet");
        assert!(check_root(&b.join("data/scratch"), &dirs).is_ok());
        // a root that CONTAINS the editor's folder would let the agent's folder overlap it
        assert!(check_root(&b, &dirs).is_err(), "contains the config dir");
        #[cfg(unix)]
        {
            let alias = b.join("alias");
            std::os::unix::fs::symlink(&cfg, &alias).unwrap();
            assert!(check_root(&alias.join("scratch"), &dirs).is_err(), "through a link");
        }
    }

    #[test]
    fn removing_only_an_empty_scratch_folder() {
        let (_d, b) = base();
        let root = b.join("scratch");
        let f = create_in(&root, "20261201").unwrap();
        std::fs::write(f.join("a.txt"), "x").unwrap();
        std::fs::create_dir(f.join("sub")).unwrap();
        std::fs::write(f.join("sub/b.txt"), "x").unwrap();
        assert_eq!(count_files(&f, 100), (2, false));
        assert!(count_files(&f, 1).1, "bounded");
        assert_eq!(remove_if_empty(&root, &f), Ok(false), "not empty: kept");
        assert!(f.join("sub/b.txt").exists());
        let g = create_in(&root, "20261201").unwrap();
        assert_eq!(remove_if_empty(&root, &g), Ok(true));
        assert!(!g.exists());
        // never a folder that is not scratch
        let p = b.join("project");
        std::fs::create_dir(&p).unwrap();
        assert!(remove_if_empty(&root, &p).is_err());
        assert!(p.exists());
    }
}
