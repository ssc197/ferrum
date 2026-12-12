//! Ctrl+click targets that need no language server: import
//! specifiers (JS/TS, Python, Rust), paths in package.json / tsconfig / Markdown /
//! comments and strings, and URLs. What was clicked is found with the tree-sitter grammars
//! Ferrum already has ([`target_at`]); where it points is resolved by [`resolve`] over a
//! [`Probe`] (the local disk, or the remote host), on a worker thread. Paths here are
//! `/`-separated strings so one resolver serves local and remote hosts (Windows accepts
//! `/` too).

use ferrum_syntax::{Language, SyntaxState};
use std::ops::Range;

/// What a Ctrl+click landed on.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    /// `http(s)://…`: opened in the browser.
    Url(String),
    /// JS/TS `import … from "x"`, `require("x")`, `import("x")`, `export … from "x"`.
    Js(String),
    /// Python `import a.b` / `from ..a import b`: leading dots, the module, an imported name.
    Py { level: u32, module: String, name: Option<String> },
    /// Rust `mod name;`.
    RustMod(String),
    /// Rust `use a::b::c` up to the clicked segment.
    RustUse(Vec<String>),
    /// A file path in a string, a comment, JSON or Markdown (`:line` kept apart).
    Path(String, Option<u32>),
}

pub fn is_js(lang: &str) -> bool {
    matches!(lang, "javascript" | "typescript" | "javascriptreact" | "typescriptreact")
}

fn delim(c: char) -> bool {
    c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '<' | '>' | '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';')
}

/// The token around `at` delimited by whitespace, quotes and brackets (byte range).
fn token_at(text: &str, at: usize) -> Option<Range<usize>> {
    if at > text.len() || !text.is_char_boundary(at) {
        return None;
    }
    let s = text[..at].char_indices().rev().find(|(_, c)| delim(*c)).map(|(i, c)| i + c.len_utf8()).unwrap_or(0);
    let e = text[at..].char_indices().find(|(_, c)| delim(*c)).map(|(i, _)| at + i).unwrap_or(text.len());
    let mut r = s..e;
    // sentence punctuation after a link
    while r.end > r.start && text[..r.end].ends_with(['.', ':', '!', '?']) {
        r.end -= 1;
    }
    (r.end > r.start && at < r.end.max(r.start + 1)).then_some(r)
}

fn unquote(s: &str) -> &str {
    let s = s.trim();
    let q = |c: char| matches!(c, '"' | '\'' | '`');
    let s = s.strip_prefix(q).unwrap_or(s);
    s.strip_suffix(q).unwrap_or(s)
}

fn looks_like_path(tok: &str) -> bool {
    !tok.contains("://")
        && tok.len() < 400
        && (tok.contains('/') || tok.starts_with('.'))
        && tok != "."
        && tok != ".."
        && !tok.starts_with("//")
        && tok.chars().any(|c| c.is_alphanumeric())
}

/// `src/a.ts:12:3` → (`src/a.ts`, 12); `README.md#usage` → `README.md`.
fn split_path(tok: &str) -> (String, Option<u32>) {
    let tok = tok.strip_prefix("file://").unwrap_or(tok);
    let tok = tok.split('#').next().unwrap_or(tok);
    let tok = tok.split('?').next().unwrap_or(tok);
    let mut parts = tok.rsplitn(3, ':');
    let a = parts.next().unwrap_or("");
    let b = parts.next();
    let c = parts.next();
    match (a.parse::<u32>().ok(), b, c) {
        (Some(_), Some(bb), Some(cc)) if bb.parse::<u32>().is_ok() => (cc.to_string(), bb.parse().ok()),
        (Some(l), Some(bb), _) if !bb.is_empty() => {
            let rest = match c {
                Some(cc) => format!("{cc}:{bb}"),
                None => bb.to_string(),
            };
            (rest, Some(l))
        }
        _ => (tok.to_string(), None),
    }
}

