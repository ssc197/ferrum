//! Path logic of the built-in ("simple") file dialog: splitting typed text into folder +
//! segment, `~` and `..`, completion, filtering, Windows drive letters and UNC roots
//! ([`PathStyle::Windows`] works on every platform, so it is unit-tested on Linux), and a
//! bounded directory listing for its worker thread.
//!
//! Listing rules (like `safe_read`): entries are never opened; `stat` only (a FIFO or a
//! device is never opened, so nothing blocks on it, and such entries are left out); at most
//! [`LIST_CAP`] entries are kept, the rest is reported as truncated.

use std::path::{Path, PathBuf};

/// Most entries one listing keeps.
pub const LIST_CAP: usize = 5000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathStyle {
    Unix,
    Windows,
}

impl PathStyle {
    pub fn native() -> PathStyle {
        if cfg!(windows) { PathStyle::Windows } else { PathStyle::Unix }
    }
    pub fn sep(self) -> char {
        match self {
            PathStyle::Unix => '/',
            PathStyle::Windows => '\\',
        }
    }
    pub fn is_sep(self, c: char) -> bool {
        c == '/' || (self == PathStyle::Windows && c == '\\')
    }
}

/// Split typed text into (folder part including its trailing separator, last segment).
/// `C:` alone is the folder `C:` (completed to `C:\`).
pub fn split(text: &str, style: PathStyle) -> (&str, &str) {
    match text.rfind(|c| style.is_sep(c)) {
        Some(i) => (&text[..=i], &text[i + 1..]),
        None if style == PathStyle::Windows && text.len() >= 2 && text.as_bytes()[1] == b':' && text.as_bytes()[0].is_ascii_alphabetic() => {
            (&text[..2], &text[2..])
        }
        None => ("", text),
    }
}

/// Expand a leading `~` (`~` / `~/x`; `~user` is not expanded).
pub fn expand_tilde(text: &str, home: Option<&str>, style: PathStyle) -> String {
    match (text.strip_prefix('~'), home) {
        (Some(rest), Some(h)) if rest.is_empty() || rest.starts_with(|c| style.is_sep(c)) => {
            let h = h.trim_end_matches(|c| style.is_sep(c));
            format!("{h}{rest}")
        }
        _ => text.to_string(),
    }
}

/// The root of an absolute path: `/`, `C:\`, `\\server\share\` (with the typed separator
/// spelling normalised). `None` = not absolute.
pub fn root_of(path: &str, style: PathStyle) -> Option<(String, usize)> {
    match style {
        PathStyle::Unix => path.starts_with('/').then(|| ("/".to_string(), 1)),
        PathStyle::Windows => {
            let b = path.as_bytes();
            if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && style.is_sep(b[2] as char) {
                return Some((format!("{}:\\", (b[0] as char).to_ascii_uppercase()), 3));
            }
            if b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
                return Some((format!("{}:\\", (b[0] as char).to_ascii_uppercase()), 2));
            }
            if b.len() >= 2 && style.is_sep(b[0] as char) && style.is_sep(b[1] as char) {
                // \\server\share\ ; \\?\ and \\.\ device paths are not dialog paths.
                let rest = &path[2..];
                let mut parts = rest.splitn(3, |c| style.is_sep(c));
                let server = parts.next().unwrap_or("");
                let share = parts.next().unwrap_or("");
                if server.is_empty() || share.is_empty() || server == "?" || server == "." {
                    return None;
                }
                let used = 2 + server.len() + 1 + share.len() + usize::from(parts.next().is_some());
                return Some((format!("\\\\{server}\\{share}\\"), used.min(path.len())));
            }
            None
        }
    }
}

/// Lexically normalise an absolute folder text: `.` and `..` resolved (never above the
/// root), separators unified, trailing separator kept. `None` when not absolute.
pub fn normalize_dir(dir: &str, style: PathStyle) -> Option<String> {
    let (root, used) = root_of(dir, style)?;
    let mut parts: Vec<&str> = Vec::new();
    for c in dir[used..].split(|c| style.is_sep(c)) {
        match c {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            c => parts.push(c),
        }
    }
    let sep = style.sep();
    let mut s = root;
    for p in parts {
        s.push_str(p);
        s.push(sep);
    }
    Some(s)
}

/// Parent of a normalised folder (`None` at a root).
pub fn parent_dir(dir: &str, style: PathStyle) -> Option<String> {
    let (root, _) = root_of(dir, style)?;
    let trimmed = dir.trim_end_matches(|c| style.is_sep(c));
    if trimmed.len() < root.trim_end_matches(|c| style.is_sep(c)).len() + 1 || dir == root {
        return None;
    }
    let i = trimmed.rfind(|c| style.is_sep(c))?;
    let p = &trimmed[..=i];
    Some(if p.len() < root.len() { root } else { p.to_string() })
}

/// Hidden entries are listed only when the typed segment starts with a dot.
pub fn show_hidden(segment: &str) -> bool {
    segment.starts_with('.')
}

