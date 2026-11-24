//! Paths and file reads of the bridges.
//!
//! * [`normalize`]: every path a native agent names becomes absolute and LEXICALLY
//!   normalised (no `.` / `..` components, no repeated separators) before anyone judges it;
//!   symlinks are not resolved here (Ferrum's policy does that). A path that cannot be
//!   normalised inside its root (`/..`, a drive-relative `C:x`, an empty path, a NUL) is
//!   passed through as joined, `..` kept, so the policy refuses it.
//! * [`FileView`]: the only way a bridge reads a file to show old text. The default
//!   ([`RootsFileView`]) reads regular files inside the session's workspace roots, size
//!   bounded; the app can plug Ferrum's policy in through
//!   [`crate::bridge::BridgeOptions::file_view`].

use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Path syntax of the platform the agent runs on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    Unix,
    /// `\` and `/` separate; `C:\`, `\\server\share\`, `\\?\` prefixes; trailing dots and
    /// spaces of a component are ignored (as Windows does).
    Windows,
}

impl Style {
    pub fn native() -> Style {
        if cfg!(windows) { Style::Windows } else { Style::Unix }
    }

    /// The path style of the host an ABSOLUTE working directory belongs to. A session's
    /// `cwd` was checked to be absolute by its host's rules before it got here, so this
    /// is exact: an editor on Windows gets `/home/me/proj` only from a Linux host (a
    /// Windows absolute path never starts with a single slash; `\\x` / `/x` is not absolute
    /// there), and such a path must not be split at `\\`, compared without case or given
    /// drive-letter rules.
    pub fn of_cwd(cwd: &str) -> Style {
        Self::of_cwd_on(cwd, cfg!(windows))
    }

    /// [`Self::of_cwd`] for an editor built for Windows (`true`) or not (tests run both).
    pub fn of_cwd_on(cwd: &str, windows_editor: bool) -> Style {
        if !windows_editor || (cwd.starts_with('/') && !cwd.starts_with("//")) { Style::Unix } else { Style::Windows }
    }
}

/// A normalised path, or the joined input when it cannot be normalised (`ok == false`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Norm {
    pub path: PathBuf,
    pub ok: bool,
}

/// [`normalize_with`] in the path style of `cwd`'s host ([`Style::of_cwd`]).
pub fn normalize(cwd: &Path, p: &str) -> Norm {
    let c = cwd.to_string_lossy();
    normalize_with(Style::of_cwd(&c), &c, p)
}

/// `p` made absolute against `cwd` and lexically normalised (pure: no file system access).
pub fn normalize_with(style: Style, cwd: &str, p: &str) -> Norm {
    let joined = |c: &str, p: &str| -> String {
        if p.is_empty() {
            return c.to_string();
        }
        let sep = if style == Style::Windows { '\\' } else { '/' };
        if c.ends_with('/') || (style == Style::Windows && c.ends_with('\\')) { format!("{c}{p}") } else { format!("{c}{sep}{p}") }
    };
    let bad = |s: String| Norm { path: PathBuf::from(s), ok: false };
    if p.is_empty() || p.contains('\0') {
        return bad(joined(cwd, p));
    }
    let (prefix, rest) = match split_root(style, p) {
        Root::Absolute(prefix, rest) => (prefix, rest.to_string()),
        Root::DriveRelative => return bad(p.to_string()),
        Root::Relative => match split_root(style, cwd) {
            Root::Absolute(prefix, rest) => (prefix, format!("{rest}{}{p}", if style == Style::Windows { '\\' } else { '/' })),
            _ => return bad(joined(cwd, p)),
        },
    };
    let is_sep = |c: char| c == '/' || (style == Style::Windows && c == '\\');
    let mut stack: Vec<String> = Vec::new();
    for raw in rest.split(is_sep) {
        let comp = if style == Style::Windows { raw.trim_end_matches(['.', ' ']) } else { raw };
        // Windows: "..." / ". ." trim to "" (the same directory); "..": parent
        let comp = if style == Style::Windows && comp.is_empty() && raw.starts_with("..") && raw.trim_end_matches(' ') == ".." { ".." } else { comp };
        match comp {
            "" | "." => {}
            ".." => {
                if stack.pop().is_none() {
                    // climbs above the root: not normalisable
                    return bad(if matches!(split_root(style, p), Root::Absolute(..)) { p.to_string() } else { joined(cwd, p) });
                }
            }
            c => stack.push(c.to_string()),
        }
    }
    let sep = if style == Style::Windows { "\\" } else { "/" };
    let body = stack.join(sep);
    let out = if prefix.ends_with(sep) || prefix.is_empty() { format!("{prefix}{body}") } else { format!("{prefix}{sep}{body}") };
    Norm { path: PathBuf::from(if out.is_empty() { sep.to_string() } else { out }), ok: true }
}

