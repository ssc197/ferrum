//! Parsing what dialog helpers print (pure, tested everywhere).
//!
//! A path from a helper is untrusted text: control characters (a newline in a file name
//! would make one path look like two; an escape sequence would reach logs and the UI) make
//! the whole answer rejected rather than guessed at.

use std::ffi::OsString;
use std::path::PathBuf;

/// Unit separator: what we ask `zenity --multiple` to put between paths (cannot appear in a
/// path we accept).
pub const ZENITY_SEPARATOR: &str = "\u{1f}";

/// Largest helper output we read (a path list).
pub const MAX_OUTPUT: usize = 1 << 20;

/// Does `b` contain a control character (C0, DEL)?
pub fn has_control(b: &[u8]) -> bool {
    b.iter().any(|&c| c < 0x20 || c == 0x7f)
}

fn bytes_to_path(b: &[u8]) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        PathBuf::from(OsString::from_vec(b.to_vec()))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(OsString::from(String::from_utf8_lossy(b).into_owned()))
    }
}

/// One absolute path, no control characters.
fn one_path(b: &[u8], what: &str) -> Result<PathBuf, String> {
    if b.is_empty() {
        return Err(format!("{what} returned an empty path"));
    }
    if has_control(b) {
        return Err(format!("{what} returned a path with control characters; refusing it"));
    }
    if !(b.starts_with(b"/") || is_windows_absolute(b)) {
        return Err(format!("{what} returned a path that is not absolute"));
    }
    Ok(bytes_to_path(b))
}

fn is_windows_absolute(b: &[u8]) -> bool {
    (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')) || b.starts_with(b"\\\\")
}

/// Strip exactly one trailing line ending (`\n` or `\r\n`).
fn strip_one_newline(b: &[u8]) -> &[u8] {
    if let Some(x) = b.strip_suffix(b"\r\n") {
        x
    } else if let Some(x) = b.strip_suffix(b"\n") {
        x
    } else {
        b
    }
}

/// `zenity --file-selection` output (exit code 0): one path + newline, or with
/// `--multiple --separator=<US>` several paths separated by [`ZENITY_SEPARATOR`].
pub fn zenity_output(out: &[u8], multiple: bool) -> Result<Vec<PathBuf>, String> {
    if out.len() > MAX_OUTPUT {
        return Err("zenity printed too much output".into());
    }
    let body = strip_one_newline(out);
    let parts: Vec<&[u8]> = if multiple { body.split(|&c| c == 0x1f).collect() } else { vec![body] };
    parts.into_iter().map(|p| one_path(p, "zenity")).collect()
}

/// `kdialog` output (exit code 0): one path + newline; with `--multiple --separate-output`
/// one path per line. A file name containing a newline cannot be told apart from two
/// paths, so with `multiple` every line must name an existing entry (`exists`), else the
/// answer is rejected.
pub fn kdialog_output(out: &[u8], multiple: bool, exists: &dyn Fn(&std::path::Path) -> bool) -> Result<Vec<PathBuf>, String> {
    if out.len() > MAX_OUTPUT {
        return Err("kdialog printed too much output".into());
    }
    let body = strip_one_newline(out);
    if !multiple {
        return one_path(body, "kdialog").map(|p| vec![p]);
    }
    let mut v = Vec::new();
    for line in body.split(|&c| c == b'\n') {
        let p = one_path(line, "kdialog")?;
        if !exists(&p) {
            return Err("kdialog returned a path that does not exist (a file name with a line break?); refusing the answer".into());
        }
        v.push(p);
    }
    Ok(v)
}

/// What the WSL PowerShell helper script printed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PsOutput {
    Cancelled,
    /// Windows paths (decoded from base64 UTF-8).
    Paths(Vec<String>),
    /// The `probe` kind: the decoded inputs echoed back (tests).
    Probe(String),
}