/// What a Ctrl+click at byte `at` of `text` (a window of the document) points at.
/// `lang` is the document's language; `hover` asks only for what deserves an underline.
pub fn target_at(lang: &'static Language, text: &str, at: usize) -> Option<(Range<usize>, Target)> {
    let tok = token_at(text, at);
    if let Some(r) = &tok {
        let t = &text[r.clone()];
        if t.starts_with("http://") || t.starts_with("https://") {
            return Some((r.clone(), Target::Url(t.to_string())));
        }
    }
    let nodes = parse_nodes(lang, text, at);
    let kind_in = |ks: &[&str]| nodes.iter().find(|(k, _)| ks.contains(&k.as_str())).cloned();
    if is_js(lang.id) {
        if let Some((_, sr)) = kind_in(&["string"]) {
            let stmt = nodes.iter().find(|(k, r)| r.start <= sr.start && r.end >= sr.end && matches!(k.as_str(), "import_statement" | "export_statement" | "call_expression" | "import_require_clause"));
            let is_import = match stmt.map(|(k, r)| (k.as_str(), r)) {
                Some(("call_expression", r)) => {
                    let head = text[r.clone()].trim_start();
                    head.starts_with("require") || head.starts_with("import")
                }
                Some(_) => true,
                None => false,
            };
            if is_import {
                let spec = unquote(&text[sr.clone()]).to_string();
                if !spec.is_empty() {
                    return Some((sr, Target::Js(spec)));
                }
            }
        }
    } else if lang.id == "python" {
        if let Some((_, stmt)) = kind_in(&["import_from_statement", "import_statement"]) {
            let st = &text[stmt.clone()];
            let clicked = nodes.iter().find(|(k, _)| matches!(k.as_str(), "dotted_name" | "relative_import")).cloned();
            if let Some((ck, cr)) = clicked {
                // the module part of `from X import …`
                let from_mod = st.trim_start().strip_prefix("from").map(|rest| {
                    let rest_trim = rest.trim_start();
                    let m = rest_trim.split_whitespace().next().unwrap_or("").to_string();
                    let start = stmt.start + (st.len() - rest_trim.len());
                    (m.clone(), start..start + m.len())
                });
                let parse_mod = |s: &str| {
                    let level = s.chars().take_while(|c| *c == '.').count() as u32;
                    (level, s.trim_start_matches('.').to_string())
                };
                let range = if ck == "dotted_name" && nodes.iter().any(|(k, r)| k == "relative_import" && r.start <= cr.start && r.end >= cr.end) {
                    nodes.iter().find(|(k, _)| k == "relative_import").map(|(_, r)| r.clone()).unwrap_or(cr.clone())
                } else {
                    cr.clone()
                };
                match from_mod {
                    Some((m, mr)) if range.start >= mr.start && range.end <= mr.end => {
                        let (level, module) = parse_mod(&m);
                        return Some((mr, Target::Py { level, module, name: None }));
                    }
                    Some((m, _)) => {
                        let (level, module) = parse_mod(&m);
                        let name = text[range.clone()].to_string();
                        return Some((range, Target::Py { level, module, name: Some(name) }));
                    }
                    None => {
                        let (level, module) = parse_mod(&text[range.clone()]);
                        return Some((range, Target::Py { level, module, name: None }));
                    }
                }
            }
        }
    } else if lang.id == "rust" {
        if let Some((_, mr)) = kind_in(&["mod_item"]) {
            let m = &text[mr.clone()];
            if m.trim_end().ends_with(';') && !m.contains('{') {
                let name = m.trim_end_matches(';').split_whitespace().last().unwrap_or("").to_string();
                if !name.is_empty() {
                    return Some((mr, Target::RustMod(name)));
                }
            }
        }
        if let Some((_, ur)) = kind_in(&["use_declaration"])
            && let Some((_, ir)) = nodes.iter().find(|(k, _)| matches!(k.as_str(), "identifier" | "crate" | "self" | "super")).cloned()
        {
            let segs = rust_use_segments(text, ur.clone(), ir.clone());
            if !segs.is_empty() {
                return Some((ir, Target::RustUse(segs)));
            }
        }
    }
    // paths: in JSON / Markdown anywhere, elsewhere inside strings and comments
    let in_text = matches!(lang.id, "json" | "jsonc" | "markdown" | "plaintext")
        || nodes.iter().any(|(k, _)| k.contains("comment") || k.contains("string"));
    if in_text && let Some(r) = tok {
        let t = &text[r.clone()];
        if looks_like_path(t) {
            let (p, line) = split_path(t);
            return Some((r, Target::Path(p, line)));
        }
    }
    None
}

/// `use a::{b, c::D}` clicked on `D` → [a, c, D] (the braces' prefixes, outer first).
fn rust_use_segments(text: &str, stmt: Range<usize>, clicked: Range<usize>) -> Vec<String> {
    let body = &text[stmt.start..clicked.end];
    let body = body.trim_start().strip_prefix("pub").map(str::trim_start).unwrap_or(body.trim_start());
    let body = body.strip_prefix("use").unwrap_or(body);
    // Walk the text keeping a stack of brace prefixes; at the end the current path.
    let mut stack: Vec<Vec<String>> = vec![Vec::new()];
    let mut cur = String::new();
    for ch in body.chars() {
        match ch {
            '{' => {
                let mut base = stack.last().cloned().unwrap_or_default();
                base.extend(cur.split("::").map(str::trim).filter(|s| !s.is_empty()).map(String::from));
                stack.push(base);
                cur.clear();
            }
            '}' => {
                stack.pop();
                cur.clear();
            }
            ',' => cur.clear(),
            c => cur.push(c),
        }
    }
    let mut out = stack.last().cloned().unwrap_or_default();
    out.extend(cur.split("::").map(str::trim).filter(|s| !s.is_empty()).map(String::from));
    out.retain(|s| s.chars().all(|c| c.is_alphanumeric() || c == '_'));
    out
}

fn parse_nodes(lang: &'static Language, text: &str, at: usize) -> Vec<(String, Range<usize>)> {
    if !lang.has_grammar() {
        return Vec::new();
    }
    let mut st = SyntaxState::new(lang);
    st.set_timeout(Some(std::time::Duration::from_millis(50)));
    st.parse_str(text, &[]);
    st.nodes_at(at)
}

/// Definition node kinds per grammar (the `name` field is the definition's name).
pub const DEFINITION_KINDS: &[&str] = &[
    // Rust
    "function_item", "function_signature_item", "struct_item", "enum_item", "union_item", "trait_item", "type_item",
    "const_item", "static_item", "mod_item", "macro_definition",
    // JavaScript / TypeScript
    "function_declaration", "generator_function_declaration", "class_declaration", "abstract_class_declaration",
    "method_definition", "variable_declarator", "interface_declaration", "type_alias_declaration", "enum_declaration",
    "function_signature", "public_field_definition",
    // Python
    "function_definition", "class_definition",
    // Go, C
    "method_declaration", "type_spec", "const_spec", "var_spec",
];

/// Definitions of `name` in `text` (byte range of the name), document order.
pub fn definitions_in(lang: &'static Language, text: &str, name: &str, limit: usize) -> Vec<Range<usize>> {
    if !lang.has_grammar() || name.is_empty() {
        return Vec::new();
    }
    let mut st = SyntaxState::new(lang);
    st.set_timeout(Some(std::time::Duration::from_millis(300)));
    st.parse_str(text, &[]);
    st.definitions_named(text, name, DEFINITION_KINDS, limit).into_iter().map(|(_, r)| r).collect()
}

