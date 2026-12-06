//! Import Keys...: parse a CSV / TSV, JSON or `.env` file of key
//! sets, show a preview that never displays a value, and write every new or replaced key
//! set into the vault in ONE write.
//!
//! * [`Source`]: the bytes, read once (at most 8 MiB) into a buffer that is wiped on drop.
//!   Nothing is copied to disk; the caller never opens the file as a document.
//! * Parsers: [`parse_delimited`] (CSV with a header row, RFC 4180 quoting; TSV with a tab),
//!   [`rows_from_json`] (an array of objects, or `{"<project>": {"<env>": {"<field>":
//!   "..."}}}`), [`env_entries`] + [`rows_from_env`] (`NAME=value` lines with a name pattern
//!   such as `LOREMAPI_{PROJECT}_{ENV}_{FIELD}`; [`propose_env_pattern`] guesses one).
//!   Columns and JSON keys are matched by name, ignoring case and `-` / `_`
//!   ([`propose_mapping`]); a title column is split with a pattern like `{project} {env}`.
//!   Every cell that may hold a secret is held in a wiped-on-drop buffer sized exactly, so no
//!   reallocation leaves a copy behind.
//! * [`preview`]: names normalised (lower case, spaces and `_` to `-`), one row per key set
//!   with New / Replaces keys / Unchanged / Error, the fields as `public_key ••• (43)`.
//! * [`apply`]: one vault write for the whole import; replaced values become "previous"
//!   (rotation); [`restore_previous`] swaps them back for an instance, project or template.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::{self, Read};
use std::path::Path;

use serde_json::Value;
use zeroize::Zeroizing;

use crate::model::{Connections, FieldInfo, Instance, ModelError, Reference, Template, check_environment_name, check_project_name, normalise_name};
use crate::seal::{Sealed, SealedInstance};
use crate::secret::{SecretId, SecretSource, SecretValue, check_secret_value};
use crate::vault_file::{Change, VaultFile, VaultFileError};

/// At most 8 MiB.
pub const MAX_IMPORT: u64 = 8 * 1024 * 1024;

#[derive(Debug)]
pub enum ImportError {
    TooLarge,
    NotText,
    Syntax { line: usize, why: String },
    NoHeader,
    Pattern(String),
    UnknownTemplate(String),
    Model(ModelError),
    VaultFile(VaultFileError),
}

impl fmt::Display for ImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ImportError::TooLarge => f.write_str("the file is larger than 8 MiB"),
            ImportError::NotText => f.write_str("the file is not UTF-8 text"),
            ImportError::Syntax { line, why } => write!(f, "line {line}: {why}"),
            ImportError::NoHeader => f.write_str("the file has no header row"),
            ImportError::Pattern(s) => f.write_str(s),
            ImportError::UnknownTemplate(t) => write!(f, "there is no template named '{t}'"),
            ImportError::Model(e) => write!(f, "{e}"),
            ImportError::VaultFile(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for ImportError {}

// ---------------------------------------------------------------------------------------
// Source

/// The imported bytes, wiped on drop. See the module docs.
pub struct Source(Zeroizing<Vec<u8>>);

impl Source {
    pub fn from_bytes(b: Vec<u8>) -> Self {
        Source(Zeroizing::new(b))
    }

    /// Read `path` once (a worker thread's job: up to 8 MiB) and close it.
    /// A folder (`IsADirectory`) or anything but a regular file (`InvalidInput`) is refused
    /// before it is opened (opening a FIFO would block).
    pub fn read_file(path: &Path) -> io::Result<Self> {
        let m = std::fs::metadata(path)?;
        if m.is_dir() {
            return Err(io::Error::new(io::ErrorKind::IsADirectory, "a folder"));
        }
        if !m.is_file() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"));
        }
        let f = std::fs::File::open(path)?;
        let len = f.metadata()?.len();
        if len > MAX_IMPORT {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "the file is larger than 8 MiB"));
        }
        // Exact capacity: a growing buffer would leave copies behind.
        let mut b = Zeroizing::new(Vec::with_capacity(len as usize + 1));
        f.take(MAX_IMPORT + 1).read_to_end(&mut b)?;
        if b.len() as u64 > MAX_IMPORT {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "the file is larger than 8 MiB"));
        }
        Ok(Source(b))
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn text(&self) -> Result<&str, ImportError> {
        if self.0.len() as u64 > MAX_IMPORT {
            return Err(ImportError::TooLarge);
        }
        let s = std::str::from_utf8(&self.0).map_err(|_| ImportError::NotText)?;
        Ok(s.strip_prefix('\u{feff}').unwrap_or(s))
    }
}

impl fmt::Debug for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Source({} bytes)", self.0.len())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Csv,
    Tsv,
    Json,
    Env,
}

fn is_env_line(l: &str) -> bool {
    let l = l.strip_prefix("export ").unwrap_or(l).trim_start();
    match l.split_once('=') {
        Some((name, _)) => {
            let name = name.trim_end();
            !name.is_empty() && name.bytes().next().is_some_and(|b| b.is_ascii_alphabetic() || b == b'_') && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        }
        None => false,
    }
}

/// The format shown in the import step (the user can change it): by the file name, else
/// by the content.
pub fn detect(name: Option<&str>, src: &Source) -> Format {
    if let Some(n) = name {
        let base = n.rsplit(['/', '\\']).next().unwrap_or(n).to_ascii_lowercase();
        if base.ends_with(".csv") {
            return Format::Csv;
        }
        if base.ends_with(".tsv") || base.ends_with(".tab") {
            return Format::Tsv;
        }
        if base.ends_with(".json") {
            return Format::Json;
        }
        if base == ".env" || base.starts_with(".env.") || base.ends_with(".env") {
            return Format::Env;
        }
    }
    let text = std::str::from_utf8(&src.0).unwrap_or("");
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let t = text.trim_start();
    if t.starts_with('[') || t.starts_with('{') {
        return Format::Json;
    }
    let first = text.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with('#')).unwrap_or("");
    if first.contains('\t') {
        Format::Tsv
    } else if is_env_line(first) {
        Format::Env
    } else {
        Format::Csv
    }
}

// ---------------------------------------------------------------------------------------
// CSV / TSV

type Cell = Zeroizing<String>;

fn cell_from(s: &str) -> Cell {
    let mut c = String::with_capacity(s.len());
    c.push_str(s);
    Zeroizing::new(c)
}

/// A parsed delimited file: the header row and the records (cells wiped on drop).
pub struct Table {
    pub headers: Vec<String>,
    rows: Vec<(usize, Vec<Cell>)>,
    /// The header record as read (its line and cells), for [`Table::header_as_row`].
    head: Option<(usize, Vec<Cell>)>,
}

