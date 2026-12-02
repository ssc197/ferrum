//! The component manifest: one TSV line per downloadable file. It is compiled into the
//! executable and decides what Ferrum will ever run after a download, so the parser is strict.

use crate::hash::from_hex;

/// The component ids.
pub const IDS: [&str; 7] = [
    "server-x86_64",
    "server-aarch64",
    "symbols-font",
    "grammars-web",
    "grammars-systems",
    "grammars-scripting",
    "grammars-data",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub id: String,
    pub file: String,
    pub size: u64,
    pub sha256: [u8; 32],
}

/// Parse `<id>\t<file>\t<size>\t<sha256 hex>` lines. Blank lines and lines starting with `#`
/// are skipped. The first error names its line number (1-based).
pub fn parse_tsv(text: &str) -> Result<Vec<Entry>, String> {
    let mut out: Vec<Entry> = Vec::new();
    for (i, raw) in text.lines().enumerate() {
        let n = i + 1;
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let e = parse_line(line).map_err(|m| format!("manifest line {n}: {m}"))?;
        if out.iter().any(|o| o.id == e.id) {
            return Err(format!("manifest line {n}: duplicate id {}", e.id));
        }
        out.push(e);
    }
    Ok(out)
}

fn parse_line(line: &str) -> Result<Entry, String> {
    let fields: Vec<&str> = line.split('\t').collect();
    let [id, file, size, hex] = fields[..] else {
        return Err(format!("expected 4 tab-separated fields, found {}", fields.len()));
    };
    if !IDS.contains(&id) {
        return Err(format!("unknown id {id:?}"));
    }
    check_file_name(file)?;
    // Digits only: no sign, no spaces, no leading zero (the one canonical spelling).
    if !size.bytes().all(|b| b.is_ascii_digit()) || (size.len() > 1 && size.starts_with('0')) {
        return Err(format!("bad size {size:?}"));
    }
    let size: u64 = size.parse().map_err(|_| format!("bad size {size:?}"))?;
    if size == 0 {
        return Err("size must be greater than zero".into());
    }
    let sha256 = from_hex(hex).ok_or_else(|| "sha256 must be 64 hex digits".to_string())?;
    Ok(Entry { id: id.into(), file: file.into(), size, sha256 })
}

