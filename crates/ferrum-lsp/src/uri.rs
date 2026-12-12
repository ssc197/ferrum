//! `path <-> file://` URI conversion (percent-encoding aware).

use std::path::{Path, PathBuf};
use std::str::FromStr;

use anyhow::{anyhow, Result};
use lsp_types::Uri;

fn is_unreserved(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~')
}

fn push_encoded(out: &mut String, bytes: &[u8]) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for &b in bytes {
        if is_unreserved(b) || b == b'/' {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 15) as usize] as char);
        }
    }
}

fn percent_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let h = (b[i + 1] as char).to_digit(16);
            let l = (b[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (h, l) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

#[cfg(unix)]
fn path_bytes(p: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    p.as_os_str().as_bytes().to_vec()
}

/// Convert an absolute filesystem path into a `file:///...` URI.
pub fn path_to_uri(path: &Path) -> Result<Uri> {
    if !path.is_absolute() {
        return Err(anyhow!("path is not absolute: {}", path.display()));
    }
    let s = path_uri_string(path);
    Uri::from_str(&s).map_err(|e| anyhow!("invalid uri {s}: {e}"))
}

#[cfg(unix)]
fn path_uri_string(path: &Path) -> String {
    let mut s = String::from("file://");
    push_encoded(&mut s, &path_bytes(path));
    s
}

#[cfg(not(unix))]
fn path_uri_string(path: &Path) -> String {
    windows_path_to_file_uri(&path.to_string_lossy())
}

fn is_drive_letter(b: u8) -> bool {
    b.is_ascii_alphabetic()
}

/// Split `host/share/rest` (after the leading `//`) into `(host, "/share/rest")`.
fn split_unc(r: &str) -> (&str, &str) {
    match r.find('/') {
        Some(i) => (&r[..i], &r[i..]),
        None => (r, ""),
    }
}

/// Convert a Windows-style path string to a `file://` URI string. Pure string
/// processing (works on any platform). Handles drive paths (`C:\a b`; the
/// drive letter is folded to lower case and the colon encoded, as VS Code and
/// language servers expect), verbatim paths (`\\?\C:\a`), UNC paths
/// (`\\server\share\a`, `\\?\UNC\server\share\a`) which become
/// `file://server/share/a`, and forward-slash spellings of the same.
pub fn windows_path_to_file_uri(path: &str) -> String {
    let p = path.replace('\\', "/");
    let (authority, rest) = if let Some(r) = p.strip_prefix("//?/UNC/").or_else(|| p.strip_prefix("//./UNC/")) {
        split_unc(r)
    } else if let Some(r) = p.strip_prefix("//?/").or_else(|| p.strip_prefix("//./")) {
        ("", r)
    } else if let Some(r) = p.strip_prefix("//").filter(|r| !r.starts_with('/')) {
        split_unc(r)
    } else {
        ("", p.as_str())
    };
    let b = rest.as_bytes();
    let rest = if b.len() >= 2 && is_drive_letter(b[0]) && b[1] == b':' && (b.len() == 2 || b[2] == b'/') {
        format!("/{}{}", (b[0] as char).to_ascii_lowercase(), &rest[1..])
    } else if rest.starts_with('/') {
        rest.to_string()
    } else {
        format!("/{rest}")
    };
    let mut out = String::from("file://");
    push_encoded(&mut out, authority.as_bytes());
    push_encoded(&mut out, rest.as_bytes());
    out
}

/// Convert a `file://` URI string to a Windows path string (`C:\a\b`,
/// `\\server\share\a`). Pure string processing. `None` for other schemes.
pub fn file_uri_to_windows_path(uri: &str) -> Option<String> {
    let (scheme, rest) = uri.split_once(':')?;
    if !scheme.eq_ignore_ascii_case("file") {
        return None;
    }
    let rest = rest.strip_prefix("//")?;
    let path_start = rest.find('/').unwrap_or(rest.len());
    let (authority, path) = rest.split_at(path_start);
    let path = path.split(['?', '#']).next().unwrap_or("");
    let decoded = String::from_utf8_lossy(&percent_decode(path)).into_owned();
    let authority = percent_decode_str(authority);
    let b = decoded.as_bytes();
    let local = authority.is_empty() || authority.eq_ignore_ascii_case("localhost");
    let body = if b.len() >= 3 && b[0] == b'/' && is_drive_letter(b[1]) && b[2] == b':' && local {
        format!("{}:{}", (b[1] as char).to_ascii_uppercase(), &decoded[3..])
    } else if local {
        decoded.clone()
    } else {
        format!("//{authority}{decoded}")
    };
    Some(body.replace('/', "\\"))
}

fn percent_decode_str(s: &str) -> String {
    String::from_utf8_lossy(&percent_decode(s)).into_owned()
}

/// Fold the case of a Windows drive letter in a normalized `file:///X%3A/...`
/// (or `file:///X:/...`) URI string so differently-cased spellings compare
/// equal. Anything else is returned unchanged.
pub fn fold_drive_letter(uri: &str) -> String {
    let Some(rest) = uri.strip_prefix("file:///") else { return uri.to_string() };
    let b = rest.as_bytes();
    let colon = if b.len() >= 2 && b[1] == b':' {
        1
    } else if b.len() >= 4 && b[1] == b'%' && b[2] == b'3' && (b[3] == b'A' || b[3] == b'a') {
        3
    } else {
        return uri.to_string();
    };
    let after = b.get(colon + 1).copied();
    if !is_drive_letter(b[0]) || !(after.is_none() || after == Some(b'/')) {
        return uri.to_string();
    }
    format!("file:///{}%3A{}", (b[0] as char).to_ascii_lowercase(), &rest[colon + 1..])
}

/// Convert a `file://` URI into a path. Returns `None` for other schemes.
pub fn uri_to_path(uri: &Uri) -> Option<PathBuf> {
    str_to_path(uri.as_str())
}

fn str_to_path(s: &str) -> Option<PathBuf> {
    let (scheme, rest) = s.split_once(':')?;
    if !scheme.eq_ignore_ascii_case("file") {
        return None;
    }
    let rest = rest.strip_prefix("//")?;
    // authority is up to the next '/'
    let path_start = rest.find('/').unwrap_or(rest.len());
    let (authority, path) = rest.split_at(path_start);
    // UNC hosts are meaningful only where paths can express them (Windows)
    if cfg!(unix) && !(authority.is_empty() || authority.eq_ignore_ascii_case("localhost")) {
        return None;
    }
    let path = path.split(['?', '#']).next().unwrap_or("");
    let bytes = percent_decode(path);
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Some(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
    }
    #[cfg(not(unix))]
    {
        let _ = bytes;
        file_uri_to_windows_path(s).map(PathBuf::from)
    }
}

/// Canonical string form used as a map key: file URIs are decoded and
/// re-encoded so differently-escaped spellings compare equal.
pub fn normalize_uri_str(uri: &str) -> String {
    match str_to_path(uri) {
        Some(p) if p.is_absolute() => fold_drive_letter(&path_uri_string(&p)),
        _ => fold_drive_letter(uri),
    }
}

/// Parse a URI string.
pub fn parse_uri(s: &str) -> Result<Uri> {
    Uri::from_str(s).map_err(|e| anyhow!("invalid uri {s}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn simple() {
        let u = path_to_uri(Path::new("/home/u/a.rs")).unwrap();
        assert_eq!(u.as_str(), "file:///home/u/a.rs");
        assert_eq!(uri_to_path(&u).unwrap(), Path::new("/home/u/a.rs"));
    }

    #[cfg(unix)]
    #[test]
    fn spaces_unicode_roundtrip() {
        for p in ["/tmp/a b/c#d?e%f.rs", "/tmp/ünï/日本語.txt", "/x/a+b=c&d,e;f:g@h"] {
            let u = path_to_uri(Path::new(p)).unwrap();
            assert!(u.as_str().is_ascii());
            assert_eq!(uri_to_path(&u).unwrap(), Path::new(p), "{}", u.as_str());
        }
        let u = path_to_uri(Path::new("/tmp/a b")).unwrap();
        assert_eq!(u.as_str(), "file:///tmp/a%20b");
    }

    #[cfg(unix)]
    #[test]
    fn decode_foreign_spellings() {
        let u = parse_uri("file:///home/me/caf%C3%A9/%7Efoo").unwrap();
        assert_eq!(uri_to_path(&u).unwrap(), Path::new("/home/me/café/~foo"));
        let u = parse_uri("file://localhost/tmp/x").unwrap();
        assert_eq!(uri_to_path(&u).unwrap(), Path::new("/tmp/x"));
        assert!(uri_to_path(&parse_uri("untitled:Untitled-1").unwrap()).is_none());
        assert!(uri_to_path(&parse_uri("file://host/tmp/x").unwrap()).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_relative() {
        assert!(path_to_uri(Path::new("a/b")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn normalize_equates_spellings() {
        assert_eq!(
            normalize_uri_str("file:///tmp/%7Ea/b%20c"),
            normalize_uri_str("file:///tmp/~a/b c".replace(' ', "%20").as_str())
        );
        assert_eq!(normalize_uri_str("untitled:x"), "untitled:x");
    }

    #[test]
    fn bad_percent_sequences_kept() {
        assert_eq!(percent_decode("a%zzb%2"), b"a%zzb%2");
        assert_eq!(percent_decode("%41"), b"A");
    }

    /// The wired-in Windows conversion, through the public API (Windows only).
    #[cfg(windows)]
    #[test]
    fn native_windows_paths_roundtrip() {
        for p in [r"C:\Users\me\a b\c#d.rs", r"D:\x\ü.txt", r"\\srv\share\f.rs"] {
            let u = path_to_uri(Path::new(p)).unwrap();
            assert!(u.as_str().is_ascii());
            assert_eq!(uri_to_path(&u).unwrap(), Path::new(p), "{}", u.as_str());
        }
        assert_eq!(path_to_uri(Path::new(r"C:\a")).unwrap().as_str(), "file:///c%3A/a");
        assert_eq!(normalize_uri_str("file:///C:/a"), normalize_uri_str("file:///c%3A/a"));
        assert!(path_to_uri(Path::new(r"a\b")).is_err());
    }

    #[test]
    fn windows_drive_paths() {
        assert_eq!(windows_path_to_file_uri(r"C:\Users\me\a b.rs"), "file:///c%3A/Users/me/a%20b.rs");
        assert_eq!(windows_path_to_file_uri(r"c:\x"), windows_path_to_file_uri(r"C:/x"));
        assert_eq!(windows_path_to_file_uri(r"D:\"), "file:///d%3A/");
        assert_eq!(windows_path_to_file_uri("C:"), "file:///c%3A");
        // verbatim prefix is dropped
        assert_eq!(windows_path_to_file_uri(r"\\?\C:\Users\me"), "file:///c%3A/Users/me");
        assert_eq!(windows_path_to_file_uri(r"\\.\C:\Users"), "file:///c%3A/Users");
    }

    #[test]
    fn windows_unc_paths() {
        assert_eq!(windows_path_to_file_uri(r"\\srv\share\dir\f.txt"), "file://srv/share/dir/f.txt");
        assert_eq!(windows_path_to_file_uri(r"\\?\UNC\srv\share\f.txt"), "file://srv/share/f.txt");
        assert_eq!(windows_path_to_file_uri(r"\\srv\sh are"), "file://srv/sh%20are");
    }

    #[test]
    fn windows_uri_to_path() {
        assert_eq!(file_uri_to_windows_path("file:///c%3A/Users/me/a%20b.rs").unwrap(), r"C:\Users\me\a b.rs");
        assert_eq!(file_uri_to_windows_path("file:///C:/x").unwrap(), r"C:\x");
        assert_eq!(file_uri_to_windows_path("file:///c%3a/x").unwrap(), r"C:\x");
        assert_eq!(file_uri_to_windows_path("file://srv/share/f.txt").unwrap(), r"\\srv\share\f.txt");
        assert_eq!(file_uri_to_windows_path("file://localhost/c%3A/x").unwrap(), r"C:\x");
        assert!(file_uri_to_windows_path("untitled:x").is_none());
        // round trip
        for p in [r"C:\a b\c.rs", r"\\srv\share\ü.txt"] {
            assert_eq!(file_uri_to_windows_path(&windows_path_to_file_uri(p)).unwrap(), p);
        }
    }

    #[test]
    fn drive_letter_case_is_folded_in_keys() {
        let a = normalize_uri_str("file:///C:/Users/me/a.rs");
        let b = normalize_uri_str("file:///c%3A/Users/me/a.rs");
        let c = normalize_uri_str("file:///C%3a/Users/me/a.rs");
        assert_eq!(a, b);
        assert_eq!(b, c);
        assert_eq!(a, "file:///c%3A/Users/me/a.rs");
        // only the drive letter is folded; the rest of the path stays case-sensitive
        assert_ne!(a, normalize_uri_str("file:///c%3A/users/me/a.rs"));
        // not a drive: untouched
        assert_eq!(fold_drive_letter("file:///Cx/a"), "file:///Cx/a");
        assert_eq!(fold_drive_letter("file:///tmp/a"), "file:///tmp/a");
        assert_eq!(fold_drive_letter("untitled:C:/x"), "untitled:C:/x");
        assert_eq!(fold_drive_letter("file:///C:"), "file:///c%3A");
    }
}