/// Parse the helper script's output: `CANCEL`, or `PATH <base64>` lines, or `PROBE <base64>`.
pub fn powershell_output(out: &[u8]) -> Result<PsOutput, String> {
    if out.len() > MAX_OUTPUT {
        return Err("powershell printed too much output".into());
    }
    let text = std::str::from_utf8(out).map_err(|_| "powershell output is not text".to_string())?;
    let text = text.trim_start_matches('\u{feff}');
    let mut paths = Vec::new();
    for line in text.split('\n').map(|l| l.trim_end_matches('\r')).filter(|l| !l.trim().is_empty()) {
        if line == "CANCEL" {
            return if paths.is_empty() { Ok(PsOutput::Cancelled) } else { Err("unexpected powershell output".into()) };
        }
        if let Some(b) = line.strip_prefix("PROBE ") {
            let s = String::from_utf8(base64_decode(b.trim())?).map_err(|_| "probe is not UTF-8".to_string())?;
            return Ok(PsOutput::Probe(s));
        }
        let Some(b) = line.strip_prefix("PATH ") else {
            return Err(format!("unexpected powershell output: {:?}", line.chars().take(80).collect::<String>()));
        };
        let bytes = base64_decode(b.trim())?;
        if has_control(&bytes) {
            return Err("the Windows dialog returned a path with control characters; refusing it".into());
        }
        let s = String::from_utf8(bytes).map_err(|_| "the Windows dialog returned a path that is not UTF-8".to_string())?;
        if !is_windows_absolute(s.as_bytes()) {
            return Err("the Windows dialog returned a path that is not absolute".into());
        }
        paths.push(s);
    }
    if paths.is_empty() { Err("powershell printed nothing".into()) } else { Ok(PsOutput::Paths(paths)) }
}

/// `wslpath -u` output: one absolute Linux path + newline.
pub fn wslpath_output(out: &[u8]) -> Result<PathBuf, String> {
    one_path(strip_one_newline(out), "wslpath").and_then(|p| {
        if p.to_string_lossy().starts_with('/') { Ok(p) } else { Err("wslpath returned a path that is not a Linux path".into()) }
    })
}

/// `file://` URI (portal answers) -> path. Only local files: the host must be empty or
/// `localhost`; percent escapes are decoded to bytes; control characters are refused.
pub fn file_uri_to_path(uri: &str) -> Result<PathBuf, String> {
    let rest = uri.strip_prefix("file://").ok_or_else(|| format!("not a local file: {}", uri.chars().take(80).collect::<String>()))?;
    let path = if rest.starts_with('/') {
        rest
    } else if let Some(r) = rest.strip_prefix("localhost") {
        r
    } else {
        return Err("the dialog returned a file on another host; refusing it".into());
    };
    let path = path.split(['?', '#']).next().unwrap_or("");
    let mut out = Vec::with_capacity(path.len());
    let b = path.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = |c: u8| (c as char).to_digit(16);
            match (b.get(i + 1).and_then(|&c| hex(c)), b.get(i + 2).and_then(|&c| hex(c))) {
                (Some(h), Some(l)) => {
                    out.push((h * 16 + l) as u8);
                    i += 3;
                    continue;
                }
                _ => return Err("malformed escape in file URI".into()),
            }
        }
        out.push(b[i]);
        i += 1;
    }
    one_path(&out, "the portal")
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard base64 (with padding).
pub fn base64_encode(data: &[u8]) -> String {
    let mut s = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for k in 0..4 {
            if k <= c.len() {
                s.push(B64[(n >> (18 - 6 * k) & 63) as usize] as char);
            } else {
                s.push('=');
            }
        }
    }
    s
}

