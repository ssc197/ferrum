//! The reduced OpenAPI document.
//!
//! The input is a document from an untrusted server, so every step is bounded: the document
//! is at most [`MAX_DOCUMENT_BYTES`], has at most [`MAX_OPERATIONS`] operations (more is
//! refused, never cut), every description and summary is cut to [`MAX_DESCRIPTION_CHARS`],
//! and [`operation`] resolves `$ref`s with an explicit loop that spends a byte budget of
//! [`MAX_OPERATION_BYTES`] and stops at [`REF_DEPTH`] levels. `servers` is dropped: the host
//! of a request is the template's base URL and nothing in this document. JSON only.

use std::borrow::Cow;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The largest document read.
pub const MAX_DOCUMENT_BYTES: usize = 16 << 20;
/// Every description and summary is cut to this many characters.
pub const MAX_DESCRIPTION_CHARS: usize = 500;
/// Operations per page of [`index`].
pub const OPS_PER_PAGE: usize = 100;
/// The JSON text of one [`operation`] is at most this many bytes.
pub const MAX_OPERATION_BYTES: usize = 32 << 10;
/// `$ref` levels inlined by [`operation`].
pub const REF_DEPTH: usize = 4;
/// More operations than this is refused.
pub const MAX_OPERATIONS: usize = 5_000;
/// The `operation` argument's maxLength in 8.2.
pub const MAX_OPERATION_NAME: usize = 300;

/// What is kept of the `components` object (nothing else is ever read).
const COMPONENT_KEYS: [&str; 5] = ["schemas", "parameters", "requestBodies", "responses", "headers"];
fn unescape(s: &str) -> Cow<'_, str> {
    if s.contains('~') { Cow::Owned(s.replace("~1", "/").replace("~0", "~")) } else { Cow::Borrowed(s) }
}

/// A `$ref` longer than this is never looked up, and a kept one is cut to [`REF_NOTE_CHARS`].
const MAX_REF_BYTES: usize = 1024;
const REF_NOTE_CHARS: usize = 200;
/// Component names longer than this are not kept (a `$ref` to one is "not resolved").
const MAX_COMPONENT_NAME: usize = 256;
/// The resolver's open containers; the output nests at most this deep plus the head.
const MAX_NEST: usize = 64;
const METHODS: [&str; 8] = ["get", "put", "post", "delete", "options", "head", "patch", "trace"];
/// The stored file is read up to this size and a larger reduced document is not saved.
const MAX_STORED_BYTES: u64 = MAX_DOCUMENT_BYTES as u64;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Reduced {
    pub title: String,
    pub version: String,
    pub operations: Vec<Operation>,
    pub components: Map<String, Value>,
    pub dropped_long_names: usize,
    /// Descriptions and summaries cut to [`MAX_DESCRIPTION_CHARS`] by `reduce`.
    #[serde(default)]
    pub descriptions_cut: usize,
    /// Component names over 256 bytes that `reduce` did not keep.
    #[serde(default)]
    pub dropped_long_components: usize,
}