impl Table {
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// The text of a cell (the mapping step may show non-secret columns).
    pub fn cell(&self, row: usize, col: usize) -> Option<&str> {
        self.rows.get(row)?.1.get(col).map(|c| c.as_str())
    }

    /// Read the header record as the first row of data (a file without a header row: see
    /// [`headers_are_names`]). The headers become empty, one per column, and are wiped.
    pub fn header_as_row(mut self) -> Table {
        if let Some(head) = self.head.take() {
            self.rows.insert(0, head);
        }
        for h in &mut self.headers {
            zeroize::Zeroize::zeroize(h);
        }
        self
    }

    /// The line the record starts on (1-based; the header is line 1).
    pub fn line(&self, row: usize) -> usize {
        self.rows.get(row).map_or(0, |r| r.0)
    }
}

impl fmt::Debug for Table {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Table {{ headers: {}, rows: {} }}", self.headers.len(), self.rows.len())
    }
}

impl Drop for Table {
    /// A file without a header row has its first record here: wipe it like the others.
    fn drop(&mut self) {
        for h in &mut self.headers {
            zeroize::Zeroize::zeroize(h);
        }
    }
}

fn parse_records(text: &str, delim: u8) -> Result<Vec<(usize, Vec<Cell>)>, ImportError> {
    let b = text.as_bytes();
    let n = b.len();
    let mut i = 0;
    let mut line = 1;
    let mut out = Vec::new();
    while i < n {
        let start_line = line;
        let mut fields: Vec<Cell> = Vec::new();
        let mut blank = true;
        loop {
            // One field starting at i.
            if i < n && b[i] == b'"' {
                blank = false;
                let mut j = i + 1;
                let mut len = 0;
                loop {
                    if j >= n {
                        return Err(ImportError::Syntax { line: start_line, why: "a quoted value is not closed".into() });
                    }
                    if b[j] == b'"' {
                        if j + 1 < n && b[j + 1] == b'"' {
                            j += 2;
                            len += 1;
                            continue;
                        }
                        break;
                    }
                    if b[j] == b'\n' {
                        line += 1;
                    }
                    j += 1;
                    len += 1;
                }
                let mut c = String::with_capacity(len);
                let mut k = i + 1;
                while k < j {
                    let seg_end = text[k..j].find("\"\"").map_or(j, |p| k + p);
                    c.push_str(&text[k..seg_end]);
                    if seg_end < j {
                        c.push('"');
                        k = seg_end + 2;
                    } else {
                        k = j;
                    }
                }
                fields.push(Zeroizing::new(c));
                i = j + 1;
                if i < n && b[i] != delim && b[i] != b'\n' && b[i] != b'\r' {
                    return Err(ImportError::Syntax { line, why: "text after a closing quote".into() });
                }
            } else {
                let mut j = i;
                while j < n && b[j] != delim && b[j] != b'\n' && !(b[j] == b'\r' && (j + 1 == n || b[j + 1] == b'\n')) {
                    j += 1;
                }
                let v = text[i..j].trim_matches(|c| c == ' ' || (c == '\t' && delim != b'\t'));
                if !v.is_empty() {
                    blank = false;
                }
                fields.push(cell_from(v));
                i = j;
            }
            if i < n && b[i] == delim {
                blank = false;
                i += 1;
                continue;
            }
            // End of record.
            if i < n && b[i] == b'\r' {
                i += 1;
            }
            if i < n && b[i] == b'\n' {
                i += 1;
                line += 1;
            }
            break;
        }
        if !blank {
            out.push((start_line, fields));
        }
    }
    Ok(out)
}

/// Parse CSV (`delim` `,`) or TSV (`\t`) with a header row.
pub fn parse_delimited(src: &Source, delim: u8) -> Result<Table, ImportError> {
    let text = src.text()?;
    let mut records = parse_records(text, delim)?.into_iter();
    let (line, head) = records.next().ok_or(ImportError::NoHeader)?;
    let headers = head.iter().map(|c| c.trim().to_string()).collect();
    Ok(Table { headers, rows: records.collect(), head: Some((line, head)) })
}

