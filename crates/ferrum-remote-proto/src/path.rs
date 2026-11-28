//! Remote (Linux) paths and the Windows <-> WSL path translations, without `wslpath`.
//!
//! A [`RemotePath`] is the raw bytes of an absolute Linux path. Linux paths are not
//! guaranteed to be UTF-8, so the bytes are the identity; [`RemotePath::display`] is a
//! lossy form for the UI only. On purpose it has no `AsRef<Path>`, no `Deref`, no
//! `From<PathBuf>` and no conversion to a native path on Windows: Windows code cannot hand
//! one to `std::fs` by accident. The server converts with [`RemotePath::to_native`] /
//! [`RemotePath::from_native`], which exist on Unix only.

use crate::wire::{DecodeError, Reader, Result, Wire};
use std::borrow::Cow;
use std::fmt;

/// Longest path accepted on the wire (Linux `PATH_MAX` is 4096; leave room for joins).
pub const MAX_PATH_BYTES: usize = 16 * 1024;

#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct RemotePath(Vec<u8>);

impl RemotePath {
    /// From raw bytes. No validation beyond "no NUL" (a NUL can never be part of a Linux
    /// path; a peer that sends one gets an error instead of a truncated path).
    pub fn from_bytes(b: Vec<u8>) -> std::result::Result<RemotePath, &'static str> {
        if b.contains(&0) {
            return Err("path contains NUL");
        }
        if b.len() > MAX_PATH_BYTES {
            return Err("path too long");
        }
        Ok(RemotePath(b))
    }

    /// From a UTF-8 spelling such as `/home/me/x`. Panics never; NUL is refused.
    pub fn parse(s: &str) -> std::result::Result<RemotePath, &'static str> {
        RemotePath::from_bytes(s.as_bytes().to_vec())
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.0
    }

    pub fn is_absolute(&self) -> bool {
        self.0.first() == Some(&b'/')
    }

    /// Lossy UTF-8 form for display.
    pub fn display(&self) -> Cow<'_, str> {
        String::from_utf8_lossy(&self.0)
    }

    /// Append one component or a relative path (`/` separated). An absolute `rel`
    /// replaces the path, like `Path::join`.
    pub fn join(&self, rel: &[u8]) -> RemotePath {
        if rel.first() == Some(&b'/') {
            return RemotePath(rel.to_vec());
        }
        let mut b = self.0.clone();
        if !b.ends_with(b"/") && !rel.is_empty() {
            b.push(b'/');
        }
        b.extend_from_slice(rel);
        RemotePath(b)
    }

    pub fn join_str(&self, rel: &str) -> RemotePath {
        self.join(rel.as_bytes())
    }

    /// Without trailing slashes (except the root itself).
    fn trimmed(&self) -> &[u8] {
        let mut b = &self.0[..];
        while b.len() > 1 && b.ends_with(b"/") {
            b = &b[..b.len() - 1];
        }
        b
    }

    pub fn parent(&self) -> Option<RemotePath> {
        let b = self.trimmed();
        if b == b"/" || b.is_empty() {
            return None;
        }
        match b.iter().rposition(|&c| c == b'/') {
            Some(0) => Some(RemotePath(b"/".to_vec())),
            Some(i) => Some(RemotePath(b[..i].to_vec())),
            None => None,
        }
    }

    /// Last component (raw bytes).
    pub fn file_name(&self) -> Option<&[u8]> {
        let b = self.trimmed();
        if b == b"/" || b.is_empty() {
            return None;
        }
        let i = b.iter().rposition(|&c| c == b'/').map_or(0, |i| i + 1);
        Some(&b[i..])
    }

    /// Component-wise prefix test (`/a/b` starts with `/a`, not `/a/bc` with `/a/b`).
    pub fn starts_with(&self, base: &RemotePath) -> bool {
        let (p, b) = (self.trimmed(), base.trimmed());
        if b == b"/" {
            return p.first() == Some(&b'/');
        }
        p == b || (p.starts_with(b) && p.get(b.len()) == Some(&b'/'))
    }

    /// The part after `base`, if `self` lies under it.
    pub fn strip_prefix(&self, base: &RemotePath) -> Option<&[u8]> {
        if !self.starts_with(base) {
            return None;
        }
        let (p, b) = (self.trimmed(), base.trimmed());
        let rest = &p[b.len()..];
        Some(rest.strip_prefix(b"/").unwrap_or(rest))
    }

    /// `file://` URI (RFC 3986 percent-encoding of everything outside the unreserved set
    /// and `/`), as the language servers inside the distro expect it.
    pub fn to_file_uri(&self) -> String {
        let mut s = String::from("file://");
        for &c in &self.0 {
            if c.is_ascii_alphanumeric() || matches!(c, b'/' | b'-' | b'.' | b'_' | b'~') {
                s.push(c as char);
            } else {
                s.push_str(&format!("%{c:02X}"));
            }
        }
        s
    }

    /// Inverse of [`RemotePath::to_file_uri`] (`file:///...` or `file://localhost/...`).
    pub fn from_file_uri(uri: &str) -> Option<RemotePath> {
        let rest = uri.strip_prefix("file://")?;
        let rest = rest.strip_prefix("localhost").unwrap_or(rest);
        if !rest.starts_with('/') {
            return None;
        }
        let b = rest.as_bytes();
        let mut out = Vec::with_capacity(b.len());
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'%' {
                let h = b.get(i + 1..i + 3)?;
                let v = u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok()?;
                out.push(v);
                i += 3;
            } else {
                out.push(b[i]);
                i += 1;
            }
        }
        RemotePath::from_bytes(out).ok()
    }

    /// Native path on the server (Unix only; there is deliberately no Windows equivalent).
    #[cfg(unix)]
    pub fn to_native(&self) -> std::path::PathBuf {
        use std::os::unix::ffi::OsStrExt;
        std::path::PathBuf::from(std::ffi::OsStr::from_bytes(&self.0))
    }

    #[cfg(unix)]
    pub fn from_native(p: &std::path::Path) -> RemotePath {
        use std::os::unix::ffi::OsStrExt;
        RemotePath(p.as_os_str().as_bytes().to_vec())
    }
}