pub fn base64_decode(s: &str) -> Result<Vec<u8>, String> {
    let s = s.trim_end_matches('=');
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut acc = 0u32;
    let mut bits = 0;
    for c in s.bytes() {
        let v = B64.iter().position(|&x| x == c).ok_or_else(|| "invalid base64".to_string())? as u32;
        acc = acc << 6 | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits & 0xff) as u8);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zenity_single_and_multiple() {
        assert_eq!(zenity_output(b"/home/me/a b.txt\n", false).unwrap(), vec![PathBuf::from("/home/me/a b.txt")]);
        assert_eq!(zenity_output(b"/a\x1f/b c\n", true).unwrap(), vec![PathBuf::from("/a"), PathBuf::from("/b c")]);
        // A newline inside the answer (two lines, or a file name with a line break) is refused.
        assert!(zenity_output(b"/a\n/b\n", false).is_err());
        assert!(zenity_output(b"/a\n/b\n", true).is_err());
        assert!(zenity_output(b"/a\x1b[31m\n", false).is_err(), "escape sequences");
        assert!(zenity_output(b"/a\x7f\n", false).is_err());
        assert!(zenity_output(b"relative\n", false).is_err());
        assert!(zenity_output(b"\n", false).is_err());
        assert!(zenity_output(b"", false).is_err());
        assert!(zenity_output(b"/a\x1f\n", true).is_err(), "empty element");
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_paths_survive_on_unix() {
        use std::os::unix::ffi::OsStrExt;
        let p = zenity_output(b"/x/\xff\xfe\n", false).unwrap();
        assert_eq!(p[0].as_os_str().as_bytes(), b"/x/\xff\xfe");
    }

    #[test]
    fn kdialog_multiple_lines_must_exist() {
        let exists = |p: &std::path::Path| p == std::path::Path::new("/a") || p == std::path::Path::new("/b");
        assert_eq!(kdialog_output(b"/a\n/b\n", true, &exists).unwrap().len(), 2);
        // "/a\nevil" (one file whose name has a line break) is not taken as two paths.
        assert!(kdialog_output(b"/a\n/b\nx\n", true, &exists).is_err());
        assert!(kdialog_output(b"/a\n/c\n", true, &exists).is_err());
        assert!(kdialog_output(b"/a\n/b\n", false, &exists).is_err(), "single answers have one line");
        assert_eq!(kdialog_output(b"/only\n", false, &exists).unwrap(), vec![PathBuf::from("/only")]);
        assert!(kdialog_output(b"/a\tb\n", false, &exists).is_err());
    }

    #[test]
    fn powershell_protocol() {
        assert_eq!(powershell_output(b"CANCEL").unwrap(), PsOutput::Cancelled);
        let p = format!("PATH {}\r\nPATH {}\r\n", base64_encode("C:\\Users\\me\\ä.txt".as_bytes()), base64_encode(b"\\\\server\\share\\x"));
        assert_eq!(powershell_output(p.as_bytes()).unwrap(), PsOutput::Paths(vec!["C:\\Users\\me\\ä.txt".into(), "\\\\server\\share\\x".into()]));
        let bad = format!("PATH {}\n", base64_encode(b"C:\\a\nb"));
        assert!(powershell_output(bad.as_bytes()).is_err(), "newline inside a decoded path");
        assert!(powershell_output(format!("PATH {}\n", base64_encode(b"relative")).as_bytes()).is_err());
        assert!(powershell_output(b"C:\\plain\\text\n").is_err());
        assert!(powershell_output(b"PATH !!!\n").is_err());
        assert!(powershell_output(b"").is_err());
        assert_eq!(powershell_output(format!("PROBE {}", base64_encode("x y".as_bytes())).as_bytes()).unwrap(), PsOutput::Probe("x y".into()));
    }

    #[test]
    fn file_uris() {
        assert_eq!(file_uri_to_path("file:///home/me/a%20b.txt").unwrap(), PathBuf::from("/home/me/a b.txt"));
        assert_eq!(file_uri_to_path("file://localhost/tmp/x").unwrap(), PathBuf::from("/tmp/x"));
        assert_eq!(file_uri_to_path("file:///tmp/%C3%A4").unwrap(), PathBuf::from("/tmp/ä"));
        assert!(file_uri_to_path("file:///tmp/a%0Ab").is_err(), "encoded newline");
        assert!(file_uri_to_path("file://evil.example/share/x").is_err());
        assert!(file_uri_to_path("https://example.com/x").is_err());
        assert!(file_uri_to_path("file:///tmp/%zz").is_err());
        assert!(file_uri_to_path("file://").is_err());
    }

    #[test]
    fn wslpath() {
        assert_eq!(wslpath_output(b"/mnt/c/Users/me\n").unwrap(), PathBuf::from("/mnt/c/Users/me"));
        assert!(wslpath_output(b"/mnt/c/a\n/b\n").is_err());
        assert!(wslpath_output(b"C:\\x\n").is_err());
    }

    #[test]
    fn base64_roundtrip() {
        for s in [&b""[..], b"f", b"fo", b"foo", b"foob", b"fooba", b"foobar", "ä€😀".as_bytes()] {
            assert_eq!(base64_decode(&base64_encode(s)).unwrap(), s);
        }
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
    }
}