impl Reduced {
    /// What `reduce` cut, in one sentence for the user, or `None` when nothing was cut.
    pub fn cut_note(&self) -> Option<String> {
        let mut parts = Vec::new();
        if self.dropped_long_names > 0 {
            parts.push(format!("{} operations with names over {MAX_OPERATION_NAME} characters were left out", self.dropped_long_names));
        }
        if self.dropped_long_components > 0 {
            parts.push(format!("{} components with names over {MAX_COMPONENT_NAME} bytes were left out", self.dropped_long_components));
        }
        if self.descriptions_cut > 0 {
            parts.push(format!("{} descriptions were cut to {MAX_DESCRIPTION_CHARS} characters", self.descriptions_cut));
        }
        (!parts.is_empty()).then(|| format!("{}.", parts.join("; ")))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Operation {
    /// `"GET /api/public/v2/prompts/{name}"`.
    pub op: String,
    pub summary: String,
    pub parameters: Vec<Value>,
    pub request_body: Option<Value>,
    pub responses: Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpenApiError {
    TooLarge,
    /// The document is within the limit but too large once its shared parameters are copied
    /// into each operation, or once reduced.
    TooLargeReduced,
    TooManyOperations(usize),
    NotJson,
    NotOpenApi3(String),
    Invalid(String),
}

impl OpenApiError {
    /// One sentence for the user. It never repeats text of the document.
    pub fn message(&self) -> String {
        match self {
            OpenApiError::TooLarge => "The OpenAPI document is larger than 16 MiB.".into(),
            OpenApiError::TooLargeReduced => "The OpenAPI document is too large once its shared parameters are copied into each operation.".into(),
            OpenApiError::TooManyOperations(n) => format!("The OpenAPI document has {n} operations; Ferrum reads at most {MAX_OPERATIONS}."),
            OpenApiError::NotJson => "Ferrum reads OpenAPI documents in JSON. Convert this one to JSON first.".into(),
            OpenApiError::NotOpenApi3(s) | OpenApiError::Invalid(s) => s.clone(),
        }
    }
}

/// Cut `s` to `max` characters, on a character boundary; whether it was cut.
fn cut(s: &mut String, max: usize) -> bool {
    match s.char_indices().nth(max) {
        Some((i, _)) => {
            s.truncate(i);
            true
        }
        None => false,
    }
}

/// Clean everything below `root` with an explicit stack: every string `description` and
/// `summary` is cut (counted in `cuts`), and `externalValue` is removed from the objects of
/// an `examples` map (a URL the agent has no use for).
fn clean(root: &mut Value, cuts: &mut usize) {
    let mut stack: Vec<&mut Value> = vec![root];
    while let Some(v) = stack.pop() {
        match v {
            Value::Object(m) => {
                for (k, c) in m.iter_mut() {
                    match c {
                        Value::String(s) if k == "description" || k == "summary" => *cuts += usize::from(cut(s, MAX_DESCRIPTION_CHARS)),
                        Value::Object(ex) if k == "examples" => {
                            for e in ex.values_mut() {
                                if let Value::Object(e) = e {
                                    e.remove("externalValue");
                                }
                            }
                            stack.push(c);
                        }
                        Value::Object(_) | Value::Array(_) => stack.push(c),
                        _ => {}
                    }
                }
            }
            Value::Array(a) => stack.extend(a.iter_mut()),
            _ => {}
        }
    }
}

/// A response object without its `links` (server URLs and operation references).
fn clean_response(r: &mut Value, cuts: &mut usize) {
    if let Value::Object(m) = r {
        m.remove("links");
    }
    clean(r, cuts);
}

fn text_of(v: Option<&Value>, cuts: &mut usize) -> String {
    let mut s = v.and_then(Value::as_str).unwrap_or("").to_string();
    *cuts += usize::from(cut(&mut s, MAX_DESCRIPTION_CHARS));
    s
}

/// A writer that only counts: the serialized size of a value without building it.
struct Counter(usize);

impl io::Write for Counter {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0 += b.len();
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn json_len<T: Serialize + ?Sized>(v: &T) -> usize {
    let mut c = Counter(0);
    match serde_json::to_writer(&mut c, v) {
        Ok(()) => c.0,
        Err(_) => usize::MAX,
    }
}

/// Reduce an OpenAPI 3.x JSON document. See the module docs for the bounds.
pub fn reduce(bytes: &[u8]) -> Result<Reduced, OpenApiError> {
    reduce_limited(bytes, MAX_DOCUMENT_BYTES)
}

/// [`reduce`] with the document limit as a parameter (the tests use a small one). Not part
/// of the interface.
#[doc(hidden)]
pub fn reduce_limited(bytes: &[u8], limit: usize) -> Result<Reduced, OpenApiError> {
    reduce_inner(bytes, limit, &mut 0)
}

/// [`reduce_limited`] and the number of copies of path-level parameters it made. Not part of
/// the interface (the tests pin that the size check comes before the copies).
#[doc(hidden)]
pub fn reduce_counting_copies(bytes: &[u8], limit: usize) -> (Result<Reduced, OpenApiError>, usize) {
    let mut n = 0;
    let r = reduce_inner(bytes, limit, &mut n);
    (r, n)
}

/// Whether one more copy of `shared_len` bytes of parameters may be made: the document, the
/// copies already made and this one must stay within `limit`. The new running total, or `None`.
#[doc(hidden)]
pub fn next_copy(doc_len: usize, copied: usize, shared_len: usize, limit: usize) -> Option<usize> {
    let total = copied.checked_add(shared_len)?;
    (doc_len.checked_add(total)? <= limit).then_some(total)
}

fn reduce_inner(bytes: &[u8], limit: usize, copies: &mut usize) -> Result<Reduced, OpenApiError> {
    if bytes.len() > limit {
        return Err(OpenApiError::TooLarge);
    }
    let doc: Value = serde_json::from_slice(bytes).map_err(|e| {
        if e.to_string().starts_with("recursion limit exceeded") {
            OpenApiError::Invalid("The OpenAPI document is nested too deeply.".into())
        } else {
            OpenApiError::NotJson
        }
    })?;
    let Value::Object(mut doc) = doc else {
        return Err(OpenApiError::NotOpenApi3("This is not an OpenAPI 3 document: it is not a JSON object.".into()));
    };
    match doc.get("openapi").and_then(Value::as_str) {
        Some(v) if v.starts_with("3.") => {}
        _ => return Err(OpenApiError::NotOpenApi3("This is not an OpenAPI 3 document: Ferrum reads OpenAPI 3.x.".into())),
    }
    let mut cuts = 0usize;
    // `servers` is never read, anywhere: only the pieces below are taken from the document.
    let info = doc.get("info");
    let title = text_of(info.and_then(|i| i.get("title")), &mut cuts);
    let version = text_of(info.and_then(|i| i.get("version")), &mut cuts);
    let paths = match doc.remove("paths") {
        Some(Value::Object(p)) => p,
        Some(_) => return Err(OpenApiError::Invalid("The OpenAPI document's paths are not an object.".into())),
        None => Map::new(),
    };
    let mut count = 0usize;
    for (p, item) in &paths {
        if p.starts_with('/')
            && let Value::Object(item) = item
        {
            count += METHODS.iter().filter(|m| item.get(**m).is_some_and(Value::is_object)).count();
        }
    }
    if count > MAX_OPERATIONS {
        return Err(OpenApiError::TooManyOperations(count));
    }
    // Everything kept is moved out of the document except the path-level parameters, which
    // are copied into each operation of their path: those copies are counted before they are
    // made, on top of the size of the document.
    let mut copied = 0usize;
    let mut operations = Vec::with_capacity(count);
    let mut dropped = 0usize;
    for (path, item) in paths {
        let Value::Object(mut item) = item else { continue };
        if !path.starts_with('/') {
            continue;
        }
        let shared: Vec<Value> = match item.remove("parameters") {
            Some(Value::Array(a)) => a,
            _ => Vec::new(),
        };
        let shared_len = json_len(&shared);
        for m in METHODS {
            let Some(Value::Object(mut o)) = item.remove(m) else { continue };
            let op = format!("{} {}", m.to_ascii_uppercase(), path);
            if op.chars().count() > MAX_OPERATION_NAME {
                dropped += 1;
                continue;
            }
            copied = next_copy(bytes.len(), copied, shared_len, limit).ok_or(OpenApiError::TooLargeReduced)?;
            *copies += 1;
            let mut parameters = shared.clone();
            if let Some(Value::Array(a)) = o.remove("parameters") {
                parameters.extend(a);
            }
            let summary = match o.get("summary").and_then(Value::as_str) {
                Some(s) if !s.is_empty() => text_of(o.get("summary"), &mut cuts),
                _ => text_of(o.get("description"), &mut cuts),
            };
            let request_body = o.remove("requestBody");
            let responses = match o.remove("responses") {
                Some(Value::Object(r)) => r,
                _ => Map::new(),
            };
            let mut op = Operation { op, summary, parameters, request_body, responses };
            for p in &mut op.parameters {
                clean(p, &mut cuts);
            }
            if let Some(b) = &mut op.request_body {
                clean(b, &mut cuts);
            }
            for r in op.responses.values_mut() {
                clean_response(r, &mut cuts);
            }
            operations.push(op);
        }
    }
    let mut components = Map::new();
    let mut long_components = 0usize;
    if let Some(Value::Object(c)) = doc.remove("components") {
        for (k, v) in c {
            if !COMPONENT_KEYS.contains(&k.as_str()) {
                continue;
            }
            let Value::Object(kind) = v else { continue };
            let mut kept = Map::new();
            for (name, mut def) in kind {
                if name.len() > MAX_COMPONENT_NAME {
                    long_components += 1;
                    continue;
                }
                if k == "responses" {
                    clean_response(&mut def, &mut cuts);
                } else {
                    clean(&mut def, &mut cuts);
                }
                kept.insert(name, def);
            }
            components.insert(k, Value::Object(kept));
        }
    }
    let r = Reduced { title, version, operations, components, dropped_long_names: dropped, descriptions_cut: cuts, dropped_long_components: long_components };
    // What `save` would write must fit what `load` reads.
    if json_len(&r) > limit {
        return Err(OpenApiError::TooLargeReduced);
    }
    Ok(r)
}

/// Lower-case hex SHA-256.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let d = ring::digest::digest(&ring::digest::SHA256, bytes);
    d.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

fn cursor_for(search: &str, offset: usize, total: usize) -> String {
    let h = sha256_hex(format!("{search}\0{offset}\0{total}").as_bytes());
    format!("{offset}-{}", &h[..16])
}

/// A page of `(op, summary)` and the cursor of the next page.
pub type IndexPage = (Vec<(String, String)>, Option<String>);

/// One page of the operations (`op`, `summary`), filtered by `search` (case-insensitive, on
/// both), and the cursor of the next page. A cursor not made by this function for this
/// `search` and this document is `Invalid`.
pub fn index(r: &Reduced, search: Option<&str>, cursor: Option<&str>) -> Result<IndexPage, OpenApiError> {
    let search = search.unwrap_or("");
    let needle = search.to_lowercase();
    let hits: Vec<&Operation> = r.operations.iter().filter(|o| needle.is_empty() || o.op.to_lowercase().contains(&needle) || o.summary.to_lowercase().contains(&needle)).collect();
    let total = hits.len();
    let start = match cursor {
        None => 0,
        Some(c) => {
            let bad = || OpenApiError::Invalid("That cursor was not given by this list.".into());
            let (n, _) = c.split_once('-').ok_or_else(bad)?;
            let n: usize = n.parse().map_err(|_| bad())?;
            if n == 0 || n >= total || cursor_for(search, n, total) != c {
                return Err(bad());
            }
            n
        }
    };
    let end = (start + OPS_PER_PAGE).min(total);
    let page = hits[start..end].iter().map(|o| (o.op.clone(), o.summary.clone())).collect();
    let next = (end < total).then(|| cursor_for(search, end, total));
    Ok((page, next))
}

enum Node<'a> {
    Obj(&'a Map<String, Value>),
    Arr(&'a [Value]),
}

enum Frame<'a> {
    Obj { it: serde_json::map::Iter<'a>, depth: usize, out: Map<String, Value>, key: Option<String> },
    Arr { it: std::slice::Iter<'a, Value>, depth: usize, out: Vec<Value> },
}

impl<'a> Frame<'a> {
    fn new(n: Node<'a>, depth: usize) -> Self {
        match n {
            Node::Obj(m) => Frame::Obj { it: m.iter(), depth, out: Map::new(), key: None },
            Node::Arr(a) => Frame::Arr { it: a.iter(), depth, out: Vec::new() },
        }
    }
    fn depth(&self) -> usize {
        match self {
            Frame::Obj { depth, .. } | Frame::Arr { depth, .. } => *depth,
        }
    }
    fn set_key(&mut self, k: Option<&str>) {
        if let Frame::Obj { key, .. } = self {
            *key = k.map(str::to_string);
        }
    }
    fn attach(&mut self, v: Value) {
        match self {
            Frame::Obj { out, key, .. } => {
                if let Some(k) = key.take() {
                    out.insert(k, v);
                }
            }
            Frame::Arr { out, .. } => out.push(v),
        }
    }
    fn into_value(self) -> Value {
        match self {
            Frame::Obj { out, .. } => Value::Object(out),
            Frame::Arr { out, .. } => Value::Array(out),
        }
    }
}

/// The budgeted resolver. Every byte it may put in the output is charged first; when the
/// budget would be passed it sets `truncated` and everything still open is closed as it is.
struct Resolver<'a> {
    components: &'a Map<String, Value>,
    spent: usize,
    truncated: bool,
}


impl<'a> Resolver<'a> {
    fn charge(&mut self, cost: usize) -> bool {
        if self.spent.saturating_add(cost) > MAX_OPERATION_BYTES {
            self.truncated = true;
            return false;
        }
        self.spent += cost;
        true
    }

    /// `#/components/<kind>/<name>...` as a JSON pointer into the kept components; nothing
    /// else is followed.
    /// A ref over [`MAX_REF_BYTES`] is not looked up; every lookup is charged its length.
    fn lookup(&mut self, r: &str) -> Option<&'a Value> {
        if r.len() > MAX_REF_BYTES || !self.charge(r.len()) {
            return None;
        }
        let rest = r.strip_prefix("#/components/")?;
        let mut segs = rest.split('/').map(unescape);
        let first = segs.next()?;
        let mut cur: &'a Value = self.components.get(first.as_ref())?;
        for s in segs {
            cur = match cur {
                Value::Object(m) => m.get(s.as_ref())?,
                Value::Array(a) => a.get(s.parse::<usize>().ok()?)?,
                _ => return None,
            };
        }
        Some(cur)
    }

    fn leaf_cost(&self, v: &Value) -> Option<usize> {
        match v {
            Value::String(s) if s.len() > MAX_OPERATION_BYTES => None,
            other => Some(json_len(other)),
        }
    }

    fn run(&mut self, root: Node<'a>) -> Value {
        let empty = |n: &Node| match n {
            Node::Obj(_) => Value::Object(Map::new()),
            Node::Arr(_) => Value::Array(Vec::new()),
        };
        if self.truncated || !self.charge(2) {
            return empty(&root);
        }
        let mut stack: Vec<Frame<'a>> = vec![Frame::new(root, 0)];
        loop {
            if !self.truncated {
                let top = stack.last_mut().expect("the root frame is popped last");
                let depth = top.depth();
                let next: Option<(Option<&'a str>, &'a Value)> = match top {
                    Frame::Obj { it, .. } => it.next().map(|(k, v)| (Some(k.as_str()), v)),
                    Frame::Arr { it, .. } => it.next().map(|v| (None, v)),
                };
                if let Some((key, child)) = next {
                    let sep = key.map_or(1, |k| json_len(k).saturating_add(2));
                    if !self.charge(sep) {
                        continue;
                    }
                    let mut v = child;
                    let mut d = depth;
                    let mut unresolved: Option<Value> = None;
                    while let Some(Value::String(rf)) = v.as_object().and_then(|o| o.get("$ref")) {
                        match if d < REF_DEPTH { self.lookup(rf) } else { None } {
                            Some(t) => {
                                v = t;
                                d += 1;
                            }
                            None => {
                                let mut o = Map::new();
                                o.insert("$ref".into(), Value::String(rf.chars().take(REF_NOTE_CHARS).collect()));
                                o.insert("note".into(), Value::String("not resolved".into()));
                                unresolved = Some(Value::Object(o));
                                break;
                            }
                        }
                    }
                    if self.truncated {
                        continue;
                    }
                    let leaf = match (unresolved, v) {
                        (Some(u), _) => Some(u),
                        (None, Value::Object(_) | Value::Array(_)) => None,
                        (None, other) => Some(other.clone()),
                    };
                    match leaf {
                        Some(l) => match self.leaf_cost(&l) {
                            Some(c) if self.charge(c) => {
                                let top = stack.last_mut().expect("open frame");
                                top.set_key(key);
                                top.attach(l);
                            }
                            _ => self.truncated = true,
                        },
                        None => {
                            if stack.len() >= MAX_NEST || !self.charge(2) {
                                self.truncated = true;
                                continue;
                            }
                            let node = match v {
                                Value::Object(m) => Node::Obj(m),
                                Value::Array(a) => Node::Arr(a),
                                _ => unreachable!("only containers are left here"),
                            };
                            stack.last_mut().expect("open frame").set_key(key);
                            stack.push(Frame::new(node, d));
                        }
                    }
                    continue;
                }
            }
            let f = stack.pop().expect("a frame to close");
            let v = f.into_value();
            match stack.last_mut() {
                Some(p) => p.attach(v),
                None => return v,
            }
        }
    }
}

/// One operation, exactly as listed: parameters, request body and responses with `$ref`s
/// resolved to depth 4 within a byte budget of [`MAX_OPERATION_BYTES`]; the JSON text is at
/// most 32 KiB. When the budget runs out the rest is left out and `"truncated": true` is set.
pub fn operation(r: &Reduced, op: &str) -> Option<Value> {
    let o = r.operations.iter().find(|o| o.op == op)?;
    let mut head = Map::new();
    head.insert("op".into(), Value::String(o.op.clone()));
    head.insert("summary".into(), Value::String(o.summary.clone()));
    // The keys of the three parts and `"truncated":true` are charged with the head.
    let head_len = Value::Object(head.clone()).to_string().len() + 96;
    let mut res = Resolver { components: &r.components, spent: head_len, truncated: false };
    let parameters = res.run(Node::Arr(&o.parameters));
    let body = o.request_body.as_ref().map(|b| res.run(Node::Arr(std::slice::from_ref(b))));
    let responses = res.run(Node::Obj(&o.responses));
    head.insert("parameters".into(), parameters);
    if let Some(Value::Array(mut a)) = body
        && let Some(b) = a.pop()
    {
        head.insert("requestBody".into(), b);
    }
    head.insert("responses".into(), responses);
    if res.truncated {
        head.insert("truncated".into(), Value::Bool(true));
    }
    let v = Value::Object(head);
    if json_len(&v) > MAX_OPERATION_BYTES {
        // Unreachable by the accounting above; the bound holds even if it were not.
        let mut m = Map::new();
        m.insert("op".into(), Value::String(o.op.clone()));
        m.insert("truncated".into(), Value::Bool(true));
        return Some(Value::Object(m));
    }
    Some(v)
}

/// `<vault>/openapi/<template>.json`; `Err` for a name that is not a valid template name, so
/// no name leaves the vault directory.
pub fn path(vault_dir: &Path, template: &str) -> io::Result<PathBuf> {
    crate::model::check_template_name(template).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e.to_string()))?;
    Ok(vault_dir.join("openapi").join(format!("{template}.json")))
}

/// Write the reduced document privately (mode 0600): a new file, then a rename. Returns the
/// SHA-256 (hex) of the bytes written: the digest the sealed copy keeps (`load_checked`).
pub fn save(vault_dir: &Path, template: &str, r: &Reduced) -> io::Result<String> {
    path(vault_dir, template)?;
    let bytes = serde_json::to_vec(r).map_err(io::Error::other)?;
    save_bytes(vault_dir, template, &bytes)
}

/// [`save`] of a reduced document serialised already (`serde_json::to_vec` of a [`Reduced`],
/// done on an engine worker: a large document is not serialised on the service thread).
pub fn save_bytes(vault_dir: &Path, template: &str, bytes: &[u8]) -> io::Result<String> {
    path(vault_dir, template)?;
    if bytes.len() as u64 > MAX_STORED_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "the reduced document is too large"));
    }
    let dir = vault_dir.join("openapi");
    ferrum_platform::private::ensure_private_dir(&dir)?;
    crate::vault_file::write_atomic(&dir, &format!("{template}.json"), bytes)?;
    Ok(sha256_hex(bytes))
}