impl fmt::Debug for RemotePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "RemotePath({:?})", self.display())
    }
}

impl Wire for RemotePath {
    fn put(&self, w: &mut Vec<u8>) {
        crate::wire::Bytes(self.0.clone()).put(w)
    }
    fn get(r: &mut Reader<'_>) -> Result<Self> {
        let n = u32::get(r)? as usize;
        if n > MAX_PATH_BYTES {
            return Err(DecodeError::TooLong);
        }
        let b = r.take(n)?;
        RemotePath::from_bytes(b.to_vec()).map_err(DecodeError::Invalid)
    }
    const MIN_SIZE: usize = 4;
}

/// Key under which the client stores per-folder decisions (workspace trust, journals,
/// recent folders) for a folder inside a distro: `wsl+<distro>:<path>`. The path part is
/// the lossy display form with every `%` and non-printable byte percent-encoded, so two
/// different byte paths never share a key.
pub fn remote_key(distro: &str, path: &RemotePath) -> String {
    remote_key_for(&format!("wsl+{distro}"), path)
}

/// [`remote_key`] for any host authority: `<prefix>:<path>` (`ssh-remote+box:/srv/app`,
/// `attached-container+<hex>:/work`).
pub fn remote_key_for(prefix: &str, path: &RemotePath) -> String {
    let mut s = format!("{prefix}:");
    for &c in path.as_bytes() {
        if (0x21..0x7f).contains(&c) && c != b'%' {
            s.push(c as char);
        } else {
            s.push_str(&format!("%{c:02X}"));
        }
    }
    s
}

