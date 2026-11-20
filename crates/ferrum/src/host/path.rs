//! `HostPath`: a path on the window's host. A local path is a `PathBuf`; a remote path is a
//! `RemotePath` (raw Linux bytes inside the distro). There is no conversion from a remote
//! path to a `PathBuf` (and `RemotePath` has none on Windows), so a remote path can never
//! reach a local filesystem call by accident: code that touches the disk asks for
//! [`HostPath::as_local`] and handles `None`.
//!
//! Display follows VS Code: remote paths are shown as Linux paths (`/home/me/proj`).

use ferrum_remote::RemotePath;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum HostPath {
    Local(PathBuf),
    Remote(RemotePath),
}

impl From<PathBuf> for HostPath {
    fn from(p: PathBuf) -> HostPath {
        HostPath::Local(p)
    }
}

impl From<&Path> for HostPath {
    fn from(p: &Path) -> HostPath {
        HostPath::Local(p.to_path_buf())
    }
}

impl From<RemotePath> for HostPath {
    fn from(p: RemotePath) -> HostPath {
        HostPath::Remote(p)
    }
}

impl HostPath {
    pub fn is_remote(&self) -> bool {
        matches!(self, HostPath::Remote(_))
    }

    /// The local path, if this is one (the only way to reach `std::fs` with a `HostPath`).
    pub fn as_local(&self) -> Option<&Path> {
        match self {
            HostPath::Local(p) => Some(p),
            HostPath::Remote(_) => None,
        }
    }

    pub fn as_remote(&self) -> Option<&RemotePath> {
        match self {
            HostPath::Remote(p) => Some(p),
            HostPath::Local(_) => None,
        }
    }

    /// Append one component or a relative `/`-separated path.
    pub fn join(&self, rel: &str) -> HostPath {
        match self {
            HostPath::Local(p) => HostPath::Local(p.join(rel)),
            HostPath::Remote(p) => HostPath::Remote(p.join_str(rel)),
        }
    }

    pub fn parent(&self) -> Option<HostPath> {
        match self {
            HostPath::Local(p) => p.parent().map(|p| HostPath::Local(p.to_path_buf())),
            HostPath::Remote(p) => p.parent().map(HostPath::Remote),
        }
    }

    /// Last component (lossy UTF-8).
    pub fn file_name(&self) -> Option<String> {
        match self {
            HostPath::Local(p) => p.file_name().map(|n| n.to_string_lossy().into_owned()),
            HostPath::Remote(p) => p.file_name().map(|n| String::from_utf8_lossy(n).into_owned()),
        }
    }

    /// Extension of the last component, without the dot.
    pub fn extension(&self) -> Option<String> {
        let n = self.file_name()?;
        let i = n.rfind('.').filter(|&i| i > 0)?;
        Some(n[i + 1..].to_string())
    }

    /// Component-wise prefix test; a local path never starts with a remote one.
    pub fn starts_with(&self, base: &HostPath) -> bool {
        match (self, base) {
            (HostPath::Local(p), HostPath::Local(b)) => p.starts_with(b),
            (HostPath::Remote(p), HostPath::Remote(b)) => p.starts_with(b),
            _ => false,
        }
    }

    /// The part below `base` with `/` separators (empty for `base` itself).
    pub fn relative_to(&self, base: &HostPath) -> Option<String> {
        match (self, base) {
            (HostPath::Local(p), HostPath::Local(b)) => {
                let r = p.strip_prefix(b).ok()?;
                Some(r.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join("/"))
            }
            (HostPath::Remote(p), HostPath::Remote(b)) => p.strip_prefix(b).map(|r| String::from_utf8_lossy(r).into_owned()),
            _ => None,
        }
    }

    /// `base` + the part of `self` below `from` (rebinding after a move / rename).
    pub fn rebase(&self, from: &HostPath, to: &HostPath) -> Option<HostPath> {
        if self == from {
            return Some(to.clone());
        }
        let rel = self.relative_to(from)?;
        Some(if rel.is_empty() { to.clone() } else { to.join(&rel) })
    }

    /// The form shown to the user (remote: the Linux path).
    pub fn display(&self) -> String {
        match self {
            HostPath::Local(p) => p.display().to_string(),
            HostPath::Remote(p) => p.display().into_owned(),
        }
    }

