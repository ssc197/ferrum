//! The component manifest: one TSV line per downloadable file. It is compiled into the
//! executable and decides what Ferrum will ever run after a download, so the parser is strict.

use crate::hash::from_hex;

/// The component ids with a fixed name. A language server's id is `lsp-<server>-<platform>`
/// ([`crate::lsp`]); [`is_id`] knows both kinds.
pub const IDS: [&str; 7] = [
    "server-x86_64",
    "server-aarch64",
    "symbols-font",
    "grammars-web",
    "grammars-systems",
    "grammars-scripting",
    "grammars-data",
];

/// Is `id` a component id: one of [`IDS`], or a language server of the catalogue for a known
/// platform?
pub fn is_id(id: &str) -> bool {
    IDS.contains(&id) || crate::rules::lsp_id(id).is_some()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub id: String,
    pub file: String,
    pub size: u64,
    pub sha256: [u8; 32],
    /// A language server of several files: the digest of its unpacked tree
    /// (`ferrum_unpack::Listing::digest`). `file` is then the archive the tree is unpacked from,
    /// and `size` and `sha256` are the archive's. `None`: the component is the one file.
    pub tree: Option<[u8; 32]>,
}

impl Entry {
    /// A component of one file.
    pub fn file(id: &str, file: &str, size: u64, sha256: [u8; 32]) -> Entry {
        Entry { id: id.into(), file: file.into(), size, sha256, tree: None }
    }