// ---------------------------------------------------------------------------------------
// Mapping

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Column {
    Project,
    Env,
    Label,
    /// An auth field of the template (secret, or the plain Basic user name).
    Field(String),
    BaseUrl,
    /// `var.<name>`.
    Var(String),
    /// A title to split with [`Mapping::title_pattern`] (password-manager exports).
    Title,
    Ignore,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Mapping {
    pub columns: Vec<Column>,
    /// Like `{project} {env}`.
    pub title_pattern: Option<String>,
}

/// A column or key name compared without case, `-`, `_` or spaces mattering.
fn norm_key(s: &str) -> String {
    s.trim().chars().map(|c| if c == '-' || c == ' ' { '_' } else { c.to_ascii_lowercase() }).collect()
}

fn all_fields(t: &Template) -> Vec<&str> {
    t.auth_fields()
}

fn column_for(t: &Template, header: &str) -> Column {
    let k = norm_key(header);
    match k.as_str() {
        "project" => return Column::Project,
        "env" | "environment" => return Column::Env,
        "label" => return Column::Label,
        "base_url" | "baseurl" => return Column::BaseUrl,
        "title" | "name" => return Column::Title,
        _ => {}
    }
    if let Some(v) = k.strip_prefix("var.") {
        return if t.vars.iter().any(|x| x == v) { Column::Var(v.to_string()) } else { Column::Ignore };
    }
    match all_fields(t).into_iter().find(|f| *f == k) {
        Some(f) => Column::Field(f.to_string()),
        None => Column::Ignore,
    }
}

/// Map columns by name (the Quick Pick then lets the user map the others).
pub fn propose_mapping(t: &Template, headers: &[String]) -> Mapping {
    Mapping { columns: headers.iter().map(|h| column_for(t, h)).collect(), title_pattern: None }
}

/// Do these headers name columns? When none of them does, the "header" row is most likely
/// a row of data (a file or a paste without a header row): it must never be shown.
pub fn headers_are_names(t: &Template, headers: &[String]) -> bool {
    headers.iter().any(|h| column_for(t, h) != Column::Ignore)
}

/// The columns a mapping still lacks: each secret field, `project` (a template with
/// projects) and `env`, unless the structure gives them (`nested` JSON) or a title column
/// is split for them.
pub fn missing_columns(t: &Template, m: &Mapping, nested: bool) -> Vec<String> {
    let has = |c: &Column| m.columns.contains(c);
    let title = has(&Column::Title) && m.title_pattern.is_some();
    let mut out: Vec<String> = t.secret_fields().iter().filter(|f| !has(&Column::Field(f.to_string()))).map(|f| f.to_string()).collect();
    if t.has_projects && !nested && !has(&Column::Project) && !title {
        out.push("project".into());
    }
    if !nested && !has(&Column::Env) && !title {
        out.push("env".into());
    }
    out
}

// ---------------------------------------------------------------------------------------
// Rows

/// One key set as found in the source, before it is checked against the model. Names are
/// as written (normalised by [`preview`]).
#[derive(Debug, Default)]
pub struct Row {
    /// The line (CSV, `.env`) or the item number (JSON) it came from.
    pub line: usize,
    pub project: Option<String>,
    pub env: Option<String>,
    pub label: Option<String>,
    pub secrets: BTreeMap<String, SecretValue>,
    pub plain: BTreeMap<String, String>,
    pub base_url: Option<String>,
    pub vars: BTreeMap<String, String>,
    /// Why the row cannot be imported, found while parsing.
    pub error: Option<String>,
    /// From a JSON document: `line` is the item number.
    pub json: bool,
}

impl Row {
    fn set_field(&mut self, t: &Template, field: &str, value: SecretValue) {
        if value.is_empty() {
            return;
        }
        if t.plain_fields().contains(&field) {
            self.plain.insert(field.to_string(), value.expose().to_string());
        } else if self.secrets.insert(field.to_string(), value).is_some() {
            self.error.get_or_insert_with(|| format!("{field} is given twice"));
        }
    }
}

fn nonempty(s: &str) -> Option<String> {
    let s = s.trim();
    (!s.is_empty()).then(|| s.to_string())
}

/// Rows of a parsed table under a mapping.
pub fn rows_from_table(t: &Template, table: &Table, m: &Mapping) -> Vec<Row> {
    let title = m.title_pattern.as_deref().map(|p| parse_pattern(p, false));
    table
        .rows
        .iter()
        .map(|(line, cells)| {
            let mut r = Row { line: *line, ..Default::default() };
            let mut title_text = None;
            for (col, cell) in m.columns.iter().zip(cells) {
                match col {
                    Column::Project => r.project = nonempty(cell),
                    Column::Env => r.env = nonempty(cell),
                    Column::Label => r.label = nonempty(cell),
                    Column::BaseUrl => r.base_url = nonempty(cell),
                    Column::Var(v) => {
                        if let Some(x) = nonempty(cell) {
                            r.vars.insert(v.clone(), x);
                        }
                    }
                    Column::Field(f) => r.set_field(t, f, SecretValue::from_str_copy(cell)),
                    Column::Title => title_text = nonempty(cell),
                    Column::Ignore => {}
                }
            }
            if let (Some(text), Some(p)) = (title_text, &title) {
                split_title(t, &mut r, &text, p);
            }
            r
        })
        .collect()
}

/// Split a title cell with the mapping's pattern into the row's project and environment.
/// A title that does not match is an error that does not repeat it (it may be a secret
/// column mapped by mistake).
fn split_title(t: &Template, r: &mut Row, text: &str, pattern: &Result<Vec<Tok>, ImportError>) {
    match pattern {
        Err(e) => r.error = Some(e.to_string()),
        Ok(toks) => match unique(match_pattern(toks, text, &|k, s| accept(t, k, s, true))) {
            Some(c) => {
                r.label.get_or_insert_with(|| c.project.clone().unwrap_or_default());
                if r.project.is_none() {
                    r.project = c.project;
                }
                if r.env.is_none() {
                    r.env = c.env;
                }
            }
            None => r.error = Some("the title does not match the pattern".into()),
        },
    }
}

fn json_line(e: &serde_json::Error) -> usize {
    e.line()
}

/// Apply one JSON member to a row, under the column its key is mapped to (a title is
/// returned to be split).
fn json_member(t: &Template, r: &mut Row, key: &str, col: Column, v: Value) -> Option<String> {
    let text = match v {
        Value::String(s) => s,
        Value::Null => return None,
        Value::Number(n) if !matches!(col, Column::Field(_)) => n.to_string(),
        _ => {
            r.error.get_or_insert_with(|| format!("{key} must be a string"));
            return None;
        }
    };
    match col {
        Column::Project => r.project = nonempty(&text),
        Column::Env => r.env = nonempty(&text),
        Column::Label => r.label = nonempty(&text),
        Column::BaseUrl => r.base_url = nonempty(&text),
        Column::Var(n) => {
            r.vars.insert(n, text);
        }
        // The string moves into the wiped buffer: no copy.
        Column::Field(f) => r.set_field(t, &f, SecretValue::new(text)),
        Column::Title => return nonempty(&text),
        Column::Ignore => {
            if norm_key(key).starts_with("var.") && column_for(t, key) == Column::Ignore {
                r.error.get_or_insert_with(|| format!("the template has no variable {key}"));
            } else {
                // Unknown members could be a mistyped key name: never keep their values.
                drop(SecretValue::new(text));
            }
        }
    }
    None
}

/// The shape of a JSON document: the member keys of its key sets, each once, sorted (the
/// order the JSON reader keeps an object's keys in; they are mapped like a header row), and whether project and environment come from its
/// structure (`{"<project>": {"<env>": {...}}}`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JsonShape {
    pub keys: Vec<String>,
    pub nested: bool,
}

fn add_keys(keys: &mut Vec<String>, v: &Value) {
    if let Value::Object(m) = v {
        for k in m.keys() {
            if !keys.contains(k) {
                keys.push(k.clone());
            }
        }
    }
}

fn json_shape(t: &Template, v: &Value) -> JsonShape {
    let mut keys = Vec::new();
    match v {
        Value::Array(items) => items.iter().for_each(|i| add_keys(&mut keys, i)),
        Value::Object(top) => {
            for inner in top.values() {
                match inner {
                    Value::Object(envs) if t.has_projects => envs.values().for_each(|f| add_keys(&mut keys, f)),
                    f => add_keys(&mut keys, f),
                }
            }
        }
        _ => {}
    }
    JsonShape { keys, nested: matches!(v, Value::Object(_)) }
}

/// Rows of a JSON document: an array of objects with the CSV's column names as keys, or
/// the nested `{"<project>": {"<env>": {"<field>": "..."}}}` (`{"<env>": {...}}` for a
/// template without projects).
pub fn rows_from_json(t: &Template, src: &Source) -> Result<Vec<Row>, ImportError> {
    json_rows(t, src, None).map(|(_, _, rows)| rows)
}