// ------------------------------------------------------------------------------ search

/// Bounds of the folder-wide definition search.
pub const SEARCH_FILES: usize = 5000;
pub const SEARCH_TIME: std::time::Duration = std::time::Duration::from_secs(3);
pub const SEARCH_RESULTS: usize = 50;

fn skip_dir(name: &str) -> bool {
    name.starts_with('.') || matches!(name, "node_modules" | "target" | "dist" | "build" | "out" | "__pycache__" | "venv" | "site-packages")
}

/// Definitions of `word` in the files under `root` written in `lang` (or its JS / TS
/// family): (path, 0-based line, 0-based UTF-16 column). Breadth first, directories and
/// files in batches (one round trip each on a remote host), only files containing `word`
/// are read and parsed; bounded by [`SEARCH_FILES`], [`SEARCH_TIME`], [`SEARCH_RESULTS`]
/// and the probe's own limit.
pub fn search_definitions(pr: &dyn Probe, root: &str, lang: &'static Language, word: &str) -> Vec<(String, u32, u32)> {
    let reg = ferrum_syntax::LanguageRegistry::builtin();
    let family = |id: &str| if is_js(id) { "js".to_string() } else { id.to_string() };
    let want = family(lang.id);
    let t0 = std::time::Instant::now();
    let mut out = Vec::new();
    let mut seen = 0;
    let mut frontier = vec![root.to_string()];
    while !frontier.is_empty() && t0.elapsed() < SEARCH_TIME && seen < SEARCH_FILES {
        let lists = pr.list_many(&frontier);
        frontier.clear();
        let mut files = Vec::new();
        for (path, dir) in lists.into_iter().flatten() {
            let name = path.rsplit('/').next().unwrap_or("").to_string();
            if dir {
                if !skip_dir(&name) {
                    frontier.push(path);
                }
            } else if reg.by_path(std::path::Path::new(&name)).is_some_and(|l| family(l.id) == want) && seen < SEARCH_FILES {
                seen += 1;
                files.push(path);
            }
        }
        for chunk in files.chunks(128) {
            if t0.elapsed() > SEARCH_TIME {
                return out;
            }
            for (path, text) in chunk.iter().zip(pr.read_containing(chunk, word)) {
                let (Some(text), Some(l)) = (text, reg.by_path(std::path::Path::new(path))) else { continue };
                for r in definitions_in(l, &text, word, SEARCH_RESULTS) {
                    let line = text[..r.start].matches('\n').count() as u32;
                    let ls = text[..r.start].rfind('\n').map_or(0, |i| i + 1);
                    let col = text[ls..r.start].encode_utf16().count() as u32;
                    out.push((path.clone(), line, col));
                    if out.len() >= SEARCH_RESULTS {
                        return out;
                    }
                }
            }
        }
    }
    out
}

// ------------------------------------------------------------------------------ resolve

/// The file system the resolver and the definition search look at (`/`-separated paths).
/// The batch methods let a remote host answer many questions in one round trip.
pub trait Probe {
    fn is_file(&self, p: &str) -> bool;
    fn is_dir(&self, p: &str) -> bool;
    fn read(&self, p: &str) -> Option<String>;
    /// The entries of a directory: (path, is a directory).
    fn list(&self, p: &str) -> Vec<(String, bool)>;
    /// The first of `cands` that is a file.
    fn first_file(&self, cands: &[String]) -> Option<String> {
        cands.iter().find(|c| self.is_file(c)).cloned()
    }
    /// [`Probe::list`] of each of `dirs`.
    fn list_many(&self, dirs: &[String]) -> Vec<Vec<(String, bool)>> {
        dirs.iter().map(|d| self.list(d)).collect()
    }
    /// The text of each of `paths` that contains `needle` (small files only).
    fn read_containing(&self, paths: &[String], needle: &str) -> Vec<Option<String>> {
        paths.iter().map(|p| self.read(p).filter(|t| t.contains(needle))).collect()
    }
    /// Round trips made (a remote host's; 0 for the local disk).
    fn requests(&self) -> usize {
        0
    }
}

/// The local disk.
pub struct LocalProbe;

impl Probe for LocalProbe {
    fn is_file(&self, p: &str) -> bool {
        std::fs::metadata(p).is_ok_and(|m| m.is_file())
    }
    fn is_dir(&self, p: &str) -> bool {
        std::fs::metadata(p).is_ok_and(|m| m.is_dir())
    }
    fn read(&self, p: &str) -> Option<String> {
        let m = std::fs::metadata(p).ok()?;
        if m.len() > 1 << 20 {
            return None;
        }
        std::fs::read_to_string(p).ok()
    }
    fn list(&self, p: &str) -> Vec<(String, bool)> {
        let Ok(rd) = std::fs::read_dir(p) else { return Vec::new() };
        let mut v: Vec<(String, bool)> = rd.flatten().take(1000).map(|e| (join(p, &e.file_name().to_string_lossy()), e.file_type().is_ok_and(|t| t.is_dir()))).collect();
        v.sort();
        v
    }
}

/// A remote host through `PathProbe` (protocol 14): one round trip per batch, at most
/// [`RemoteProbe::MAX_REQUESTS`] per Ctrl+click, answers cached. Runs on a worker thread.
pub struct RemoteProbe {
    conn: ferrum_remote::conn::Connection,
    kinds: std::cell::RefCell<std::collections::HashMap<String, u8>>,
    texts: std::cell::RefCell<std::collections::HashMap<String, Option<String>>>,
    requests: std::cell::Cell<usize>,
}

impl RemoteProbe {
    pub const MAX_REQUESTS: usize = 48;
    const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