/// A renamed template's document goes with it: `<from>.json` becomes `<to>.json` (none is not
/// an error). Its bytes, and so its digest, are unchanged.
pub fn rename(vault_dir: &Path, from: &str, to: &str) -> io::Result<()> {
    let (a, b) = (path(vault_dir, from)?, path(vault_dir, to)?);
    match std::fs::rename(a, b) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// A duplicated template gets its own copy of the document: the stored bytes of `from`, read
/// once (a regular file of at most 16 MiB), written as `to` (none is not an error).
pub fn duplicate(vault_dir: &Path, from: &str, to: &str) -> io::Result<()> {
    path(vault_dir, to)?;
    match read_stored(vault_dir, from)? {
        Some(b) => save_bytes(vault_dir, to, &b).map(|_| ()),
        None => Ok(()),
    }
}

/// Tests (`test-hooks` only): how many times a stored document at `path` was opened to be
/// read. Keyed by path, so tests in their own directories do not see each other's reads.
#[cfg(feature = "test-hooks")]
#[doc(hidden)]
pub fn reads_of(path: &Path) -> usize {
    READS.lock().unwrap_or_else(|e| e.into_inner()).get(path).copied().unwrap_or(0)
}

#[cfg(feature = "test-hooks")]
static READS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<PathBuf, usize>>> = std::sync::LazyLock::new(Default::default);

/// The stored file's bytes, read once (a regular file of at most 16 MiB); `None` when there
/// is none.
fn read_stored(vault_dir: &Path, template: &str) -> io::Result<Option<Vec<u8>>> {
    let p = path(vault_dir, template)?;
    let f = match ferrum_platform::private::open_private_read(&p) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    #[cfg(feature = "test-hooks")]
    {
        *READS.lock().unwrap_or_else(|e| e.into_inner()).entry(p.clone()).or_default() += 1;
    }
    let mut b = Vec::new();
    f.take(MAX_STORED_BYTES + 1).read_to_end(&mut b)?;
    if b.len() as u64 > MAX_STORED_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "the stored document is too large"));
    }
    Ok(Some(b))
}

fn parse_stored(b: &[u8]) -> io::Result<Reduced> {
    serde_json::from_slice(b).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "the stored OpenAPI document is damaged"))
}

/// The stored document; `None` when there is none.
pub fn load(vault_dir: &Path, template: &str) -> io::Result<Option<Reduced>> {
    read_stored(vault_dir, template)?.map(|b| parse_stored(&b)).transpose()
}

/// One read (regular file, at most 16 MiB, as `load`), the SHA-256 of those bytes compared
/// with `sha256`: a mismatch is `Ok(None)`, treated as no document; a match parses those same
/// bytes. `path`'s Err (an invalid name) is returned as Err.
pub fn load_checked(vault_dir: &Path, template: &str, sha256: &str) -> io::Result<Option<Reduced>> {
    match read_stored(vault_dir, template)? {
        Some(b) if sha256_hex(&b) == sha256 => parse_stored(&b).map(Some),
        _ => Ok(None),
    }
}

/// Delete the stored document (none is not an error).
pub fn remove(vault_dir: &Path, template: &str) -> io::Result<()> {
    match std::fs::remove_file(path(vault_dir, template)?) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}