/// [`rows_from_json`] under a mapping of the member keys ([`JsonShape::keys`]; none: the
/// proposed one). The document is parsed once. Returns its shape and the mapping used.
pub fn json_rows(t: &Template, src: &Source, mapping: Option<&Mapping>) -> Result<(JsonShape, Mapping, Vec<Row>), ImportError> {
    let text = src.text()?;
    let v: Value = serde_json::from_str(text).map_err(|e| ImportError::Syntax { line: json_line(&e), why: e.to_string() })?;
    let shape = json_shape(t, &v);
    let m = match mapping {
        Some(m) if m.columns.len() == shape.keys.len() => m.clone(),
        _ => propose_mapping(t, &shape.keys),
    };
    let title = m.title_pattern.as_deref().map(|p| parse_pattern(p, false));
    let col_of = |k: &str| shape.keys.iter().position(|x| x == k).and_then(|i| m.columns.get(i)).cloned().unwrap_or(Column::Ignore);
    let members = |r: &mut Row, obj: serde_json::Map<String, Value>| {
        let mut title_text = None;
        for (k, v) in obj {
            if let Some(x) = json_member(t, r, &k, col_of(&k), v) {
                title_text = Some(x);
            }
        }
        if let (Some(text), Some(p)) = (title_text, &title) {
            split_title(t, r, &text, p);
        }
    };
    let mut rows = Vec::new();
    match v {
        Value::Array(items) => {
            for (i, item) in items.into_iter().enumerate() {
                let mut r = Row { line: i + 1, json: true, ..Default::default() };
                match item {
                    Value::Object(obj) => members(&mut r, obj),
                    _ => r.error = Some("not an object".into()),
                }
                rows.push(r);
            }
        }
        Value::Object(top) => {
            let mut item = 0;
            let fields_row = |r: &mut Row, fields: Value| match fields {
                Value::Object(f) => members(r, f),
                _ => r.error = Some("the fields must be an object".into()),
            };
            for (a, inner) in top {
                if t.has_projects {
                    match inner {
                        Value::Object(envs) => {
                            for (e, fields) in envs {
                                item += 1;
                                let mut r = Row { line: item, json: true, project: Some(a.clone()), env: Some(e), ..Default::default() };
                                fields_row(&mut r, fields);
                                rows.push(r);
                            }
                        }
                        _ => {
                            item += 1;
                            rows.push(Row { line: item, json: true, project: Some(a), error: Some("expected environments".into()), ..Default::default() });
                        }
                    }
                } else {
                    item += 1;
                    let mut r = Row { line: item, json: true, env: Some(a), ..Default::default() };
                    fields_row(&mut r, inner);
                    rows.push(r);
                }
            }
        }
        _ => return Err(ImportError::Syntax { line: 1, why: "expected an array or an object".into() }),
    }
    Ok((shape, m, rows))
}

// ---------------------------------------------------------------------------------------
// .env

/// One `NAME=value` line; the value is wiped on drop and never printed.
pub struct EnvEntry {
    pub line: usize,
    pub name: String,
    value: Cell,
}

impl EnvEntry {
    pub fn value_len(&self) -> usize {
        self.value.len()
    }
}

impl fmt::Debug for EnvEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "EnvEntry {{ line: {}, name: {:?}, value: ••• ({}) }}", self.line, self.name, self.value.len())
    }
}