    pub fn new(conn: ferrum_remote::conn::Connection) -> RemoteProbe {
        RemoteProbe { conn, kinds: Default::default(), texts: Default::default(), requests: Default::default() }
    }

    fn rp(p: &str) -> Option<ferrum_remote_proto::RemotePath> {
        ferrum_remote_proto::RemotePath::parse(p).ok()
    }

    fn ask(&self, paths: &[String], read: &[String], contains: &str, list: &[String]) -> Option<ferrum_remote_proto::msg::PathProbed> {
        if self.requests.get() >= Self::MAX_REQUESTS {
            return None;
        }
        self.requests.set(self.requests.get() + 1);
        let conv = |v: &[String]| v.iter().filter_map(|p| Self::rp(p)).collect::<Vec<_>>();
        self.conn.path_probe_blocking(conv(paths), conv(read), contains, conv(list), Self::TIMEOUT)
    }

    fn kinds_of(&self, paths: &[String]) -> Vec<u8> {
        let missing: Vec<String> = paths.iter().filter(|p| !self.kinds.borrow().contains_key(*p)).cloned().collect();
        for chunk in missing.chunks(256) {
            let Some(a) = self.ask(chunk, &[], "", &[]) else { break };
            let mut k = self.kinds.borrow_mut();
            for (p, kind) in chunk.iter().zip(a.kinds) {
                k.insert(p.clone(), kind);
            }
        }
        let k = self.kinds.borrow();
        paths.iter().map(|p| k.get(p).copied().unwrap_or(0)).collect()
    }
}

impl Probe for RemoteProbe {
    fn is_file(&self, p: &str) -> bool {
        self.kinds_of(&[p.to_string()])[0] == 1
    }
    fn is_dir(&self, p: &str) -> bool {
        self.kinds_of(&[p.to_string()])[0] == 2
    }
    fn read(&self, p: &str) -> Option<String> {
        if let Some(t) = self.texts.borrow().get(p) {
            return t.clone();
        }
        let t = self.ask(&[], &[p.to_string()], "", &[]).and_then(|a| a.texts.into_iter().next().flatten());
        self.texts.borrow_mut().insert(p.to_string(), t.clone());
        t
    }
    fn list(&self, p: &str) -> Vec<(String, bool)> {
        self.list_many(&[p.to_string()]).into_iter().next().unwrap_or_default()
    }
    fn first_file(&self, cands: &[String]) -> Option<String> {
        let kinds = self.kinds_of(cands);
        cands.iter().zip(kinds).find(|(_, k)| *k == 1).map(|(c, _)| c.clone())
    }
    fn list_many(&self, dirs: &[String]) -> Vec<Vec<(String, bool)>> {
        let mut out = Vec::new();
        for chunk in dirs.chunks(64) {
            let lists = self.ask(&[], &[], "", chunk).map(|a| a.lists).unwrap_or_default();
            for (i, d) in chunk.iter().enumerate() {
                let names = lists.get(i).cloned().unwrap_or_default();
                out.push(names.into_iter().map(|n| match n.strip_suffix('/') {
                    Some(dn) => (join(d, dn), true),
                    None => (join(d, &n), false),
                }).collect());
            }
        }
        out
    }
    fn read_containing(&self, paths: &[String], needle: &str) -> Vec<Option<String>> {
        let mut out = Vec::new();
        for chunk in paths.chunks(128) {
            let texts = self.ask(&[], chunk, needle, &[]).map(|a| a.texts).unwrap_or_default();
            out.extend((0..chunk.len()).map(|i| texts.get(i).cloned().flatten()));
        }
        out
    }
    fn requests(&self) -> usize {
        self.requests.get()
    }
}

/// `a/b` + `../c` → `a/c` (`.` and `..` folded).
pub fn join(base: &str, rel: &str) -> String {
    let abs = rel.starts_with('/') || rel.chars().nth(1) == Some(':');
    let mut parts: Vec<&str> = if abs { Vec::new() } else { base.split('/').collect() };
    let lead = if abs { if rel.starts_with('/') { "/" } else { "" } } else if base.starts_with('/') { "/" } else { "" };
    for seg in rel.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|l| !l.is_empty()) {
                    parts.pop();
                }
            }
            s => parts.push(s),
        }
    }
    let body = parts.into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("/");
    format!("{lead}{body}")
}

pub fn parent(p: &str) -> String {
    match p.rfind('/') {
        Some(0) => "/".to_string(),
        Some(i) => p[..i].to_string(),
        None => String::new(),
    }
}

/// `file`'s directory and its ancestors down to `root` (inclusive), innermost first.
fn ancestors(file: &str, root: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut d = parent(file);
    loop {
        out.push(d.clone());
        if d == root || d.len() <= root.len() || d == "/" || d.is_empty() {
            break;
        }
        d = parent(&d);
    }
    out
}

const JS_EXTS: &[&str] = &[".ts", ".tsx", ".d.ts", ".js", ".jsx", ".mjs", ".cjs", ".mts", ".cts", ".json"];

fn js_file_like(pr: &dyn Probe, p: &str) -> Option<String> {
    // in order: the path itself, TypeScript's `./x.js` that names `x.ts`, extensions, index
    let mut cands = vec![p.to_string()];
    for (js, ts) in [(".js", ".ts"), (".js", ".tsx"), (".jsx", ".tsx"), (".mjs", ".mts"), (".cjs", ".cts")] {
        if let Some(stem) = p.strip_suffix(js) {
            cands.push(format!("{stem}{ts}"));
        }
    }
    cands.extend(JS_EXTS.iter().map(|e| format!("{p}{e}")));
    cands.extend(JS_EXTS.iter().map(|e| format!("{p}/index{e}")));
    pr.first_file(&cands)
}

