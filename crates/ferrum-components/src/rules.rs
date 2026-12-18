//! The syntax rules of one manifest line, with no dependency on the rest of the crate so that
//! `ferrum`'s `build.rs` includes this very file (`#[path]`): the build-time check of the embedded
//! list and the run-time parser apply the same rules and cannot drift apart.

/// One line's fields once every rule holds: `(id, file, size, sha256 hex)`, and for a language
/// server of several files the digest of its unpacked tree.
pub struct Fields<'a> {
    pub id: &'a str,
    pub file: &'a str,
    pub size: u64,
    pub hex: &'a str,
    pub tree: Option<&'a str>,
}

/// The language servers a component may carry, by the command that starts them.
pub const LSP_SERVERS: [&str; 6] = ["rust-analyzer", "ty", "marksman", "taplo", "clangd", "tsgo"];

/// The language servers that are several files: `(server, its program in the tree, the same for
/// Windows)`. Such a server's file is an archive (`.tar.gz`) that is unpacked where it is
/// installed; its line carries the digest of the unpacked tree as a fifth field. Every other
/// server is one file, its program.
pub const LSP_TREES: [(&str, &str, &str); 2] = [("clangd", "bin/clangd", "bin/clangd.exe"), ("tsgo", "lib/tsc", "lib/tsc.exe")];

/// The program of the several-file server `server` inside its tree, for `platform` (`/` between
/// the names). `None`: the server is one file.
pub fn lsp_tree(server: &str, platform: &str) -> Option<&'static str> {
    LSP_TREES.iter().find(|(s, _, _)| *s == server).map(|(_, exe, windows)| if platform.starts_with("windows-") { *windows } else { *exe })
}

/// The name a several-file server's archive ends with, on every platform.
pub const LSP_ARCHIVE: &str = ".tar.gz";

/// The platforms a language server component is built for.
pub const LSP_PLATFORMS: [&str; 4] = ["linux-x86_64", "linux-aarch64", "windows-x86_64", "macos-aarch64"];

/// `(server, platform)` of a language server id, `lsp-<server>-<platform>`; `None` for any other
/// id, a server that is not in [`LSP_SERVERS`] or a platform that is not in [`LSP_PLATFORMS`].
pub fn lsp_id(id: &str) -> Option<(&'static str, &'static str)> {
    let rest = id.strip_prefix("lsp-")?;
    LSP_PLATFORMS.iter().find_map(|p| {
        let server = rest.strip_suffix(p)?.strip_suffix('-')?;
        LSP_SERVERS.iter().find(|s| **s == server).map(|s| (*s, *p))
    })
}

/// The release tag every language server file is published under, whatever the version of
/// Ferrum: the files are named for the server's own version and are published once.
pub const LSP_RELEASE_TAG: &str = "language-servers";

/// The shape of a language server's own version: letters, digits and `. + _ -`, starting with a
/// letter or a digit (`1.5.0`, `2026-12-14`). It names a directory of the store.
pub fn lsp_version(s: &str) -> bool {
    s.bytes().next().is_some_and(|b| b.is_ascii_alphanumeric()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+'))
}

/// The server's own version in the name of its file,
/// `ferrum-lsp-<server>-<version>-<platform>` (with `.exe` after it for Windows, and only there;
/// with `.tar.gz` after it for a several-file server, on every platform).
/// `None`: the name does not have that form.
pub fn lsp_file_version<'a>(server: &str, platform: &str, file: &'a str) -> Option<&'a str> {
    if lsp_tree(server, platform).is_some() {
        let version = file.strip_suffix(LSP_ARCHIVE)?.strip_prefix("ferrum-lsp-")?.strip_prefix(server)?.strip_prefix('-')?.strip_suffix(platform)?.strip_suffix('-')?;
        return lsp_version(version).then_some(version);
    }
    let exe = file.len() > 4 && file[file.len() - 4..].eq_ignore_ascii_case(".exe");
    if exe != platform.starts_with("windows-") {
        return None;
    }
    let stem = if exe { &file[..file.len() - 4] } else { file };
    let version = stem.strip_prefix("ferrum-lsp-")?.strip_prefix(server)?.strip_prefix('-')?.strip_suffix(platform)?.strip_suffix('-')?;
    lsp_version(version).then_some(version)
}

/// A language server's file is a program named for the server's own version: on Windows its name
/// must end in `.exe` (nothing else is started there by its path alone), and nowhere else may it.
fn check_lsp_file(server: &str, platform: &str, file: &str) -> Result<(), String> {
    if lsp_tree(server, platform).is_some() {
        return match lsp_file_version(server, platform, file) {
            Some(_) => Ok(()),
            None => Err(format!("bad file name {file:?}: a language server of several files is named ferrum-lsp-{server}-<version>-{platform}{LSP_ARCHIVE}")),
        };
    }
    let exe = file.len() > 4 && file[file.len() - 4..].eq_ignore_ascii_case(".exe");
    match (platform.starts_with("windows-"), exe) {
        (true, false) => return Err(format!("bad file name {file:?}: a Windows language server must end in .exe")),
        (false, true) => return Err(format!("bad file name {file:?}: only a Windows language server ends in .exe")),
        _ => {}
    }
    match lsp_file_version(server, platform, file) {
        Some(_) => Ok(()),
        None => Err(format!("bad file name {file:?}: a language server is named ferrum-lsp-{server}-<version>-{platform}")),
    }
}

/// Check `<id>\t<file>\t<size>\t<sha256 hex>` against `ids` and the language server ids
/// ([`lsp_id`]). The line of a several-file language server ([`LSP_TREES`]) has a fifth field,
/// the digest of its unpacked tree (64 hex digits), and no other line has one.
pub fn check_line<'a>(line: &'a str, ids: &[&str]) -> Result<Fields<'a>, String> {
    let fields: Vec<&str> = line.split('\t').collect();
    let (id, file, size, hex, tree) = match fields[..] {
        [id, file, size, hex] => (id, file, size, hex, None),
        [id, file, size, hex, tree] => (id, file, size, hex, Some(tree)),
        _ => return Err(format!("expected 4 tab-separated fields, found {}", fields.len())),
    };
    let lsp = lsp_id(id);
    match (lsp.and_then(|(server, platform)| lsp_tree(server, platform)), tree) {
        (Some(_), None) => return Err(format!("{id} is a language server of several files: its line needs a fifth field, the digest of its files")),
        (None, Some(_)) => return Err(format!("expected 4 tab-separated fields, found {}", fields.len())),
        (Some(_), Some(t)) if t.len() != 64 || !t.bytes().all(|b| b.is_ascii_hexdigit()) => return Err("the digest of the files must be 64 hex digits".into()),
        _ => {}
    }
    if !ids.contains(&id) && lsp.is_none() {
        return Err(format!("unknown id {id:?}"));
    }
    check_file_name(file)?;
    if let Some((server, platform)) = lsp {
        check_lsp_file(server, platform, file)?;
    }
    // Digits only: no sign, no spaces, no leading zero (the one canonical spelling).
    if !size.bytes().all(|b| b.is_ascii_digit()) || (size.len() > 1 && size.starts_with('0')) {
        return Err(format!("bad size {size:?}"));
    }
    let size: u64 = size.parse().map_err(|_| format!("bad size {size:?}"))?;
    if size == 0 {
        return Err("size must be greater than zero".into());
    }
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("sha256 must be 64 hex digits".into());
    }
    Ok(Fields { id, file, size, hex, tree })
}

/// A single, plain file name: safe to join to a directory or a URL on every platform.
pub fn check_file_name(file: &str) -> Result<(), String> {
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