/// Parse `NAME=value` lines (`export` accepted, `#` comments, single or double quotes; in
/// double quotes `\"` and `\\` are escapes).
pub fn env_entries(src: &Source) -> Result<Vec<EnvEntry>, ImportError> {
    let text = src.text()?;
    let mut out = Vec::new();
    for (i, raw) in text.split('\n').enumerate() {
        let line = i + 1;
        let l = raw.strip_suffix('\r').unwrap_or(raw).trim_start();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        if !is_env_line(l) {
            return Err(ImportError::Syntax { line, why: "expected NAME=value".into() });
        }
        let l = l.strip_prefix("export ").unwrap_or(l).trim_start();
        let (name, rest) = l.split_once('=').unwrap_or((l, ""));
        let rest = rest.trim_start();
        let value = if let Some(body) = rest.strip_prefix('"') {
            let mut end = None;
            let b = body.as_bytes();
            let mut k = 0;
            while k < b.len() {
                match b[k] {
                    b'\\' => k += 2,
                    b'"' => {
                        end = Some(k);
                        break;
                    }
                    _ => k += 1,
                }
            }
            let end = end.ok_or(ImportError::Syntax { line, why: "a quoted value is not closed".into() })?;
            let inner = &body[..end];
            let mut c = String::with_capacity(inner.len());
            let mut chars = inner.chars();
            while let Some(ch) = chars.next() {
                if ch == '\\' {
                    match chars.next() {
                        Some(n @ ('"' | '\\')) => c.push(n),
                        Some(n) => {
                            c.push('\\');
                            c.push(n);
                        }
                        None => c.push('\\'),
                    }
                } else {
                    c.push(ch);
                }
            }
            Zeroizing::new(c)
        } else if let Some(body) = rest.strip_prefix('\'') {
            let end = body.find('\'').ok_or(ImportError::Syntax { line, why: "a quoted value is not closed".into() })?;
            cell_from(&body[..end])
        } else {
            let v = match rest.find(" #") {
                Some(p) => &rest[..p],
                None => rest,
            };
            cell_from(v.trim_end())
        };
        out.push(EnvEntry { line, name: name.trim_end().to_string(), value });
    }
    Ok(out)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok {
    Lit(String),
    Project,
    Env,
    Field,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Project,
    Env,
    Field,
}

/// `{project}`, `{env}` and (for `.env` names) `{field}`, in any case; literal text
/// between them.
fn parse_pattern(p: &str, with_field: bool) -> Result<Vec<Tok>, ImportError> {
    let mut toks = Vec::new();
    let mut s = p;
    let mut seen = BTreeSet::new();
    while let Some(i) = s.find('{') {
        if i > 0 {
            toks.push(Tok::Lit(s[..i].to_string()));
        }
        // (no message repeats the typed pattern)
        let j = s[i..].find('}').ok_or_else(|| ImportError::Pattern("the pattern has an unclosed {".into()))?;
        let name = s[i + 1..i + j].to_ascii_lowercase();
        let tok = match name.as_str() {
            "project" => Tok::Project,
            "env" | "environment" => Tok::Env,
            "field" if with_field => Tok::Field,
            _ if crate::model::check_field_name(&name).is_ok() => return Err(ImportError::Pattern(format!("'{{{name}}}' is not a placeholder here"))),
            _ => return Err(ImportError::Pattern("the pattern has a placeholder that is not {project}, {env} or {field}".into())),
        };
        if !seen.insert(name.clone()) {
            return Err(ImportError::Pattern(format!("the pattern names {{{name}}} twice")));
        }
        toks.push(tok);
        s = &s[i + j + 1..];
    }
    if !s.is_empty() {
        toks.push(Tok::Lit(s.to_string()));
    }
    Ok(toks)
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Caps {
    project: Option<String>,
    env: Option<String>,
    field: Option<String>,
}

/// Every way `s` matches `toks` where each capture is accepted by `ok` (at most 8).
fn match_pattern(toks: &[Tok], s: &str, ok: &dyn Fn(Kind, &str) -> bool) -> Vec<Caps> {
    fn go(toks: &[Tok], s: &str, i: usize, caps: &mut Caps, ok: &dyn Fn(Kind, &str) -> bool, out: &mut Vec<Caps>) {
        if out.len() >= 8 {
            return;
        }
        let Some(t) = toks.first() else {
            if i == s.len() {
                out.push(caps.clone());
            }
            return;
        };
        match t {
            Tok::Lit(l) => {
                if s.len() - i >= l.len() && s.is_char_boundary(i + l.len()) && s[i..i + l.len()].eq_ignore_ascii_case(l) {
                    go(&toks[1..], s, i + l.len(), caps, ok, out);
                }
            }
            Tok::Project | Tok::Env | Tok::Field => {
                let kind = match t {
                    Tok::Project => Kind::Project,
                    Tok::Env => Kind::Env,
                    _ => Kind::Field,
                };
                for end in (i + 1)..=s.len() {
                    if !s.is_char_boundary(end) {
                        continue;
                    }
                    let cap = &s[i..end];
                    if !ok(kind, cap) {
                        continue;
                    }
                    let slot = match kind {
                        Kind::Project => &mut caps.project,
                        Kind::Env => &mut caps.env,
                        Kind::Field => &mut caps.field,
                    };
                    let old = slot.replace(cap.to_string());
                    go(&toks[1..], s, end, caps, ok, out);
                    let slot = match kind {
                        Kind::Project => &mut caps.project,
                        Kind::Env => &mut caps.env,
                        Kind::Field => &mut caps.field,
                    };
                    *slot = old;
                }
            }
        }
    }
    let mut out = Vec::new();
    go(toks, s, 0, &mut Caps { project: None, env: None, field: None }, ok, &mut out);
    out
}

/// The one match, normalised; `None` for no match or several different ones.
fn unique(mut v: Vec<Caps>) -> Option<Caps> {
    for c in &mut v {
        c.project = c.project.as_deref().map(normalise_name);
        c.env = c.env.as_deref().map(normalise_name);
        c.field = c.field.as_deref().map(norm_key);
    }
    v.sort();
    v.dedup();
    if v.len() == 1 { v.pop() } else { None }
}

fn accept(t: &Template, k: Kind, s: &str, strict_env: bool) -> bool {
    match k {
        Kind::Project => check_project_name(&normalise_name(s)).is_ok(),
        Kind::Env => {
            let n = normalise_name(s);
            if strict_env { t.environment(&n).is_some() } else { check_environment_name(&n).is_ok() }
        }
        Kind::Field => {
            let n = norm_key(s);
            all_fields(t).contains(&n.as_str())
        }
    }
}

/// Rows of `.env` entries under a name pattern such as `LOREMAPI_{PROJECT}_{ENV}_{FIELD}`
/// (compared without case). Names that do not match are not keys and are left out; a name
/// that matches but names an environment the template does not list is an error row.
pub fn rows_from_env(t: &Template, entries: &[EnvEntry], pattern: &str) -> Result<Vec<Row>, ImportError> {
    let toks = parse_pattern(pattern, true)?;
    let has = |x: &Tok| toks.contains(x);
    if !has(&Tok::Env) || !has(&Tok::Field) {
        return Err(ImportError::Pattern("the pattern needs {ENV} and {FIELD}".into()));
    }
    if t.has_projects != has(&Tok::Project) {
        return Err(ImportError::Pattern(if t.has_projects {
            "this template has projects: the pattern needs {PROJECT}".into()
        } else {
            "this template has no projects: the pattern cannot have {PROJECT}".into()
        }));
    }
    let mut order: Vec<(Option<String>, String)> = Vec::new();
    let mut rows: BTreeMap<(Option<String>, String), Row> = BTreeMap::new();
    for e in entries {
        let strict = match_pattern(&toks, &e.name, &|k, s| accept(t, k, s, true));
        let (caps, err) = if strict.is_empty() {
            match unique(match_pattern(&toks, &e.name, &|k, s| accept(t, k, s, false))) {
                Some(c) => {
                    let env = c.env.clone().unwrap_or_default();
                    (c, Some(format!("the environment '{env}' is not in {}", t.name)))
                }
                None => continue,
            }
        } else {
            match unique(strict) {
                Some(c) => (c, None),
                None => {
                    log::debug!("vault import: {} matches the pattern in several ways", e.name);
                    let key = (None, format!("?{}", e.name));
                    order.push(key.clone());
                    rows.insert(key, Row { line: e.line, error: Some(format!("{} matches the pattern in several ways", e.name)), ..Default::default() });
                    continue;
                }
            }
        };
        let key = (c_project(&caps), caps.env.clone().unwrap_or_default());
        let row = rows.entry(key.clone()).or_insert_with(|| {
            order.push(key.clone());
            Row { line: e.line, project: caps.project.clone(), env: caps.env.clone(), ..Default::default() }
        });
        if let Some(err) = err {
            row.error.get_or_insert(err);
        }
        if let Some(f) = &caps.field {
            row.set_field(t, f, SecretValue::from_str_copy(&e.value));
        }
    }
    Ok(order.into_iter().filter_map(|k| rows.remove(&k)).collect())
}

fn c_project(c: &Caps) -> Option<String> {
    c.project.clone()
}

/// Guess the name pattern from the names in the file: a common prefix, then
/// `{PROJECT}_{ENV}_{FIELD}` or `{ENV}_{PROJECT}_{FIELD}` (`{ENV}_{FIELD}` without
/// projects), whichever matches the most names.
pub fn propose_env_pattern(t: &Template, names: &[&str]) -> Option<String> {
    let fields: Vec<String> = all_fields(t).iter().map(|f| f.to_ascii_uppercase()).collect();
    let cands: Vec<&str> = names.iter().copied().filter(|n| fields.iter().any(|f| n.to_ascii_uppercase().ends_with(&format!("_{f}")))).collect();
    if cands.is_empty() {
        return None;
    }
    let segs: Vec<Vec<&str>> = cands.iter().map(|n| n.split('_').collect()).collect();
    let mut common = 0;
    while segs.iter().all(|s| s.len() > common + 1 && s[common].eq_ignore_ascii_case(segs[0][common])) {
        common += 1;
    }
    let shapes: &[&str] = if t.has_projects { &["{PROJECT}_{ENV}_{FIELD}", "{ENV}_{PROJECT}_{FIELD}"] } else { &["{ENV}_{FIELD}"] };
    let mut best: Option<(usize, String)> = None;
    for k in (0..=common).rev() {
        let prefix = if k == 0 { String::new() } else { format!("{}_", segs[0][..k].join("_")) };
        for shape in shapes {
            let p = format!("{prefix}{shape}");
            let Ok(toks) = parse_pattern(&p, true) else { continue };
            let n = cands.iter().filter(|c| unique(match_pattern(&toks, c, &|kd, s| accept(t, kd, s, true))).is_some()).count();
            if n > 0 && best.as_ref().is_none_or(|(b, _)| n > *b) {
                best = Some((n, p));
            }
        }
    }
    best.map(|(_, p)| p)
}

// ---------------------------------------------------------------------------------------
// Preview

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    New,
    /// Replaces keys: the current values become the previous ones.
    Replaces,
    Unchanged,
    Error(String),
}

/// A field as the preview shows it: a secret only by its length.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldShown {
    Secret { name: String, len: usize },
    Plain { name: String, value: String },
}