fn read_json(pr: &dyn Probe, p: &str) -> Option<serde_json::Value> {
    let t = pr.read(p)?;
    ferrum_workspace::settings::parse_jsonc(&t).ok()
}

/// The first string in an `exports` value (conditions in TypeScript's order of interest).
fn export_string(v: &serde_json::Value) -> Option<String> {
    match v {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Array(a) => a.iter().find_map(export_string),
        serde_json::Value::Object(o) => {
            for k in ["types", "import", "module", "default", "require", "node", "browser"] {
                if let Some(s) = o.get(k).and_then(export_string) {
                    return Some(s);
                }
            }
            o.values().find_map(export_string)
        }
        _ => None,
    }
}

/// A package directory's entry for `sub` (`""` = the package itself).
fn package_entry(pr: &dyn Probe, dir: &str, sub: &str) -> Option<String> {
    let pkg = read_json(pr, &join(dir, "package.json")).unwrap_or_default();
    let key = if sub.is_empty() { ".".to_string() } else { format!("./{sub}") };
    let exports = &pkg["exports"];
    let from_exports = match exports {
        serde_json::Value::Object(o) if o.keys().any(|k| k.starts_with('.')) => o.get(&key).and_then(export_string),
        v if sub.is_empty() => export_string(v),
        _ => None,
    };
    let mut cands: Vec<String> = from_exports.into_iter().collect();
    if sub.is_empty() {
        for k in ["types", "typings", "module", "main"] {
            if let Some(s) = pkg[k].as_str() {
                cands.push(s.to_string());
            }
        }
        cands.push("src/index".into());
        cands.push("index".into());
    } else {
        cands.push(sub.to_string());
        cands.push(format!("src/{sub}"));
    }
    for c in cands {
        let p = join(dir, &c);
        if let Some(f) = js_file_like(pr, &p) {
            return Some(f);
        }
        // `dist/index.js` not built yet: its source
        for (from, to) in [("dist/", "src/"), ("lib/", "src/"), ("build/", "src/"), ("out/", "src/")] {
            if c.trim_start_matches("./").starts_with(from) {
                let src = join(dir, &c.trim_start_matches("./").replacen(from, to, 1));
                let src = src.trim_end_matches(".d.ts").trim_end_matches(".js").trim_end_matches(".mjs").trim_end_matches(".cjs").to_string();
                if let Some(f) = js_file_like(pr, &src) {
                    return Some(f);
                }
            }
        }
    }
    None
}

/// The workspace packages (npm / yarn `workspaces`, pnpm-workspace.yaml) named `name`.
fn workspace_package(pr: &dyn Probe, root: &str, name: &str) -> Option<String> {
    let mut globs: Vec<String> = Vec::new();
    if let Some(pkg) = read_json(pr, &join(root, "package.json")) {
        let ws = pkg.get("workspaces").map(|w| w.get("packages").unwrap_or(w).clone());
        if let Some(serde_json::Value::Array(a)) = ws {
            globs.extend(a.iter().filter_map(|v| v.as_str().map(String::from)));
        }
    }
    if let Some(y) = pr.read(&join(root, "pnpm-workspace.yaml")) {
        for l in y.lines() {
            if let Some(g) = l.trim().strip_prefix("- ") {
                globs.push(unquote(g).to_string());
            }
        }
    }
    if globs.is_empty() {
        globs = vec!["packages/*".into(), "apps/*".into(), "libs/*".into()];
    }
    for g in globs.iter().filter(|g| !g.starts_with('!')) {
        let dirs: Vec<String> = match g.strip_suffix("/*").or_else(|| g.strip_suffix("/**")) {
            Some(base) => pr.list(&join(root, base)).into_iter().filter(|(_, dir)| *dir).map(|(p, _)| p).collect(),
            None => vec![join(root, g)],
        };
        for d in dirs {
            if let Some(pkg) = read_json(pr, &join(&d, "package.json"))
                && pkg["name"].as_str() == Some(name)
            {
                return Some(d);
            }
        }
    }
    None
}

fn resolve_js(pr: &dyn Probe, spec: &str, file: &str, root: &str) -> Option<String> {
    let dir = parent(file);
    if spec.starts_with('.') || spec.starts_with('/') {
        return js_file_like(pr, &join(&dir, spec));
    }
    // tsconfig / jsconfig `paths` and `baseUrl` (the nearest config)
    for d in ancestors(file, root) {
        let cfg = ["tsconfig.json", "jsconfig.json"].iter().find_map(|n| read_json(pr, &join(&d, n)));
        let Some(cfg) = cfg else { continue };
        let co = &cfg["compilerOptions"];
        let base = co["baseUrl"].as_str().map(|b| join(&d, b)).unwrap_or_else(|| d.clone());
        if let Some(paths) = co["paths"].as_object() {
            for (pat, targets) in paths {
                let star = match pat.strip_suffix('*') {
                    Some(prefix) => spec.strip_prefix(prefix).map(String::from),
                    None => (pat == spec).then(String::new),
                };
                let Some(star) = star else { continue };
                for t in targets.as_array().into_iter().flatten().filter_map(|t| t.as_str()) {
                    if let Some(f) = js_file_like(pr, &join(&base, &t.replace('*', &star))) {
                        return Some(f);
                    }
                }
            }
        }
        if co["baseUrl"].is_string()
            && let Some(f) = js_file_like(pr, &join(&base, spec))
        {
            return Some(f);
        }
        break;
    }
    // a package: node_modules (workspace packages are linked there), then the workspace
    let mut parts = spec.splitn(if spec.starts_with('@') { 3 } else { 2 }, '/');
    let name = if spec.starts_with('@') {
        let a = parts.next().unwrap_or("");
        let b = parts.next().unwrap_or("");
        format!("{a}/{b}")
    } else {
        parts.next().unwrap_or("").to_string()
    };
    let sub = parts.next().unwrap_or("");
    for d in ancestors(file, root) {
        let p = join(&d, &format!("node_modules/{name}"));
        if pr.is_dir(&p)
            && let Some(f) = package_entry(pr, &p, sub)
        {
            return Some(f);
        }
    }
    let d = workspace_package(pr, root, &name)?;
    package_entry(pr, &d, sub)
}