/// Windows path (`C:\Users\me\x`) -> the distro's view (`/mnt/c/Users/me/x`), given the
/// distro's automount root (`/mnt/` by default; the server reports the real one from
/// `/etc/wsl.conf`). `\\wsl$\<distro>\x` / `\\wsl.localhost\<distro>\x` naming `distro`
/// map to `/x`. Anything else (UNC shares, device paths, relative paths) is `None`.
pub fn windows_to_wsl(win: &str, distro: &str, automount_root: &str) -> Option<RemotePath> {
    let p = win.replace('/', "\\");
    if let Some(rest) = strip_wsl_unc(&p, distro) {
        let mut s = String::from("/");
        s.push_str(&rest.replace('\\', "/"));
        return RemotePath::parse(&squash_slashes(&s)).ok();
    }
    let b = p.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b.len() == 2 || b[2] == b'\\') {
        if p.starts_with("\\\\") {
            return None;
        }
        let drive = (b[0] as char).to_ascii_lowercase();
        let root = automount_root.trim_end_matches('/');
        let rest = p.get(2..).unwrap_or("").replace('\\', "/");
        let s = format!("{root}/{drive}{rest}");
        return RemotePath::parse(&squash_slashes(&s)).ok();
    }
    None
}

/// `\\wsl$\<distro>\rest` or `\\wsl.localhost\<distro>\rest` -> `rest` (case-insensitive
/// host and distro, as Windows compares them).
fn strip_wsl_unc<'a>(p: &'a str, distro: &str) -> Option<&'a str> {
    let lower = p.to_ascii_lowercase();
    for host in ["\\\\wsl$\\", "\\\\wsl.localhost\\", "\\\\?\\unc\\wsl$\\", "\\\\?\\unc\\wsl.localhost\\"] {
        if let Some(r) = lower.strip_prefix(host) {
            let d = distro.to_ascii_lowercase();
            if let Some(after) = r.strip_prefix(&d)
                && (after.is_empty() || after.starts_with('\\'))
            {
                let start = p.len() - after.len();
                return Some(p[start..].trim_start_matches('\\'));
            }
        }
    }
    None
}

/// The distro named by a `\\wsl$\<distro>\...` / `\\wsl.localhost\<distro>\...` path (the
/// "this is a WSL path: reopen it in WSL?" prompt).
pub fn wsl_unc_distro(win: &str) -> Option<String> {
    let p = win.replace('/', "\\");
    let lower = p.to_ascii_lowercase();
    for host in ["\\\\wsl$\\", "\\\\wsl.localhost\\", "\\\\?\\unc\\wsl$\\", "\\\\?\\unc\\wsl.localhost\\"] {
        if lower.starts_with(host) {
            let rest = &p[host.len()..];
            let d = rest.split('\\').next().unwrap_or("");
            return (!d.is_empty()).then(|| d.to_string());
        }
    }
    None
}

/// The distro's view of a path -> Windows: `/mnt/c/x` -> `C:\x` (under the automount root),
/// anything else -> `\\wsl.localhost\<distro>\...`. Non-UTF-8 paths have no Windows
/// spelling (`None`).
pub fn wsl_to_windows(p: &RemotePath, distro: &str, automount_root: &str) -> Option<String> {
    let s = std::str::from_utf8(p.as_bytes()).ok()?;
    if !s.starts_with('/') {
        return None;
    }
    let root = format!("{}/", automount_root.trim_end_matches('/'));
    if let Some(rest) = s.strip_prefix(&root) {
        let mut it = rest.splitn(2, '/');
        let drive = it.next().unwrap_or("");
        if drive.len() == 1 && drive.as_bytes()[0].is_ascii_alphabetic() {
            let tail = it.next().unwrap_or("").replace('/', "\\");
            return Some(format!("{}:\\{tail}", drive.to_ascii_uppercase()));
        }
    }
    let tail = s.trim_end_matches('/').replace('/', "\\");
    Some(if tail.is_empty() { format!("\\\\wsl.localhost\\{distro}\\") } else { format!("\\\\wsl.localhost\\{distro}{tail}") })
}