#[derive(Debug, Clone)]
pub struct PreviewRow {
    pub line: usize,
    pub reference: Option<Reference>,
    /// `catalog / stage` (or `live` without projects).
    pub display: String,
    pub label: Option<String>,
    pub fields: Vec<FieldShown>,
    /// The row sets a base URL that is not the instance's now: (was, now), "the template's"
    /// for none. Shown for review; applying a moved base turns the template's folder switches
    /// and read grants off, as a manual change does.
    pub base_url: Option<(String, String)>,
    /// The row moves the sealed address of an instance the copy holds: the service's own test
    /// ([`Preview::moves_a_base`], the one Apply uses), against the copy, never the files
    /// These rows are listed first.
    pub moves: bool,
    /// The variables the row changes that the base URL holds ("port: 8080 → 9090"), shown
    /// with the address they move.
    pub vars_changed: Vec<String>,
    pub status: Status,
}

impl PreviewRow {
    /// `public_key ••• (43) · secret_key ••• (46)`.
    pub fn fields_text(&self) -> String {
        self.fields
            .iter()
            .map(|f| match f {
                FieldShown::Secret { name, len } => format!("{name} ••• ({len})"),
                FieldShown::Plain { name, value } => format!("{name} {value}"),
            })
            .collect::<Vec<_>>()
            .join(" · ")
    }
}

struct Pending {
    reference: Reference,
    secrets: BTreeMap<String, SecretValue>,
    plain: BTreeMap<String, String>,
    label: Option<String>,
    base_url: Option<String>,
    vars: BTreeMap<String, String>,
}

/// The import preview. It holds the values to import (wiped on drop) but shows none.
pub struct Preview {
    template: String,
    rows: Vec<PreviewRow>,
    pending: Vec<Option<Pending>>,
}

impl fmt::Debug for Preview {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Preview {{ template: {:?}, rows: {}, summary: {} }}", self.template, self.rows.len(), self.summary())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Summary {
    pub total: usize,
    pub new: usize,
    pub replace: usize,
    pub unchanged: usize,
    pub errors: usize,
}

impl fmt::Display for Summary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} key sets: {} new, {} replace, {} unchanged, {} errors", self.total, self.new, self.replace, self.unchanged, self.errors)
    }
}

impl Preview {
    pub fn template(&self) -> &str {
        &self.template
    }

    pub fn rows(&self) -> &[PreviewRow] {
        &self.rows
    }

    pub fn summary(&self) -> Summary {
        let mut s = Summary { total: self.rows.len(), ..Default::default() };
        for r in &self.rows {
            match r.status {
                Status::New => s.new += 1,
                Status::Replaces => s.replace += 1,
                Status::Unchanged => s.unchanged += 1,
                Status::Error(_) => s.errors += 1,
            }
        }
        s
    }

    /// The instances an import would write (New and Replaces): what "Test new keys first"
    /// tests.
    pub fn importable(&self) -> Vec<Reference> {
        self.rows.iter().filter(|r| matches!(r.status, Status::New | Status::Replaces)).filter_map(|r| r.reference.clone()).collect()
    }

    /// A value to import, for the key test before import. Never for display.
    pub fn secret(&self, r: &Reference, field: &str) -> Option<&SecretValue> {
        self.pending.iter().flatten().find(|p| &p.reference == r)?.secrets.get(field)
    }

    /// The instance [`apply`] would write for `r` over `current` (its plain fields, label,
    /// base URL and variables; not its `fields_set`): what "Test new keys first" tests.
    /// None when `r` is not importable.
    /// Does a row move the base (origin or path) of an instance that `current` holds, against
    /// the template `t`?
    pub fn moves_a_base(&self, t: &Template, current: impl Fn(&Reference) -> Option<Instance>) -> bool {
        self.pending.iter().flatten().any(|p| moves(p, t, &current))
    }

    /// Set each row's [`PreviewRow::moves`] by the test of [`Preview::moves_a_base`] (the one
    /// Apply uses), against the copy's template `t` and instances `current`.
    pub fn mark_moves(&mut self, t: &Template, current: impl Fn(&Reference) -> Option<Instance>) {
        for (row, p) in self.rows.iter_mut().zip(&self.pending) {
            row.moves = p.as_ref().is_some_and(|p| moves(p, t, &current));
        }
    }

    pub fn planned(&self, r: &Reference, current: Option<&Instance>) -> Option<Instance> {
        let p = self.pending.iter().flatten().find(|p| &p.reference == r)?;
        Some(planned(p, current))
    }

    /// Keep only the importable rows `keep` accepts (the ones whose test passed); the others
    /// become error rows and their values are dropped.
    pub fn retain(&mut self, mut keep: impl FnMut(&Reference) -> bool) {
        for (row, p) in self.rows.iter_mut().zip(self.pending.iter_mut()) {
            if let (Some(r), Status::New | Status::Replaces) = (&row.reference, &row.status)
                && !keep(r)
            {
                row.status = Status::Error("not imported: the test of these keys failed".into());
                *p = None;
            }
        }
    }
}

