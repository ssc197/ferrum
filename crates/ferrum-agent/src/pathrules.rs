//! Path rules of the host an agent runs on.
//!
//! An agent's paths (the session's `cwd`, tool-call locations, diffs, the workspace roots)
//! are paths of the AGENT's host. In a WSL window that host is Linux while the editor runs
//! on Windows: such a path must never be judged with the editor's own `std::path` rules
//! (on Windows `/home/me/proj` is not absolute, `\` separates components, names compare
//! case-insensitively and `join` inserts a backslash). Every decision about an agent path
//! therefore goes through a [`PathRules`] value: [`PathRules::Host`] (a local window: the
//! editor's own rules, exactly `std::path`), [`PathRules::Posix`] or [`PathRules::Windows`]
//! (string rules that do not depend on the build target, so a Linux build tests the
//! Windows-client-on-Linux-remote behaviour and the reverse).
//!
//! A path is still carried as a `PathBuf` (an opaque container of the host's spelling);
//! only these functions interpret it.

use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Hash)]
pub enum PathRules {
    /// The machine the editor runs on (`std::path`).
    #[default]
    Host,
    /// `/` separates, names are case-sensitive, a leading `/` is the only root.
    Posix,
    /// `\` and `/` separate, names compare case-insensitively (ASCII and Unicode simple
    /// lowercase), roots are `X:\`, `\\server\share` and the `\\?\` forms.
    Windows,
}