enum Root<'a> {
    /// (the root prefix, e.g. `/`, `C:\`, `\\server\share\`; the rest)
    Absolute(String, &'a str),
    /// `C:x` (relative to the drive's own current directory)
    DriveRelative,
    Relative,
}

fn split_root(style: Style, p: &str) -> Root<'_> {
    match style {
        Style::Unix => match p.strip_prefix('/') {
            Some(rest) => Root::Absolute("/".into(), rest),
            None => Root::Relative,
        },
        Style::Windows => {
            let b = p.as_bytes();
            let sep = |c: u8| c == b'\\' || c == b'/';
            if b.len() >= 4 && sep(b[0]) && sep(b[1]) && (b[2] == b'?' || b[2] == b'.') && sep(b[3]) {
                // \\?\C:\x or \\?\UNC\server\share\x (verbatim: kept as given after the prefix)
                let rest = &p[4..];
                return match split_root(style, rest) {
                    Root::Absolute(pre, r) => Root::Absolute(format!("\\\\?\\{pre}"), r),
                    _ if rest.len() >= 4 && rest[..4].eq_ignore_ascii_case("UNC\\") => unc(&rest[4..], "\\\\?\\UNC\\"),
                    _ => Root::DriveRelative,
                };
            }
            if b.len() >= 2 && sep(b[0]) && sep(b[1]) {
                return unc(&p[2..], "\\\\");
            }
            if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
                if b.len() >= 3 && sep(b[2]) {
                    return Root::Absolute(format!("{}:\\", (b[0] as char).to_ascii_uppercase()), &p[3..]);
                }
                return Root::DriveRelative;
            }
            if !b.is_empty() && sep(b[0]) {
                // \x: relative to the current drive's root: not normalisable without it
                return Root::DriveRelative;
            }
            Root::Relative
        }
    }
}

/// `server\share\rest` after a UNC prefix.
fn unc<'a>(p: &'a str, prefix: &str) -> Root<'a> {
    let mut it = p.splitn(3, ['\\', '/']);
    let (Some(server), Some(share)) = (it.next(), it.next()) else { return Root::DriveRelative };
    if server.is_empty() || share.is_empty() || server == "." || server == ".." || share == "." || share == ".." {
        return Root::DriveRelative;
    }
    Root::Absolute(format!("{prefix}{server}\\{share}\\"), it.next().unwrap_or(""))
}

// ---------------------------------------------------------------- reading files

/// Why a file was not read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotRead {
    Missing,
    Outside,
    NotRegular,
    TooLarge(u64),
    NotText,
    Refused(String),
}

impl NotRead {
    pub fn why(&self) -> String {
        match self {
            NotRead::Missing => "it does not exist".into(),
            NotRead::Outside => "it is outside the workspace".into(),
            NotRead::NotRegular => "it is not a regular file".into(),
            NotRead::TooLarge(n) => format!("it is too large ({n} bytes)"),
            NotRead::NotText => "it is not UTF-8 text".into(),
            NotRead::Refused(w) => w.clone(),
        }
    }
}

/// How a bridge reads a file to show its current text (old text of a diff).
pub trait FileView: Send + Sync {
    /// The text of `path` (absolute, normalised) if it may be shown: inside one of `roots`,
    /// a regular file, at most `max` bytes, UTF-8.
    fn read(&self, roots: &[PathBuf], path: &Path, max: u64) -> Result<String, NotRead>;

    /// The real location of an existing DIRECTORY (links resolved) on the file's host,
    /// `None` when it is not one. The default asks this machine.
    fn real_dir(&self, path: &Path) -> Option<PathBuf> {
        std::fs::canonicalize(path).ok().filter(|r| r.is_dir())
    }

    /// Where a write to `path` lands: the longest existing prefix with links resolved
    /// (a final link too), plus the rest. `None` when it cannot be told.
    fn real_target(&self, path: &Path) -> Option<PathBuf> {
        let mut rest: Vec<&std::ffi::OsStr> = Vec::new();
        let mut cur = path;
        loop {
            if let Ok(r) = std::fs::canonicalize(cur) {
                let mut out = r;
                for c in rest.iter().rev() {
                    out.push(c);
                }
                return Some(out);
            }
            // a dangling link: where it points is not known
            if std::fs::symlink_metadata(cur).is_ok() {
                return None;
            }
            rest.push(cur.file_name()?);
            cur = cur.parent()?;
        }
    }

    /// The path rules of the host the files are on.
    fn rules(&self) -> crate::pathrules::PathRules {
        crate::pathrules::PathRules::Host
    }
}