/// The instance [`apply`] writes for the row `p` over `current`.
fn planned(p: &Pending, current: Option<&Instance>) -> Instance {
    let mut inst = current.cloned().unwrap_or_else(|| Instance::new(&p.reference));
    inst.plain.extend(p.plain.iter().map(|(k, v)| (k.clone(), v.clone())));
    if p.label.is_some() {
        inst.label = p.label.clone();
    }
    if p.base_url.is_some() {
        inst.base_url = p.base_url.clone();
    }
    inst.vars.extend(p.vars.iter().map(|(k, v)| (k.clone(), v.clone())));
    inst
}

/// Does the row `p` move the bound of an instance `current` holds, against `t`?
fn moves(p: &Pending, t: &Template, current: &impl Fn(&Reference) -> Option<Instance>) -> bool {
    let Some(old) = current(&p.reference) else { return false };
    // the instance exactly as `apply` writes it (base URL, variables, plain values)
    crate::seal::bound_of(t, &old) != crate::seal::bound_of(t, &planned(p, Some(&old)))
}

/// Key prefixes a name never starts with.
const KEY_PREFIXES: [&str; 6] = ["sk-", "pk-", "sk_", "pk_", "ghp_", "xox"];

/// Does a cell that should be a name (a project, an environment, a label, a plain field)
/// look like a key? At least 24 characters with more than 2 digits, or a common key prefix.
pub fn looks_like_key(s: &str) -> bool {
    let s = s.trim();
    let lower = s.to_ascii_lowercase();
    (s.chars().count() >= 24 && s.chars().filter(char::is_ascii_digit).count() > 2) || KEY_PREFIXES.iter().any(|p| lower.starts_with(p)) || s.starts_with("AKIA")
}

/// A name cell that looks like a key, or that is one of the row's secret cells (a column
/// mapped by mistake): its reason names what it is, never the cell.
fn key_in_names(row: &Row) -> Option<String> {
    let is_key = |v: &str| {
        let v = v.trim();
        !v.is_empty() && (looks_like_key(v) || row.secrets.values().any(|s| s.expose().trim() == v))
    };
    for (what, v) in [("the project", &row.project), ("the environment", &row.env), ("the label", &row.label)] {
        if v.as_deref().is_some_and(is_key) {
            return Some(format!("{what} looks like a key"));
        }
    }
    row.plain.iter().chain(row.vars.iter()).find(|(_, v)| is_key(v)).map(|(f, _)| format!("{f} looks like a key"))
}

/// Check `rows` against the model and the current secrets (see the module docs).
pub fn preview(conns: &Connections, secrets: &dyn SecretSource, template: &str, rows: Vec<Row>) -> Result<Preview, ImportError> {
    let t = conns.template(template).ok_or_else(|| ImportError::UnknownTemplate(template.into()))?;
    let mut seen: BTreeMap<Reference, usize> = BTreeMap::new();
    let mut out_rows = Vec::with_capacity(rows.len());
    let mut pending = Vec::with_capacity(rows.len());
    for row in rows {
        let mut err = row.error.clone();
        let unit = if row.json { "item" } else { "line" };
        let project = row.project.as_deref().map(normalise_name);
        let env = row.env.as_deref().map(normalise_name);
        let mut fields = Vec::new();
        for f in all_fields(t) {
            if let Some(v) = row.secrets.get(f) {
                fields.push(FieldShown::Secret { name: f.into(), len: v.len() });
            } else if let Some(v) = row.plain.get(f) {
                fields.push(FieldShown::Plain { name: f.into(), value: v.clone() });
            }
        }
        let names = match (&project, &env) {
            (Some(p), Some(e)) => format!("{p} / {e}"),
            (None, Some(e)) => e.clone(),
            (Some(p), None) => format!("{p} / ?"),
            (None, None) => "?".into(),
        };
        // The reference.
        let mut reference = None;
        if err.is_none() {
            err = (|| {
                if let Some(why) = key_in_names(&row) {
                    return Err(why);
                }
                let e = env.as_deref().ok_or("no environment")?;
                if t.has_projects {
                    let p = project.as_deref().ok_or("no project")?;
                    check_project_name(p).map_err(|_| format!("not a valid project name ({} characters)", p.chars().count()))?;
                } else if project.is_some() {
                    return Err(format!("{} has no projects", t.name));
                }
                if t.environment(e).is_none() {
                    let names: Vec<&str> = t.environments.iter().map(|x| x.name.as_str()).collect();
                    return Err(format!("the environment is not one of {} ({})", t.name, names.join(", ")));
                }
                let r = Reference::new(&t.name, project.as_deref(), e).map_err(|_| "not a valid connection name".to_string())?;
                for f in t.secret_fields() {
                    match row.secrets.get(f) {
                        None => return Err(format!("{f} is missing")),
                        Some(v) => check_secret_value(v.expose()).map_err(|why| format!("{f}: {why}"))?,
                    }
                }
                for f in t.plain_fields() {
                    if !row.plain.contains_key(f) {
                        return Err(format!("{f} is missing"));
                    }
                }
                if let Some(u) = &row.base_url {
                    t.check_instance_base_url(u).map_err(|_| "the base URL is not allowed for this template".to_string())?;
                }
                if let Some(first) = seen.get(&r) {
                    return Err(format!("this key set is listed twice (first on {unit} {first})"));
                }
                reference = Some(r);
                Ok(())
            })()
            .err();
        }
        // An error row shows no plain value either: it may be a key in the wrong column.
        if err.is_some() {
            fields.retain(|f| !matches!(f, FieldShown::Plain { .. }));
        }
        // An error row is shown by its line: its names may be cells of a column mapped by
        // mistake (a secret as the project), so neither they nor its label are shown.
        let display = if err.is_some() { format!("{unit} {}", row.line) } else { names };
        let label = if err.is_some() {
            None
        } else {
            row.label.clone().or_else(|| row.project.clone().filter(|raw| Some(raw.trim()) != project.as_deref()).map(|s| s.trim().to_string()))
        };
        let status = match (&err, &reference) {
            (Some(e), _) => Status::Error(e.clone()),
            (None, Some(r)) => {
                seen.insert(r.clone(), row.line);
                match conns.instance(r) {
                    Some(inst) if !inst.fields_set.is_empty() => {
                        let same_secrets = t.secret_fields().iter().all(|f| {
                            let cur = secrets.secret(&SecretId::conn(r, f));
                            matches!((cur, row.secrets.get(*f)), (Some(a), Some(b)) if a.ct_eq(b))
                        });
                        let same_plain = row.plain.iter().all(|(k, v)| inst.plain.get(k) == Some(v));
                        let same_url = row.base_url.is_none() || row.base_url == inst.base_url;
                        let same_vars = row.vars.iter().all(|(k, v)| inst.vars.get(k) == Some(v));
                        if same_secrets && same_plain && same_url && same_vars { Status::Unchanged } else { Status::Replaces }
                    }
                    _ => Status::New,
                }
            }
            (None, None) => Status::Error("no connection name".into()),
        };
        // The address the row moves the instance to: its whole base as it will be
        // written (the base URL column, the variables, against the template and environment),
        // resolved, compared with the instance's now; and the base's variables it changes.
        let (base_url, vars_changed) = match (&status, &reference) {
            (Status::New | Status::Replaces, Some(r)) => match conns.instance(r) {
                Some(old) => {
                    let mut new = old.clone();
                    if let Some(u) = &row.base_url {
                        new.base_url = Some(u.clone());
                    }
                    new.vars.extend(row.vars.iter().map(|(k, v)| (k.clone(), v.clone())));
                    let shown = |i: &Instance| t.effective_base_url(i).unwrap_or_else(|e| format!("(no address: {})", e.0));
                    let moved = crate::seal::bound_of(t, old) != crate::seal::bound_of(t, &new);
                    let raw = new.base_url.clone().or_else(|| t.environment(&new.environment).and_then(|e| e.base_url.clone())).unwrap_or_else(|| t.base_url.clone());
                    let vars: Vec<String> = row
                        .vars
                        .iter()
                        .filter(|(k, v)| raw.contains(&format!("{{{k}}}")) && old.vars.get(*k) != Some(*v))
                        .map(|(k, v)| format!("{k}: {} \u{2192} {v}", old.vars.get(k).map_or("none", String::as_str)))
                        .collect();
                    (moved.then(|| (shown(old), shown(&new))), vars)
                }
                // a new instance: the base URL it sets, if any
                None => (row.base_url.clone().map(|u| (TEMPLATES_BASE.to_string(), u)), Vec::new()),
            },
            _ => (None, Vec::new()),
        };
        let p = match (&status, &reference) {
            (Status::New | Status::Replaces, Some(r)) => {
                Some(Pending { reference: r.clone(), secrets: row.secrets, plain: row.plain, label: label.clone(), base_url: row.base_url, vars: row.vars })
            }
            _ => None,
        };
        out_rows.push(PreviewRow { line: row.line, reference, display, label, fields, base_url, moves: false, vars_changed, status });
        pending.push(p);
    }
    Ok(Preview { template: template.into(), rows: out_rows, pending })
}