fn text(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// (root prefix, rest) of a Windows-rule path: `C:` + `\x`, `\\srv\share` + `\x`; `None`
/// root for a relative path. The root is returned with `/` separators, lowercased.
fn win_split(s: &str) -> (Option<String>, String) {
    let n = s.replace('\\', "/");
    let b = n.as_bytes();
    if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'/' {
        return (Some(n[..2].to_lowercase()), n[2..].to_string());
    }
    if let Some(rest) = n.strip_prefix("//") {
        let mut it = rest.splitn(3, '/');
        let (a, b2) = (it.next().unwrap_or(""), it.next().unwrap_or(""));
        if !a.is_empty() && !b2.is_empty() {
            return (Some(format!("//{}/{}", a.to_lowercase(), b2.to_lowercase())), format!("/{}", it.next().unwrap_or("")));
        }
    }
    (None, n)
}

impl PathRules {
    /// The rules of the build target.
    pub fn native() -> PathRules {
        if cfg!(windows) { PathRules::Windows } else { PathRules::Posix }
    }

    /// Whether these rules are the build target's own (a local window, or a remote host
    /// with the same rules).
    pub fn is_host(self) -> bool {
        self == PathRules::Host
    }

    /// Names differ only by case are the same file.
    pub fn case_insensitive(self) -> bool {
        match self {
            PathRules::Host => cfg!(windows) || cfg!(target_os = "macos"),
            PathRules::Posix => false,
            PathRules::Windows => true,
        }
    }

    pub fn is_absolute(self, p: &Path) -> bool {
        match self {
            PathRules::Host => p.is_absolute(),
            PathRules::Posix => text(p).starts_with('/'),
            PathRules::Windows => win_split(&text(p)).0.is_some(),
        }
    }

    /// The components after the root, in order (no empty ones).
    pub fn components(self, p: &Path) -> Vec<String> {
        match self {
            PathRules::Host => p
                .components()
                .filter_map(|c| match c {
                    std::path::Component::Normal(n) => Some(n.to_string_lossy().into_owned()),
                    std::path::Component::CurDir => Some(".".into()),
                    std::path::Component::ParentDir => Some("..".into()),
                    _ => None,
                })
                .collect(),
            PathRules::Posix => text(p).split('/').filter(|c| !c.is_empty()).map(str::to_string).collect(),
            PathRules::Windows => win_split(&text(p)).1.split('/').filter(|c| !c.is_empty()).map(str::to_string).collect(),
        }
    }

    /// Does the path contain a `.` or `..` component?
    pub fn has_dot_components(self, p: &Path) -> bool {
        match self {
            PathRules::Host => p.components().any(|c| matches!(c, std::path::Component::CurDir | std::path::Component::ParentDir)),
            // `std::path` drops interior `.` components; the string rules see them all
            _ => self.components(p).iter().any(|c| c == "." || c == ".."),
        }
    }

    /// `base` + a relative path (`rel` absolute: `rel`).
    pub fn join(self, base: &Path, rel: &str) -> PathBuf {
        match self {
            PathRules::Host => base.join(rel),
            PathRules::Posix => {
                if rel.starts_with('/') {
                    return PathBuf::from(rel);
                }
                let b = text(base);
                let b = b.trim_end_matches('/');
                if rel.is_empty() {
                    return PathBuf::from(if b.is_empty() { "/" } else { b });
                }
                PathBuf::from(format!("{b}/{rel}"))
            }
            PathRules::Windows => {
                if win_split(rel).0.is_some() {
                    return PathBuf::from(rel);
                }
                let b = text(base);
                let b = b.trim_end_matches(['/', '\\']);
                PathBuf::from(format!("{b}\\{}", rel.trim_start_matches(['/', '\\'])))
            }
        }
    }

    /// The path without its last component (`None` at a root or for a single relative name).
    pub fn parent(self, p: &Path) -> Option<PathBuf> {
        match self {
            PathRules::Host => p.parent().filter(|x| !x.as_os_str().is_empty()).map(Path::to_path_buf),
            PathRules::Posix => {
                let s = text(p);
                let t = s.trim_end_matches('/');
                let i = t.rfind('/')?;
                if t.is_empty() {
                    return None;
                }
                Some(PathBuf::from(if i == 0 { "/" } else { &t[..i] }))
            }
            PathRules::Windows => {
                let s = text(p);
                let t = s.trim_end_matches(['/', '\\']);
                let i = t.rfind(['/', '\\'])?;
                let head = &t[..i];
                if head.is_empty() || win_split(t).1.trim_matches('/').is_empty() {
                    return None;
                }
                // `C:\x` -> `C:\`
                Some(PathBuf::from(if head.len() == 2 && head.ends_with(':') { format!("{head}\\") } else { head.to_string() }))
            }
        }
    }

    /// The last component (never `..`).
    pub fn file_name(self, p: &Path) -> Option<String> {
        match self {
            PathRules::Host => p.file_name().map(|n| n.to_string_lossy().into_owned()),
            _ => self.components(p).pop().filter(|c| c != ".." && c != "."),
        }
    }

    fn same(self, a: &str, b: &str) -> bool {
        if self.case_insensitive() { a.to_lowercase() == b.to_lowercase() } else { a == b }
    }

    fn same_root(self, a: &Path, b: &Path) -> bool {
        match self {
            PathRules::Host => true, // callers use `std` for the whole comparison
            PathRules::Posix => self.is_absolute(a) == self.is_absolute(b),
            PathRules::Windows => win_split(&text(a)).0 == win_split(&text(b)).0,
        }
    }

    /// Component-wise: `child` is `root` or lies below it.
    pub fn is_within(self, child: &Path, root: &Path) -> bool {
        self.rel(child, root).is_some()
    }

    /// `child` relative to `root` (`/`-separated; empty when equal); `None` when it is not
    /// inside.
    pub fn rel(self, child: &Path, root: &Path) -> Option<String> {
        if self == PathRules::Host && !self.case_insensitive() {
            return child.strip_prefix(root).ok().map(|r| r.to_string_lossy().replace('\\', "/"));
        }
        if self != PathRules::Host && !self.same_root(child, root) {
            return None;
        }
        if self == PathRules::Host {
            // a case-insensitive host: compare the spellings (as the policy always did)
            let key = |p: &Path| p.to_string_lossy().replace('\\', "/");
            let (c, r) = (key(child), key(root));
            let r = r.trim_end_matches('/');
            if c.len() < r.len() || !c.is_char_boundary(r.len()) || !self.same(&c[..r.len()], r) {
                return None;
            }
            let rest = &c[r.len()..];
            return if rest.is_empty() { Some(String::new()) } else { rest.strip_prefix('/').map(str::to_string) };
        }
        let (c, r) = (self.components(child), self.components(root));
        if c.len() < r.len() || !c.iter().zip(&r).all(|(a, b)| self.same(a, b)) {
            return None;
        }
        Some(c[r.len()..].join("/"))
    }

    /// A key under which two spellings of the same path (by these rules) are equal.
    pub fn key(self, p: &Path) -> String {
        let s = p.to_string_lossy().replace('\\', if self == PathRules::Posix { "\\" } else { "/" });
        if self.case_insensitive() { s.to_lowercase() } else { s }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> &Path {
        Path::new(s)
    }

    /// A Windows client judging the paths of a Linux remote: none of the Windows rules
    /// applies (the build target does not matter: this test passes on every target).
    #[test]
    fn posix_rules_do_not_depend_on_the_build_target() {
        let r = PathRules::Posix;
        assert!(r.is_absolute(p("/home/me/proj")));
        assert!(!r.is_absolute(p("C:/x")) && !r.is_absolute(p("C:\\x")) && !r.is_absolute(p("\\\\srv\\share\\x")), "drive letters and UNC are relative names on Linux");
        assert!(!r.is_absolute(p("home/me")));
        // a backslash is an ordinary character of a name
        assert_eq!(r.components(p("/w/a\\..\\b")), vec!["w", "a\\..\\b"]);
        assert!(!r.has_dot_components(p("/w/a\\..\\b")));
        assert!(r.has_dot_components(p("/w/../etc")) && r.has_dot_components(p("/w/./a")));
        // names are case-sensitive: another spelling is another folder
        assert!(r.is_within(p("/home/me/proj/src/a.rs"), p("/home/me/proj")));
        assert!(!r.is_within(p("/home/me/Proj/src/a.rs"), p("/home/me/proj")));
        assert!(!r.is_within(p("/home/me/project/a"), p("/home/me/proj")), "a name prefix is not a folder prefix");
        assert_eq!(r.rel(p("/home/me/proj/src/a.rs"), p("/home/me/proj/")).as_deref(), Some("src/a.rs"));
        assert_eq!(r.rel(p("/home/me/proj"), p("/home/me/proj")).as_deref(), Some(""));
        assert_eq!(r.rel(p("/etc/passwd"), p("/home/me/proj")), None);
        // joining never inserts a backslash
        assert_eq!(r.join(p("/home/me"), ".claude/settings.json"), PathBuf::from("/home/me/.claude/settings.json"));
        assert_eq!(r.join(p("/home/me/"), "x"), PathBuf::from("/home/me/x"));
        assert_eq!(r.join(p("/home/me"), "/abs"), PathBuf::from("/abs"));
        assert_eq!(r.join(p("/"), "x"), PathBuf::from("/x"));
        assert_eq!(r.parent(p("/home/me/a.rs")), Some(PathBuf::from("/home/me")));
        assert_eq!(r.parent(p("/home")), Some(PathBuf::from("/")));
        assert_eq!(r.parent(p("/")), None);
        assert_eq!(r.file_name(p("/home/me/a.rs")).as_deref(), Some("a.rs"));
        assert_eq!(r.file_name(p("/home/me/..")), None);
        assert!(!r.case_insensitive());
        assert_ne!(r.key(p("/w/A")), r.key(p("/w/a")));
    }

    /// The reverse: Windows rules on any build target.
    #[test]
    fn windows_rules_do_not_depend_on_the_build_target() {
        let r = PathRules::Windows;
        assert!(r.is_absolute(p("C:\\Users\\me")) && r.is_absolute(p("c:/Users/me")) && r.is_absolute(p("\\\\srv\\share\\x")));
        assert!(!r.is_absolute(p("/home/me")) && !r.is_absolute(p("C:x")) && !r.is_absolute(p("\\x")));
        assert!(r.is_within(p("C:\\Users\\Me\\proj\\A.rs"), p("c:/users/me/PROJ")));
        assert!(!r.is_within(p("D:\\Users\\me\\proj\\a"), p("C:\\Users\\me\\proj")));
        assert!(!r.is_within(p("C:\\Users\\me\\project"), p("C:\\Users\\me\\proj")));
        assert_eq!(r.rel(p("C:\\w\\src\\a.rs"), p("C:\\w")).as_deref(), Some("src/a.rs"));
        assert!(r.has_dot_components(p("C:\\w\\..\\x")) && r.has_dot_components(p("C:/w/a/../x")));
        assert_eq!(r.join(p("C:\\w"), "a\\b"), PathBuf::from("C:\\w\\a\\b"));
        assert_eq!(r.parent(p("C:\\w\\a")), Some(PathBuf::from("C:\\w")));
        assert_eq!(r.parent(p("C:\\w")), Some(PathBuf::from("C:\\")));
        assert_eq!(r.file_name(p("C:\\w\\a.rs")).as_deref(), Some("a.rs"));
        assert_eq!(r.key(p("C:\\W\\A")), r.key(p("c:/w/a")));
    }

    /// The host rules are `std::path` (a local window behaves as before).
    #[test]
    fn host_rules_are_the_standard_library() {
        let r = PathRules::Host;
        let d = std::env::temp_dir();
        assert!(r.is_absolute(&d));
        assert_eq!(r.join(&d, "x"), d.join("x"));
        assert!(r.is_within(&d.join("a").join("b"), &d));
        assert_eq!(r.rel(&d.join("a").join("b"), &d).as_deref(), Some("a/b"));
        assert_eq!(r.parent(&d.join("a")), Some(d.clone()));
        assert_eq!(r.file_name(&d.join("a.rs")).as_deref(), Some("a.rs"));
        assert!(r.has_dot_components(&d.join("..").join("x")));
    }
}
