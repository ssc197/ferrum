//! Showing paths someone else chose (a language server, a repository, a dropped file) in
//! dialogs and notifications: control characters and bidi controls are rendered visibly
//! escaped (a name cannot reorder or hide the text around it), long paths are shortened in
//! the middle (the file name and the start stay visible) and long lists end in
//! "… and N more".

use std::path::Path;

/// Longest path shown (characters) before the middle is elided.
pub const MAX_PATH_CHARS: usize = 96;

/// Characters that change how surrounding text is displayed (bidi embeddings / overrides /
/// isolates, marks) or are invisible; shown as `\u{XXXX}`.
fn is_suspicious(c: char) -> bool {
    c.is_control()
        || matches!(c,
            '\u{200B}'..='\u{200F}' // zero width, LRM / RLM
            | '\u{202A}'..='\u{202E}' // LRE RLE PDF LRO RLO
            | '\u{2060}'..='\u{2069}' // word joiner .. isolates (LRI RLI FSI PDI)
            | '\u{061C}' // ARABIC LETTER MARK
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}')
}

/// `s` with every control / bidi / invisible character escaped (`\n`, `\t`, `\u{202E}`).
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if is_suspicious(c) => out.push_str(&format!("\\u{{{:04X}}}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// Shorten `s` to at most `max` characters by replacing its middle with `…`.
pub fn middle(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max || max < 5 {
        return s.to_string();
    }
    let keep = max - 1;
    let tail = keep * 3 / 5; // the end (file name) matters most
    let head = keep - tail;
    let start: String = s.chars().take(head).collect();
    let end: String = s.chars().skip(n - tail).collect();
    format!("{start}…{end}")
}

/// One path for display: escaped, then shortened in the middle.
pub fn path(p: &Path) -> String {
    middle(&escape(&p.to_string_lossy()), MAX_PATH_CHARS)
}

/// Up to `max` paths joined with ", " and "… and N more".
pub fn path_list<P: AsRef<Path>>(paths: &[P], max: usize) -> String {
    let mut parts: Vec<String> = paths.iter().take(max).map(|p| path(p.as_ref())).collect();
    if paths.len() > max {
        parts.push(format!("… and {} more", paths.len() - max));
    }
    parts.join(", ")
}

/// One host path for display (a remote path as its Linux path).
pub fn host_path(p: &crate::host::HostPath) -> String {
    middle(&escape(&p.display()), MAX_PATH_CHARS)
}

/// [`path_list`] for host paths.
pub fn host_path_list(paths: &[crate::host::HostPath], max: usize) -> String {
    let mut parts: Vec<String> = paths.iter().take(max).map(host_path).collect();
    if paths.len() > max {
        parts.push(format!("… and {} more", paths.len() - max));
    }
    parts.join(", ")
}

/// [`path_lines`] for host paths.
pub fn host_path_lines(paths: &[crate::host::HostPath], max: usize) -> String {
    let mut parts: Vec<String> = paths.iter().take(max).map(|p| format!("• {}", host_path(p))).collect();
    if paths.len() > max {
        parts.push(format!("… and {} more", paths.len() - max));
    }
    parts.join("\n")
}

/// Up to `max` paths, one per line (`• path`), then "… and N more".
pub fn path_lines<P: AsRef<Path>>(paths: &[P], max: usize) -> String {
    let mut parts: Vec<String> = paths.iter().take(max).map(|p| format!("• {}", path(p.as_ref()))).collect();
    if paths.len() > max {
        parts.push(format!("… and {} more", paths.len() - max));
    }
    parts.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn control_and_bidi_characters_are_visible() {
        let p = PathBuf::from("/ws/evil\u{202E}txt.exe\nline2\u{2066}\u{200B}\t\u{1b}[31m");
        let s = path(&p);
        assert_eq!(s, "/ws/evil\\u{202E}txt.exe\\nline2\\u{2066}\\u{200B}\\t\\u{001B}[31m");
        assert!(!s.chars().any(is_suspicious));
        assert_eq!(escape("plain/ü/日本"), "plain/ü/日本");
    }

    #[test]
    fn long_paths_and_lists_are_shortened() {
        let long = format!("/{}/file.rs", "d".repeat(300));
        let s = path(Path::new(&long));
        assert_eq!(s.chars().count(), MAX_PATH_CHARS);
        assert!(s.starts_with("/ddd") && s.ends_with("/file.rs") && s.contains('…'));
        let many: Vec<PathBuf> = (0..12).map(|i| PathBuf::from(format!("/w/{i}"))).collect();
        assert_eq!(path_list(&many, 3), "/w/0, /w/1, /w/2, … and 9 more");
        assert_eq!(path_lines(&many[..2], 3), "• /w/0\n• /w/1");
        assert!(path_lines(&many, 10).ends_with("\n… and 2 more"));
    }
}