/// The `was` of a preview row's base URL when the instance has none of its own.
pub const TEMPLATES_BASE: &str = "the template's";

/// What [`apply`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ApplyReport {
    pub new: usize,
    pub replaced: usize,
    pub unchanged: usize,
    pub errors: usize,
}

/// Import the preview's New and Replaces rows: ONE vault write (none when nothing
/// changes), then the instances in `conns` (the caller saves `connections.json`). A field
/// whose value did not change keeps its date and gets no previous value. On any error
/// nothing changes.
pub fn apply(preview: Preview, conns: &mut Connections, vault: &mut VaultFile, today: &str) -> Result<ApplyReport, ImportError> {
    apply_inner(preview, conns, vault, today, None)
}

/// [`apply`] that also records each written instance in the sealed copy `copy` and writes
/// the copy in the same (ONE) vault write.
pub fn apply_sealed(preview: Preview, conns: &mut Connections, vault: &mut VaultFile, today: &str, copy: &mut Sealed) -> Result<ApplyReport, ImportError> {
    apply_inner(preview, conns, vault, today, Some(copy))
}

fn apply_inner(preview: Preview, conns: &mut Connections, vault: &mut VaultFile, today: &str, mut copy: Option<&mut Sealed>) -> Result<ApplyReport, ImportError> {
    let s = preview.summary();
    let report = ApplyReport { new: s.new, replaced: s.replace, unchanged: s.unchanged, errors: s.errors };
    let mut next = conns.clone();
    let mut changes = Vec::new();
    for p in preview.pending.into_iter().flatten() {
        let r = p.reference;
        let mut inst = next.instance(&r).cloned().unwrap_or_else(|| Instance::new(&r));
        for (f, v) in p.secrets {
            let id = SecretId::conn(&r, &f);
            if vault.get(&id).is_some_and(|cur| cur.ct_eq(&v)) {
                continue;
            }
            inst.fields_set.insert(f.clone(), FieldInfo { len: v.len(), changed: today.to_string() });
            changes.push(Change::Set { id, value: v, keep_previous: true, changed: today.to_string() });
        }
        inst.plain.extend(p.plain);
        if p.label.is_some() {
            inst.label = p.label;
        }
        if p.base_url.is_some() {
            inst.base_url = p.base_url;
        }
        inst.vars.extend(p.vars);
        if let Some(c) = copy.as_deref_mut() {
            c.instances.insert(r.to_string(), SealedInstance::of(&inst));
        }
        next.upsert_instance(inst).map_err(ImportError::Model)?;
    }
    match copy {
        // The previous keys of a moved base are forgotten in this same write
        Some(c) => crate::seal::write_sealed(vault, changes, Some(c.clone())).map_err(ImportError::VaultFile)?,
        None if !changes.is_empty() => vault.apply(changes).map_err(ImportError::VaultFile)?,
        None => {}
    }
    *conns = next;
    Ok(report)
}

/// Restore Previous Keys for a template, one project of it, or one environment of a
/// project: every secret field with a previous value gets it back (and the current one
/// becomes the previous). One vault write. Returns the number of fields restored.
pub fn restore_previous(conns: &mut Connections, vault: &mut VaultFile, template: &str, project: Option<&str>, environment: Option<&str>, today: &str) -> Result<usize, ImportError> {
    let t = conns.template(template).ok_or_else(|| ImportError::UnknownTemplate(template.into()))?.clone();
    let mut next = conns.clone();
    let mut changes = Vec::new();
    for inst in next.instances.iter_mut().filter(|i| i.template == template) {
        if project.is_some_and(|p| inst.project.as_deref() != Some(p)) || environment.is_some_and(|e| inst.environment != e) {
            continue;
        }
        let r = inst.reference();
        for f in t.secret_fields() {
            let id = SecretId::conn(&r, f);
            if let Some(prev) = vault.previous(&id) {
                inst.fields_set.insert(f.to_string(), FieldInfo { len: prev.len(), changed: today.to_string() });
                changes.push(Change::RestorePrevious(id));
            }
        }
    }
    let n = changes.len();
    if n > 0 {
        vault.apply(changes).map_err(ImportError::VaultFile)?;
        *conns = next;
    }
    Ok(n)
}
