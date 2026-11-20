//! Canonical paths and path comparison.
//!
//! On Unix these are `std::fs::canonicalize`, `==` and `Path::starts_with`. On Windows,
//! `canonicalize` returns a verbatim path (`\\?\C:\...`) that never compares equal to the
//! spelling users, settings and `PATH` use, and names compare case-insensitively; so
//! [`canonicalize`] strips the verbatim prefix when that is lossless and [`eq`] /
//! [`starts_with`] / [`key`] compare through [`crate::winpath`]. `canonicalize` resolves
//! symbolic links, junctions and other name-surrogate reparse points, and expands 8.3 short
//! names (it is `GetFinalPathNameByHandleW` underneath).

use std::path::{Path, PathBuf};

/// `std::fs::canonicalize`, without the Windows verbatim prefix where dropping it is lossless.
pub fn canonicalize(p: &Path) -> std::io::Result<PathBuf> {
    std::fs::canonicalize(p).map(clean)
}

/// Drop a lossless Windows verbatim prefix (`\\?\C:\x` -> `C:\x`); identity on Unix.
pub fn clean(p: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        match p.to_str() {
            Some(s) => PathBuf::from(crate::winpath::strip_verbatim(s)),
            None => p,
        }
    }
    #[cfg(not(windows))]
    {
        p
    }
}

/// Do `a` and `b` name the same path (Windows: case-insensitive, verbatim-independent)?
pub fn eq(a: &Path, b: &Path) -> bool {
    #[cfg(windows)]
    {
        crate::winpath::eq(&a.to_string_lossy(), &b.to_string_lossy())
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

/// Is `p` equal to or below `base` (component-wise; Windows: case-insensitive)?
pub fn starts_with(p: &Path, base: &Path) -> bool {
    #[cfg(windows)]
    {
        crate::winpath::starts_with(&p.to_string_lossy(), &base.to_string_lossy())
    }
    #[cfg(not(windows))]
    {
        p.starts_with(base)
    }
}

/// `p` relative to `base` when `p` is equal to or below it ([`starts_with`] rules: on
/// Windows case-insensitive and verbatim-independent).
pub fn strip_prefix(p: &Path, base: &Path) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        if !starts_with(p, base) {
            return None;
        }
        let n = crate::winpath::parse(&base.to_string_lossy()).parts.len();
        let parts = crate::winpath::parse(&p.to_string_lossy()).parts;
        Some(PathBuf::from(parts[n.min(parts.len())..].join("\\")))
    }
    #[cfg(not(windows))]
    {
        p.strip_prefix(base).ok().map(Path::to_path_buf)
    }
}

/// A string that is equal for equal paths (map keys, recorded decisions).
pub fn key(p: &Path) -> String {
    #[cfg(windows)]
    {
        crate::winpath::key(&p.to_string_lossy())
    }
    #[cfg(not(windows))]
    {
        p.to_string_lossy().into_owned()
    }
}

/// May `p` be touched at all (stat, canonicalize, open) when it is only legitimate inside
/// one of `roots`? Windows: only when it is on the same drive or UNC share as one of them —
/// merely resolving `\\attacker\share\x` makes Windows authenticate to that server
/// (leaking the user's NTLM credentials), so a path from an untrusted source (a language
/// server, a file in the workspace) is first checked textually. Unix: always true.
pub fn same_volume_as_any(p: &Path, roots: &[PathBuf]) -> bool {
    #[cfg(windows)]
    {
        let ps = p.to_string_lossy();
        roots.iter().any(|r| crate::winpath::same_volume(&ps, &r.to_string_lossy()))
    }
    #[cfg(not(windows))]
    {
        let _ = (p, roots);
        true
    }
}

/// Why this path must never be opened as a regular file (`None`: no objection). Windows:
/// device names, device-namespace paths, pipes, alternate data streams
/// ([`crate::winpath::io_refusal`]). Unix: always `None` (kinds are checked on the opened
/// descriptor instead).
pub fn io_refusal(p: &Path) -> Option<String> {
    #[cfg(windows)]
    {
        crate::winpath::io_refusal(&p.to_string_lossy())
    }
    #[cfg(not(windows))]
    {
        let _ = p;
        None
    }
}

/// The network path a mapped drive letter stands for: `Z:\proj` with `Z:` mapped to
/// `\\wsl.localhost\Ubuntu` -> `\\wsl.localhost\Ubuntu\proj` (`WNetGetConnectionW`).
/// `None` for anything that is not a path on a mapped drive (and always off Windows).
pub fn unmap_network_drive(p: &str) -> Option<String> {
    let b = p.as_bytes();
    if b.len() < 2 || !b[0].is_ascii_alphabetic() || b[1] != b':' || (b.len() > 2 && b[2] != b'\\' && b[2] != b'/') {
        return None;
    }
    let remote = mapped_drive_target(b[0] as char)?;
    let rest = &p[2..];
    Some(format!("{}{}", remote.trim_end_matches(['\\', '/']), rest.replace('/', "\\")))
}

#[cfg(windows)]
fn mapped_drive_target(drive: char) -> Option<String> {
    use windows_sys::Win32::NetworkManagement::WNet::WNetGetConnectionW;
    let local: Vec<u16> = format!("{drive}:").encode_utf16().chain(std::iter::once(0)).collect();
    let mut buf = vec![0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: `local` is NUL-terminated, `buf` holds `len` u16s.
    let r = unsafe { WNetGetConnectionW(local.as_ptr(), buf.as_mut_ptr(), &mut len) };
    if r != 0 {
        return None;
    }
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..n]))
}

#[cfg(not(windows))]
fn mapped_drive_target(_drive: char) -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unix_semantics_are_plain_std() {
        let d = tempfile::tempdir().unwrap();
        let c = canonicalize(d.path()).unwrap();
        if cfg!(unix) {
            assert_eq!(c, std::fs::canonicalize(d.path()).unwrap());
        } else {
            assert!(!c.to_string_lossy().starts_with(r"\\?\"), "verbatim prefix dropped: {c:?}");
        }
        assert!(starts_with(&c.join("a"), &c));
        assert!(eq(&c, &c));
        if cfg!(unix) {
            assert!(!eq(Path::new("/A"), Path::new("/a")), "case-sensitive on Unix");
            assert_eq!(io_refusal(Path::new("/tmp/nul")), None);
        }
    }
}
