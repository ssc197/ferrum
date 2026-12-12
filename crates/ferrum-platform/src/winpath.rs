//! Windows path rules as pure string logic (compiled and tested on every platform).
//!
//! Windows paths have spellings that name the same file (`C:\a`, `c:/A`, `\\?\C:\a`,
//! `\\?\UNC\srv\share` = `\\srv\share`) and spellings that do not name a file at all
//! (`NUL`, `com1.txt`, `\\.\pipe\x`, `file.txt:stream`). Every comparison or safety decision
//! about a Windows path goes through [`parse`] so both kinds are handled in one place:
//!
//! * [`key`] / [`eq`] / [`starts_with`]: case-insensitive, separator- and verbatim-prefix-
//!   independent comparison (NTFS and ReFS are case-insensitive by default; per-directory
//!   case sensitivity exists but is rare and opt-in, so case-insensitive is the safe
//!   direction for containment checks: it can only make "inside" larger, never smaller,
//!   for a check that refuses things outside a root use [`starts_with`] on canonical paths).
//! * [`strip_verbatim`]: `\\?\C:\x` -> `C:\x` when that is lossless.
//! * [`io_refusal`]: device names, device-namespace paths, named pipes, alternate data
//!   streams: reasons a path must never be opened as a "regular file".

/// The root a Windows path hangs off.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Prefix {
    /// `C:` (letter stored upper case).
    Drive(u8),
    /// `\\server\share` (either part may be empty for malformed input).
    Unc { server: String, share: String },
    /// Anything in the device namespaces: `\\.\X`, `\\?\X` that is not a drive or UNC,
    /// `\??\X`. Holds the first component after the prefix (`pipe`, `globalroot`, `c:`...).
    Device(String),
    /// No prefix: relative (`a\b`) or rooted on the current drive (`\a`).
    None,
}

/// A parsed Windows path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WinPath {
    pub prefix: Prefix,
    /// A root separator follows the prefix (`C:\x`, `\x`; always true for UNC / device).
    pub rooted: bool,
    /// Components with `.` removed and `..` applied (a `..` above the root is dropped,
    /// like Windows does; a leading `..` of a relative path is kept).
    pub parts: Vec<String>,
    /// The input used a verbatim prefix (`\\?\`).
    pub verbatim: bool,
}

impl WinPath {
    /// Absolute in the sense that it does not depend on a current directory or drive.
    pub fn is_absolute(&self) -> bool {
        match self.prefix {
            Prefix::Drive(_) => self.rooted,
            Prefix::Unc { .. } | Prefix::Device(_) => true,
            Prefix::None => false,
        }
    }

    /// `C:\`, `\\server\share` (no components below the root).
    pub fn is_root(&self) -> bool {
        self.parts.is_empty() && matches!(self.prefix, Prefix::Drive(_) | Prefix::Unc { .. }) && self.is_absolute()
    }
}

fn is_sep(c: char) -> bool {
    c == '\\' || c == '/'
}

/// Parse a Windows path string (either separator; verbatim and device prefixes understood).
pub fn parse(s: &str) -> WinPath {
    let mut verbatim = false;
    let (prefix, rest, rooted): (Prefix, &str, bool);
    let b = s.as_bytes();
    let starts2sep = b.len() >= 2 && is_sep(b[0] as char) && is_sep(b[1] as char);
    if starts2sep && b.len() >= 4 && (b[2] == b'?' || b[2] == b'.') && is_sep(b[3] as char) {
        // \\?\ (verbatim) or \\.\ (device namespace).
        let dot = b[2] == b'.';
        verbatim = !dot;
        let r = &s[4..];
        let first_end = r.find(is_sep).unwrap_or(r.len());
        let first = &r[..first_end];
        let after = r[first_end..].trim_start_matches(is_sep);
        if !dot && first.eq_ignore_ascii_case("UNC") {
            let (server, tail) = split_first(after);
            let (share, tail) = split_first(tail);
            prefix = Prefix::Unc { server: server.to_string(), share: share.to_string() };
            rest = tail;
            rooted = true;
        } else if !dot && first.len() == 2 && first.as_bytes()[0].is_ascii_alphabetic() && first.as_bytes()[1] == b':' {
            prefix = Prefix::Drive(first.as_bytes()[0].to_ascii_uppercase());
            rest = after;
            rooted = true;
        } else {
            prefix = Prefix::Device(first.to_ascii_lowercase());
            rest = after;
            rooted = true;
        }
    } else if b.len() >= 4 && b[0] == b'\\' && b[1] == b'?' && b[2] == b'?' && b[3] == b'\\' {
        // NT object namespace (`\??\C:\x`): never a plain file path for us.
        let r = &s[4..];
        let first_end = r.find(is_sep).unwrap_or(r.len());
        prefix = Prefix::Device(r[..first_end].to_ascii_lowercase());
        rest = r[first_end..].trim_start_matches(is_sep);
        rooted = true;
    } else if starts2sep {
        let r = s[2..].trim_start_matches(is_sep);
        let (server, tail) = split_first(r);
        let (share, tail) = split_first(tail);
        prefix = Prefix::Unc { server: server.to_string(), share: share.to_string() };
        rest = tail;
        rooted = true;
    } else if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        prefix = Prefix::Drive(b[0].to_ascii_uppercase());
        rooted = b.len() > 2 && is_sep(b[2] as char);
        rest = if rooted { &s[3..] } else { &s[2..] };
    } else {
        prefix = Prefix::None;
        rooted = b.first().is_some_and(|&c| is_sep(c as char));
        rest = s;
    }
    let mut parts: Vec<String> = Vec::new();
    for p in rest.split(is_sep) {
        match p {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|l| l != "..") {
                    parts.pop();
                } else if !rooted && prefix == Prefix::None {
                    parts.push("..".into());
                }
            }
            _ => parts.push(p.to_string()),
        }
    }
    WinPath { prefix, rooted, parts, verbatim }
}