/// A single, plain file name: safe to join to a directory or a URL on every platform.
fn check_file_name(file: &str) -> Result<(), String> {
    let bad = |why: &str| Err(format!("bad file name {file:?}: {why}"));
    if file.is_empty() {
        return bad("empty");
    }
    if file.starts_with('.') {
        return bad("starts with a dot");
    }
    if file.contains("..") {
        return bad("contains ..");
    }
    if file.ends_with(' ') || file.ends_with('.') {
        return bad("ends with a space or a dot");
    }
    // A whitelist covers `/`, `\`, NUL, `:` (Windows streams, drive letters), control and
    // non-ASCII characters (a BOM among them) in one rule.
    if !file.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+')) {
        return bad("only letters, digits and . - _ + are allowed");
    }
    // Windows device names, with or without an extension (`CON`, `nul.txt`, `COM1.ttf`).
    let stem = file.split('.').next().unwrap_or("");
    let up = stem.to_ascii_uppercase();
    let reserved = matches!(up.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((up.starts_with("COM") || up.starts_with("LPT"))
            && up.len() == 4
            && matches!(up.as_bytes()[3], b'1'..=b'9'));
    if reserved {
        return bad("reserved on Windows");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h() -> String {
        "ab".repeat(32)
    }

    fn line(id: &str, file: &str, size: &str, hex: &str) -> String {
        format!("{id}\t{file}\t{size}\t{hex}\n")
    }

    #[test]
    fn parses_lines_and_comments() {
        let h = h();
        let v = parse_tsv(&format!("# c\nsymbols-font\tSymbolsNerdFontMono-Regular.ttf\t2610012\t{h}\n")).unwrap();
        assert_eq!(
            v,
            vec![Entry {
                id: "symbols-font".into(),
                file: "SymbolsNerdFontMono-Regular.ttf".into(),
                size: 2_610_012,
                sha256: [0xab; 32]
            }]
        );
    }

    #[test]
    fn refuses_unknown_id_bad_hex_duplicate_and_path_in_file() {
        let h = h();
        assert!(parse_tsv(&format!("nope\tf\t1\t{h}\n")).is_err());
        assert!(parse_tsv("symbols-font\tf\t1\txyz\n").is_err());
        assert!(parse_tsv(&format!("symbols-font\tf\t1\t{h}\nsymbols-font\tg\t1\t{h}\n")).is_err());
        assert!(parse_tsv(&format!("symbols-font\t../f\t1\t{h}\n")).is_err());
        assert!(parse_tsv(&format!("symbols-font\ta/f\t1\t{h}\n")).is_err());
    }

    #[test]
    fn skips_blank_lines_and_accepts_crlf_and_all_ids() {
        let h = h();
        let mut t = String::from("\r\n# x\r\n\r\n");
        for (i, id) in IDS.iter().enumerate() {
            t.push_str(&format!("{id}\tf{i}\t{}\t{h}\r\n", i + 1));
        }
        assert_eq!(parse_tsv(&t).unwrap().len(), 7);
        assert_eq!(parse_tsv("").unwrap(), vec![]);
    }

    #[test]
    fn refuses_wrong_field_count() {
        let h = h();
        assert!(parse_tsv("symbols-font\tf\t1\n").is_err());
        assert!(parse_tsv(&format!("symbols-font\tf\t1\t{h}\textra\n")).is_err());
        assert!(parse_tsv(&format!("symbols-font\tf\t1\t{h}\t\n")).is_err());
        assert!(parse_tsv("symbols-font f 1 aa\n").is_err());
        // A comment marker is only a comment at the start of a line.
        assert!(parse_tsv(" # x\n").is_err());
    }

    #[test]
    fn refuses_bad_sizes() {
        let h = h();
        for s in ["0", "-1", "", "1.5", "+", "+5", "007", "00", "abc", "18446744073709551616", " 1"] {
            assert!(parse_tsv(&line("symbols-font", "f", s, &h)).is_err(), "size {s:?}");
        }
        assert!(parse_tsv(&line("symbols-font", "f", "18446744073709551615", &h)).is_ok());
    }

    #[test]
    fn refuses_bad_hashes() {
        let h = h();
        for x in [&h[..63], &format!("{h}0"), &format!("g{}", &h[1..]), "", &format!(" {h}")] {
            assert!(parse_tsv(&line("symbols-font", "f", "1", x)).is_err(), "hash {x:?}");
        }
        // Upper-case hex is accepted and normalised.
        let up = h.to_ascii_uppercase();
        assert_eq!(parse_tsv(&line("symbols-font", "f", "1", &up)).unwrap()[0].sha256, [0xab; 32]);
    }

    #[test]
    fn refuses_unsafe_file_names() {
        let h = h();
        let bad = [
            "", ".", "..", ".hidden", "f.", "a.b.", "\u{feff}f", "a..b", "a/b", "a\\b", "/abs", "C:\\x", "C:x", "a:b", "a\0b", "a b",
            "trailing ", "a\u{e9}", "CON", "con", "NUL", "nul.txt", "Aux.ttf", "COM1", "lpt9.so", "PRN",
            "name?", "na*me", "a|b", "a\"b", "~", "-rf ", "f\n",
        ];
        for f in bad {
            assert!(parse_tsv(&line("symbols-font", f, "1", &h)).is_err(), "file {f:?}");
        }
        for f in ["f", "ferrum-server-0.1.0-x86_64", "ferrum-grammars-web-0.1.0-x86_64-linux.so", "a+b_c-1.0", "COM0", "COM10", "CONSOLE", "nullable"] {
            assert!(parse_tsv(&line("symbols-font", f, "1", &h)).is_ok(), "file {f:?}");
        }
    }

    #[test]
    fn errors_name_the_line() {
        let h = h();
        let t = format!("# c\n\nsymbols-font\tf\t1\t{h}\ngrammars-web\tg\t0\t{h}\n");
        let e = parse_tsv(&t).unwrap_err();
        assert!(e.contains("line 4"), "{e}");
        let t = format!("symbols-font\tf\t1\t{h}\nsymbols-font\tg\t1\t{h}\n");
        assert!(parse_tsv(&t).unwrap_err().contains("line 2"));
    }
}