impl std::fmt::Debug for dyn FileView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FileView")
    }
}

/// The default [`FileView`]: inside the workspace roots (after resolving links), regular
/// files only, size-bounded. No policy beyond that: the app plugs Ferrum's policy in.
#[derive(Clone, Copy, Debug, Default)]
pub struct RootsFileView;

impl FileView for RootsFileView {
    fn read(&self, roots: &[PathBuf], path: &Path, max: u64) -> Result<String, NotRead> {
        if !path.is_absolute() || path.components().any(|c| matches!(c, std::path::Component::ParentDir | std::path::Component::CurDir)) {
            return Err(NotRead::Outside);
        }
        let inside_lexically = roots.iter().any(|r| path.starts_with(r));
        if !inside_lexically {
            return Err(NotRead::Outside);
        }
        let real = match std::fs::canonicalize(path) {
            Ok(r) => r,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(NotRead::Missing),
            Err(e) => return Err(NotRead::Refused(e.to_string())),
        };
        let inside = roots.iter().any(|r| std::fs::canonicalize(r).is_ok_and(|rr| real.starts_with(rr)));
        if !inside {
            return Err(NotRead::Outside);
        }
        let m = std::fs::metadata(&real).map_err(|e| NotRead::Refused(e.to_string()))?;
        if !m.is_file() {
            return Err(NotRead::NotRegular);
        }
        if m.len() > max {
            return Err(NotRead::TooLarge(m.len()));
        }
        let f = std::fs::File::open(&real).map_err(|e| NotRead::Refused(e.to_string()))?;
        let mut b = Vec::new();
        std::io::Read::read_to_end(&mut std::io::Read::take(f, max + 1), &mut b).map_err(|e| NotRead::Refused(e.to_string()))?;
        if b.len() as u64 > max {
            return Err(NotRead::TooLarge(b.len() as u64));
        }
        String::from_utf8(b).map_err(|_| NotRead::NotText)
    }
}