fn squash_slashes(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev = false;
    for c in s.chars() {
        if c == '/' {
            if !prev {
                out.push(c);
            }
            prev = true;
        } else {
            out.push(c);
            prev = false;
        }
    }
    if out.len() > 1 && out.ends_with('/') {
        out.pop();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rp(s: &str) -> RemotePath {
        RemotePath::parse(s).unwrap()
    }

    #[test]
    fn components() {
        assert_eq!(rp("/a/b/c").parent(), Some(rp("/a/b")));
        assert_eq!(rp("/a").parent(), Some(rp("/")));
        assert_eq!(rp("/").parent(), None);
        assert_eq!(rp("/a/b/").file_name(), Some(&b"b"[..]));
        assert!(rp("/a/b").starts_with(&rp("/a")));
        assert!(!rp("/a/bc").starts_with(&rp("/a/b")));
        assert!(rp("/a").starts_with(&rp("/")));
        assert_eq!(rp("/a/b/c").strip_prefix(&rp("/a")), Some(&b"b/c"[..]));
        assert_eq!(rp("/a").join(b"x"), rp("/a/x"));
        assert_eq!(rp("/").join(b"x"), rp("/x"));
        assert!(RemotePath::from_bytes(b"/a\0b".to_vec()).is_err());
    }

    #[test]
    fn uris() {
        let p = RemotePath::from_bytes(b"/home/me/a b/\xff%.rs".to_vec()).unwrap();
        let u = p.to_file_uri();
        assert_eq!(u, "file:///home/me/a%20b/%FF%25.rs");
        assert_eq!(RemotePath::from_file_uri(&u), Some(p));
        assert_eq!(RemotePath::from_file_uri("file://localhost/x"), Some(rp("/x")));
        assert_eq!(RemotePath::from_file_uri("file:///x%zz"), None);
    }

    #[test]
    fn keys_do_not_collide() {
        let a = RemotePath::from_bytes(b"/x/\xff".to_vec()).unwrap();
        let b = rp("/x/%FF");
        assert_ne!(remote_key("Ubuntu", &a), remote_key("Ubuntu", &b));
        assert_eq!(remote_key("Ubuntu", &rp("/home/me")), "wsl+Ubuntu:/home/me");
    }

    #[test]
    fn translation() {
        assert_eq!(windows_to_wsl(r"C:\Users\me\x", "Ubuntu", "/mnt/"), Some(rp("/mnt/c/Users/me/x")));
        assert_eq!(windows_to_wsl(r"d:\", "Ubuntu", "/mnt"), Some(rp("/mnt/d")));
        assert_eq!(windows_to_wsl(r"\\wsl$\Ubuntu\home\me", "ubuntu", "/mnt/"), Some(rp("/home/me")));
        assert_eq!(windows_to_wsl(r"\\wsl.localhost\Ubuntu\", "Ubuntu", "/mnt/"), Some(rp("/")));
        assert_eq!(windows_to_wsl(r"\\wsl.localhost\Debian\x", "Ubuntu", "/mnt/"), None);
        assert_eq!(windows_to_wsl(r"\\server\share\x", "Ubuntu", "/mnt/"), None);
        assert_eq!(windows_to_wsl(r"rel\x", "Ubuntu", "/mnt/"), None);
        assert_eq!(wsl_to_windows(&rp("/mnt/c/Users/me"), "Ubuntu", "/mnt/"), Some(r"C:\Users\me".into()));
        assert_eq!(wsl_to_windows(&rp("/home/me/x"), "Ubuntu", "/mnt/"), Some(r"\\wsl.localhost\Ubuntu\home\me\x".into()));
        assert_eq!(wsl_to_windows(&rp("/"), "Ubuntu", "/mnt/"), Some(r"\\wsl.localhost\Ubuntu\".into()));
        assert_eq!(wsl_unc_distro(r"\\wsl.localhost\Ubuntu-24.04\home"), Some("Ubuntu-24.04".into()));
        assert_eq!(wsl_unc_distro(r"C:\x"), None);
    }
}