fn split_first(s: &str) -> (&str, &str) {
    match s.find(is_sep) {
        Some(i) => (&s[..i], s[i..].trim_start_matches(is_sep)),
        None => (s, ""),
    }
}

/// The display form: `C:\a\b`, `\\server\share\a`, `\\.\pipe\x`, `a\b` (no verbatim prefix).
pub fn display(p: &WinPath) -> String {
    let mut out = String::new();
    match &p.prefix {
        Prefix::Drive(d) => {
            out.push(*d as char);
            out.push(':');
            if p.rooted {
                out.push('\\');
            }
        }
        Prefix::Unc { server, share } => {
            out.push_str("\\\\");
            out.push_str(server);
            out.push('\\');
            out.push_str(share);
            if !p.parts.is_empty() {
                out.push('\\');
            }
        }
        Prefix::Device(d) => {
            out.push_str("\\\\.\\");
            out.push_str(d);
            if !p.parts.is_empty() {
                out.push('\\');
            }
        }
        Prefix::None => {
            if p.rooted {
                out.push('\\');
            }
        }
    }
    out.push_str(&p.parts.join("\\"));
    out
}

/// Comparison key: the display form, lower case (Unicode simple lowercase, an
/// approximation of the NTFS upcase table that agrees for every script in practice).
pub fn key(s: &str) -> String {
    display(&parse(s)).to_lowercase()
}

/// Do `a` and `b` name the same path (case-insensitive, any separator, verbatim or not)?
pub fn eq(a: &str, b: &str) -> bool {
    key(a) == key(b)
}

/// Is `path` equal to or below `base` (component-wise, case-insensitive)?
pub fn starts_with(path: &str, base: &str) -> bool {
    let (p, b) = (parse(path), parse(base));
    let pre = |x: &Prefix| match x {
        Prefix::Drive(d) => format!("{}:", *d as char),
        Prefix::Unc { server, share } => format!("\\\\{}\\{}", server.to_lowercase(), share.to_lowercase()),
        Prefix::Device(d) => format!("\\\\.\\{d}"),
        Prefix::None => String::new(),
    };
    if pre(&p.prefix) != pre(&b.prefix) || p.rooted != b.rooted || b.parts.len() > p.parts.len() {
        return false;
    }
    b.parts.iter().zip(&p.parts).all(|(x, y)| x.to_lowercase() == y.to_lowercase())
}

/// `\\?\C:\x` -> `C:\x`, `\\?\UNC\srv\share\x` -> `\\srv\share\x`. The verbatim prefix
/// is kept when dropping it would change the meaning: a component Win32 would rewrite
/// (trailing dot or space, a reserved device name, `.` / `..`), or a result at or above
/// `MAX_PATH` (260) characters.
pub fn strip_verbatim(s: &str) -> String {
    let b = s.as_bytes();
    if !(b.len() >= 4 && b[0] == b'\\' && b[1] == b'\\' && b[2] == b'?' && b[3] == b'\\') {
        return s.to_string();
    }
    let raw: Vec<&str> = s[4..].split('\\').collect();
    let p = parse(s);
    if !matches!(p.prefix, Prefix::Drive(_) | Prefix::Unc { .. }) {
        return s.to_string();
    }
    let lossy = raw.iter().skip(1).any(|c| {
        *c == "." || *c == ".." || c.ends_with('.') || c.ends_with(' ') || reserved_device_name(c) || c.contains('/')
    });
    let out = display(&p);
    if lossy || out.chars().count() >= 260 { s.to_string() } else { out }
}