    /// Path as a command argument (`{"path": ...}`): the display form. A command reads it
    /// back with `Workbench::host_path_arg`, which interprets it on the window's host.
    pub fn to_arg(&self) -> String {
        match self {
            HostPath::Local(p) => p.to_string_lossy().into_owned(),
            HostPath::Remote(p) => p.display().into_owned(),
        }
    }

    /// Lexically normalized (no `.` components, `..` resolved where possible, no trailing
    /// separator). Remote paths are normalized the same way on bytes.
    pub fn normalized(&self) -> HostPath {
        match self {
            HostPath::Local(p) => HostPath::Local(crate::docs::normalize_path(p)),
            HostPath::Remote(p) => HostPath::Remote(normalize_remote(p)),
        }
    }
}

/// A host path as a quick-pick item id: a local path is its string (as before); a remote
/// one is `\u{1}` + its bytes percent-encoded (exact, also for non-UTF-8 names).
pub fn item_id(p: &HostPath) -> String {
    match p {
        HostPath::Local(p) => p.to_string_lossy().into_owned(),
        HostPath::Remote(r) => {
            let k = ferrum_remote::path::remote_key("x", r);
            format!("\u{1}{}", k.split_once(':').map(|x| x.1).unwrap_or(""))
        }
    }
}

/// Inverse of [`item_id`].
pub fn parse_item_id(id: &str) -> Option<HostPath> {
    match id.strip_prefix('\u{1}') {
        Some(enc) => super::launch::percent_decoded_path(enc).map(HostPath::Remote),
        None => Some(HostPath::Local(PathBuf::from(id))),
    }
}

/// Lexical normalization of an absolute Linux path (`/a/./b/../c/` -> `/a/c`).
pub fn normalize_remote(p: &RemotePath) -> RemotePath {
    let mut out: Vec<&[u8]> = Vec::new();
    for c in p.as_bytes().split(|&b| b == b'/') {
        match c {
            b"" | b"." => {}
            b".." => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    let mut b = Vec::new();
    for c in out {
        b.push(b'/');
        b.extend_from_slice(c);
    }
    if b.is_empty() {
        b.push(b'/');
    }
    RemotePath::from_bytes(b).unwrap_or_else(|_| p.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(s: &str) -> HostPath {
        HostPath::Remote(RemotePath::parse(s).unwrap())
    }

    #[test]
    fn remote_ops() {
        let root = r("/home/me/proj");
        let f = root.join("src/main.rs");
        assert_eq!(f.display(), "/home/me/proj/src/main.rs");
        assert_eq!(f.file_name().as_deref(), Some("main.rs"));
        assert_eq!(f.extension().as_deref(), Some("rs"));
        assert!(f.starts_with(&root));
        assert!(!r("/home/me/projx").starts_with(&root));
        assert_eq!(f.relative_to(&root).as_deref(), Some("src/main.rs"));
        assert_eq!(root.relative_to(&root).as_deref(), Some(""));
        assert_eq!(f.parent().unwrap().display(), "/home/me/proj/src");
        assert_eq!(f.rebase(&root.join("src"), &root.join("lib")).unwrap().display(), "/home/me/proj/lib/main.rs");
        assert!(f.as_local().is_none());
        assert_eq!(r("/a/./b/../c/").normalized().display(), "/a/c");
        assert_eq!(r("/..").normalized().display(), "/");
    }

    #[test]
    fn item_ids_round_trip() {
        let odd = HostPath::Remote(RemotePath::from_bytes(b"/home/me/a b%c\xff\n".to_vec()).unwrap());
        for p in [r("/home/me/proj/x.rs"), odd, HostPath::Local(PathBuf::from("/tmp/a b"))] {
            assert_eq!(parse_item_id(&item_id(&p)), Some(p.clone()));
        }
        assert_eq!(item_id(&HostPath::Local(PathBuf::from("/tmp/x"))), "/tmp/x");
    }

    #[test]
    fn local_and_remote_never_mix() {
        let l = HostPath::Local(PathBuf::from("/home/me/proj"));
        let rp = r("/home/me/proj");
        assert_ne!(l, rp);
        assert!(!l.starts_with(&rp));
        assert!(!rp.starts_with(&l));
        assert!(l.relative_to(&rp).is_none());
        assert_eq!(l.display(), rp.display());
    }
}