/// Case-insensitive prefix match (VS Code's simple dialog matches this way everywhere).
pub fn matches(name: &str, segment: &str) -> bool {
    segment.is_empty() || name.to_lowercase().starts_with(&segment.to_lowercase())
}

/// Text after completing `name` (a folder gets its trailing separator).
pub fn complete(folder_text: &str, name: &str, is_dir: bool, style: PathStyle) -> String {
    let mut s = folder_text.to_string();
    if style == PathStyle::Windows && s.len() == 2 && s.ends_with(':') {
        s.push('\\');
    }
    s.push_str(name);
    if is_dir {
        s.push(style.sep());
    }
    s
}

/// One listed entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub is_dir: bool,
    pub hidden: bool,
}

/// A bounded listing of one folder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listing {
    pub entries: Vec<Entry>,
    /// More entries existed than [`LIST_CAP`].
    pub truncated: bool,
    /// FIFOs, sockets, devices and non-UTF-8 names left out.
    pub skipped: usize,
    pub error: Option<String>,
}

/// Sort folders first, then by case-insensitive name.
pub fn sort_entries(v: &mut [Entry]) {
    v.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())).then_with(|| a.name.cmp(&b.name)));
}

/// The entries to show for `segment`: matching names, hidden ones only for a dot segment,
/// files only when `files` is true.
pub fn filter<'a>(l: &'a Listing, segment: &str, files: bool) -> Vec<&'a Entry> {
    let hidden = show_hidden(segment);
    l.entries.iter().filter(|e| (files || e.is_dir) && (hidden || !e.hidden) && matches(&e.name, segment)).collect()
}

/// List `dir` (worker thread). Never opens an entry; symlinks are followed with `stat`
/// only to tell folders from files.
pub fn list_dir(dir: &Path, cap: usize) -> Listing {
    let rd = match std::fs::read_dir(dir) {
        Ok(r) => r,
        Err(e) => return Listing { error: Some(e.to_string()), ..Default::default() },
    };
    let mut l = Listing::default();
    for ent in rd {
        let Ok(ent) = ent else {
            l.skipped += 1;
            continue;
        };
        if l.entries.len() >= cap {
            l.truncated = true;
            break;
        }
        let Some(name) = ent.file_name().to_str().map(str::to_string) else {
            l.skipped += 1;
            continue;
        };
        let Ok(mut ft) = ent.file_type() else {
            l.skipped += 1;
            continue;
        };
        if ft.is_symlink() {
            // stat (never open): a dangling link or a link to a FIFO / device is skipped.
            match std::fs::metadata(ent.path()) {
                Ok(m) => ft = m.file_type(),
                Err(_) => {
                    l.skipped += 1;
                    continue;
                }
            }
        }
        if !ft.is_dir() && !ft.is_file() {
            l.skipped += 1;
            continue;
        }
        let hidden = name.starts_with('.') || is_hidden_attr(&ent);
        l.entries.push(Entry { name, is_dir: ft.is_dir(), hidden });
    }
    sort_entries(&mut l.entries);
    l
}

#[cfg(windows)]
fn is_hidden_attr(e: &std::fs::DirEntry) -> bool {
    use std::os::windows::fs::MetadataExt;
    e.metadata().is_ok_and(|m| m.file_attributes() & 0x2 != 0)
}

#[cfg(not(windows))]
fn is_hidden_attr(_e: &std::fs::DirEntry) -> bool {
    false
}