/// Is `component` a name Win32 maps to a device instead of a file: `CON`, `PRN`, `AUX`,
/// `NUL`, `COM0`-`COM9`, `LPT0`-`LPT9` (also the superscript-digit forms), `CONIN$`,
/// `CONOUT$`, `CLOCK$` — with any extension and with trailing dots / spaces (`nul.txt`,
/// `COM1 .log`, `con.`). Windows 11 no longer maps every extension form, but older
/// versions do and a project must not behave differently by Windows build, so all are
/// refused.
pub fn reserved_device_name(component: &str) -> bool {
    // A stream suffix does not change the name (`nul:x`).
    let base = component.split(':').next().unwrap_or(component);
    let stem = base.split('.').next().unwrap_or(base).trim_end_matches([' ', '.']);
    let up = stem.to_uppercase();
    if matches!(up.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$") {
        return true;
    }
    let mut ch = up.chars();
    let head: String = ch.by_ref().take(3).collect();
    let tail: Vec<char> = ch.collect();
    (head == "COM" || head == "LPT")
        && tail.len() == 1
        && (tail[0].is_ascii_digit() || matches!(tail[0], '\u{00B9}' | '\u{00B2}' | '\u{00B3}'))
}

/// Why `s` must not be opened as a regular file on Windows (`None`: it may be). Refuses
/// device-namespace paths (`\\.\`, `\\?\GLOBALROOT`, `\\?\Volume{..}`, `\??\`), named
/// pipes and mailslots, reserved device names in any component, and alternate data
/// streams (`file:stream`, `file::$DATA`).
pub fn io_refusal(s: &str) -> Option<String> {
    let p = parse(s);
    if let Prefix::Device(d) = &p.prefix {
        return Some(if d == "pipe" || d == "mailslot" {
            format!("'{s}' is a named pipe, not a file")
        } else {
            format!("'{s}' is a device path, not a file")
        });
    }
    if let Prefix::Unc { server, share } = &p.prefix
        && (server == "." || server == "?")
    {
        return Some(format!("'{s}' is a device path ({share}), not a file"));
    }
    for c in &p.parts {
        if c.contains(':') {
            return Some(format!("'{s}' names an alternate data stream, not a file"));
        }
        if reserved_device_name(c) {
            return Some(format!("'{c}' is a reserved device name on Windows, not a file"));
        }
    }
    None
}

/// The extension of the last component, lower case, with the dot (`.exe`).
pub fn extension(s: &str) -> Option<String> {
    let p = parse(s);
    let last = p.parts.last()?;
    let i = last.rfind('.')?;
    (i > 0).then(|| last[i..].to_ascii_lowercase()).filter(|e| e.len() > 1)
}

/// Are both paths absolute and on the same drive letter or the same UNC share (no file
/// system access)?
pub fn same_volume(a: &str, b: &str) -> bool {
    let k = |s: &str| {
        let p = parse(s);
        if !p.is_absolute() {
            return None;
        }
        match p.prefix {
            Prefix::Drive(d) => Some(format!("{}:", d as char)),
            Prefix::Unc { server, share } => Some(format!("\\\\{}\\{}", server.to_lowercase(), share.to_lowercase())),
            _ => None,
        }
    };
    matches!((k(a), k(b)), (Some(x), Some(y)) if x == y)
}

/// Why `name` cannot be a Windows file name (`None`: it can): empty, `.` / `..`, a
/// reserved device name, a trailing dot or space (Win32 silently strips them, so the file
/// would get a different name), control characters, or one of `<>:"/\\|?*` (`:` would
/// address an alternate data stream).
pub fn invalid_file_name(name: &str) -> Option<&'static str> {
    if name.is_empty() || name == "." || name == ".." {
        return Some("empty or special name");
    }
    if name.chars().any(|c| (c as u32) < 32 || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')) {
        return Some("contains a character Windows does not allow in file names (<>:\"/\\|?*)");
    }
    if name.ends_with('.') || name.ends_with(' ') {
        return Some("ends with a dot or space");
    }
    if reserved_device_name(name) {
        return Some("is a reserved device name (CON, NUL, COM1...)");
    }
    None
}