fn py_module(pr: &dyn Probe, base: &str, module: &str) -> Option<String> {
    let rel = module.replace('.', "/");
    let p = if rel.is_empty() { base.to_string() } else { join(base, &rel) };
    pr.first_file(&[format!("{p}.py"), format!("{p}.pyi"), format!("{p}/__init__.py"), format!("{p}/__init__.pyi")])
}

fn resolve_py(pr: &dyn Probe, level: u32, module: &str, name: Option<&str>, file: &str, root: &str) -> Option<String> {
    let full = |m: &str| match name {
        Some(n) if m.is_empty() => n.to_string(),
        Some(n) => format!("{m}.{n}"),
        None => m.to_string(),
    };
    let try_base = |base: &str| -> Option<String> {
        if name.is_some()
            && let Some(f) = py_module(pr, base, &full(module))
        {
            return Some(f);
        }
        if module.is_empty() { None } else { py_module(pr, base, module) }
    };
    if level > 0 {
        let mut base = parent(file);
        for _ in 1..level {
            base = parent(&base);
        }
        return try_base(&base).or_else(|| if module.is_empty() { py_module(pr, &base, "") } else { None });
    }
    // sys.path-like roots inside the folder: the file's folders up to the root, and `src/`
    let mut roots = ancestors(file, root);
    if !roots.contains(&root.to_string()) {
        roots.push(root.to_string());
    }
    let mut with_src = Vec::new();
    for r in roots {
        with_src.push(join(&r, "src"));
        with_src.push(r);
    }
    with_src.into_iter().find_map(|b| try_base(&b))
}

/// The directory of a Rust module file's children (`a/b.rs` → `a/b`, `a/mod.rs` → `a`).
fn rust_mod_dir(file: &str) -> String {
    let dir = parent(file);
    let name = file.rsplit('/').next().unwrap_or("");
    match name {
        "mod.rs" | "lib.rs" | "main.rs" => dir,
        n => join(&dir, n.trim_end_matches(".rs")),
    }
}

fn rust_child(pr: &dyn Probe, dir: &str, seg: &str) -> Option<String> {
    pr.first_file(&[join(dir, &format!("{seg}.rs")), join(dir, &format!("{seg}/mod.rs"))])
}

fn resolve_rust_use(pr: &dyn Probe, segs: &[String], file: &str, root: &str) -> Option<String> {
    let first = segs.first()?;
    let (mut dir, mut found, rest) = match first.as_str() {
        "crate" => {
            let krate = ancestors(file, root).into_iter().find(|d| pr.is_file(&join(d, "Cargo.toml")))?;
            let src = join(&krate, "src");
            let lib = ["lib.rs", "main.rs"].iter().map(|n| join(&src, n)).find(|p| pr.is_file(p));
            (src, lib, &segs[1..])
        }
        "self" => (rust_mod_dir(file), Some(file.to_string()), &segs[1..]),
        "super" => {
            let mut d = rust_mod_dir(file);
            let mut n = 0;
            while segs.get(n).is_some_and(|s| s == "super") {
                d = parent(&d);
                n += 1;
            }
            let f = rust_child(pr, &parent(&d), d.rsplit('/').next().unwrap_or("")).or_else(|| ["lib.rs", "main.rs", "mod.rs"].iter().map(|x| join(&d, x)).find(|p| pr.is_file(p)));
            (d, f, &segs[n..])
        }
        name => {
            // another crate of the workspace (`my-crate` is `my_crate` in paths)
            let dash = name.replace('_', "-");
            let dirs = [format!("crates/{name}"), format!("crates/{dash}"), name.to_string(), dash.clone()];
            let krate = dirs.iter().map(|d| join(root, d)).find(|d| pr.is_file(&join(d, "Cargo.toml")))?;
            let src = join(&krate, "src");
            let lib = join(&src, "lib.rs");
            (src, pr.is_file(&lib).then_some(lib), &segs[1..])
        }
    };
    for seg in rest {
        match rust_child(pr, &dir, seg) {
            Some(f) => {
                found = Some(f);
                dir = join(&dir, seg);
            }
            None => break,
        }
    }
    found
}