    /// The program of a several-file language server inside its tree (`/` between the names).
    pub fn tree_program(&self) -> Option<&'static str> {
        let (server, platform) = crate::rules::lsp_id(&self.id)?;
        self.tree.and(crate::rules::lsp_tree(server, platform))
    }

    /// A language server's own version, which its file name carries
    /// (`ferrum-lsp-<server>-<version>-<platform>`); `None` for every other component.
    pub fn server_version(&self) -> Option<&str> {
        let (server, platform) = crate::rules::lsp_id(&self.id)?;
        crate::rules::lsp_file_version(server, platform, &self.file)
    }

    /// The version the store keeps this component under: a language server's own, so that it
    /// outlives an update of Ferrum; for every other component `version`, Ferrum's.
    pub fn store_version<'a>(&'a self, version: &'a str) -> &'a str {
        self.server_version().unwrap_or(version)
    }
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
    let f = crate::rules::check_line(line, &IDS)?;
    let sha256 = from_hex(f.hex).ok_or_else(|| "sha256 must be 64 hex digits".to_string())?;
    let tree = match f.tree {
        Some(hex) => Some(from_hex(hex).ok_or_else(|| "the digest of the files must be 64 hex digits".to_string())?),
        None => None,
    };
    Ok(Entry { id: f.id.into(), file: f.file.into(), size: f.size, sha256, tree })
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
                sha256: [0xab; 32],
                tree: None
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

    /// Lines as `scripts/release-components.sh` writes them: the file is named for the server's
    /// own version (`ferrum-lsp-<server>-<version>-<platform>`, `.exe` for Windows).
    #[test]
    fn language_server_lines_of_a_release_parse() {
        let text = "\
lsp-rust-analyzer-linux-x86_64\tferrum-lsp-rust-analyzer-2026-12-14-linux-x86_64\t44686456\t9772963b593090f89a8cdc28609793ad7b92254fe3eef9dd9e11286aee30b0c4
lsp-ty-windows-x86_64\tferrum-lsp-ty-1.5.0-windows-x86_64.exe\t37712688\t134fb89ae313c11d29419e2376c3deebf85a73d48be8808a5af1a04daa3073fc
lsp-marksman-macos-aarch64\tferrum-lsp-marksman-2026-02-08-macos-aarch64\t43856208\t6a801c17b5ac0dba69787c5282b3b3bd416e66c96253fae098d311c6bbd1833b
lsp-taplo-linux-aarch64\tferrum-lsp-taplo-0.10.0-linux-aarch64\t10170648\t82df9d765856d0d94d2147cc0912016e4a2bfb96cbe947347b7cc04c7f4431ba
";
        let v = parse_tsv(text).unwrap();
        assert_eq!(v.len(), 4);
        assert_eq!(v[1].file, "ferrum-lsp-ty-1.5.0-windows-x86_64.exe");
        assert_eq!(v[1].size, 37_712_688);
        assert_eq!(v[3].sha256[..2], [0x82, 0xdf]);
        for e in &v {
            let (server, platform) = crate::lsp::parse_id(&e.id).unwrap();
            assert!(e.file.starts_with(&format!("ferrum-lsp-{}-", server.name)) && e.file.contains(platform), "{e:?}");
        }
        // The store keeps each under the server's own version, whatever Ferrum's is; every
        // other component under Ferrum's.
        let versions: Vec<&str> = v.iter().map(|e| e.store_version("0.3.0")).collect();
        assert_eq!(versions, ["2026-12-14", "1.5.0", "2026-02-08", "0.10.0"]);
        assert_eq!(v[1].server_version(), Some("1.5.0"));
        let font = Entry { id: "symbols-font".into(), file: "ferrum-lsp-ty-1.5.0-linux-x86_64".into(), size: 1, sha256: [0; 32], tree: None };
        assert_eq!((font.server_version(), font.store_version("0.3.0")), (None, "0.3.0"));
    }

    /// A language server of several files: its file is an archive on every platform, and its
    /// line carries the digest of the unpacked files; a one-file server's line may carry none.
    #[test]
    fn a_several_file_server_is_an_archive_with_the_digest_of_its_files() {
        let (h, t) = (h(), "cd".repeat(32));
        let v = parse_tsv(&format!(
            "lsp-clangd-linux-x86_64\tferrum-lsp-clangd-23.1.0-linux-x86_64.tar.gz\t5\t{h}\t{t}\nlsp-tsgo-windows-x86_64\tferrum-lsp-tsgo-7.1.2-windows-x86_64.tar.gz\t6\t{h}\t{t}\n"
        ))
        .unwrap();
        assert_eq!((v[0].tree, v[0].sha256), (Some([0xcd; 32]), [0xab; 32]));
        assert_eq!((v[0].server_version(), v[0].store_version("0.3.0")), (Some("23.1.0"), "23.1.0"));
        assert_eq!((v[0].tree_program(), v[1].tree_program()), (Some("bin/clangd"), Some("lib/tsc.exe")));
        assert_eq!(Entry::file("lsp-taplo-linux-x86_64", "ferrum-lsp-taplo-1-linux-x86_64", 1, [0; 32]).tree_program(), None);
        for (what, line) in [
            ("no digest of the files", format!("lsp-clangd-linux-x86_64\tferrum-lsp-clangd-23.1.0-linux-x86_64.tar.gz\t5\t{h}")),
            ("a short digest", format!("lsp-clangd-linux-x86_64\tferrum-lsp-clangd-23.1.0-linux-x86_64.tar.gz\t5\t{h}\tabcd")),
            ("a digest that is not hex", format!("lsp-clangd-linux-x86_64\tferrum-lsp-clangd-23.1.0-linux-x86_64.tar.gz\t5\t{h}\t{}", "zz".repeat(32))),
            ("a sixth field", format!("lsp-clangd-linux-x86_64\tferrum-lsp-clangd-23.1.0-linux-x86_64.tar.gz\t5\t{h}\t{t}\tx")),
            ("a bare program", format!("lsp-clangd-linux-x86_64\tferrum-lsp-clangd-23.1.0-linux-x86_64\t5\t{h}\t{t}")),
            ("an exe", format!("lsp-clangd-windows-x86_64\tferrum-lsp-clangd-23.1.0-windows-x86_64.exe\t5\t{h}\t{t}")),
            ("another archive", format!("lsp-clangd-linux-x86_64\tferrum-lsp-clangd-23.1.0-linux-x86_64.zip\t5\t{h}\t{t}")),
            ("another platform's name", format!("lsp-clangd-linux-x86_64\tferrum-lsp-clangd-23.1.0-linux-aarch64.tar.gz\t5\t{h}\t{t}")),
            ("no version", format!("lsp-clangd-linux-x86_64\tferrum-lsp-clangd--linux-x86_64.tar.gz\t5\t{h}\t{t}")),
            ("a one-file server with a digest of files", format!("lsp-taplo-linux-x86_64\tferrum-lsp-taplo-0.10.0-linux-x86_64\t5\t{h}\t{t}")),
            ("a one-file server as an archive", format!("lsp-taplo-linux-x86_64\tferrum-lsp-taplo-0.10.0-linux-x86_64.tar.gz\t5\t{h}")),
            ("a font with a digest of files", format!("symbols-font\tfont.ttf\t5\t{h}\t{t}")),
        ] {
            assert!(parse_tsv(&line).is_err(), "{what}");
        }
    }

    #[test]
    fn language_server_ids_are_accepted_for_known_servers_and_platforms() {
        let h = h();
        for (id, file) in [
            ("lsp-rust-analyzer-linux-x86_64", "ferrum-lsp-rust-analyzer-1.0-linux-x86_64"),
            ("lsp-rust-analyzer-windows-x86_64", "ferrum-lsp-rust-analyzer-1.0-windows-x86_64.exe"),
            ("lsp-marksman-linux-aarch64", "ferrum-lsp-marksman-2026-02-08-linux-aarch64"),
            ("lsp-taplo-macos-aarch64", "ferrum-lsp-taplo-0.10.0+build_2-macos-aarch64"),
            ("lsp-taplo-windows-x86_64", "ferrum-lsp-taplo-0.10.0-windows-x86_64.EXE"),
        ] {
            let v = parse_tsv(&line(id, file, "9", &h)).unwrap_or_else(|e| panic!("{id}: {e}"));
            assert_eq!((v[0].id.as_str(), v[0].file.as_str()), (id, file));
            assert!(is_id(id));
        }
        for id in [
            "lsp-",
            "lsp-rust-analyzer",
            "lsp-rust-analyzer-",
            "lsp-rust-analyzer-linux",
            "lsp-rust-analyzer-linux-sparc64",
            "lsp-rust-analyzer-macos-x86_64",
            "lsp-nope-linux-x86_64",
            "lsp--linux-x86_64",
            "lsp-rust-analyzerlinux-x86_64",
            "lsp-rust-analyzer-linux-x86_64-",
            "LSP-taplo-linux-x86_64",
            "lsp-taplo-linux-x86_64/..",
        ] {
            assert!(parse_tsv(&line(id, "f", "9", &h)).is_err(), "{id}");
            assert!(!is_id(id), "{id}");
        }
        // The file is a program: `.exe` on Windows and only there.
        assert!(parse_tsv(&line("lsp-taplo-windows-x86_64", "ferrum-lsp-taplo-1.0-windows-x86_64", "9", &h)).is_err());
        assert!(parse_tsv(&line("lsp-taplo-windows-x86_64", ".exe", "9", &h)).is_err());
        assert!(parse_tsv(&line("lsp-taplo-linux-x86_64", "ferrum-lsp-taplo-1.0-linux-x86_64.exe", "9", &h)).is_err());
        assert!(parse_tsv(&line("lsp-taplo-linux-x86_64", "../taplo", "9", &h)).is_err());
        // The file is named for the server, its own version and the platform of the id.
        for file in [
            "taplo",
            "taplo-1.0-linux-x86_64",
            "ferrum-lsp-taplo-linux-x86_64",
            "ferrum-lsp-taplo--linux-x86_64",
            "ferrum-lsp-taplo-.1-linux-x86_64",
            "ferrum-lsp-ty-1.0-linux-x86_64",
            "ferrum-lsp-taplo-1.0-linux-aarch64",
            "ferrum-lsp-taplo-1.0-linux-x86_64-x",
        ] {
            assert!(parse_tsv(&line("lsp-taplo-linux-x86_64", file, "9", &h)).is_err(), "{file}");
        }
        // Every fixed id is an id; nothing else is.
        assert!(IDS.iter().all(|i| is_id(i)));
        assert!(!is_id("nope") && !is_id(""));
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

    #[test]
    fn the_shared_rules_and_the_parser_refuse_the_same_lines() {
        let h = h();
        let bad = [
            format!("symbols-font\tf\tabc\t{h}"),
            format!("symbols-font\tf\t0\t{h}"),
            format!("symbols-font\tf\t01\t{h}"),
            format!("symbols-font\t../f\t1\t{h}"),
            format!("symbols-font\tCON\t1\t{h}"),
            format!("symbols-font\tf\t1\t{}", &h[..63]),
            "symbols-font\tf\t1".to_string(),
            format!("nope\tf\t1\t{h}"),
            format!("lsp-nope-linux-x86_64\tf\t1\t{h}"),
            format!("lsp-taplo-windows-x86_64\ttaplo\t1\t{h}"),
            format!("lsp-taplo-linux-x86_64\ttaplo\t1\t{h}"),
        ];
        for b in bad {
            assert!(crate::rules::check_line(&b, &IDS).is_err(), "rules accept {b:?}");
            assert!(parse_tsv(&b).is_err(), "parser accepts {b:?}");
        }
    }
}