/// Windows: the drive roots that exist (`C:\`, `D:\`...), for an empty dialog text.
pub fn drive_roots() -> Vec<PathBuf> {
    if !cfg!(windows) {
        return Vec::new();
    }
    (b'A'..=b'Z').map(|d| PathBuf::from(format!("{}:\\", d as char))).filter(|p| p.is_dir()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use PathStyle::{Unix, Windows};

    #[test]
    fn splitting() {
        assert_eq!(split("/home/me/pro", Unix), ("/home/me/", "pro"));
        assert_eq!(split("/home/me/", Unix), ("/home/me/", ""));
        assert_eq!(split("rel", Unix), ("", "rel"));
        assert_eq!(split(r"C:\Users\me\Doc", Windows), (r"C:\Users\me\", "Doc"));
        assert_eq!(split("C:/Users/me", Windows), ("C:/Users/", "me"));
        assert_eq!(split("C:", Windows), ("C:", ""));
        assert_eq!(split("C:Us", Windows), ("C:", "Us"));
        assert_eq!(split(r"\\srv\share\x", Windows), (r"\\srv\share\", "x"));
        assert_eq!(split(r"a\b", Unix), ("", r"a\b"), "a backslash is a name character on Unix");
    }

    #[test]
    fn tilde_and_dots() {
        assert_eq!(expand_tilde("~/src", Some("/home/me"), Unix), "/home/me/src");
        assert_eq!(expand_tilde("~", Some("/home/me/"), Unix), "/home/me");
        assert_eq!(expand_tilde("~bob/x", Some("/home/me"), Unix), "~bob/x");
        assert_eq!(expand_tilde(r"~\src", Some(r"C:\Users\me"), Windows), r"C:\Users\me\src");
        assert_eq!(normalize_dir("/home/me/../you/./x/", Unix).unwrap(), "/home/you/x/");
        assert_eq!(normalize_dir("/../../", Unix).unwrap(), "/");
        assert_eq!(normalize_dir("//a//b", Unix).unwrap(), "/a/b/");
        assert_eq!(normalize_dir("rel/", Unix), None);
        assert_eq!(normalize_dir(r"c:/Users\me\..\", Windows).unwrap(), r"C:\Users\");
        assert_eq!(normalize_dir(r"C:\..\..", Windows).unwrap(), r"C:\");
        assert_eq!(normalize_dir("C:", Windows).unwrap(), r"C:\");
        assert_eq!(normalize_dir(r"\\srv\share\a\..\..\", Windows).unwrap(), r"\\srv\share\", "never above the share root");
        assert_eq!(normalize_dir(r"\\srv\", Windows), None, "a server without a share is not a folder");
        assert_eq!(normalize_dir(r"\\?\C:\x", Windows), None);
        assert_eq!(normalize_dir(r"\\.\pipe\x", Windows), None);
        assert_eq!(normalize_dir(r"\Users", Windows), None, "current-drive-rooted is not absolute");
        assert_eq!(normalize_dir("C:rel", Windows), None);
    }

    #[test]
    fn parents() {
        assert_eq!(parent_dir("/home/me/", Unix).as_deref(), Some("/home/"));
        assert_eq!(parent_dir("/home/", Unix).as_deref(), Some("/"));
        assert_eq!(parent_dir("/", Unix), None);
        assert_eq!(parent_dir(r"C:\Users\", Windows).as_deref(), Some(r"C:\"));
        assert_eq!(parent_dir(r"C:\", Windows), None);
        assert_eq!(parent_dir(r"\\srv\share\a\", Windows).as_deref(), Some(r"\\srv\share\"));
        assert_eq!(parent_dir(r"\\srv\share\", Windows), None);
    }

    #[test]
    fn completion_and_filtering() {
        assert_eq!(complete("/home/", "me", true, Unix), "/home/me/");
        assert_eq!(complete("/home/me/", "a.rs", false, Unix), "/home/me/a.rs");
        assert_eq!(complete("C:", "Users", true, Windows), r"C:\Users\");
        let l = Listing {
            entries: vec![
                Entry { name: "src".into(), is_dir: true, hidden: false },
                Entry { name: ".git".into(), is_dir: true, hidden: true },
                Entry { name: "Cargo.toml".into(), is_dir: false, hidden: false },
                Entry { name: ".env".into(), is_dir: false, hidden: true },
            ],
            ..Default::default()
        };
        let names = |v: Vec<&Entry>| v.into_iter().map(|e| e.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(filter(&l, "", true)), ["src", "Cargo.toml"], "hidden entries need a dot");
        assert_eq!(names(filter(&l, ".", true)), [".git", ".env"]);
        assert_eq!(names(filter(&l, "c", true)), ["Cargo.toml"], "case-insensitive prefix");
        assert_eq!(names(filter(&l, "", false)), ["src"], "folder mode lists folders only");
    }

    #[cfg(unix)]
    #[test]
    fn listing_is_capped_and_skips_special_files() {
        let d = tempfile::tempdir().unwrap();
        for i in 0..50 {
            std::fs::write(d.path().join(format!("f{i:03}")), "").unwrap();
        }
        std::fs::create_dir(d.path().join("sub")).unwrap();
        let fifo = d.path().join("pipe");
        let c = std::ffi::CString::new(fifo.to_string_lossy().as_bytes()).unwrap();
        // SAFETY: a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        std::os::unix::fs::symlink(&fifo, d.path().join("link-to-pipe")).unwrap();
        std::os::unix::fs::symlink(d.path().join("sub"), d.path().join("link-to-sub")).unwrap();
        std::os::unix::fs::symlink("/nonexistent", d.path().join("dangling")).unwrap();
        let t = std::time::Instant::now();
        let l = list_dir(d.path(), LIST_CAP);
        assert!(t.elapsed() < std::time::Duration::from_secs(2), "a FIFO never blocks the listing");
        assert!(!l.truncated);
        assert_eq!(l.skipped, 3, "{l:?}");
        assert_eq!(&l.entries[0].name, "link-to-sub", "folders first");
        assert!(l.entries[0].is_dir && l.entries[1].is_dir);
        assert_eq!(l.entries.len(), 52);
        let capped = list_dir(d.path(), 10);
        assert!(capped.truncated);
        assert_eq!(capped.entries.len(), 10);
        assert!(list_dir(&d.path().join("missing"), 10).error.is_some());
    }

    #[test]
    fn huge_listing_cap() {
        let d = tempfile::tempdir().unwrap();
        for i in 0..(LIST_CAP + 20) {
            std::fs::write(d.path().join(format!("{i}")), "").unwrap();
        }
        let l = list_dir(d.path(), LIST_CAP);
        assert!(l.truncated);
        assert_eq!(l.entries.len(), LIST_CAP);
    }
}