/// Where `target` (found in `file`, of a folder at `root`) points: (file, 1-based line).
pub fn resolve(pr: &dyn Probe, target: &Target, file: &str, root: &str) -> Option<(String, Option<u32>)> {
    let f = match target {
        Target::Url(_) => return None,
        Target::Js(s) => resolve_js(pr, s, file, root)?,
        Target::Py { level, module, name } => resolve_py(pr, *level, module, name.as_deref(), file, root)?,
        Target::RustMod(n) => rust_child(pr, &rust_mod_dir(file), n)?,
        Target::RustUse(segs) => resolve_rust_use(pr, segs, file, root)?,
        Target::Path(p, line) => {
            let cands = if p.starts_with('/') { vec![p.clone(), join(root, p)] } else { vec![join(&parent(file), p), join(root, p)] };
            let f = pr.first_file(&cands)?;
            return Some((f, *line));
        }
    };
    Some((f, None))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// An in-memory file system.
    struct Mem(BTreeMap<String, String>);

    impl Probe for Mem {
        fn is_file(&self, p: &str) -> bool {
            self.0.contains_key(p)
        }
        fn is_dir(&self, p: &str) -> bool {
            let pre = format!("{p}/");
            self.0.keys().any(|k| k.starts_with(&pre))
        }
        fn read(&self, p: &str) -> Option<String> {
            self.0.get(p).cloned()
        }
        fn list(&self, p: &str) -> Vec<(String, bool)> {
            let pre = format!("{p}/");
            let mut v: Vec<(String, bool)> = self.0.keys().filter_map(|k| k.strip_prefix(&pre).map(|r| (format!("{pre}{}", r.split('/').next().unwrap_or("")), r.contains('/')))).collect();
            v.dedup();
            v
        }
    }

    fn mem(files: &[(&str, &str)]) -> Mem {
        Mem(files.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect())
    }

    #[cfg(feature = "bundled-grammars")]
    fn lang(id: &str) -> &'static Language {
        ferrum_syntax::LanguageRegistry::builtin().by_id(id).unwrap()
    }

    #[cfg(feature = "bundled-grammars")]
    fn at(text: &str, needle: &str) -> usize {
        text.find(needle).unwrap() + 1
    }

    #[cfg(feature = "bundled-grammars")] // parses real code: needs the grammars in the binary
    #[test]
    fn js_specifiers_are_found_in_imports_requires_and_exports() {
        let ts = lang("typescript");
        let t = "import { a } from './util';\nconst b = require(\"../lib/b\");\nexport * from '@app/core';\nconst s = 'not/an/import';\n";
        assert_eq!(target_at(ts, t, at(t, "./util")).map(|x| x.1), Some(Target::Js("./util".into())));
        assert_eq!(target_at(ts, t, at(t, "../lib")).map(|x| x.1), Some(Target::Js("../lib/b".into())));
        assert_eq!(target_at(ts, t, at(t, "@app")).map(|x| x.1), Some(Target::Js("@app/core".into())));
        // a path-like string that is no import is still a path
        assert_eq!(target_at(ts, t, at(t, "not/an")).map(|x| x.1), Some(Target::Path("not/an/import".into(), None)));
        // an identifier is nothing
        assert_eq!(target_at(ts, t, t.find("const b").unwrap() + 7).map(|x| x.1), None);
    }

    #[test]
    fn js_relative_imports_resolve_extensions_and_index() {
        let fs = mem(&[("/w/src/util.ts", ""), ("/w/lib/b/index.js", ""), ("/w/src/x.ts", ""), ("/w/src/app.ts", "")]);
        let r = |s: &str| resolve(&fs, &Target::Js(s.into()), "/w/src/app.ts", "/w").map(|x| x.0);
        assert_eq!(r("./util").as_deref(), Some("/w/src/util.ts"));
        assert_eq!(r("../lib/b").as_deref(), Some("/w/lib/b/index.js"));
        assert_eq!(r("./x.js").as_deref(), Some("/w/src/x.ts"), "TypeScript's .js spelling of a .ts file");
        assert_eq!(r("./missing"), None);
    }

    #[test]
    fn js_tsconfig_paths_and_workspace_packages() {
        let fs = mem(&[
            ("/w/tsconfig.json", "{ // jsonc\n \"compilerOptions\": { \"baseUrl\": \".\", \"paths\": { \"@app/*\": [\"src/app/*\"] } } }"),
            ("/w/src/app/core.ts", ""),
            ("/w/src/main.ts", ""),
            ("/w/package.json", "{ \"workspaces\": [\"packages/*\"] }"),
            ("/w/packages/ui/package.json", "{ \"name\": \"@acme/ui\", \"main\": \"dist/index.js\" }"),
            ("/w/packages/ui/src/index.tsx", ""),
            ("/w/packages/kit/package.json", "{ \"name\": \"kit\", \"exports\": { \".\": { \"import\": \"./esm/kit.mjs\" }, \"./button\": \"./button.js\" } }"),
            ("/w/packages/kit/esm/kit.mjs", ""),
            ("/w/packages/kit/button.js", ""),
        ]);
        let r = |s: &str| resolve(&fs, &Target::Js(s.into()), "/w/src/main.ts", "/w").map(|x| x.0);
        assert_eq!(r("@app/core").as_deref(), Some("/w/src/app/core.ts"));
        assert_eq!(r("@acme/ui").as_deref(), Some("/w/packages/ui/src/index.tsx"), "unbuilt dist → src");
        assert_eq!(r("kit").as_deref(), Some("/w/packages/kit/esm/kit.mjs"));
        assert_eq!(r("kit/button").as_deref(), Some("/w/packages/kit/button.js"));
    }

    #[cfg(feature = "bundled-grammars")] // parses real code: needs the grammars in the binary
    #[test]
    fn python_imports_are_found_and_resolved() {
        let py = lang("python");
        let t = "import pkg.mod\nfrom .sib import thing\nfrom ..up import other\nfrom app.models import User\n";
        assert_eq!(target_at(py, t, at(t, "pkg.mod")).map(|x| x.1), Some(Target::Py { level: 0, module: "pkg.mod".into(), name: None }));
        assert_eq!(target_at(py, t, at(t, "sib")).map(|x| x.1), Some(Target::Py { level: 1, module: "sib".into(), name: None }));
        assert_eq!(target_at(py, t, at(t, "User")).map(|x| x.1), Some(Target::Py { level: 0, module: "app.models".into(), name: Some("User".into()) }));
        let fs = mem(&[
            ("/w/src/app/models/__init__.py", ""),
            ("/w/src/app/views/sib.py", ""),
            ("/w/src/app/views/x.py", ""),
            ("/w/src/app/up.py", ""),
            ("/w/pkg/mod.py", ""),
        ]);
        let file = "/w/src/app/views/x.py";
        let r = |t: Target| resolve(&fs, &t, file, "/w").map(|x| x.0);
        assert_eq!(r(Target::Py { level: 1, module: "sib".into(), name: None }).as_deref(), Some("/w/src/app/views/sib.py"));
        assert_eq!(r(Target::Py { level: 2, module: "up".into(), name: None }).as_deref(), Some("/w/src/app/up.py"));
        assert_eq!(r(Target::Py { level: 0, module: "app.models".into(), name: Some("User".into()) }).as_deref(), Some("/w/src/app/models/__init__.py"), "src/ layout");
        assert_eq!(r(Target::Py { level: 0, module: "pkg.mod".into(), name: None }).as_deref(), Some("/w/pkg/mod.py"));
    }

    #[cfg(feature = "bundled-grammars")] // parses real code: needs the grammars in the binary
    #[test]
    fn rust_mod_and_use_are_found_and_resolved() {
        let rs = lang("rust");
        let t = "mod net;\nuse crate::net::http::Client;\nuse super::{a, b::C};\n";
        assert_eq!(target_at(rs, t, at(t, "net;")).map(|x| x.1), Some(Target::RustMod("net".into())));
        assert_eq!(target_at(rs, t, at(t, "http")).map(|x| x.1), Some(Target::RustUse(vec!["crate".into(), "net".into(), "http".into()])));
        assert_eq!(target_at(rs, t, at(t, "C}") - 1).map(|x| x.1), Some(Target::RustUse(vec!["super".into(), "b".into(), "C".into()])));
        let fs = mem(&[("/w/Cargo.toml", ""), ("/w/src/lib.rs", ""), ("/w/src/net.rs", ""), ("/w/src/net/http/mod.rs", ""), ("/w/src/x.rs", "")]);
        let r = |t: Target, f: &str| resolve(&fs, &t, f, "/w").map(|x| x.0);
        assert_eq!(r(Target::RustMod("net".into()), "/w/src/lib.rs").as_deref(), Some("/w/src/net.rs"));
        assert_eq!(r(Target::RustMod("http".into()), "/w/src/net.rs").as_deref(), Some("/w/src/net/http/mod.rs"));
        let u = |s: &[&str]| Target::RustUse(s.iter().map(|x| x.to_string()).collect());
        assert_eq!(r(u(&["crate", "net", "http", "Client"]), "/w/src/x.rs").as_deref(), Some("/w/src/net/http/mod.rs"));
        assert_eq!(r(u(&["crate", "Thing"]), "/w/src/x.rs").as_deref(), Some("/w/src/lib.rs"));
    }

    #[cfg(feature = "bundled-grammars")] // parses real code: needs the grammars in the binary
    #[test]
    fn urls_and_paths_in_json_markdown_and_comments() {
        let md = lang("markdown");
        let t = "See [the guide](docs/guide.md#setup) and https://example.com/a.\n";
        assert_eq!(target_at(md, t, at(t, "docs/")).map(|x| x.1), Some(Target::Path("docs/guide.md".into(), None)));
        assert_eq!(target_at(md, t, at(t, "https")).map(|x| x.1), Some(Target::Url("https://example.com/a".into())));
        let json = lang("json");
        let t = "{ \"main\": \"./dist/index.js\" }";
        assert_eq!(target_at(json, t, at(t, "./dist")).map(|x| x.1), Some(Target::Path("./dist/index.js".into(), None)));
        let rs = lang("rust");
        let t = "// see src/net.rs:12 for details\nlet x = a / b;\n";
        assert_eq!(target_at(rs, t, at(t, "src/")).map(|x| x.1), Some(Target::Path("src/net.rs".into(), Some(12))));
        assert_eq!(target_at(rs, t, t.find("a / b").unwrap() + 2), None, "division is no path");
        let fs = mem(&[("/w/src/net.rs", ""), ("/w/docs/guide.md", "")]);
        assert_eq!(resolve(&fs, &Target::Path("src/net.rs".into(), Some(12)), "/w/src/lib.rs", "/w"), Some(("/w/src/net.rs".into(), Some(12))));
    }

    #[cfg(feature = "bundled-grammars")] // parses real code: needs the grammars in the binary
    #[test]
    fn definitions_are_found_by_name() {
        let ts = lang("typescript");
        let t = "export function helper() {}\nconst value = 1;\nclass Box {}\nhelper();\n";
        let d = definitions_in(ts, t, "helper", 10);
        assert_eq!(d, vec![16..22]);
        assert_eq!(definitions_in(ts, t, "Box", 10).len(), 1);
        let py = lang("python");
        let t = "def run():\n    pass\nclass Job:\n    def run(self):\n        pass\nrun()\n";
        assert_eq!(definitions_in(py, t, "run", 10).len(), 2);
    }

    #[cfg(feature = "bundled-grammars")] // parses real code: needs the grammars in the binary
    #[test]
    fn the_folder_search_finds_definitions_and_skips_dependencies() {
        let fs = mem(&[
            ("/w/a.py", "def shared():\n    pass\n"),
            ("/w/pkg/b.py", "x = 1\n\ndef shared():\n    pass\n"),
            ("/w/node_modules/c.py", "def shared(): pass\n"),
            ("/w/pkg/c.ts", "function shared() {}\n"),
            ("/w/pkg/d.py", "shared()\n"),
        ]);
        let mut d = search_definitions(&fs, "/w", lang("python"), "shared");
        d.sort();
        assert_eq!(d, vec![("/w/a.py".to_string(), 0, 4), ("/w/pkg/b.py".to_string(), 2, 4)]);
    }

    #[test]
    fn join_folds_dots() {
        assert_eq!(join("/w/src", "../lib/./b"), "/w/lib/b");
        assert_eq!(join("/w", "/abs/x"), "/abs/x");
        assert_eq!(parent("/w/a.ts"), "/w");
    }
}
