//! The syntax rules of one manifest line, with no dependency on the rest of the crate so that
//! `ferrum`'s `build.rs` includes this very file (`#[path]`): the build-time check of the embedded
//! list and the run-time parser apply the same rules and cannot drift apart.

/// One line's fields once every rule holds: `(id, file, size, sha256 hex)`.
pub struct Fields<'a> {
    pub id: &'a str,
    pub file: &'a str,
    pub size: u64,
    pub hex: &'a str,
}

/// Check `<id>\t<file>\t<size>\t<sha256 hex>` against `ids`.
pub fn check_line<'a>(line: &'a str, ids: &[&str]) -> Result<Fields<'a>, String> {
    let fields: Vec<&str> = line.split('\t').collect();
    let [id, file, size, hex] = fields[..] else {
        return Err(format!("expected 4 tab-separated fields, found {}", fields.len()));
    };
    if !ids.contains(&id) {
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
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("sha256 must be 64 hex digits".into());
    }
    Ok(Fields { id, file, size, hex })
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