/// The file view of a bridge: the given one or the default.
pub fn view_or_default(v: Option<&Arc<dyn FileView>>) -> Arc<dyn FileView> {
    v.cloned().unwrap_or_else(|| Arc::new(RootsFileView))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Windows editor with a folder in a Linux distribution: the session's working
    /// directory decides the path style, not the machine the editor was built for.
    #[test]
    fn the_path_style_is_the_agents_hosts_not_the_editors() {
        // an editor built for Windows
        assert_eq!(Style::of_cwd_on("/home/me/proj", true), Style::Unix, "a Linux folder in a Windows editor");
        assert_eq!(Style::of_cwd_on("C:\\Users\\me\\proj", true), Style::Windows);
        assert_eq!(Style::of_cwd_on("\\\\wsl.localhost\\Ubuntu\\home\\me", true), Style::Windows, "a UNC folder is a Windows folder");
        assert_eq!(Style::of_cwd_on("//server/share/x", true), Style::Windows);
        // an editor built for Linux / macOS
        assert_eq!(Style::of_cwd_on("/home/me/proj", false), Style::Unix);
        // what the Unix style does with a Linux agent's paths, whatever the editor is:
        let n = |p: &str| {
            let n = normalize_with(Style::of_cwd_on("/home/me/proj", true), "/home/me/proj", p);
            (n.path.to_string_lossy().into_owned(), n.ok)
        };
        assert_eq!(n("src/a.rs"), ("/home/me/proj/src/a.rs".into(), true), "joined with `/`, never `\\`");
        assert_eq!(n("../outside.txt"), ("/home/me/outside.txt".into(), true), "`..` is resolved before anyone judges the path");
        assert_eq!(n("a\\..\\..\\x"), ("/home/me/proj/a\\..\\..\\x".into(), true), "a backslash is a character of a Linux file name, not a separator");
        assert_eq!(n("C:\\Windows\\x"), ("/home/me/proj/C:\\Windows\\x".into(), true), "a drive letter means nothing on Linux: a relative name");
        assert_eq!(n("/etc/passwd"), ("/etc/passwd".into(), true));
        assert_eq!(n("/home/me/proj/../../../etc/passwd").0, "/etc/passwd");
        assert!(!n("/..").1 || n("/..").0 == "/", "above the root cannot be normalised into something else");
    }

    fn u(cwd: &str, p: &str) -> (String, bool) {
        let n = normalize_with(Style::Unix, cwd, p);
        (n.path.to_string_lossy().into_owned(), n.ok)
    }
    fn w(cwd: &str, p: &str) -> (String, bool) {
        let n = normalize_with(Style::Windows, cwd, p);
        (n.path.to_string_lossy().into_owned(), n.ok)
    }

    #[test]
    fn unix_paths_are_normalised_lexically() {
        let ok = |s: &str| (s.to_string(), true);
        assert_eq!(u("/w/p", "../../home/u/.bashrc"), ok("/home/u/.bashrc"));
        assert_eq!(u("/w", "./a.txt"), ok("/w/a.txt"));
        assert_eq!(u("/w", "a//b///c"), ok("/w/a/b/c"));
        assert_eq!(u("/w", "a/./b/."), ok("/w/a/b"));
        assert_eq!(u("/w", "a/b/.."), ok("/w/a"));
        assert_eq!(u("/w", "/etc/../etc/passwd"), ok("/etc/passwd"));
        assert_eq!(u("/w/", "x"), ok("/w/x"));
        assert_eq!(u("/w", "/"), ok("/"));
        // trailing dots are names on Unix
        assert_eq!(u("/w", "a./..."), ok("/w/a./..."));
        // backslashes are file name characters on Unix
        assert_eq!(u("/w", "..\\x"), ok("/w/..\\x"));
        assert_eq!(u("/w", "C:\\Users\\x"), ok("/w/C:\\Users\\x"));
        // climbing above the root: passed through, `..` kept (the policy refuses it)
        assert_eq!(u("/w", "../../x"), ("/w/../../x".to_string(), false));
        assert_eq!(u("/w", "/../etc"), ("/../etc".to_string(), false));
        assert!(!u("/w", "").1);
        assert!(!u("/w", "a\0b").1);
        assert!(!u("relative", "x").1, "a relative cwd cannot anchor a path");
    }

    #[test]
    fn windows_paths_are_normalised_lexically() {
        let ok = |s: &str| (s.to_string(), true);
        assert_eq!(w("C:\\w\\p", "..\\..\\Users\\u\\x"), ok("C:\\Users\\u\\x"));
        assert_eq!(w("C:\\w", "a/b\\c"), ok("C:\\w\\a\\b\\c"));
        assert_eq!(w("C:\\w", ".\\a"), ok("C:\\w\\a"));
        assert_eq!(w("C:\\w", "a\\\\b"), ok("C:\\w\\a\\b"));
        assert_eq!(w("c:\\w", "a."), ok("C:\\w\\a"), "trailing dots are dropped as Windows does");
        assert_eq!(w("C:\\w", "a\\b. \\c"), ok("C:\\w\\a\\b\\c"));
        assert_eq!(w("C:\\w", "D:\\x\\..\\y"), ok("D:\\y"));
        assert_eq!(w("C:\\w", "\\\\srv\\share\\a\\..\\b"), ok("\\\\srv\\share\\b"));
        assert_eq!(w("C:\\w", "\\\\?\\C:\\a\\.\\b"), ok("\\\\?\\C:\\a\\b"));
        assert_eq!(w("\\\\srv\\share\\w", "..\\x"), ok("\\\\srv\\share\\x"));
        // not normalisable: drive-relative, rooted without a drive, above the root, bad UNC
        assert!(!w("C:\\w", "D:x").1);
        assert!(!w("C:\\w", "\\x").1);
        assert!(!w("C:\\w", "..\\..\\x").1);
        assert!(!w("C:\\w", "\\\\srv").1);
        assert!(!w("C:\\w", "\\\\srv\\share\\..\\..\\x").1);
        assert!(!w("C:\\w", "\\\\..\\share\\x").1);
    }

    #[test]
    fn the_default_view_reads_inside_regular_and_bounded_only() {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let ws = base.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("a.txt"), "hi\n").unwrap();
        std::fs::write(base.join("secret"), "key\n").unwrap();
        std::fs::write(ws.join("big"), "x".repeat(100)).unwrap();
        let roots = vec![ws.clone()];
        let v = RootsFileView;
        assert_eq!(v.read(&roots, &ws.join("a.txt"), 1000), Ok("hi\n".into()));
        assert_eq!(v.read(&roots, &base.join("secret"), 1000), Err(NotRead::Outside));
        assert_eq!(v.read(&roots, &ws.join("..").join("secret"), 1000), Err(NotRead::Outside));
        assert_eq!(v.read(&roots, &ws.join("big"), 10), Err(NotRead::TooLarge(100)));
        assert_eq!(v.read(&roots, &ws.join("none"), 10), Err(NotRead::Missing));
        assert_eq!(v.read(&roots, &ws, 10), Err(NotRead::NotRegular));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(base.join("secret"), ws.join("link")).unwrap();
            assert_eq!(v.read(&roots, &ws.join("link"), 1000), Err(NotRead::Outside), "a link out of the workspace is not followed");
        }
    }
}