/// Does the file-name component `c` name `target` (an ASCII name like `.git`) on NTFS /
/// FAT? Case-insensitive; Win32 strips trailing dots and spaces (`.git.`, `.git `); an
/// 8.3 short name (`GIT~1`, `VSCODE~2`) may alias it; `::$INDEX_ALLOCATION`-style stream
/// suffixes still open the directory itself. The short-name test is a heuristic on the
/// name alone (`<first six alphanumerics of the name, upper case>~<digit>`), so it errs
/// towards "same".
pub fn ntfs_name_is(c: &str, target: &str) -> bool {
    let base = c.split(':').next().unwrap_or(c).trim_end_matches(['.', ' ']);
    if base.eq_ignore_ascii_case(target) {
        return true;
    }
    let stem: String = target.chars().filter(|ch| ch.is_ascii_alphanumeric()).take(6).collect::<String>().to_ascii_uppercase();
    let up = base.to_ascii_uppercase();
    match up.split_once('~') {
        Some((head, tail)) => !stem.is_empty() && stem.starts_with(head) && !head.is_empty() && !tail.is_empty() && tail.chars().all(|d| d.is_ascii_digit()),
        None => false,
    }
}

/// Join a component onto a Windows path string with one backslash.
pub fn join(base: &str, name: &str) -> String {
    if base.ends_with(['\\', '/']) || base.is_empty() { format!("{base}{name}") } else { format!("{base}\\{name}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_every_prefix() {
        let p = parse(r"C:\Users\me\..\you\.\x");
        assert_eq!(p.prefix, Prefix::Drive(b'C'));
        assert!(p.rooted && p.is_absolute());
        assert_eq!(p.parts, ["Users", "you", "x"]);
        assert_eq!(parse("c:/a/b").parts, ["a", "b"]);
        assert!(!parse("C:rel").is_absolute(), "drive-relative");
        assert!(!parse(r"\rooted").is_absolute(), "current-drive rooted");
        assert!(!parse(r"bin\x").is_absolute());
        let u = parse(r"\\srv\share\dir");
        assert_eq!(u.prefix, Prefix::Unc { server: "srv".into(), share: "share".into() });
        assert_eq!(u.parts, ["dir"]);
        assert_eq!(parse(r"\\?\UNC\srv\share\dir"), WinPath { verbatim: true, ..u.clone() });
        let v = parse(r"\\?\C:\x");
        assert_eq!((v.prefix, v.verbatim), (Prefix::Drive(b'C'), true));
        assert_eq!(parse(r"\\.\pipe\x").prefix, Prefix::Device("pipe".into()));
        assert_eq!(parse(r"\\?\GLOBALROOT\Device\X").prefix, Prefix::Device("globalroot".into()));
        assert_eq!(parse(r"\\.\C:\x").prefix, Prefix::Device("c:".into()), "the \\\\.\\ namespace is always a device path");
        assert_eq!(parse(r"\??\C:\x").prefix, Prefix::Device("c:".into()));
        assert_eq!(parse(r"C:\..\..\x").parts, ["x"], ".. above the root is dropped");
        assert_eq!(parse(r"..\x").parts, ["..", "x"]);
        assert!(parse(r"C:\").is_root() && parse(r"\\srv\share").is_root() && !parse(r"C:\a").is_root());
    }

    #[test]
    fn comparison_ignores_case_separators_and_verbatim() {
        assert!(eq(r"C:\Users\Me\Proj", "c:/users/me/proj/"));
        assert!(eq(r"\\?\C:\Users\me", r"C:\Users\me"));
        assert!(eq(r"\\?\UNC\Srv\Share\a", r"\\srv\share\A"));
        assert!(!eq(r"C:\a", r"D:\a"));
        assert!(starts_with(r"C:\Users\me\proj\src", r"c:\users\ME"));
        assert!(starts_with(r"\\?\C:\Users\me", r"C:\Users\me"));
        assert!(!starts_with(r"C:\Users\me2", r"C:\Users\me"), "component-wise, not textual");
        assert!(!starts_with(r"C:\Users", r"C:\Users\me"));
        assert!(!starts_with(r"\\srv\other\x", r"\\srv\share"));
        assert!(starts_with(r"C:\proj\..\proj\x", r"C:\proj"));
        assert!(!starts_with(r"C:\proj\..\evil", r"C:\proj"));
        assert!(!starts_with(r"proj\x", r"C:\proj"));
        assert_eq!(key(r"\\?\C:\A\B"), r"c:\a\b");
    }

    #[test]
    fn verbatim_prefix_is_stripped_only_when_lossless() {
        assert_eq!(strip_verbatim(r"\\?\C:\Users\me"), r"C:\Users\me");
        assert_eq!(strip_verbatim(r"\\?\UNC\srv\share\x"), r"\\srv\share\x");
        assert_eq!(strip_verbatim(r"C:\plain"), r"C:\plain");
        assert_eq!(strip_verbatim(r"\\?\C:\a\trailing."), r"\\?\C:\a\trailing.");
        assert_eq!(strip_verbatim(r"\\?\C:\a\nul"), r"\\?\C:\a\nul");
        assert_eq!(strip_verbatim(r"\\?\Volume{1234}\x"), r"\\?\Volume{1234}\x");
        let long = format!(r"\\?\C:\{}", "a".repeat(300));
        assert_eq!(strip_verbatim(&long), long, "MAX_PATH");
    }

    #[test]
    fn reserved_names() {
        for n in ["CON", "con", "nul.txt", "Com1", "lpt9.log", "COM\u{00B9}", "aux.tar.gz", "con.", "NUL ", "conin$", "CONOUT$", "nul:stream", "PRN .x"] {
            assert!(reserved_device_name(n), "{n}");
        }
        for n in ["console", "nullable", "com10", "lpt", "COMA", "x.con", "auxiliary.rs", "conin"] {
            assert!(!reserved_device_name(n), "{n}");
        }
    }

    #[test]
    fn io_refusals() {
        for p in [r"\\.\pipe\evil", r"\\?\pipe\evil", r"\\.\C:", r"\\.\PhysicalDrive0", r"\\?\GLOBALROOT\Device\Null", r"C:\proj\nul", r"C:\proj\con.json", r"C:\proj\file.txt:hidden", r"C:\proj\a::$DATA", r"\??\C:\x", r"//./pipe/x"] {
            assert!(io_refusal(p).is_some(), "{p}");
        }
        for p in [r"C:\proj\settings.json", r"\\srv\share\a.txt", r"\\?\C:\x\y.rs", r"rel\a.txt", r"C:\proj\console.log"] {
            assert_eq!(io_refusal(p), None, "{p}");
        }
    }

    #[test]
    fn ntfs_aliases() {
        for alias in [".git", ".GIT", ".git.", ".git ", ".git..", "GIT~1", "git~2", ".git::$INDEX_ALLOCATION", "GI~1"] {
            assert!(ntfs_name_is(alias, ".git"), "{alias}");
        }
        for other in [".gitignore", "git", ".github", "GITX~1", "~1", ".gi"] {
            assert!(!ntfs_name_is(other, ".git"), "{other}");
        }
        assert!(ntfs_name_is("VSCODE~1", ".vscode"));
    }

    #[test]
    fn file_names() {
        for bad in ["", ".", "..", "a:b", "x*", "con", "NUL.txt", "trail.", "trail ", "a|b", "q?", "tab\there", "a/b", "a\\b"] {
            assert!(invalid_file_name(bad).is_some(), "{bad:?}");
        }
        for ok in ["a.rs", ".gitignore", "con-fig", "a b", "ü.txt", "x..y"] {
            assert_eq!(invalid_file_name(ok), None, "{ok:?}");
        }
    }

    #[test]
    fn volumes() {
        assert!(same_volume(r"c:\a\b", r"C:\x"));
        assert!(same_volume(r"\\?\C:\a", r"C:\x"));
        assert!(same_volume(r"\\Srv\Share\a", r"\\srv\share"));
        assert!(!same_volume(r"\\evil\share\a", r"C:\x"), "a UNC path is never on a drive");
        assert!(!same_volume(r"\\srv\other\a", r"\\srv\share"));
        assert!(!same_volume(r"D:\a", r"C:\a"));
        assert!(!same_volume(r"a\b", r"C:\a"));
        assert!(!same_volume(r"\\.\pipe\x", r"C:\a"));
    }

    #[test]
    fn extensions_and_join() {
        assert_eq!(extension(r"C:\x\Git.EXE").as_deref(), Some(".exe"));
        assert_eq!(extension("node.cmd").as_deref(), Some(".cmd"));
        assert_eq!(extension("rust-analyzer"), None);
        assert_eq!(extension(".hidden"), None);
        assert_eq!(join(r"C:\bin", "git.exe"), r"C:\bin\git.exe");
        assert_eq!(join(r"C:\bin\", "git.exe"), r"C:\bin\git.exe");
    }
}
