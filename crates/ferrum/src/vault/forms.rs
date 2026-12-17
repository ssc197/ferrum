//! The template form's model (add and edit a connection template);
//! dumped as `/vault/form`. `form_view` paints it.
//!
//! * The form edits a draft [`Template`]; [`TemplateForm::rows`] lists its fields in a
//!   fixed order, each with a field id that `vault.form.set` takes.
//! * The `auth.*` rows hold the NAMES of the auth fields (`token`, `secret_key`), never a
//!   value: no secret ever enters the form or its dump. Their labels and hints say so, and
//!   where the key goes (Add Instance...).
//! * No refusal repeats what was typed. A name box whose text is
//!   refused and looks like a key (`model::looks_like_a_key`) is emptied (an auth field name
//!   goes back to its default) by [`TemplateForm::clear_key`], and says so.
//! * [`TemplateForm::validate`] is `Template::validate` plus the form's own rules, and names
//!   the field a refusal belongs to. Names use the model's `check_*` functions.
//! * Save sends `SaveTemplate`; nothing is sent to any network.

use super::st;
use crate::modal::Modal;
use crate::notify::Level;
use crate::workbench::Workbench;
use ferrum_vault::engine::path_rules::{self, MAX_RULES, PathRule, Then};
use ferrum_vault::engine::url::{document_url, parse_base, substitute};
use ferrum_vault::model::{
    Auth, Environment, ExtraSecretHeader, Instance, Limits, MAX_ENVIRONMENTS, MAX_EXTRA_SECRET_HEADERS, MAX_NOTES, METHODS, ModelError, OpenApiRef, Reads, Reference, Template,
    TestRequest, check_environment_name, check_field_name, check_template_name, env_name_byte, field_name_byte, header_name_byte, key_in_name_box,
    looks_like_a_key, looks_like_key, query_param_byte,
};
use ferrum_vault::service::{Command, OpenApiSource, Outcome, Snapshot, VaultState};
use ferrum_gfx::Cx;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender};

/// The kind of a form row (how `form_view` paints it and what `set` takes).
#[derive(Clone, Debug, PartialEq)]
pub enum FieldKind {
    Text,
    Number,
    Switch,
    /// One of these values.
    Pick(Vec<String>),
    Check,
    MultiLine,
    Button,
}

impl FieldKind {
    fn name(&self) -> &'static str {
        match self {
            FieldKind::Text => "text",
            FieldKind::Number => "number",
            FieldKind::Switch => "switch",
            FieldKind::Pick(_) => "pick",
            FieldKind::Check => "check",
            FieldKind::MultiLine => "multiLine",
            FieldKind::Button => "button",
        }
    }
}

/// One row of the form. `value` is the field's text (`true` / `false` for a switch or a
/// check box, the chosen value of a pick); never a secret.
#[derive(Clone, Debug, PartialEq)]
pub struct FormRow {
    pub id: String,
    pub label: String,
    pub kind: FieldKind,
    pub value: String,
    pub hint: String,
    pub indent: u8,
    pub read_only: bool,
}

fn row(id: impl Into<String>, label: impl Into<String>, kind: FieldKind, value: impl Into<String>, hint: &str, indent: u8) -> FormRow {
    FormRow { id: id.into(), label: label.into(), kind, value: value.into(), hint: hint.into(), indent, read_only: false }
}

fn pick(options: &[&str]) -> FieldKind {
    FieldKind::Pick(options.iter().map(|s| s.to_string()).collect())
}

/// The auth schemes, as `auth.scheme` takes them.
const SCHEMES: [&str; 5] = ["bearer", "basic", "header", "query", "none"];
const TEST_METHODS: [&str; 3] = ["GET", "HEAD", "none"];
/// The message of `set("name")` while editing.
pub const RENAME: &str = "Use Rename... to rename a template.";
pub const NO_ENVIRONMENT: &str = "Add at least one environment.";
/// The `allow_http` dialog's detail.
pub const HTTP_DETAIL: &str = "Keys are sent unencrypted. Use only on a network you trust.";
/// The field id of a failure the service gave on Save.
pub const SAVE_FIELD: &str = "save";
/// The hint of a security row while the vault is locked: the sealed
/// copy changes only with the vault open (Save asks to unlock).
pub const LOCKED_HINT: &str = "Changing this needs the vault unlocked.";

/// A row whose value decides where keys go or what an agent may do: the base URLs, the
/// environments' protection and reads, auth, methods, the More rows of headers, paths, plain
/// HTTP, encoded slashes and the CA file.
fn security_row(id: &str) -> bool {
    let env = id.strip_prefix("env.").and_then(|r| r.split_once('.')).map(|(_, f)| f);
    matches!(id, "base_url" | "agent_headers" | "read_posts" | "allow_http" | "allow_encoded_slash" | "ca_file" | "fixed_headers.add" | "extra_secret_headers.add")
        || id.starts_with("auth.")
        || id.starts_with("methods.")
        || id == RULES_ADD
        || matches!(env, Some("protected" | "reads" | "base_url"))
}

/// The methods a path rule may name: any, then the ones Ferrum sends.
const RULE_METHODS: [&str; 7] = ["*", "GET", "HEAD", "POST", "PUT", "PATCH", "DELETE"];
/// What a path rule decides.
const RULE_DECISIONS: [&str; 3] = ["allow", "ask", "block"];
/// The field of the row that adds a path rule (the Path Rules... entry of a key focuses it).
pub const RULES_ADD: &str = "path_rules.add";
/// Under the rules of a key that has none.
pub const NO_RULES: &str = "No rules: every read follows 'Reads' above.";
/// Under the rules of a key that has some.
pub const WITH_RULES: &str = "A read that no rule allows asks.";
/// What the add row takes.
pub const RULE_EXAMPLE: &str = "Type a path like /customers/* and press Enter.";
/// An `ask` or `block` rule whose path an `allow` rule's wildcard covers too.
pub const RULE_UNDER_ALLOW: &str =
    "An allow rule also covers this path; spellings of it that Ferrum does not recognise would run without asking. List the allowed paths specifically if this matters.";
/// An `ask` or `block` rule that names a method that only writes.
pub const RULE_WRITES_ONLY: &str = "Reads of this path are not covered; use * to cover them.";
/// An `allow` rule that ends in `**`, with what it is under for `{path}`.
pub const RULE_EVERY_PATH_UNDER: &str = "Allows every path under {path}.";
/// An `allow` rule that is `/**`.
pub const RULE_EVERY_PATH: &str = "Allows every path of this key.";

fn decision_word(t: &Then) -> &str {
    match t {
        Then::Allow => "allow",
        Then::Ask => "ask",
        Then::Block => "block",
        Then::Other(s) => s,
    }
}

/// The segments of a pattern (it starts with `/`).
fn pattern_segments(p: &str) -> Vec<&str> {
    p.strip_prefix('/').unwrap_or(p).split('/').collect()
}

/// Do the requests of the `allow` rule `a` and of the `ask` or `block` rule `r` meet in a
/// method? A rule that names `GET` or `HEAD` and asks or blocks covers every read.
fn methods_meet(a: &PathRule, r: &PathRule) -> bool {
    a.method == "*" || r.method == "*" || a.method == r.method || (matches!(r.method.as_str(), "GET" | "HEAD") && matches!(a.method.as_str(), "GET" | "HEAD" | "POST"))
}

/// The `ask` or `block` rule `r` names a path that a wildcard of the `allow` rule `a` covers:
/// a path both match (the engine's own matchers decide) in which a name `r` spells out sits
/// where `a` has `*` or `**`. Another spelling of that name may then match `a` alone.
fn under_allow_wildcard(r: &PathRule, a: &PathRule) -> bool {
    if !methods_meet(a, r) || path_rules::check_rule(a).is_err() || path_rules::check_rule(r).is_err() {
        return false;
    }
    let (asegs, mut rsegs) = (pattern_segments(&a.path), pattern_segments(&r.path));
    // an ask or block rule covers everything under its path: a last `**` or `/` adds nothing
    if matches!(rsegs.last(), Some(&"**") | Some(&"")) && rsegs.len() > 1 {
        rsegs.pop();
    }
    let rest = asegs.last() == Some(&"**");
    let head = if rest { asegs.len() - 1 } else { asegs.len() };
    let n = if rest { (head + 1).max(rsegs.len()) } else { head };
    if rsegs.len() > n {
        return false;
    }
    let mut named_under_wildcard = false;
    let mut sample = String::new();
    for j in 0..n {
        // the allow rule's own name at this place; none where it has `*` or is under its `**`
        let name = asegs.get(j).copied().filter(|s| j < head && *s != "*");
        let seg = match (rsegs.get(j), name) {
            (Some(&l), None) if l != "*" => {
                named_under_wildcard = true;
                l
            }
            (_, Some(name)) => name,
            (_, None) => "x",
        };
        sample.push('/');
        sample.push_str(seg);
    }
    named_under_wildcard && path_rules::matches_narrowly(&a.path, &sample) && path_rules::matches_widely(&r.path, &sample)
}

/// What the form says under rule `i` of `rules` (not a refusal: the rule is saved as it is):
/// an `ask` or `block` rule under an `allow` rule's wildcard, one that names a method that
/// only writes, an `allow` rule that takes a whole subtree. Empty: nothing to say.
pub fn rule_warnings(rules: &[PathRule], i: usize) -> String {
    let Some(r) = rules.get(i) else { return String::new() };
    let mut out: Vec<String> = Vec::new();
    match r.then {
        Then::Allow => {
            if let Some(under) = r.path.strip_suffix("/**") {
                out.push(if under.is_empty() { RULE_EVERY_PATH.to_string() } else { RULE_EVERY_PATH_UNDER.replace("{path}", under) });
            }
        }
        Then::Ask | Then::Block => {
            if rules.iter().any(|a| a.then == Then::Allow && under_allow_wildcard(r, a)) {
                out.push(RULE_UNDER_ALLOW.to_string());
            }
            if matches!(r.method.as_str(), "POST" | "PUT" | "PATCH" | "DELETE") {
                out.push(RULE_WRITES_ONLY.to_string());
            }
        }
        Then::Other(_) => {}
    }
    out.join(" ")
}

/// The hint under Variables (comma-separated names, used as `{name}` in base URLs).
pub const VARS_HINT: &str = "Not secret. Shown in the UI and given to the agent.";
/// The refusal of notes longer than [`MAX_NOTES`].
pub const NOTES_LIMIT: &str = "Notes are limited to 32 KiB.";

/// The hint under an auth field's name (`token`, `value`): the box is a label for the key, and
/// the key is entered elsewhere (form fix: a key was pasted into "Token field").
pub fn field_hint(example: &str) -> String {
    format!("A label for the key, like {example}. The key itself is entered when you add a connection.")
}
/// The hint under the Header row (the header's name; its value is the key, entered later).
pub const HEADER_HINT: &str = "The header's name, like X-API-Key. Its value is the key, entered when you add a connection.";
/// The hint under the Query parameter row.
pub const PARAM_HINT: &str = "The parameter's name, like api_key. Its value is the key, entered when you add a connection.";
/// The start of every refusal of a name box that was emptied because it held a key
/// ([`ferrum_vault::model::key_in_name_box`]).
pub const KEY_IN_NAME_BOX: &str = "That looks like a key.";
/// The refusal of a fixed header whose value looks like a key (the view empties the row).
pub const KEY_IN_FIXED_HEADER: &str =
    "That looks like a key. A fixed header is not secret. Use Auth: Header, or an extra secret header, and enter the key when you add a connection.";
/// (what the box is, a name it could hold) for [`key_in_name_box`].
const NAME_BOX: (&str, &str) = ("the template's name", "orders");
const ENV_BOX: (&str, &str) = ("the environment's name", "stage");
const EXTRA_BOX: (&str, &str) = ("a header and a field name", "X-Org-Key: org_key");
const VARS_BOX: (&str, &str) = ("a list of variable names", "region");
const AGENT_HEADERS_BOX: (&str, &str) = ("a list of header names", "X-Request-Id");

/// The row of the template's OpenAPI document and its buttons.
pub const DOC_ROW: &str = "openapi";
/// The line of the OpenAPI row while a document is read.
pub const DOC_READING: &str = "Reading the OpenAPI document...";
/// Save while a document is read.
pub const DOC_WAIT: &str = "Wait until the OpenAPI document is read, then save.";
/// Save before the CA file's digest is shown.
pub const CA_WAIT: &str = "Wait until the CA file's digest is shown, then save.";
/// Save with a CA file that cannot be read.
pub const CA_UNREADABLE: &str = "The CA file cannot be read. Check it and save again.";

/// What the form shows of the CA file.
#[derive(Clone, Debug, PartialEq)]
pub enum CaShown {
    /// The read is running (on a thread of its own).
    Reading,
    /// SHA-256 (hex) of the file as it was read.
    Digest(String),
    Unreadable,
}

/// "SHA-256 <first 16 hex digits>".
fn short(digest: &str) -> String {
    format!("SHA-256 {}", digest.get(..16).unwrap_or(digest))
}

/// `source` as the row shows it: a URL without user name, password or fragment; a file
/// by its name only. No file is looked at. Control characters are shown as `?`.
pub fn source_shown(source: &str) -> String {
    let lower = source.get(..8).unwrap_or(source).to_ascii_lowercase();
    let shown = if lower.starts_with("https://") || lower.starts_with("http://") {
        let at = source.find("://").map_or(0, |i| i + 3);
        let (scheme, rest) = source.split_at(at);
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let (authority, tail) = rest.split_at(end);
        let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        let tail = tail.split_once('#').map_or(tail, |(t, _)| t);
        format!("{scheme}{host}{tail}")
    } else {
        let name = source.rsplit(['/', '\\']).next().unwrap_or(source);
        name.to_string()
    };
    shown.chars().map(|c| if c.is_control() { '?' } else { c }).collect()
}

/// A stored source shown whole (a Refresh asks with it): control, bidi and zero-width
/// characters written as `\u{..}`, so no part of the path hides or reorders another.
pub fn source_whole(source: &str) -> String {
    let hidden = |c: char| c.is_control() || matches!(c as u32, 0xAD | 0x61C | 0x180E | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x206F | 0xFEFF | 0xFFF9..=0xFFFB);
    let mut o = String::with_capacity(source.len());
    for c in source.chars() {
        if hidden(c) {
            o.push_str(&format!("\\u{{{:x}}}", c as u32));
        } else {
            o.push(c);
        }
    }
    o
}

/// The OpenAPI row's value: "none", or "<file name or URL> · 212 operations · fetched 2026-12-01".
pub fn doc_text(doc: Option<&OpenApiRef>) -> String {
    let Some(d) = doc else { return "none".into() };
    let mut parts = vec![source_shown(&d.source)];
    if let Some(n) = d.operations {
        parts.push(if n == 1 { "1 operation".into() } else { format!("{n} operations") });
    }
    if let Some(f) = &d.fetched {
        parts.push(format!("fetched {}", f.get(..10).unwrap_or(f)));
    }
    parts.retain(|p| !p.is_empty());
    parts.join(" \u{b7} ")
}

/// An open template form.
#[derive(Clone, Debug)]
pub struct TemplateForm {
    pub draft: Template,
    /// The name of the template being edited; none for a new one.
    pub original: Option<String>,
    /// The refusal shown: (field id, message).
    pub error: Option<(String, String)>,
    /// The More rows are shown.
    pub more: bool,
    /// Goes up by one with every change.
    pub rev: u64,
    /// Save was sent and has not answered yet.
    pub saving: bool,
    /// The field to focus when the form opens (`notes` for Open API Notes).
    pub focus: Option<String>,
    /// The CA file's digest as the form shows it: (the path it was read for, what the read
    /// gave). Read off the UI thread ([`read_ca`]) when the form opens and when the path
    /// changes; Save sends the digest shown as `ca_seen`.
    pub ca: Option<(String, CaShown)>,
    /// The sealed digest of the CA file (short form, or "none") when the file on disk no
    /// longer matches it (the snapshot's drift row of this template's CA file).
    pub ca_sealed: Option<String>,
    /// An OpenAPI document is being read for this template (Save waits for it).
    pub doc_busy: bool,
    /// The `cut` sentence of the last attach of this template's document.
    pub doc_cut: Option<String>,
    /// The vault is locked (the last snapshot): the security rows say a change needs it
    /// unlocked ([`LOCKED_HINT`]).
    pub locked: bool,
    /// Per path rule of the draft: its method was chosen (by the user here, or it came with
    /// the template). A rule added here keeps following its decision until then: `GET` while
    /// it allows, `*` once it asks or blocks.
    rule_method_chosen: Vec<bool>,
    /// This form among the forms opened in this process (a dialog answers only its own).
    id: u64,
    /// The draft as the form opened ([`changed`](Self::changed)).
    base: Template,
}

/// The id of the next form.
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

impl Default for TemplateForm {
    fn default() -> Self {
        TemplateForm::new()
    }
}

/// A model message as a sentence: its first letter capitalised, a full stop at the end.
fn sentence(m: &str) -> String {
    let mut c = m.chars();
    let mut s: String = c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default();
    if !s.ends_with(['.', '?', '!']) {
        s.push('.');
    }
    s
}

fn text(v: &Value) -> Result<String, String> {
    match v {
        Value::String(s) => Ok(s.clone()),
        Value::Number(n) => Ok(n.to_string()),
        Value::Bool(b) => Ok(b.to_string()),
        Value::Null => Ok(String::new()),
        _ => Err("Expected text.".into()),
    }
}

fn flag(v: &Value) -> Result<bool, String> {
    match v {
        Value::Bool(b) => Ok(*b),
        Value::String(s) if s == "true" => Ok(true),
        Value::String(s) if s == "false" => Ok(false),
        _ => Err("Expected on or off.".into()),
    }
}

/// The budget field's hint: what happens past it.
pub const BUDGET_HINT: &str = "Agents' calls with this key in any 24 hours. Past it, each call waits for you: Stop, or Allow More. Empty: no limit.";

/// A whole number, or empty for none.
fn optional_number(v: &Value) -> Result<Option<u32>, String> {
    match v {
        Value::Null => Ok(None),
        Value::String(s) if s.trim().is_empty() => Ok(None),
        _ => number(v).map(Some),
    }
}

fn number(v: &Value) -> Result<u32, String> {
    let n = match v {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.trim().parse::<u64>().ok(),
        _ => None,
    };
    n.and_then(|n| u32::try_from(n).ok()).ok_or_else(|| "Type a whole number.".into())
}

/// A comma list (`agent_headers`, `vars`): trimmed, empty items dropped.
fn comma_list(v: &Value) -> Result<Vec<String>, String> {
    Ok(text(v)?.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect())
}

/// Empty text is none.
fn optional(v: &Value) -> Result<Option<String>, String> {
    let s = text(v)?.trim().to_string();
    Ok((!s.is_empty()).then_some(s))
}

fn reads_word(r: Reads) -> &'static str {
    match r {
        Reads::Ask => "ask",
        Reads::Allow => "allow",
    }
}

fn scheme_word(a: &Auth) -> &'static str {
    match a {
        Auth::Bearer { .. } => "bearer",
        Auth::Basic { .. } => "basic",
        Auth::Header { .. } => "header",
        Auth::Query { .. } => "query",
        Auth::None => "none",
    }
}

/// The scheme's default field names.
fn scheme(word: &str) -> Option<Auth> {
    Some(match word {
        "bearer" => Auth::Bearer { token: "token".into() },
        "basic" => Auth::Basic { username: "username".into(), password: "password".into(), username_is_secret: true },
        "header" => Auth::Header { header: "X-API-Key".into(), prefix: None, value: "value".into() },
        "query" => Auth::Query { param: "api_key".into(), value: "value".into() },
        "none" => Auth::None,
        _ => return None,
    })
}

/// The name box `field` (`auth.token`, `auth.header`...) of `a`, if its scheme has it.
fn auth_slot<'a>(a: &'a mut Auth, field: &str) -> Option<&'a mut String> {
    match (a, field) {
        (Auth::Bearer { token }, "auth.token") => Some(token),
        (Auth::Basic { username, .. }, "auth.username") => Some(username),
        (Auth::Basic { password, .. }, "auth.password") => Some(password),
        (Auth::Header { header, .. }, "auth.header") => Some(header),
        (Auth::Header { value, .. } | Auth::Query { value, .. }, "auth.value") => Some(value),
        (Auth::Query { param, .. }, "auth.param") => Some(param),
        _ => None,
    }
}

/// Empty `slot` when its text looks like a key (true).
fn empty_if_key(slot: &mut String, max: usize, alphabet: fn(u8) -> bool) -> bool {
    let key = looks_like_a_key(slot, max, alphabet);
    if key {
        slot.clear();
    }
    key
}

/// Drop the items of `list` that look like keys and were not in `base` (true: one did).
fn drop_keys(list: &mut Vec<String>, base: &[String], max: usize, alphabet: fn(u8) -> bool) -> bool {
    let n = list.len();
    list.retain(|s| base.contains(s) || !looks_like_a_key(s, max, alphabet));
    list.len() != n
}

/// A template that passes `Template::validate`, to check one part of a draft alone.
fn sample() -> Template {
    let mut t = TemplateForm::new().draft;
    t.name = "sample".into();
    t.base_url = "https://sample.example".into();
    t.has_projects = false;
    t.environments = vec![Environment::new("e")];
    t.auth = Auth::None;
    t
}

/// [`sample`] with `part` of the draft put in, validated.
fn alone(part: impl FnOnce(&mut Template)) -> Result<(), ModelError> {
    let mut t = sample();
    part(&mut t);
    t.validate()
}

fn refuse<T>(field: impl Into<String>, m: impl AsRef<str>) -> Result<T, (String, String)> {
    Err((field.into(), sentence(m.as_ref())))
}

/// `base_url` with sample values for its placeholders (`project` → `p`, `env` → `env`, each
/// variable → `v`), checked with the engine's rule.
fn check_url(t: &Template, url: &str, env: &str) -> Result<(), String> {
    let vars: BTreeMap<String, String> = t.vars.iter().map(|v| (v.clone(), "v".to_string())).collect();
    let project = t.has_projects.then_some("p");
    let full = substitute(url, project, env, &vars).map_err(|e| e.reason().to_string())?;
    match parse_base(&full, t.allow_http) {
        // a key in the host or the path would be written where agents can read it: the quick
        // form's own rule (`check_quick_address`), only its two key sentences
        Ok(_) => match ferrum_vault::model::check_quick_address(&full, t.allow_http) {
            Err(e) if e == ferrum_vault::model::KEY_SHAPED || e == ferrum_vault::model::ADDRESS_PATH_KEY => Err(e),
            _ => Ok(()),
        },
        Err(e) if e.reason().contains("plain http") => {
            Err("The base URL must start with https://; plain http is allowed only for localhost or a loopback address, or with Allow plain HTTP under More".into())
        }
        Err(e) => Err(e.reason().to_string()),
    }
}

impl TemplateForm {
    /// A new template: Bearer `token`, no environment, GET, HEAD, POST, PUT and PATCH on and
    /// DELETE off, limits 5 / 4 / 30, no test request, projects on.
    pub fn new() -> TemplateForm {
        let draft = Template {
            name: String::new(),
            description: String::new(),
            base_url: String::new(),
            has_projects: true,
            environments: Vec::new(),
            auth: Auth::Bearer { token: "token".into() },
            extra_secret_headers: Vec::new(),
            methods: ["GET", "HEAD", "POST", "PUT", "PATCH"].iter().map(|s| s.to_string()).collect(),
            read_posts: Vec::new(),
            fixed_headers: BTreeMap::new(),
            agent_headers: Vec::new(),
            test: None,
            limits: Limits::default(),
            notes: String::new(),
            proposed: None,
            openapi: None,
            allow_http: false,
            allow_encoded_slash: false,
            ca_file: None,
            log_bodies: false,
            log_query_values: false,
            allow_in_routines: false,
            vars: Vec::new(),
            path_rules: Vec::new(),
            extra: Map::new(),
        };
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        TemplateForm { base: draft.clone(), draft, original: None, error: None, more: false, rev: 0, saving: false, focus: None, ca: None, ca_sealed: None, doc_busy: false, doc_cut: None, locked: false, rule_method_chosen: Vec::new(), id }
    }

    /// Edit `t` (members this Ferrum does not know are kept). Its name is read-only: Rename...
    /// renames.
    pub fn edit(t: &Template) -> TemplateForm {
        TemplateForm { draft: t.clone(), base: t.clone(), original: Some(t.name.clone()), rule_method_chosen: vec![true; t.path_rules.len()], ..TemplateForm::new() }
    }

    /// This form among the forms opened in this process.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// The draft differs from the template the form opened with.
    pub fn changed(&self) -> bool {
        self.draft != self.base
    }

    /// The rows's order; the rows of More only when `more`. With the
    /// vault [`locked`](Self::locked) each security row's hint ends with [`LOCKED_HINT`].
    pub fn rows(&self) -> Vec<FormRow> {
        let mut v = self.rows_unlocked();
        if self.locked {
            for r in v.iter_mut().filter(|r| !r.read_only && security_row(&r.id)) {
                r.hint = match r.hint.as_str() {
                    "" => LOCKED_HINT.to_string(),
                    h if h.ends_with('.') => format!("{h} {LOCKED_HINT}"),
                    h => format!("{h}. {LOCKED_HINT}"),
                };
            }
        }
        v
    }

    fn rows_unlocked(&self) -> Vec<FormRow> {
        let t = &self.draft;
        let b = |v: bool| v.to_string();
        let mut v = Vec::new();
        let mut name = row("name", "Name", FieldKind::Text, &t.name, "a-z, 0-9 and -, starting with a letter", 0);
        name.read_only = self.original.is_some();
        v.push(name);
        v.push(row("description", "Description", FieldKind::Text, &t.description, "One line, shown to the agent", 0));
        v.push(row("base_url", "Base URL", FieldKind::Text, &t.base_url, "https://{env}.api.example.com/v1", 0));
        v.push(row("has_projects", "Has projects", FieldKind::Switch, b(t.has_projects), "Off: instances are template/environment", 0));
        let n = t.environments.len();
        for (i, e) in t.environments.iter().enumerate() {
            v.push(row(format!("env.{i}.name"), "Environment", FieldKind::Text, &e.name, "", 1));
            v.push(row(format!("env.{i}.protected"), "Protected", FieldKind::Check, b(e.protected), "", 2));
            v.push(row(format!("env.{i}.reads"), "Reads", pick(&["ask", "allow"]), reads_word(e.reads), "Ask, or allow without asking", 2));
            v.push(row(format!("env.{i}.base_url"), "Base URL override", FieldKind::Text, e.base_url.clone().unwrap_or_default(), "Empty: the template's", 2));
            let mut up = row(format!("env.{i}.up"), "Move Up", FieldKind::Button, "", "", 2);
            up.read_only = i == 0;
            v.push(up);
            let mut down = row(format!("env.{i}.down"), "Move Down", FieldKind::Button, "", "", 2);
            down.read_only = i + 1 == n;
            v.push(down);
            v.push(row(format!("env.{i}.remove"), "Remove", FieldKind::Button, "", "", 2));
        }
        let mut add = row("env.add", "Add environment", FieldKind::Text, "", "a-z, 0-9 and -, like stage or prod", 0);
        add.read_only = n >= MAX_ENVIRONMENTS;
        v.push(add);
        // the key's path rules: per rule its method, pattern, decision and Remove; then the row
        // that adds one, with what the list means under it
        for (i, r) in t.path_rules.iter().enumerate() {
            v.push(row(format!("path_rules.{i}.method"), "Method", pick(&RULE_METHODS), &r.method, "", 1));
            v.push(row(format!("path_rules.{i}.path"), "Path", FieldKind::Text, &r.path, &rule_warnings(&t.path_rules, i), 1));
            v.push(row(format!("path_rules.{i}.then"), "Decision", pick(&RULE_DECISIONS), decision_word(&r.then), "", 1));
            v.push(row(format!("path_rules.{i}.remove"), "Remove", FieldKind::Button, "", "", 1));
        }
        let meaning = if t.path_rules.is_empty() { NO_RULES } else { WITH_RULES };
        let mut add = row(RULES_ADD, "Add rule", FieldKind::Text, "", &format!("{meaning} {RULE_EXAMPLE}"), 0);
        add.read_only = t.path_rules.len() >= MAX_RULES;
        v.push(add);
        v.push(row("auth.scheme", "Auth", pick(&SCHEMES), scheme_word(&t.auth), "", 0));
        match &t.auth {
            Auth::Bearer { token } => v.push(row("auth.token", "Token field name", FieldKind::Text, token, &field_hint("token"), 1)),
            Auth::Basic { username, password, username_is_secret } => {
                v.push(row("auth.username", "User name field name", FieldKind::Text, username, &field_hint("username"), 1));
                v.push(row("auth.password", "Password field name", FieldKind::Text, password, &field_hint("password"), 1));
                v.push(row("auth.username_is_secret", "User name is secret", FieldKind::Check, b(*username_is_secret), "", 1));
            }
            Auth::Header { header, prefix, value } => {
                v.push(row("auth.header", "Header", FieldKind::Text, header, HEADER_HINT, 1));
                v.push(row("auth.prefix", "Prefix", FieldKind::Text, prefix.clone().unwrap_or_default(), "Text before the value, like Token", 1));
                v.push(row("auth.value", "Value field name", FieldKind::Text, value, &field_hint("value"), 1));
            }
            Auth::Query { param, value } => {
                v.push(row("auth.param", "Query parameter", FieldKind::Text, param, PARAM_HINT, 1));
                v.push(row("auth.value", "Value field name", FieldKind::Text, value, &field_hint("value"), 1));
            }
            Auth::None => {}
        }
        for m in METHODS {
            v.push(row(format!("methods.{m}"), m, FieldKind::Check, b(t.methods.iter().any(|x| x == m)), "", 0));
        }
        let method = t.test.as_ref().map_or("none", |r| r.method.as_str());
        v.push(row("test.method", "Test request", pick(&TEST_METHODS), method, "", 0));
        if let Some(r) = &t.test {
            v.push(row("test.path", "Test path", FieldKind::Text, &r.path, "/health", 1));
            v.push(row("test.expect", "Expected statuses", FieldKind::Text, &r.expect, "200-299", 1));
        }
        let l = &t.limits;
        v.push(row("limits.per_second", "Requests per second", FieldKind::Number, l.per_second.to_string(), "1-100", 0));
        v.push(row("limits.concurrent", "Requests at once", FieldKind::Number, l.concurrent.to_string(), "1-8", 0));
        v.push(row("limits.timeout_secs", "Timeout (seconds)", FieldKind::Number, l.timeout_secs.to_string(), "1-120", 0));
        v.push(row("limits.per_day", "Calls per 24 hours", FieldKind::Number, l.per_day.map_or(String::new(), |n| n.to_string()), BUDGET_HINT, 0));
        v.push(row("notes", "Notes for the agent", FieldKind::MultiLine, &t.notes, "At most 32 KiB", 0));
        // the template's OpenAPI document: only a saved template has one
        if self.original.is_some() {
            let hint = if self.doc_busy { DOC_READING.to_string() } else { self.doc_cut.clone().unwrap_or_default() };
            let mut doc = row(DOC_ROW, "OpenAPI document", FieldKind::Text, doc_text(t.openapi.as_ref()), "", 0);
            doc.hint = hint;
            doc.read_only = true;
            v.push(doc);
            // (a read in progress does not disable them: the focus stays where it is; a
            // second attach is refused while one runs, see `attach`)
            let none = t.openapi.is_none();
            for (id, label, off) in [("openapi.file", "Choose File...", false), ("openapi.url", "From URL...", false), ("openapi.refresh", "Refresh", none), ("openapi.remove", "Remove", none)] {
                let mut b = row(id, label, FieldKind::Button, "", "", 0);
                b.read_only = off;
                v.push(b);
            }
        }
        v.push(row("more", "More", FieldKind::Switch, b(self.more), "", 0));
        if !self.more {
            return v;
        }
        for (name, value) in &t.fixed_headers {
            v.push(row(format!("fixed_headers.{name}.remove"), "Remove", FieldKind::Button, format!("{name}: {value}"), "", 1));
        }
        v.push(row("fixed_headers.add", "Add fixed header", FieldKind::Text, "", "Name: value (not a secret)", 0));
        v.push(row("agent_headers", "Headers the agent may set", FieldKind::Text, t.agent_headers.join(", "), "Comma-separated", 0));
        for (i, h) in t.extra_secret_headers.iter().enumerate() {
            v.push(row(format!("extra_secret_headers.{i}.remove"), "Remove", FieldKind::Button, format!("{}: {}", h.header, h.field), "", 1));
        }
        let mut extra = row("extra_secret_headers.add", "Add secret header", FieldKind::Text, "", "Header: field name", 0);
        extra.read_only = t.extra_secret_headers.len() >= MAX_EXTRA_SECRET_HEADERS;
        v.push(extra);
        v.push(row("read_posts", "POST paths that only read", FieldKind::MultiLine, t.read_posts.join("\n"), "One per line, like /api/*/search", 0));
        v.push(row("vars", "Variables", FieldKind::Text, t.vars.join(", "), VARS_HINT, 0));
        v.push(row("allow_http", "Allow plain HTTP", FieldKind::Switch, b(t.allow_http), HTTP_DETAIL, 0));
        v.push(row("allow_encoded_slash", "Allow encoded slashes in paths", FieldKind::Switch, b(t.allow_encoded_slash), "", 0));
        v.push(row("ca_file", "Extra CA certificate file", FieldKind::Text, t.ca_file.clone().unwrap_or_default(), &self.ca_text(), 0));
        v.push(row("log_bodies", "Log request and response bodies", FieldKind::Switch, b(t.log_bodies), "", 0));
        v.push(row("log_query_values", "Log query values", FieldKind::Switch, b(t.log_query_values), "", 0));
        v.push(row("allow_in_routines", "Allow in routines", FieldKind::Switch, b(t.allow_in_routines), "", 0));
        v
    }

    /// The CA row's line under the path: the digest of the file as it is now (short form),
    /// and, when the file no longer matches the sealed digest, that digest and so plainly.
    fn ca_text(&self) -> String {
        let Some(path) = &self.draft.ca_file else { return String::new() };
        let mut out = match &self.ca {
            Some((p, shown)) if p == path => match shown {
                CaShown::Reading => "Reading the file...".to_string(),
                CaShown::Digest(d) => short(d),
                CaShown::Unreadable => "The file cannot be read.".to_string(),
            },
            _ => "Reading the file...".to_string(),
        };
        if let Some(sealed) = &self.ca_sealed {
            out.push_str(&format!(" The file on disk no longer matches the sealed digest (sealed: {sealed})."));
        }
        out
    }

    /// Follow the service's snapshot: the template's OpenAPI reference (only Attach and Remove
    /// change it, never this form's Save) and the CA file's sealed digest when the file on
    /// disk no longer matches it.
    pub fn sync_snapshot(&mut self, snap: &Snapshot) {
        self.locked = matches!(snap.vault, VaultState::Locked);
        let Some(name) = self.original.clone() else { return };
        if let Some(t) = snap.connections.template(&name) {
            self.draft.openapi = t.openapi.clone();
            self.base.openapi = t.openapi.clone();
        }
        let what = format!("{name}: CA file content");
        self.ca_sealed = snap.drift.iter().find(|d| d.what == what).and_then(|d| {
            let path = self.draft.ca_file.as_deref()?;
            match d.was.rsplit_once(' ') {
                Some((p, h)) if p == path && h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()) => Some(short(h)),
                Some((p, _)) if p == path => Some("none".into()),
                _ if d.was == ferrum_vault::seal::NONE => Some("none".into()),
                _ => None,
            }
        });
    }

    /// Change one field (ids as [`rows`](Self::rows) gives them; `env.add`,
    /// `fixed_headers.add` and `extra_secret_headers.add` take the new item). A refusal is a
    /// sentence; the draft is then unchanged.
    pub fn set(&mut self, field: &str, value: &Value) -> Result<(), String> {
        self.apply(field, value)?;
        self.rev += 1;
        if self.error.as_ref().is_some_and(|(f, _)| f == field) {
            self.error = None;
        }
        Ok(())
    }

    fn apply(&mut self, field: &str, value: &Value) -> Result<(), String> {
        let editing = self.original.is_some();
        let t = &mut self.draft;
        match field {
            "name" if editing => return Err(RENAME.into()),
            "name" => t.name = text(value)?.trim().to_string(),
            "description" => t.description = text(value)?,
            "base_url" => t.base_url = text(value)?.trim().to_string(),
            "has_projects" => t.has_projects = flag(value)?,
            "env.add" => {
                let name = text(value)?.trim().to_string();
                if let Err(e) = check_environment_name(&name) {
                    // (the row's text is in the view's control only: `form_view` empties it)
                    return Err(if looks_like_a_key(&name, 32, env_name_byte) { key_in_name_box(ENV_BOX.0, ENV_BOX.1) } else { sentence(&e.0) });
                }
                if t.environment(&name).is_some() {
                    return Err("This environment is listed already.".into());
                }
                if t.environments.len() >= MAX_ENVIRONMENTS {
                    return Err(format!("At most {MAX_ENVIRONMENTS} environments."));
                }
                t.environments.push(Environment::new(&name));
            }
            "path_rules.add" => {
                let rule = PathRule::new("GET", text(value)?.trim(), Then::Allow);
                path_rules::check_rule(&rule).map_err(|e| sentence(&e))?;
                if t.path_rules.len() >= MAX_RULES {
                    return Err(format!("At most {MAX_RULES} path rules."));
                }
                if t.path_rules.contains(&rule) {
                    return Err("This rule is listed already.".into());
                }
                t.path_rules.push(rule);
                self.rule_method_chosen.push(false);
            }
            "auth.scheme" => {
                let w = text(value)?;
                let a = scheme(&w).ok_or("That is not an auth scheme.")?;
                if scheme_word(&t.auth) != w {
                    t.auth = a;
                }
            }
            "auth.token" | "auth.username" | "auth.password" | "auth.username_is_secret" | "auth.header" | "auth.prefix" | "auth.value" | "auth.param" => {
                let scheme = scheme_word(&t.auth);
                match (&mut t.auth, field) {
                    (Auth::Basic { username_is_secret, .. }, "auth.username_is_secret") => {
                        *username_is_secret = flag(value)?;
                        return Ok(());
                    }
                    (Auth::Header { prefix, .. }, "auth.prefix") => {
                        // the prefix keeps its spaces ("Token ")
                        let p = text(value)?;
                        *prefix = (!p.is_empty()).then_some(p);
                        return Ok(());
                    }
                    _ => {}
                }
                let slot = auth_slot(&mut t.auth, field).ok_or_else(|| format!("The {scheme} scheme has no {field}."))?;
                *slot = text(value)?.trim().to_string();
            }
            "test.method" => {
                let m = text(value)?;
                match m.as_str() {
                    "none" => t.test = None,
                    "GET" | "HEAD" => match &mut t.test {
                        Some(r) => r.method = m,
                        None => t.test = Some(TestRequest { method: m, path: "/".into(), expect: "200-299".into() }),
                    },
                    _ => return Err("The test request's method is GET or HEAD.".into()),
                }
            }
            "test.path" | "test.expect" => {
                let r = t.test.as_mut().ok_or("Choose the test request's method first.")?;
                let s = text(value)?.trim().to_string();
                if field == "test.path" {
                    r.path = s;
                } else {
                    r.expect = s;
                }
            }
            "limits.per_second" => t.limits.per_second = number(value)?,
            "limits.concurrent" => t.limits.concurrent = number(value)?,
            "limits.timeout_secs" => t.limits.timeout_secs = number(value)?,
            "limits.per_day" => t.limits.per_day = optional_number(value)?,
            "notes" => {
                let s = text(value)?;
                if s.len() > MAX_NOTES {
                    return Err(NOTES_LIMIT.into());
                }
                t.notes = s;
            }
            "more" => self.more = flag(value)?,
            "fixed_headers.add" => {
                let s = text(value)?;
                let (name, v) = s.split_once(':').ok_or("Type the header as Name: value.")?;
                let (name, v) = (name.trim().to_string(), v.trim().to_string());
                // a fixed header is plain text in connections.json and on its row
                if v.split_whitespace().any(looks_like_key) {
                    return Err(KEY_IN_FIXED_HEADER.into());
                }
                alone(|p| {
                    p.fixed_headers.insert(name.clone(), v.clone());
                })
                .map_err(|e| sentence(&e.0))?;
                t.fixed_headers.insert(name, v);
            }
            "agent_headers" => t.agent_headers = comma_list(value)?,
            "extra_secret_headers.add" => {
                let s = text(value)?;
                let (header, f) = s.split_once(':').ok_or("Type the header as Header: field name.")?;
                let h = ExtraSecretHeader { header: header.trim().to_string(), field: f.trim().to_string() };
                if t.extra_secret_headers.len() >= MAX_EXTRA_SECRET_HEADERS {
                    return Err(format!("At most {MAX_EXTRA_SECRET_HEADERS} extra secret headers."));
                }
                alone(|p| p.extra_secret_headers = vec![h.clone()]).map_err(|e| {
                    // (as `env.add`: the view empties its control)
                    let key = looks_like_a_key(&h.header, 64, header_name_byte) || looks_like_a_key(&h.field, 32, field_name_byte);
                    if key { key_in_name_box(EXTRA_BOX.0, EXTRA_BOX.1) } else { sentence(&e.0) }
                })?;
                t.extra_secret_headers.push(h);
            }
            "read_posts" => t.read_posts = text(value)?.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect(),
            "vars" => t.vars = comma_list(value)?,
            "allow_http" => t.allow_http = flag(value)?,
            "allow_encoded_slash" => t.allow_encoded_slash = flag(value)?,
            "ca_file" => t.ca_file = optional(value)?,
            "log_bodies" => t.log_bodies = flag(value)?,
            "log_query_values" => t.log_query_values = flag(value)?,
            "allow_in_routines" => t.allow_in_routines = flag(value)?,
            _ => return self.apply_indexed(field, value),
        }
        Ok(())
    }

    /// `env.<i>.*`, `methods.<M>`, `fixed_headers.<name>.remove`,
    /// `extra_secret_headers.<i>.remove`.
    fn apply_indexed(&mut self, field: &str, value: &Value) -> Result<(), String> {
        let unknown = || format!("The form has no field {field}.");
        let t = &mut self.draft;
        if let Some(m) = field.strip_prefix("methods.") {
            let m = METHODS.into_iter().find(|x| *x == m).ok_or_else(unknown)?;
            let on = flag(value)?;
            let mut set: BTreeSet<&str> = t.methods.iter().map(String::as_str).collect();
            if on {
                set.insert(m);
            } else {
                set.remove(m);
            }
            t.methods = METHODS.iter().filter(|x| set.contains(*x)).map(|x| x.to_string()).collect();
            return Ok(());
        }
        if let Some(name) = field.strip_prefix("fixed_headers.").and_then(|r| r.strip_suffix(".remove")) {
            return t.fixed_headers.remove(name).map(drop).ok_or_else(unknown);
        }
        if let Some(i) = field.strip_prefix("extra_secret_headers.").and_then(|r| r.strip_suffix(".remove")) {
            let i = i.parse::<usize>().ok().filter(|i| *i < t.extra_secret_headers.len()).ok_or_else(unknown)?;
            t.extra_secret_headers.remove(i);
            return Ok(());
        }
        if let Some((i, what)) = field.strip_prefix("path_rules.").and_then(|r| r.split_once('.')) {
            let i = i.parse::<usize>().ok().filter(|i| *i < t.path_rules.len()).ok_or_else(unknown)?;
            self.rule_method_chosen.resize(t.path_rules.len(), true);
            let r = &mut t.path_rules[i];
            match what {
                "path" => r.path = text(value)?.trim().to_string(),
                "method" => {
                    let m = text(value)?;
                    r.method = RULE_METHODS.into_iter().find(|x| *x == m).ok_or("That is not a method a rule can name.")?.to_string();
                    self.rule_method_chosen[i] = true;
                }
                "then" => {
                    r.then = match text(value)?.as_str() {
                        "allow" => Then::Allow,
                        "ask" => Then::Ask,
                        "block" => Then::Block,
                        _ => return Err("A rule allows, asks or blocks.".into()),
                    };
                    // a method nobody chose follows the decision: an ask or a block is for
                    // every method, an allow for GET only (never wider than it was added)
                    if !self.rule_method_chosen[i] {
                        r.method = if r.then == Then::Allow { "GET" } else { "*" }.to_string();
                    }
                }
                "remove" => {
                    t.path_rules.remove(i);
                    self.rule_method_chosen.remove(i);
                }
                _ => return Err(unknown()),
            }
            return Ok(());
        }
        let (i, what) = field.strip_prefix("env.").and_then(|r| r.split_once('.')).ok_or_else(unknown)?;
        let i = i.parse::<usize>().ok().filter(|i| *i < t.environments.len()).ok_or_else(unknown)?;
        match what {
            "up" | "down" | "remove" => {
                match what {
                    "up" if i > 0 => t.environments.swap(i, i - 1),
                    "down" if i + 1 < t.environments.len() => t.environments.swap(i, i + 1),
                    "remove" => drop(t.environments.remove(i)),
                    _ => {}
                }
                return Ok(());
            }
            _ => {}
        }
        let e = &mut t.environments[i];
        match what {
            "name" => e.name = text(value)?.trim().to_string(),
            "protected" => e.protected = flag(value)?,
            "reads" => {
                e.reads = match text(value)?.as_str() {
                    "ask" => Reads::Ask,
                    "allow" => Reads::Allow,
                    _ => return Err("Reads are ask or allow.".into()),
                }
            }
            "base_url" => e.base_url = optional(value)?,
            _ => return Err(unknown()),
        }
        Ok(())
    }

    /// The template to save, or the first refusal as (field id, message):
    /// `Template::validate`, plus a unique name (unless editing it), at least one
    /// environment, a base URL that passes the engine's rule with sample values, and no
    /// environment removed that instances use.
    pub fn validate(&self, snap: &Snapshot) -> Result<Template, (String, String)> {
        let t = &self.draft;
        let c = &snap.connections;
        check_template_name(&t.name).or_else(|e| refuse("name", e.0))?;
        if self.original.as_deref() != Some(t.name.as_str()) && c.template(&t.name).is_some() {
            return refuse("name", "A template with this name exists");
        }
        alone(|p| p.description = t.description.clone()).or_else(|e| refuse("description", e.0))?;
        alone(|p| p.vars = t.vars.clone()).or_else(|e| refuse("vars", e.0))?;
        if t.base_url.is_empty() {
            return refuse("base_url", "Type the base URL, like https://api.example.com");
        }
        let first = t.environments.first().map_or("e", |e| e.name.as_str());
        check_url(t, &t.base_url, first).or_else(|m| refuse("base_url", m))?;
        alone(|p| {
            p.vars = t.vars.clone();
            p.has_projects = t.has_projects;
            p.base_url = t.base_url.clone();
        })
        .or_else(|e| refuse("base_url", e.0))?;
        if t.environments.is_empty() {
            return refuse("env.add", NO_ENVIRONMENT);
        }
        if t.environments.len() > MAX_ENVIRONMENTS {
            return refuse("env.add", format!("At most {MAX_ENVIRONMENTS} environments"));
        }
        for (i, e) in t.environments.iter().enumerate() {
            check_environment_name(&e.name).or_else(|x| refuse(format!("env.{i}.name"), x.0))?;
            if t.environments[..i].iter().any(|o| o.name == e.name) {
                return refuse(format!("env.{i}.name"), "This environment is listed twice");
            }
            if let Some(u) = &e.base_url {
                check_url(t, u, &e.name).or_else(|m| refuse(format!("env.{i}.base_url"), m))?;
            }
        }
        if let Some(name) = &self.original {
            let envs = c.template(name).map(|o| o.environments.clone()).unwrap_or_default();
            for gone in envs.iter().filter(|e| t.environment(&e.name).is_none()) {
                let n = c.instances_of(name).filter(|i| i.environment == gone.name).count();
                match n {
                    0 => {}
                    1 => return refuse("env.add", format!("1 instance uses {}. Delete it first.", gone.name)),
                    n => return refuse("env.add", format!("{n} instances use {}. Delete them first.", gone.name)),
                }
            }
        }
        for (i, r) in t.path_rules.iter().enumerate() {
            path_rules::check_rule(r).or_else(|e| refuse(format!("path_rules.{i}.path"), e))?;
        }
        path_rules::check_rules(&t.path_rules).or_else(|e| refuse(RULES_ADD, e))?;
        self.check_auth()?;
        if let Some(r) = &t.test {
            // the path with the default statuses, then the statuses
            let path = TestRequest { method: r.method.clone(), path: r.path.clone(), expect: "200-299".into() };
            alone(|p| p.test = Some(path)).or_else(|e| refuse("test.path", e.0))?;
            alone(|p| p.test = Some(r.clone())).or_else(|e| refuse("test.expect", e.0))?;
        }
        let l = t.limits;
        alone(|p| p.limits.per_second = l.per_second).or_else(|e| refuse("limits.per_second", e.0))?;
        alone(|p| p.limits.concurrent = l.concurrent).or_else(|e| refuse("limits.concurrent", e.0))?;
        alone(|p| p.limits.timeout_secs = l.timeout_secs).or_else(|e| refuse("limits.timeout_secs", e.0))?;
        alone(|p| p.limits.per_day = l.per_day).or_else(|e| refuse("limits.per_day", e.0))?;
        alone(|p| p.notes = t.notes.clone()).or_else(|e| refuse("notes", e.0))?;
        alone(|p| p.fixed_headers = t.fixed_headers.clone()).or_else(|e| refuse("fixed_headers.add", e.0))?;
        alone(|p| p.agent_headers = t.agent_headers.clone()).or_else(|e| refuse("agent_headers", e.0))?;
        alone(|p| p.extra_secret_headers = t.extra_secret_headers.clone()).or_else(|e| refuse("extra_secret_headers.add", e.0))?;
        alone(|p| p.read_posts = t.read_posts.clone()).or_else(|e| refuse("read_posts", e.0))?;
        // what is left is how the parts meet (a field named twice, a secret header the
        // agent may set): the part whose removal makes the draft valid
        if let Err(e) = t.validate() {
            type Reset = (&'static str, fn(&mut Template));
            let resets: [Reset; 3] = [
                ("agent_headers", |p| p.agent_headers.clear()),
                ("extra_secret_headers.add", |p| p.extra_secret_headers.clear()),
                ("auth.scheme", |p| p.auth = Auth::None),
            ];
            let field = resets
                .iter()
                .find(|(_, reset)| {
                    let mut p = t.clone();
                    reset(&mut p);
                    p.validate().is_ok()
                })
                .map_or("auth.scheme", |(f, _)| f);
            return refuse(field, e.0);
        }
        Ok(t.clone())
    }

    /// The auth part alone: the field names (the model's grammar), then the scheme's own
    /// rules on the row they belong to.
    fn check_auth(&self) -> Result<(), (String, String)> {
        let a = &self.draft.auth;
        let names: Vec<(&str, &str)> = match a {
            Auth::Bearer { token } => vec![("auth.token", token)],
            // an empty password name with a secret user name: no password (the key as the user
            // name, `curl -u <key>:`); the model refuses it with a plain user name
            Auth::Basic { username, password, username_is_secret: true } if password.is_empty() => vec![("auth.username", username)],
            Auth::Basic { username, password, .. } => vec![("auth.username", username), ("auth.password", password)],
            Auth::Header { value, .. } | Auth::Query { value, .. } => vec![("auth.value", value)],
            Auth::None => vec![],
        };
        for (i, (id, n)) in names.iter().enumerate() {
            check_field_name(n).or_else(|e| refuse(*id, e.0))?;
            if names[..i].iter().any(|(_, o)| o == n) {
                return refuse(*id, "This field name is used twice");
            }
        }
        match a {
            Auth::Header { header, value, .. } => {
                let bare = Auth::Header { header: header.clone(), prefix: None, value: value.clone() };
                alone(|p| p.auth = bare).or_else(|e| refuse("auth.header", e.0))?;
                alone(|p| p.auth = a.clone()).or_else(|e| refuse("auth.prefix", e.0))
            }
            Auth::Query { .. } => alone(|p| p.auth = a.clone()).or_else(|e| refuse("auth.param", e.0)),
            _ => alone(|p| p.auth = a.clone()).or_else(|e| refuse("auth.scheme", e.0)),
        }
    }

    /// When the name box `field` holds text that looks like a key
    /// ([`looks_like_a_key`]: by its shape even when it is a valid name, or refused and too
    /// long or not of the name's alphabet), the text leaves the draft (an auth field name goes
    /// back to its scheme's default, a list loses the items that look like keys, another box
    /// is emptied) and the refusal to show is returned; `rev` moves, so the view's control
    /// takes the new value and drops its undo history (`TextInput::set_text`). Text the form
    /// opened with is left alone (an edited template's names were accepted before).
    pub fn clear_key(&mut self, field: &str) -> Option<String> {
        let editing = self.original.is_some();
        let (t, base) = (&mut self.draft, &self.base);
        let says = |b: (&str, &str)| key_in_name_box(b.0, b.1);
        let env = field.strip_prefix("env.").and_then(|r| r.strip_suffix(".name")).and_then(|i| i.parse::<usize>().ok());
        let cleared = if field == "name" {
            (!editing && t.name != base.name && empty_if_key(&mut t.name, 32, env_name_byte)).then(|| says(NAME_BOX))
        } else if let Some(e) = env.and_then(|i| t.environments.get_mut(i)) {
            let known = base.environments.iter().any(|b| b.name == e.name);
            (!known && empty_if_key(&mut e.name, 32, env_name_byte)).then(|| says(ENV_BOX))
        } else if field == "vars" {
            drop_keys(&mut t.vars, &base.vars, 32, field_name_byte).then(|| says(VARS_BOX))
        } else if field == "agent_headers" {
            drop_keys(&mut t.agent_headers, &base.agent_headers, 64, header_name_byte).then(|| says(AGENT_HEADERS_BOX))
        } else {
            let mut fresh = scheme(scheme_word(&t.auth))?;
            let default = auth_slot(&mut fresh, field)?.clone();
            let mut before = base.auth.clone();
            let was = auth_slot(&mut before, field).cloned();
            let (max, alphabet, what): (usize, fn(u8) -> bool, &str) = match field {
                "auth.header" => (64, header_name_byte, "the header's name"),
                "auth.param" => (64, query_param_byte, "the query parameter's name"),
                _ => (32, field_name_byte, "the field's name"),
            };
            let slot = auth_slot(&mut t.auth, field)?;
            (was.as_ref() != Some(&*slot) && looks_like_a_key(slot, max, alphabet)).then(|| {
                *slot = default.clone();
                key_in_name_box(what, &default)
            })
        };
        if cleared.is_some() {
            self.rev += 1;
        }
        cleared
    }

    /// Save's first step: [`clear_key`](Self::clear_key) on EVERY name box, so a key
    /// in one box does not wait on screen for another box's refusal. The first box cleared
    /// and its refusal, if any.
    pub fn clear_keys(&mut self) -> Option<(String, String)> {
        let mut fields: Vec<String> = vec!["name".into()];
        fields.extend((0..self.draft.environments.len()).map(|i| format!("env.{i}.name")));
        fields.extend(["auth.token", "auth.username", "auth.password", "auth.header", "auth.param", "auth.value", "vars", "agent_headers"].map(String::from));
        let mut first = None;
        for f in fields {
            if let Some(m) = self.clear_key(&f) {
                first.get_or_insert((f, m));
            }
        }
        first
    }

    /// `/vault/form`: the rows, the refusal shown, whether More is open, the name
    /// being edited (null: a new template), whether Save is in flight. Each row carries
    /// its box's text as typed (`value`; test-only: `--script` dumps), never a vault secret;
    /// a key typed into a name box is cleared at Save ([`clear_keys`](Self::clear_keys)).
    pub fn dump(&self) -> Value {
        let rows: Vec<Value> = self
            .rows()
            .into_iter()
            .map(|r| {
                let mut o = json!({"id": r.id, "label": r.label, "kind": r.kind.name(), "value": r.value, "hint": r.hint, "indent": r.indent, "readOnly": r.read_only});
                if let FieldKind::Pick(options) = &r.kind {
                    o["options"] = json!(options);
                }
                o
            })
            .collect();
        json!({
            "rows": rows,
            "error": self.error.as_ref().map(|(f, m)| json!([f, m])),
            "more": self.more,
            "editing": self.original,
            "saving": self.saving,
            // the OpenAPI document (an edited template only) and the CA file's digest as shown
            "doc": self.original.as_ref().map(|_| json!({"busy": self.doc_busy, "operations": self.draft.openapi.as_ref().and_then(|o| o.operations), "cut": self.doc_cut})),
            "ca": self.ca.as_ref().map(|(p, c)| match c {
                CaShown::Reading => json!({"path": p, "state": "reading"}),
                CaShown::Digest(d) => json!({"path": p, "state": "digest", "short": short(d)}),
                CaShown::Unreadable => json!({"path": p, "state": "unreadable"}),
            }),
            "caSealed": self.ca_sealed,
            "focus": self.focus,
            "rev": self.rev,
        })
    }
}

// ------------------------------------------------------------------ commands

/// The message of a question before an open form with changes is replaced.
fn discard_question(f: &TemplateForm) -> String {
    match &f.original {
        Some(name) => format!("Discard changes to {name}?"),
        None => "Discard the new template?".into(),
    }
}

pub const DISCARD_DETAIL: &str = "Your changes to the form are not saved.";
/// The form's error when Save or Edit comes before the first snapshot.
pub const LOADING: &str = "Loading connections...";

/// Open `form`; a form with changes open asks first (Discard / Cancel).
fn open(wb: &mut Workbench, cx: &mut Cx, form: TemplateForm) {
    let Some(old) = st(wb).form.as_ref().filter(|f| f.changed()) else {
        replace(wb, cx, form);
        return;
    };
    let (message, id) = (discard_question(old), old.id);
    let m = Modal::new(&message, DISCARD_DETAIL, &["Discard", "Cancel"], 1, move |wb, cx, c| {
        // only the form the question was about (it may have been saved or closed since)
        if c == 0 && st(wb).form.as_ref().is_some_and(|f| f.id == id && !f.saving) {
            replace(wb, cx, form);
        }
    });
    super::show_modal(wb, m);
}

/// Open a template form made by Add key's Advanced... (what was typed, never the key).
pub(super) fn open_prepared(wb: &mut Workbench, cx: &mut Cx, form: TemplateForm) {
    open(wb, cx, form);
}

/// Close the open template form, then run `then`. A form with changes asks first
/// (the same question as [`open`]): `then` runs only on Discard, and only if that same form
/// is still open and not saving. No form, or no changes: closed (if open) and `then` at once.
pub fn close_then(wb: &mut Workbench, cx: &mut Cx, then: impl FnOnce(&mut Workbench, &mut Cx) + 'static) {
    let Some(old) = st(wb).form.as_ref().filter(|f| f.changed()) else {
        st(wb).form = None;
        then(wb, cx);
        return;
    };
    let (message, id) = (discard_question(old), old.id);
    let m = Modal::new(&message, DISCARD_DETAIL, &["Discard", "Cancel"], 1, move |wb, cx, c| {
        if c == 0 && st(wb).form.as_ref().is_some_and(|f| f.id == id && !f.saving) {
            st(wb).form = None;
            then(wb, cx);
        }
    });
    super::show_modal(wb, m);
}

/// Put `form` in place (closing the Add MCP Server form) and show the view.
fn replace(wb: &mut Workbench, cx: &mut Cx, form: TemplateForm) {
    st(wb).form = Some(form);
    // the Add key form closes (its key is wiped as it drops): one form at a time
    super::quick::close(wb);
    wb.agent.custom.form = None;
    on_snapshot(wb);
    doc_state(wb);
    read_ca(wb, true);
    super::show(wb, cx);
}

/// The row key of the command's arguments, else the selected row.
fn key_arg(wb: &Workbench, a: &Value) -> Option<String> {
    a.get("key").and_then(Value::as_str).map(str::to_string).or_else(|| wb.agent.custom.vault.tree.selected.clone())
}

/// The template a `t:` or `p:` key names.
fn template_key(key: &str) -> Option<&str> {
    if let Some(t) = key.strip_prefix("t:") {
        return Some(t);
    }
    key.strip_prefix("p:").map(|k| k.split_once('/').map_or(k, |(t, _)| t))
}

/// Edit the template of `key` (`t:` or `p:`), focusing `focus`; an instance key (`i:`)
/// opens its keys form.
fn edit(wb: &mut Workbench, cx: &mut Cx, a: &Value, focus: Option<&str>) {
    let Some(key) = key_arg(wb, a) else { return };
    if let Some(r) = key.strip_prefix("i:") {
        if focus.is_none() {
            super::instances::edit(wb, cx, r);
            return;
        }
        // Open API Notes on an environment: its template's notes
        let Ok(r) = Reference::parse(r) else { return };
        return edit_template(wb, cx, &r.template, focus);
    }
    if let Some(t) = template_key(&key).map(str::to_string) {
        edit_template(wb, cx, &t, focus);
    }
}

fn edit_template(wb: &mut Workbench, cx: &mut Cx, name: &str, focus: Option<&str>) {
    let Some(snap) = st(wb).snap.clone() else {
        super::ensure_started(wb);
        match st(wb).form.as_mut() {
            Some(f) => f.error = Some((SAVE_FIELD.into(), LOADING.into())),
            None => wb.notify(Level::Info, LOADING),
        }
        return;
    };
    let Some(t) = snap.connections.template(name) else {
        wb.notify(Level::Info, &format!("The template '{name}' no longer exists."));
        return;
    };
    let mut f = TemplateForm::edit(t);
    f.focus = focus.map(str::to_string);
    open(wb, cx, f);
}

/// `vault.form.set {"field", "value", "confirmed"?}` (the form view calls it directly; the
/// command is test-only: no keybinding can change a draft). Turning on plain HTTP asks
/// first (unless confirmed under `vault.test.confirmed`); the draft changes only on Allow.
pub(super) fn form_set(wb: &mut Workbench, a: &Value) {
    let Some(field) = a.get("field").and_then(Value::as_str).map(str::to_string) else { return };
    let value = a.get("value").cloned().unwrap_or(Value::Null);
    // (scripted tests only: a keybinding's "confirmed" still gets the question)
    let confirmed = super::pre_confirmed(wb, a);
    let Some(f) = st(wb).form.as_ref() else { return };
    if f.saving {
        return;
    }
    // "turning on" is decided by the parser `set` uses, so `"true"` asks too
    if field == "allow_http" && flag(&value) == Ok(true) && !f.draft.allow_http && !confirmed {
        let name = if f.draft.name.is_empty() { "this template".to_string() } else { f.draft.name.clone() };
        let (id, original, rev) = (f.id, f.original.clone(), f.rev);
        let m = Modal::new(&format!("Allow plain HTTP for {name}?"), HTTP_DETAIL, &["Allow", "Cancel"], 1, move |wb, _cx, c| {
            // only the form it was asked for, unchanged since and not saving
            let same = st(wb).form.as_ref().is_some_and(|f| f.id == id && f.original == original && f.rev == rev && !f.saving);
            if c == 0 && same {
                set_field(wb, "allow_http", &json!(true));
            }
        })
        .irreversible(0);
        super::show_modal(wb, m);
        return;
    }
    set_field(wb, &field, &value);
}

/// Set a field of the open form; a refusal becomes the form's error on that field.
fn set_field(wb: &mut Workbench, field: &str, value: &Value) {
    let Some(f) = st(wb).form.as_mut() else { return };
    if let Err(m) = f.set(field, value) {
        f.error = Some((field.to_string(), m));
    }
    if field == "ca_file" {
        // the drift row is about the path the files have: follow the draft's
        on_snapshot(wb);
        read_ca(wb, false);
    }
}

/// `vault.form.save`: validate, then send `SaveTemplate`. Success closes the form and
/// selects the template's row; a refusal stays on the form. The template keeps the OpenAPI
/// reference the service has (only Attach and Remove change it), and `ca_seen` is the CA
/// file's digest the form shows (a file replaced since is refused by the service).
pub(super) fn save(wb: &mut Workbench) {
    let c = st(wb);
    let Some(f) = c.form.as_ref() else { return };
    if f.saving {
        return;
    }
    let Some(snap) = c.snap.clone() else {
        if let Some(f) = c.form.as_mut() {
            f.error = Some((SAVE_FIELD.into(), LOADING.into()));
        }
        super::ensure_started(wb);
        return;
    };
    // a key in any name box leaves the form first, and the refusal says so
    if let Some(e) = st(wb).form.as_mut().and_then(TemplateForm::clear_keys) {
        if let Some(f) = st(wb).form.as_mut() {
            f.error = Some(e);
        }
        return;
    }
    let Some(f) = st(wb).form.as_ref() else { return };
    let checked = f.validate(&snap);
    let replaces = f.original.clone();
    // the digest of the template the form opened on: the service refuses
    // the save unless it is the sealed copy's
    let based_on = f.original.as_ref().map(|_| ferrum_vault::seal::template_digest(&f.base));
    let busy = f.doc_busy;
    let shown = f.ca.clone();
    let Some(f) = st(wb).form.as_mut() else { return };
    let mut template = match checked {
        Ok(t) => t,
        Err((field, m)) => {
            // a key pasted into a name box leaves the form, and the refusal says so
            let m = f.clear_key(&field).unwrap_or(m);
            f.error = Some((field, m));
            return;
        }
    };
    if busy {
        f.error = Some((SAVE_FIELD.into(), DOC_WAIT.into()));
        return;
    }
    // the reference the service holds, never the draft's
    template.openapi = replaces.as_deref().and_then(|n| snap.connections.template(n)).and_then(|t| t.openapi.clone());
    let ca_seen = match &template.ca_file {
        None => None,
        Some(p) => match shown {
            Some((q, CaShown::Digest(d))) if q == *p => Some(d),
            Some((q, CaShown::Reading)) if q == *p => {
                f.error = Some(("ca_file".into(), CA_WAIT.into()));
                return;
            }
            _ => {
                f.error = Some(("ca_file".into(), CA_UNREADABLE.into()));
                read_ca(wb, true);
                return;
            }
        },
    };
    let Some(f) = st(wb).form.as_mut() else { return };
    f.saving = true;
    f.error = None;
    let name = template.name.clone();
    // a template the sealed copy does not hold shows its settings first (the review step);
    // the form stays open, saving, until the answer; a cancelled review leaves it as it was
    let make = move |_: &mut Workbench, seen| Command::SaveTemplate { template: template.clone(), based_on: based_on.clone(), ca_seen: ca_seen.clone(), seen, replaces: replaces.clone() };
    let cancelled = |wb: &mut Workbench| {
        if let Some(f) = st(wb).form.as_mut() {
            f.saving = false;
        }
    };
    let t = name.clone();
    super::actions::send_reviewed(wb, super::actions::Reviewed::new(&t, make, move |wb, _cx, r| {
        let c = st(wb);
        let Some(f) = c.form.as_mut().filter(|f| f.saving) else { return };
        f.saving = false;
        match r {
            Ok(_) => {
                c.form = None;
                c.tree.select_request = Some(format!("t:{name}"));
            }
            Err(e) => {
                f.error = Some((SAVE_FIELD.into(), sentence(&e.message)));
                let id = f.id;
                // the file may have changed: what it is now is shown (the next Save sends it)
                read_ca(wb, true);
                // Opened on settings that have changed since (nothing to review): the
                // form offers to close; the user's click decides, nothing is discarded silently
                if e.message == ferrum_vault::service::FORM_STALE {
                    reopen_question(wb, id);
                }
            }
        }
    }).on_cancel(cancelled));
}

/// The detail of the question after a form was refused for being opened on old settings.
const REOPEN_DETAIL: &str = "Close Form closes it without saving. Open it again to edit the settings as they are now.";

/// Close Form (closes form `id`, if it is still the open one) or Keep Editing (the default).
fn reopen_question(wb: &mut Workbench, id: u64) {
    let m = Modal::new(ferrum_vault::service::FORM_STALE, REOPEN_DETAIL, &["Close Form", "Keep Editing"], 1, move |wb, _cx, c| {
        if c == 0 && st(wb).form.as_ref().is_some_and(|f| f.id == id) {
            st(wb).form = None;
        }
    });
    super::show_modal(wb, m);
}

// ------------------------------------------------------------------ the CA file's digest

/// The CA digest reads, never on the UI thread: one thread per (form, path), each one bounded
/// read (`seal::ca_digest`). A read that never returns (a dead network mount) holds only its
/// own path: another path or another form starts its own (up to [`MAX_CA_READS`] at once).
/// Each answer wakes the window once.
#[derive(Default)]
pub struct CaReader {
    tx: Option<Sender<(u64, String, Option<String>)>>,
    /// The reads running: (form id, path).
    running: BTreeSet<(u64, String)>,
    rx: Option<Receiver<(u64, String, Option<String>)>>,
}

/// Reads running at once; past it a form waits for one to end (`on_wake`).
const MAX_CA_READS: usize = 8;

/// Show the digest of the open form's CA file: read it when the path changed since the
/// last read (or always, `again`). The same path of the same form already being read is
/// answered by that read.
pub(super) fn read_ca(wb: &mut Workbench, again: bool) {
    let Some(f) = st(wb).form.as_mut() else { return };
    let Some(path) = f.draft.ca_file.clone() else {
        f.ca = None;
        return;
    };
    if !again && f.ca.as_ref().is_some_and(|(p, _)| *p == path) {
        return;
    }
    f.ca = Some((path.clone(), CaShown::Reading));
    let id = f.id;
    let r = &st(wb).ca_reader;
    if !r.running.contains(&(id, path.clone())) && r.running.len() < MAX_CA_READS {
        start_read(wb, id, path);
    }
}

fn start_read(wb: &mut Workbench, id: u64, path: String) {
    let waker = wb.waker.clone();
    let r = &mut st(wb).ca_reader;
    if r.tx.is_none() {
        let (tx, rx) = std::sync::mpsc::channel();
        r.tx = Some(tx);
        r.rx = Some(rx);
    }
    let Some(tx) = r.tx.clone() else { return };
    let p = path.clone();
    let spawned = std::thread::Builder::new().name("ferrum-vault-ca".into()).spawn(move || {
        let digest = ferrum_vault::seal::ca_digest(Path::new(&p)).ok();
        let _ = tx.send((id, p, digest));
        waker();
    });
    match spawned {
        Ok(_) => {
            r.running.insert((id, path));
        }
        Err(_) => {
            if let Some(f) = st(wb).form.as_mut().filter(|f| f.id == id) {
                f.ca = Some((path, CaShown::Unreadable));
            }
        }
    }
}

/// The CA reads that finished (from the vault's wake): shown on the form they were for,
/// when it still shows that path; then the path the form has now, if it waits for a read.
pub(super) fn on_wake(wb: &mut Workbench) -> bool {
    let mut any = false;
    while let Some(Ok((id, path, digest))) = st(wb).ca_reader.rx.as_ref().map(Receiver::try_recv) {
        any = true;
        st(wb).ca_reader.running.remove(&(id, path.clone()));
        if let Some(f) = st(wb).form.as_mut().filter(|f| f.id == id)
            && f.ca.as_ref().is_some_and(|(p, s)| *p == path && *s == CaShown::Reading)
        {
            f.ca = Some((path, digest.map_or(CaShown::Unreadable, CaShown::Digest)));
        }
    }
    if any {
        let next = st(wb).form.as_ref().and_then(|f| match &f.ca {
            Some((p, CaShown::Reading)) => Some((f.id, p.clone())),
            _ => None,
        });
        let r = &st(wb).ca_reader;
        if let Some((id, p)) = next
            && !r.running.contains(&(id, p.clone()))
            && r.running.len() < MAX_CA_READS
        {
            start_read(wb, id, p);
        }
    }
    any
}

/// A new snapshot: the open form follows it.
pub(super) fn on_snapshot(wb: &mut Workbench) {
    let c = st(wb);
    let (Some(snap), Some(f)) = (c.snap.clone(), c.form.as_mut()) else { return };
    f.sync_snapshot(&snap);
}

// ------------------------------------------------------------------ the OpenAPI document

/// The OpenAPI documents being read and the last `cut` sentence of each template.
#[derive(Default)]
pub struct DocUi {
    pub busy: BTreeSet<String>,
    pub cut: BTreeMap<String, String>,
    /// The template a Choose File... dialog is open for.
    pub file_for: Option<String>,
}

/// The open form, when it edits `template`.
fn form_of<'a>(wb: &'a mut Workbench, template: &str) -> Option<&'a mut TemplateForm> {
    st(wb).form.as_mut().filter(|f| f.original.as_deref() == Some(template))
}

/// Bring the open form's OpenAPI state in line with [`DocUi`].
fn doc_state(wb: &mut Workbench) {
    let c = st(wb);
    let Some(f) = c.form.as_mut() else { return };
    let Some(name) = f.original.clone() else { return };
    f.doc_busy = c.openapi.busy.contains(&name);
    f.doc_cut = c.openapi.cut.get(&name).cloned();
}

/// The template a `vault.openApi.*` command is for: its `template`, else the open form's.
fn doc_template(wb: &Workbench, a: &Value) -> Option<String> {
    a.get("template").and_then(Value::as_str).map(str::to_string).or_else(|| wb.agent.custom.vault.form.as_ref().and_then(|f| f.original.clone()))
}

/// The arguments may answer the dialogs only under the test-only `vault.test.confirmed`:
/// a keybinding, the palette or any other caller gets the dialogs.
fn scripted(wb: &Workbench) -> bool {
    wb.agent.custom.vault.test_confirmed
}

/// Attach the document of `source` to `template` (through the unlock step). The service
/// reads, masks and reduces it on a worker; its refusal is shown on the form's OpenAPI row.
fn attach(wb: &mut Workbench, cx: &mut Cx, template: String, source: OpenApiSource) {
    super::unlock::with_vault(wb, cx, move |wb, _cx| {
        if st(wb).openapi.busy.contains(&template) {
            return;
        }
        st(wb).openapi.busy.insert(template.clone());
        if let Some(f) = form_of(wb, &template)
            && f.error.as_ref().is_some_and(|(e, _)| e == DOC_ROW)
        {
            f.error = None;
        }
        doc_state(wb);
        let t = template.clone();
        super::send(wb, Command::AttachOpenApi { template, source }, move |wb, _cx, r| {
            st(wb).openapi.busy.remove(&t);
            match r {
                Ok(Outcome::OpenApi { cut, .. }) => {
                    match cut {
                        Some(c) => st(wb).openapi.cut.insert(t.clone(), c),
                        None => st(wb).openapi.cut.remove(&t),
                    };
                }
                Ok(_) => {}
                Err(e) => match form_of(wb, &t) {
                    Some(f) => f.error = Some((DOC_ROW.into(), sentence(&e.message))),
                    None => super::fail(wb, &e),
                },
            }
            doc_state(wb);
        });
    });
}

/// `vault.openApi.chooseFile {"template"}`: the system open dialog (local, as Import
/// Keys'); the chosen path goes to the service, which reads it (no file IO here).
fn choose_file(wb: &mut Workbench, cx: &mut Cx, a: &Value) {
    let Some(template) = doc_template(wb, a) else { return };
    if scripted(wb)
        && let Some(p) = a.get("path").and_then(Value::as_str)
    {
        attach(wb, cx, template, OpenApiSource::File(PathBuf::from(p)));
        return;
    }
    st(wb).openapi.file_for = Some(template);
    crate::dialogs::openapi_document(wb, cx);
}

/// The dialog's file (`Purpose::OpenApiDocument`): attached to the template it was opened for.
pub fn file_chosen(wb: &mut Workbench, cx: &mut Cx, path: PathBuf) {
    let Some(template) = st(wb).openapi.file_for.take() else { return };
    attach(wb, cx, template, OpenApiSource::File(path));
}

/// The dialog was closed without a file.
pub fn file_cancelled(wb: &mut Workbench) {
    st(wb).openapi.file_for = None;
}

/// `vault.openApi.fromUrl {"template"}`: the URL (a Quick Input step), then, when it is under
/// an instance's base URL, the keys pick at the row. `vault.openApi.refresh`: the stored URL
/// again (shown, to be confirmed), the keys asked again; a stored file only after the user saw
/// its whole path and chose Read Again (Cancel is the default): `connections.json` names it,
/// and what it names is read only when the user says so.
fn from_url(wb: &mut Workbench, cx: &mut Cx, a: &Value, refresh: bool) {
    let Some(template) = doc_template(wb, a) else { return };
    if scripted(wb)
        && let Some(url) = a.get("url").and_then(Value::as_str)
    {
        let keys_of = a.get("keys").and_then(Value::as_str).and_then(|k| Reference::parse(k).ok());
        attach(wb, cx, template, OpenApiSource::Url { url: url.to_string(), keys_of });
        return;
    }
    let mut initial = String::new();
    if refresh {
        let stored = st(wb).snap.as_ref().and_then(|s| s.connections.template(&template)).and_then(|t| t.openapi.as_ref()).map(|o| o.source.clone());
        let Some(source) = stored.filter(|s| !s.is_empty()) else { return };
        let lower = source.get(..8).unwrap_or(&source).to_ascii_lowercase();
        if !(lower.starts_with("https://") || lower.starts_with("http://")) {
            let m = Modal::new(&format!("Read {} again?", source_whole(&source)), REREAD_DETAIL, &["Read Again", "Cancel"], 1, move |wb, cx, c| {
                if c == 0 {
                    attach(wb, cx, template, OpenApiSource::File(PathBuf::from(source)));
                }
            });
            super::show_modal(wb, m);
            return;
        }
        initial = source;
    }
    let button = if refresh { "openapi.refresh" } else { "openapi.url" };
    super::prompt(wb, "The OpenAPI document's URL (https://...)", &initial, None, move |wb, cx, url| {
        let url = url.trim().to_string();
        if !url.is_empty() {
            keys_step(wb, cx, template, url, button);
        }
    });
}

/// The Refresh question's detail.
const REREAD_DETAIL: &str = "The file is read, reduced and stored as the template's OpenAPI document. Agents can read it.";

/// The instances of `template` whose base URL (as the files have it; the service checks the
/// sealed copy again) has `url` under it, and that have keys.
fn offers(snap: &Snapshot, template: &str, url: &str) -> Vec<Reference> {
    let Some(t) = snap.connections.template(template) else { return Vec::new() };
    let under = |i: &Instance| {
        let Ok(b) = t.effective_base_url(i) else { return false };
        let Ok(base) = parse_base(&b, t.allow_http) else { return false };
        document_url(url, t.allow_http, Some((&base, t.allow_encoded_slash))).is_ok()
    };
    snap.connections.instances_of(template).filter(|i| !i.fields_set.is_empty() && under(i)).map(Instance::reference).collect()
}

/// The keys choice: none to offer, the document is fetched without keys; else a pick
/// opened at the button (anchored).
fn keys_step(wb: &mut Workbench, cx: &mut Cx, template: String, url: String, button: &str) {
    let refs = st(wb).snap.as_ref().map(|s| offers(s, &template, &url)).unwrap_or_default();
    if refs.is_empty() {
        attach(wb, cx, template, OpenApiSource::Url { url, keys_of: None });
        return;
    }
    let mut items = vec![crate::quick_input::QuickItem { label: "Without keys".into(), id: String::new(), ..Default::default() }];
    for r in &refs {
        items.push(crate::quick_input::QuickItem { label: format!("Use the keys of {r}"), id: r.to_string(), ..Default::default() });
    }
    let id = st(wb).form.as_ref().filter(|f| f.original.as_deref() == Some(template.as_str())).map(|f| f.id);
    let pick = move |wb: &mut Workbench, cx: &mut Cx, it: &crate::quick_input::QuickItem| {
        let keys_of = (!it.id.is_empty()).then(|| Reference::parse(&it.id).ok()).flatten();
        attach(wb, cx, template, OpenApiSource::Url { url, keys_of });
    };
    match id.and_then(|_| super::form_view::rect_of(wb, button)) {
        Some(anchor) => {
            crate::dropdown::open(wb, anchor, None, items, Box::new(pick));
            // closed with the form (or when it leaves the screen): `dropdown::sync`
            if let (Some(d), Some(id)) = (wb.dropdown.as_mut(), id) {
                d.form_button = Some((id, button.to_string()));
            }
            cx.request_redraw();
        }
        // the form is not on screen: the Quick Pick
        None => super::pick(wb, "The keys to send with the request", items, pick),
    }
}

/// `vault.openApi.remove {"template"}`.
fn remove_doc(wb: &mut Workbench, cx: &mut Cx, a: &Value) {
    let Some(template) = doc_template(wb, a) else { return };
    super::unlock::with_vault(wb, cx, move |wb, _cx| {
        let t = template.clone();
        super::send(wb, Command::RemoveOpenApi { template }, move |wb, _cx, r| match r {
            Ok(_) => {
                st(wb).openapi.cut.remove(&t);
                if let Some(f) = form_of(wb, &t)
                    && f.error.as_ref().is_some_and(|(e, _)| e == DOC_ROW)
                {
                    f.error = None;
                }
                doc_state(wb);
            }
            Err(e) => match form_of(wb, &t) {
                Some(f) => f.error = Some((DOC_ROW.into(), sentence(&e.message))),
                None => super::fail(wb, &e),
            },
        });
    });
}

/// A button of the OpenAPI row (`openapi.file`, `.url`, `.refresh`, `.remove`) of the open form.
pub(super) fn doc_button(wb: &mut Workbench, cx: &mut Cx, id: &str) {
    let Some(template) = st(wb).form.as_ref().filter(|f| !f.doc_busy).and_then(|f| f.original.clone()) else { return };
    let a = json!({"template": template});
    match id {
        "openapi.file" => choose_file(wb, cx, &a),
        "openapi.url" => from_url(wb, cx, &a, false),
        "openapi.refresh" => from_url(wb, cx, &a, true),
        "openapi.remove" => remove_doc(wb, cx, &a),
        _ => {}
    }
}

/// Register the form's commands.
pub fn register(wb: &mut Workbench) {
    for c in commands() {
        wb.commands.register(c);
    }
}

/// The form's commands (the registry drops the test-only ones outside `--script`).
fn commands() -> Vec<crate::commands::Command> {
    use crate::commands::Command as Cmd;
    vec![
        Cmd::new("vault.addTemplate", "Add Connection Template...", |wb, cx, _| {
            super::ensure_started(wb);
            open(wb, cx, TemplateForm::new());
        })
        .category("Vault"),
        Cmd::new("vault.edit", "Edit Connection...", |wb, cx, a| edit(wb, cx, a, None)).hidden(),
        Cmd::new("vault.openNotes", "Open API Notes", |wb, cx, a| edit(wb, cx, a, Some("notes"))).hidden(),
        Cmd::new("vault.pathRules", "Path Rules...", |wb, cx, a| edit(wb, cx, a, Some(RULES_ADD))).hidden(),
        // test-only: no keybinding can set a draft field; the form view
        // calls `form_set` itself
        Cmd::new("vault.form.set", "Set Connection Template Field", |wb, _cx, a| form_set(wb, a)).test_only(),
        Cmd::new("vault.form.save", "Save Connection Template", |wb, _cx, _| save(wb)).hidden(),
        Cmd::new("vault.openApi.chooseFile", "Attach OpenAPI Document from File...", choose_file).hidden(),
        Cmd::new("vault.openApi.fromUrl", "Attach OpenAPI Document from URL...", |wb, cx, a| from_url(wb, cx, a, false)).hidden(),
        Cmd::new("vault.openApi.refresh", "Refresh OpenAPI Document", |wb, cx, a| from_url(wb, cx, a, true)).hidden(),
        Cmd::new("vault.openApi.remove", "Remove OpenAPI Document", remove_doc).hidden(),
        Cmd::new("vault.form.cancel", "Cancel Connection Template", |wb, _cx, _| {
            st(wb).form = None;
        })
        .hidden(),
    ]
}

/// `/vault/form`: the open form's dump, else null.
/// The painted rects and the focus come from `form_view` (the last frame).
pub fn dump(wb: &Workbench) -> Value {
    let Some(f) = wb.agent.custom.vault.form.as_ref() else { return Value::Null };
    let mut v = f.dump();
    super::form_view::decorate(wb, &mut v);
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_vault::model::{Connections, Folders, Instance, Reference, Template};
    use ferrum_vault::service::{Snapshot, VaultState};
    use serde_json::json;

    fn snap(templates: &[Template], refs: &[&str]) -> Snapshot {
        let mut connections = Connections::default();
        for t in templates {
            connections.add_template(t.clone()).unwrap();
        }
        for r in refs {
            connections.upsert_instance(Instance::new(&Reference::parse(r).unwrap())).unwrap();
        }
        Snapshot { rev: 1, connections, folders: Folders::default(), covered: Default::default(), vault: VaultState::Locked, kind: None, elsewhere: false, form_changed: false, key_leftover: None, recoverable: false, idle_lock_at: None, auto_lock: None, user_key_offered: false, user_key_hardware: None, budget_used: Default::default(), previous: Default::default(), drift: Vec::new(), agent_mode: None, log_error: None, dir: None, notices: Vec::new() } // the new Snapshot field (the new Snapshot field agent_mode) // (the new Snapshot member covered) // (the new Snapshot members form_changed and key_leftover) (recoverable) (idle_lock_at and auto_lock)
    }

    fn empty() -> Snapshot {
        snap(&[], &[])
    }

    fn ids(f: &TemplateForm) -> Vec<String> {
        f.rows().into_iter().map(|r| r.id).collect()
    }

    /// A form that validates: name, base URL and one environment.
    fn filled() -> TemplateForm {
        let mut f = TemplateForm::new();
        f.set("name", &json!("orders")).unwrap();
        f.set("base_url", &json!("https://orders.example/api")).unwrap();
        f.set("env.add", &json!("stage")).unwrap();
        f
    }

    #[test]
    fn the_rows_follow_the_specs_order() {
        let f = TemplateForm::new();
        let want = [
            "name", "description", "base_url", "has_projects", "env.add", "path_rules.add", "auth.scheme", "auth.token", "methods.GET", "methods.HEAD", "methods.POST", "methods.PUT", "methods.PATCH",
            "methods.DELETE", "test.method", "limits.per_second", "limits.concurrent", "limits.timeout_secs", "limits.per_day", "notes", "more",
        ];
        assert_eq!(ids(&f), want);
        // the test request's path and statuses only with a method
        let mut f = filled();
        f.set("test.method", &json!("GET")).unwrap();
        let got = ids(&f);
        let at = got.iter().position(|i| i == "test.method").unwrap();
        assert_eq!(&got[at..at + 3], ["test.method", "test.path", "test.expect"]);
        // an environment's rows sit with the environments, before Add
        let at = got.iter().position(|i| i == "env.0.name").unwrap();
        assert_eq!(&got[at..at + 8], ["env.0.name", "env.0.protected", "env.0.reads", "env.0.base_url", "env.0.up", "env.0.down", "env.0.remove", "env.add"]);
        // More's rows only when it is open, after `more`
        f.set("more", &json!(true)).unwrap();
        let got = ids(&f);
        let at = got.iter().position(|i| i == "more").unwrap();
        assert_eq!(
            &got[at + 1..],
            ["fixed_headers.add", "agent_headers", "extra_secret_headers.add", "read_posts", "vars", "allow_http", "allow_encoded_slash", "ca_file", "log_bodies", "log_query_values", "allow_in_routines"]
        );
    }

    #[test]
    fn the_auth_rows_follow_the_scheme() {
        let mut f = TemplateForm::new();
        let auth = |f: &TemplateForm| -> Vec<String> { ids(f).into_iter().filter(|i| i.starts_with("auth.")).collect() };
        assert_eq!(auth(&f), ["auth.scheme", "auth.token"]);
        f.set("auth.scheme", &json!("basic")).unwrap();
        assert_eq!(auth(&f), ["auth.scheme", "auth.username", "auth.password", "auth.username_is_secret"]);
        f.set("auth.scheme", &json!("header")).unwrap();
        assert_eq!(auth(&f), ["auth.scheme", "auth.header", "auth.prefix", "auth.value"]);
        f.set("auth.scheme", &json!("query")).unwrap();
        assert_eq!(auth(&f), ["auth.scheme", "auth.param", "auth.value"]);
        f.set("auth.scheme", &json!("none")).unwrap();
        assert_eq!(auth(&f), ["auth.scheme"]);
        assert!(f.set("auth.scheme", &json!("oauth")).is_err());
        // the rows hold field names, never a value
        f.set("auth.scheme", &json!("basic")).unwrap();
        f.set("auth.password", &json!("secret_key")).unwrap();
        let row = f.rows().into_iter().find(|r| r.id == "auth.password").unwrap();
        assert_eq!(row.value, "secret_key");
        assert_eq!(f.draft.secret_fields(), ["username", "secret_key"]);
    }

    #[test]
    fn a_new_template_has_delete_off_and_reads_ask() {
        let mut f = TemplateForm::new();
        assert_eq!(f.draft.methods, ["GET", "HEAD", "POST", "PUT", "PATCH"]);
        assert!(f.draft.has_projects);
        assert!(f.draft.test.is_none());
        assert_eq!((f.draft.limits.per_second, f.draft.limits.concurrent, f.draft.limits.timeout_secs), (5, 4, 30));
        assert!(matches!(&f.draft.auth, Auth::Bearer { token } if token == "token"));
        let row = |f: &TemplateForm, id: &str| f.rows().into_iter().find(|r| r.id == id).unwrap();
        assert_eq!(row(&f, "methods.DELETE").value, "false");
        assert_eq!(row(&f, "methods.GET").value, "true");
        f.set("env.add", &json!("stage")).unwrap();
        assert_eq!(f.draft.environments[0].reads, Reads::Ask);
        assert_eq!(row(&f, "env.0.reads").value, "ask");
        assert_eq!(row(&f, "env.0.protected").value, "false");
        f.set("methods.DELETE", &json!(true)).unwrap();
        f.set("methods.GET", &json!(false)).unwrap();
        assert_eq!(f.draft.methods, ["HEAD", "POST", "PUT", "PATCH", "DELETE"]);
        assert!(f.original.is_none() && f.error.is_none() && !f.more && !f.saving);
    }

    #[test]
    fn validation_names_the_field() {
        let s = empty();
        assert!(filled().validate(&s).is_ok(), "{:?}", filled().validate(&s));
        let field = |f: &TemplateForm| f.validate(&s).unwrap_err();
        let mut f = filled();
        f.set("name", &json!("Ferrum")).unwrap();
        assert_eq!(field(&f).0, "name");
        f.set("name", &json!("ferrum")).unwrap();
        assert_eq!(field(&f).0, "name");
        let mut f = filled();
        f.set("base_url", &json!("http://example.com")).unwrap();
        let (id, m) = field(&f);
        assert_eq!(id, "base_url");
        assert!(m.contains("https"), "{m}");
        let mut f = filled();
        f.set("description", &json!("x".repeat(201))).unwrap();
        assert_eq!(field(&f).0, "description");
        f.set("description", &json!("x".repeat(200))).unwrap();
        assert!(f.validate(&s).is_ok());
        f.set("description", &json!("two\nlines")).unwrap();
        assert_eq!(field(&f).0, "description");
        let mut f = filled();
        f.set("env.0.remove", &json!(true)).unwrap();
        assert_eq!(field(&f), ("env.add".to_string(), "Add at least one environment.".to_string()));
        // the name is unique, unless the form edits that template
        let t = filled().validate(&s).unwrap();
        let s = snap(std::slice::from_ref(&t), &[]);
        let (id, m) = filled().validate(&s).unwrap_err();
        assert_eq!(id, "name");
        assert_eq!(m, "A template with this name exists."); // (form fix: the message no longer echoes the value; was assert!(m.contains("orders"), "{m}");)
        assert!(TemplateForm::edit(&t).validate(&s).is_ok());
        // the other fields name themselves
        let mut f = filled();
        f.set("limits.timeout_secs", &json!(121)).unwrap();
        assert_eq!(field(&f).0, "limits.timeout_secs");
        let mut f = filled();
        f.set("test.method", &json!("GET")).unwrap();
        f.set("test.path", &json!("no-slash")).unwrap();
        assert_eq!(field(&f).0, "test.path");
        assert!(f.set("limits.per_second", &json!("many")).is_err(), "a number field takes numbers");
        // the budget: empty is no limit; over the largest is refused at its field
        let mut f = filled();
        f.set("limits.per_day", &json!("500")).unwrap();
        assert_eq!(f.draft.limits.per_day, Some(500));
        f.set("limits.per_day", &json!("")).unwrap();
        assert_eq!(f.draft.limits.per_day, None);
        f.set("limits.per_day", &json!(0)).unwrap();
        assert_eq!(field(&f).0, "limits.per_day");
    }

    #[test]
    fn a_placeholder_base_url_is_checked_with_sample_values() {
        let s = empty();
        let mut f = filled();
        f.set("base_url", &json!("https://{env}.orders.internal.example/api")).unwrap();
        assert!(f.validate(&s).is_ok(), "{:?}", f.validate(&s));
        f.set("base_url", &json!("https://{env}/../x")).unwrap();
        assert_eq!(f.validate(&s).unwrap_err().0, "base_url");
        f.set("base_url", &json!("https://{project}.example/{region}")).unwrap();
        assert_eq!(f.validate(&s).unwrap_err().0, "base_url", "an unknown variable");
        f.set("more", &json!(true)).unwrap();
        f.set("vars", &json!("region")).unwrap();
        assert!(f.validate(&s).is_ok(), "{:?}", f.validate(&s));
        f.set("has_projects", &json!(false)).unwrap();
        assert_eq!(f.validate(&s).unwrap_err().0, "base_url", "{{project}} without projects");
        f.set("base_url", &json!("https://orders.example")).unwrap();
        f.set("env.0.base_url", &json!("https://{env}/../y")).unwrap();
        assert_eq!(f.validate(&s).unwrap_err().0, "env.0.base_url");
    }

    #[test]
    fn an_environment_in_use_cannot_be_removed() {
        let mut f = filled();
        f.set("env.add", &json!("tst")).unwrap();
        let t = f.validate(&empty()).unwrap();
        let s = snap(std::slice::from_ref(&t), &["orders/a/tst", "orders/b/tst", "orders/c/tst", "orders/a/stage"]);
        let mut f = TemplateForm::edit(&t);
        f.set("env.1.remove", &json!(true)).unwrap();
        assert_eq!(f.validate(&s).unwrap_err(), ("env.add".to_string(), "3 instances use tst. Delete them first.".to_string()));
        // a rename of the environment is a removal too
        let mut f = TemplateForm::edit(&t);
        f.set("env.0.name", &json!("staging")).unwrap();
        assert_eq!(f.validate(&s).unwrap_err().1, "1 instance uses stage. Delete it first.");
        // an unused one goes
        let s = snap(std::slice::from_ref(&t), &["orders/a/stage"]);
        let mut f = TemplateForm::edit(&t);
        f.set("env.1.remove", &json!(true)).unwrap();
        assert!(f.validate(&s).is_ok());
        // editing: the name is read-only
        assert!(TemplateForm::edit(&t).rows()[0].read_only);
        assert!(TemplateForm::edit(&t).set("name", &json!("other")).is_err());
    }

    #[test]
    fn environments_move_up_and_down() {
        let mut f = filled();
        f.set("env.add", &json!("tst")).unwrap();
        f.set("env.add", &json!("prod")).unwrap();
        let names = |f: &TemplateForm| f.draft.environments.iter().map(|e| e.name.clone()).collect::<Vec<_>>();
        let ro = |f: &TemplateForm, id: &str| f.rows().into_iter().find(|r| r.id == id).unwrap().read_only;
        assert!(ro(&f, "env.0.up") && !ro(&f, "env.0.down"), "the first cannot move up");
        assert!(!ro(&f, "env.1.up") && !ro(&f, "env.1.down"));
        assert!(!ro(&f, "env.2.up") && ro(&f, "env.2.down"), "the last cannot move down");
        f.set("env.2.up", &json!(true)).unwrap();
        assert_eq!(names(&f), ["stage", "prod", "tst"]);
        f.set("env.0.down", &json!(true)).unwrap();
        assert_eq!(names(&f), ["prod", "stage", "tst"]);
        f.set("env.0.up", &json!(true)).unwrap();
        f.set("env.2.down", &json!(true)).unwrap();
        assert_eq!(names(&f), ["prod", "stage", "tst"], "at the ends nothing moves");
        assert!(f.set("env.3.up", &json!(true)).is_err());
    }

    #[test]
    fn an_environments_unknown_members_survive_an_edit() {
        let t: Template = serde_json::from_value(json!({
            "name": "orders", "base_url": "https://orders.example", "auth": {"scheme": "none"},
            "environments": [{"name": "stage", "x_env": 1}, {"name": "prod", "x_env": 2}],
            "x_future": true
        }))
        .unwrap();
        let mut f = TemplateForm::edit(&t);
        f.set("env.1.protected", &json!(true)).unwrap();
        f.set("env.1.up", &json!(true)).unwrap();
        let s = snap(std::slice::from_ref(&t), &[]);
        let saved = serde_json::to_value(f.validate(&s).unwrap()).unwrap();
        assert_eq!(saved["environments"][0], json!({"name": "prod", "protected": true, "reads": "ask", "base_url": null, "x_env": 2}));
        assert_eq!(saved["environments"][1]["x_env"], 1);
        assert_eq!(saved["x_future"], true);
    }

    #[test]
    fn a_form_knows_whether_it_changed() {
        let mut f = TemplateForm::new();
        assert!(!f.changed());
        f.set("more", &json!(true)).unwrap();
        assert!(!f.changed(), "opening More changes nothing");
        f.set("name", &json!("orders")).unwrap();
        assert!(f.changed());
        f.set("name", &json!("")).unwrap();
        assert!(!f.changed(), "back as it was");
    }


    #[test]
    fn a_bound_key_finds_no_vault_form_set() {
        // Outside `--script` the command does not exist, so a keybinding
        // bound to it gets "command 'vault.form.set' not found" and changes nothing
        let mut r = crate::commands::CommandRegistry::default();
        for c in commands() {
            r.register(c);
        }
        assert!(r.get("vault.form.set").is_none(), "registered in a normal window");
        for id in ["vault.form.save", "vault.form.cancel", "vault.edit", "vault.openApi.chooseFile", "vault.openApi.fromUrl", "vault.openApi.refresh", "vault.openApi.remove"] {
            assert!(r.get(id).is_some(), "{id}");
        }
        let mut r = crate::commands::CommandRegistry::default();
        r.test_mode = true;
        for c in commands() {
            r.register(c);
        }
        assert!(r.get("vault.form.set").is_some(), "scripted tests keep it");
    }

    #[test]
    fn the_openapi_row_shows_no_user_info_and_a_files_name() {
        assert_eq!(source_shown("https://user:pw@api.example.com/v1/openapi.json#x"), "https://api.example.com/v1/openapi.json");
        assert_eq!(source_shown("http://u@127.0.0.1:8080/a?b=c"), "http://127.0.0.1:8080/a?b=c");
        assert_eq!(source_shown("/home/me/docs/orders.json"), "orders.json");
        assert_eq!(source_shown("C:\\docs\\orders.json"), "orders.json");
        assert_eq!(source_shown("a\u{7}b.json"), "a?b.json");
        assert_eq!(doc_text(None), "none");
        let r = OpenApiRef { source: "/x/api.json".into(), fetched: Some("2026-12-01T10:00:00Z".into()), sha256: Some("ab".into()), operations: Some(212), extra: Map::new() };
        assert_eq!(doc_text(Some(&r)), "api.json \u{b7} 212 operations \u{b7} fetched 2026-12-01");
    }

    #[test]
    fn the_ca_row_says_when_the_file_no_longer_matches_the_sealed_digest() {
        use ferrum_vault::seal::Drift;
        let mut t = filled().validate(&empty()).unwrap();
        t.ca_file = Some("/c/ca.pem".into());
        let mut s = snap(std::slice::from_ref(&t), &[]);
        let mut f = TemplateForm::edit(&t);
        f.ca = Some(("/c/ca.pem".into(), CaShown::Digest("b".repeat(64))));
        f.sync_snapshot(&s);
        assert_eq!(f.ca_text(), format!("SHA-256 {}", "b".repeat(16)), "matches: the digest only");
        s.drift.push(Drift { what: "orders: CA file content".into(), was: format!("/c/ca.pem {}", "a".repeat(64)), now: format!("/c/ca.pem {}", "b".repeat(64)), hash: String::new(), changed: true, grants_access: false, has_keys: false, removes_keys: false });
        f.sync_snapshot(&s);
        assert!(f.ca_text().ends_with(&format!("The file on disk no longer matches the sealed digest (sealed: SHA-256 {}).", "a".repeat(16))), "{}", f.ca_text());
        // another path in the draft: the sealed digest of the old one is not about it
        f.set("ca_file", &json!("/c/other.pem")).unwrap();
        f.sync_snapshot(&s);
        assert_eq!(f.ca_sealed, None);
    }

    #[test]
    fn the_draft_follows_the_services_openapi_reference() {
        let t = filled().validate(&empty()).unwrap();
        let mut f = TemplateForm::edit(&t);
        f.set("description", &json!("changed")).unwrap();
        let mut with = t.clone();
        with.openapi = Some(OpenApiRef { source: "/x/api.json".into(), fetched: None, sha256: Some("ab".into()), operations: Some(2), extra: Map::new() });
        f.sync_snapshot(&snap(std::slice::from_ref(&with), &[]));
        assert_eq!(f.draft.openapi, with.openapi);
        assert_eq!(f.draft.description, "changed", "the user's edits stay");
        f.set("description", &json!(t.description.clone())).unwrap();
        assert!(!f.changed(), "an attach is not a change of the form");
        assert!(f.set("openapi", &json!(null)).is_err(), "no field sets it");
    }

    /// Each auth name box says it is a name, what a name looks like and where the key goes;
    /// each scheme prefills its defaults.
    #[test]
    fn the_auth_boxes_say_they_are_names_and_where_the_key_goes() {
        let rows = |scheme: &str| -> Vec<(String, String, String, String)> {
            let mut f = filled();
            f.set("auth.scheme", &json!(scheme)).unwrap();
            f.rows().into_iter().filter(|r| r.id.starts_with("auth.") && r.id != "auth.scheme").map(|r| (r.id, r.label, r.value, r.hint)).collect()
        };
        let own = |id: &str, label: &str, value: &str, hint: &str| (id.to_string(), label.to_string(), value.to_string(), hint.to_string());
        let named = |example: &str| format!("A label for the key, like {example}. The key itself is entered when you add a connection.");
        assert_eq!(rows("bearer"), [own("auth.token", "Token field name", "token", &named("token"))]);
        assert_eq!(
            rows("basic"),
            [
                own("auth.username", "User name field name", "username", &named("username")),
                own("auth.password", "Password field name", "password", &named("password")),
                own("auth.username_is_secret", "User name is secret", "true", ""),
            ]
        );
        assert_eq!(
            rows("header"),
            [
                own("auth.header", "Header", "X-API-Key", "The header's name, like X-API-Key. Its value is the key, entered when you add a connection."),
                own("auth.prefix", "Prefix", "", "Text before the value, like Token"),
                own("auth.value", "Value field name", "value", &named("value")),
            ]
        );
        assert_eq!(
            rows("query"),
            [
                own("auth.param", "Query parameter", "api_key", "The parameter's name, like api_key. Its value is the key, entered when you add a connection."),
                own("auth.value", "Value field name", "value", &named("value")),
            ]
        );
        assert!(rows("none").is_empty());
        // a new form starts on Bearer with `token` filled in
        assert_eq!(TemplateForm::new().rows().into_iter().find(|r| r.id == "auth.token").map(|r| r.value), Some("token".to_string()));
    }

    /// The form fix: a key pasted into a name box leaves the draft at Save, and the refusal
    /// says what the box is; a mistyped name is kept for the user to fix, and never repeated.
    #[test]
    fn a_key_in_a_name_box_leaves_the_draft_and_a_mistyped_name_stays() {
        const CANARY: &str = "zq7canary";
        let key = format!("ifk_test_{CANARY}AbCdEfGhIjKlMnOpQrStUvWxYz0123456789+/AbCdEfGhIjKl");
        let s = empty();
        let field_box = |example: &str| format!("That looks like a key. This box is the field's name (for example {example}). The key itself is entered when you add a connection (Add Instance...).");
        // (scheme, field, value after, message)
        let cases: Vec<(&str, &str, &str, String)> = vec![
            ("bearer", "auth.token", "token", field_box("token")),
            ("basic", "auth.username", "username", field_box("username")),
            ("basic", "auth.password", "password", field_box("password")),
            ("header", "auth.value", "value", field_box("value")),
            ("header", "auth.header", "X-API-Key", key_in_name_box("the header's name", "X-API-Key")),
            ("query", "auth.value", "value", field_box("value")),
            ("query", "auth.param", "api_key", key_in_name_box("the query parameter's name", "api_key")),
            ("bearer", "name", "", key_in_name_box("the template's name", "orders")),
            ("bearer", "env.0.name", "", key_in_name_box("the environment's name", "stage")),
        ];
        for (scheme, field, after, message) in cases {
            let mut f = filled();
            f.set("auth.scheme", &json!(scheme)).unwrap();
            f.set(field, &json!(key)).unwrap();
            let (id, m) = f.validate(&s).unwrap_err();
            assert_eq!(id, field, "{field}: the refusal is on the box");
            assert!(!m.contains(CANARY), "{field}: the plain refusal does not repeat the value: {m}");
            let rev = f.rev;
            assert_eq!(f.clear_key(&id).as_deref(), Some(message.as_str()), "{field}");
            assert!(f.rev > rev, "{field}: the view's control follows");
            let row = f.rows().into_iter().find(|r| r.id == field).unwrap();
            assert_eq!(row.value, after, "{field}: emptied or back to its default");
            assert!(!f.dump().to_string().contains(CANARY), "{field}: not in the dump");
        }
        // a name the user can fix: refused without its text, and kept
        let mut f = filled();
        f.set("auth.token", &json!("My Token")).unwrap();
        let (id, m) = f.validate(&s).unwrap_err();
        assert_eq!((id.as_str(), m.as_str()), ("auth.token", "This field name is not valid: a-z, 0-9 and _, starting with a letter, at most 32."));
        assert_eq!(f.clear_key(&id), None, "a short name is not taken for a key");
        assert_eq!(f.rows().into_iter().find(|r| r.id == "auth.token").unwrap().value, "My Token", "kept for the user to fix");
        // the lists lose only the items that look like keys
        let mut f = filled();
        f.set("vars", &json!(format!("region, {key}"))).unwrap();
        let (id, _) = f.validate(&s).unwrap_err();
        assert_eq!(id, "vars");
        assert!(f.clear_key(&id).is_some_and(|m| m.starts_with(KEY_IN_NAME_BOX)));
        assert_eq!(f.draft.vars, ["region"]);
        // an Add environment row refused for a key says so (the view empties its control)
        let mut f = filled();
        let m = f.set("env.add", &json!(key)).unwrap_err();
        assert_eq!(m, key_in_name_box("the environment's name", "stage"));
        assert_eq!(f.set("env.add", &json!("Stage One")).unwrap_err(), "This environment name is not valid: a-z, 0-9 and -, starting with a letter, at most 32.");
    }

    /// A key that is also a valid name is cleared by
    /// its shape; every name box is cleared at once; a phrase is not a key; a fixed header's
    /// value that looks like a key is refused; text the form opened with is left alone.
    #[test]
    fn a_valid_name_shaped_like_a_key_is_cleared_and_every_box_at_once() {
        let hex = "d41d8cd98f00b204e9800998ecf8427e"; // a valid field name
        let s = empty();
        let mut f = filled();
        f.set("auth.token", &json!(hex)).unwrap();
        assert!(f.validate(&s).is_ok(), "a valid name: validation alone lets it through");
        let (id, m) = f.clear_keys().expect("cleared by its shape");
        assert_eq!((id.as_str(), m.as_str()), ("auth.token", key_in_name_box("the field's name", "token").as_str()));
        assert_eq!(f.rows().into_iter().find(|r| r.id == "auth.token").unwrap().value, "token");
        // two boxes: both are cleared, the first is named
        let mut f = filled();
        f.set("env.0.name", &json!("0f3a9c2e7b5d4f1a8c6e2b9d7a4f1c3e")).unwrap();
        f.set("auth.token", &json!(hex)).unwrap();
        let (id, _) = f.clear_keys().unwrap();
        assert_eq!(id, "env.0.name");
        assert_eq!((f.draft.environments[0].name.as_str(), f.draft.secret_fields()), ("", vec!["token"]));
        // a phrase gets the plain sentence and is kept
        let mut f = filled();
        f.set("name", &json!("Customer Orders Service")).unwrap();
        assert_eq!(f.clear_keys(), None);
        let (id, m) = f.validate(&s).unwrap_err();
        assert_eq!((id.as_str(), m.as_str()), ("name", "This template name is not valid: a-z, 0-9 and -, starting with a letter, at most 32."));
        assert_eq!(f.draft.name, "Customer Orders Service");
        // an edited template's own names are not touched
        let mut t = filled().validate(&s).unwrap();
        t.auth = Auth::Bearer { token: hex.into() };
        let mut f = TemplateForm::edit(&t);
        assert_eq!(f.clear_keys(), None, "accepted before: left alone");
        // a fixed header's value shaped like a key is refused, never kept
        let mut f = filled();
        let m = f.set("fixed_headers.add", &json!("X-Api-Key: sk_live_51HqZ2bExampleKey00001")).unwrap_err();
        assert_eq!(m, KEY_IN_FIXED_HEADER);
        assert!(m.starts_with(KEY_IN_NAME_BOX), "the view empties the row");
        assert!(f.draft.fixed_headers.is_empty());
        f.set("fixed_headers.add", &json!("Accept: application/json, text/plain, application/problem+json")).unwrap();
        assert_eq!(f.draft.fixed_headers.len(), 1, "a long value that is not a key stays allowed");
    }

    // ---------------------------------------------------------------- path rules

    fn rule(method: &str, path: &str, then: Then) -> PathRule {
        PathRule::new(method, path, then)
    }

    fn rule_of(f: &TemplateForm, i: usize) -> (String, String, String) {
        let r = &f.draft.path_rules[i];
        (r.method.clone(), r.path.clone(), decision_word(&r.then).to_string())
    }

    fn value_of(f: &TemplateForm, id: &str) -> Option<FormRow> {
        f.rows().into_iter().find(|r| r.id == id)
    }

    #[test]
    fn the_rules_rows_follow_the_environments_and_say_what_the_list_means() {
        let mut f = filled();
        let at = |f: &TemplateForm, id: &str| ids(f).iter().position(|x| x == id);
        assert_eq!(at(&f, RULES_ADD), at(&f, "env.add").map(|i| i + 1), "{:?}", ids(&f));
        assert!(at(&f, RULES_ADD) < at(&f, "auth.scheme"));
        let add = value_of(&f, RULES_ADD).unwrap();
        assert_eq!((add.label.as_str(), add.kind.clone(), add.value.as_str()), ("Add rule", FieldKind::Text, ""));
        assert!(add.hint.starts_with(NO_RULES), "{}", add.hint);
        f.set(RULES_ADD, &json!("/customers/*")).unwrap();
        f.set(RULES_ADD, &json!(" /reports/daily ")).unwrap();
        let rows: Vec<String> = ids(&f).into_iter().filter(|x| x.starts_with("path_rules.")).collect();
        assert_eq!(rows, ["path_rules.0.method", "path_rules.0.path", "path_rules.0.then", "path_rules.0.remove", "path_rules.1.method", "path_rules.1.path", "path_rules.1.then", "path_rules.1.remove", "path_rules.add"]);
        assert!(value_of(&f, RULES_ADD).unwrap().hint.starts_with(WITH_RULES));
        assert_eq!(rule_of(&f, 0), ("GET".into(), "/customers/*".into(), "allow".into()), "a new rule allows a GET");
        assert_eq!(rule_of(&f, 1).1, "/reports/daily", "trimmed");
        assert_eq!(value_of(&f, "path_rules.0.method").unwrap().kind, pick(&["*", "GET", "HEAD", "POST", "PUT", "PATCH", "DELETE"]));
        assert_eq!(value_of(&f, "path_rules.0.then").unwrap().kind, pick(&["allow", "ask", "block"]));
        assert_eq!(value_of(&f, "path_rules.1.remove").unwrap().kind, FieldKind::Button);
        assert!(!ids(&f).iter().any(|x| x.starts_with("path_rules.") && (x.ends_with(".up") || x.ends_with(".down"))), "the order of the list means nothing");
        assert!(f.changed());
    }

    #[test]
    fn rules_are_edited_and_removed() {
        let mut f = filled();
        for p in ["/a", "/b", "/c"] {
            f.set(RULES_ADD, &json!(p)).unwrap();
        }
        f.set("path_rules.1.path", &json!("/b/*")).unwrap();
        f.set("path_rules.1.method", &json!("HEAD")).unwrap();
        f.set("path_rules.2.then", &json!("block")).unwrap();
        assert_eq!(rule_of(&f, 1), ("HEAD".into(), "/b/*".into(), "allow".into()));
        assert_eq!(rule_of(&f, 2), ("*".into(), "/c".into(), "block".into()));
        f.set("path_rules.0.remove", &Value::Null).unwrap();
        assert_eq!(f.draft.path_rules.len(), 2);
        assert_eq!(rule_of(&f, 0), ("HEAD".into(), "/b/*".into(), "allow".into()));
        // the chosen method stays with its rule after the one before it went
        f.set("path_rules.0.then", &json!("ask")).unwrap();
        assert_eq!(rule_of(&f, 0).0, "HEAD");
        assert!(f.set("path_rules.5.path", &json!("/x")).is_err());
        assert!(f.set("path_rules.0.method", &json!("OPTIONS")).is_err());
        assert!(f.set("path_rules.0.then", &json!("deny")).is_err());
        assert!(f.set("path_rules.0.up", &Value::Null).is_err());
        assert_eq!(rule_of(&f, 0), ("HEAD".into(), "/b/*".into(), "ask".into()), "a refusal changes nothing");
    }

    #[test]
    fn a_method_nobody_chose_follows_the_decision() {
        let mut f = filled();
        f.set(RULES_ADD, &json!("/admin")).unwrap();
        assert_eq!(rule_of(&f, 0).0, "GET");
        f.set("path_rules.0.then", &json!("ask")).unwrap();
        assert_eq!(rule_of(&f, 0).0, "*", "an ask is for every method");
        f.set("path_rules.0.then", &json!("block")).unwrap();
        assert_eq!(rule_of(&f, 0).0, "*");
        f.set("path_rules.0.then", &json!("allow")).unwrap();
        assert_eq!(rule_of(&f, 0).0, "GET", "back to allow: never wider than it was added");
        // a chosen method is left alone
        f.set("path_rules.0.method", &json!("DELETE")).unwrap();
        f.set("path_rules.0.then", &json!("block")).unwrap();
        assert_eq!(rule_of(&f, 0).0, "DELETE");
        f.set("path_rules.0.method", &json!("GET")).unwrap();
        f.set("path_rules.0.then", &json!("ask")).unwrap();
        assert_eq!(rule_of(&f, 0).0, "GET", "GET was chosen");
        // the rules a template came with were chosen
        let mut t = filled().draft;
        t.path_rules = vec![rule("GET", "/a", Then::Allow)];
        let mut f = TemplateForm::edit(&t);
        f.set("path_rules.0.then", &json!("block")).unwrap();
        assert_eq!(rule_of(&f, 0).0, "GET");
    }

    #[test]
    fn a_rule_that_is_not_one_is_refused_on_its_row_and_nothing_is_saved() {
        let mut f = filled();
        for bad in ["customers", "", "/a*b", "/**/a", "/a b", "/a/../b", "/a?x=1"] {
            let e = f.set(RULES_ADD, &json!(bad)).unwrap_err();
            assert!(e.chars().next().is_some_and(char::is_uppercase) && !e.contains(bad) || bad.is_empty(), "{bad:?}: {e}");
        }
        assert!(f.draft.path_rules.is_empty(), "nothing was added");
        f.set(RULES_ADD, &json!("/customers/*")).unwrap();
        assert_eq!(f.set(RULES_ADD, &json!("/customers/*")).unwrap_err(), "This rule is listed already.");
        assert!(f.validate(&empty()).is_ok());
        // an edit is taken as typed and refused at Save, on its row
        f.set(RULES_ADD, &json!("/ok")).unwrap();
        f.set("path_rules.1.path", &json!("/a*b")).unwrap();
        let (field, m) = f.validate(&empty()).unwrap_err();
        assert_eq!(field, "path_rules.1.path");
        assert!(m.contains("* stands for one whole segment"), "{m}");
        f.set("path_rules.1.path", &json!("no-slash")).unwrap();
        let (field, m) = f.validate(&empty()).unwrap_err();
        assert_eq!((field.as_str(), m.as_str()), ("path_rules.1.path", "A path rule's pattern must start with / and be at most 512 bytes."));
        f.set("path_rules.1.path", &json!("/fine")).unwrap();
        assert_eq!(f.validate(&empty()).unwrap().path_rules, vec![rule("GET", "/customers/*", Then::Allow), rule("GET", "/fine", Then::Allow)]);
        // a rule of another version (a decision or a member this Ferrum does not know)
        let mut t = filled().draft;
        t.path_rules = vec![rule("GET", "/a", Then::Other("deny".into()))];
        assert_eq!(TemplateForm::edit(&t).validate(&empty()).unwrap_err().0, "path_rules.0.path");
    }

    #[test]
    fn the_list_takes_sixty_four_rules() {
        let mut f = filled();
        for i in 0..MAX_RULES {
            f.set(RULES_ADD, &json!(format!("/r{i}"))).unwrap();
        }
        assert!(value_of(&f, RULES_ADD).unwrap().read_only, "full");
        assert_eq!(f.set(RULES_ADD, &json!("/one-more")).unwrap_err(), "At most 64 path rules.");
        assert!(f.validate(&empty()).is_ok());
        let mut t = f.draft.clone();
        t.path_rules.push(rule("GET", "/one-more", Then::Allow));
        assert_eq!(TemplateForm::edit(&t).validate(&empty()).unwrap_err().0, RULES_ADD);
    }

    #[test]
    fn an_ask_or_block_under_an_allowed_wildcard_is_warned_about() {
        let warned = |list: &[PathRule], i: usize| rule_warnings(list, i).contains(RULE_UNDER_ALLOW);
        let allow = |p: &str| rule("GET", p, Then::Allow);
        // the name the rule spells out sits where the allow has a wildcard
        for (a, r) in [
            ("/reports/*", rule("GET", "/reports/export", Then::Ask)),
            ("/reports/*", rule("*", "/reports/export", Then::Block)),
            ("/reports/*", rule("HEAD", "/reports/export.csv", Then::Block)),
            ("/v1/**", rule("*", "/v1/admin/**", Then::Block)),
            ("/v1/**", rule("*", "/v1/admin", Then::Block)),
            ("/**", rule("*", "/admin", Then::Ask)),
            ("/customers/*/keys", rule("*", "/customers/7", Then::Block)),
            ("/customers/*/*", rule("*", "/customers/*/keys", Then::Block)),
            ("/a/*/c", rule("*", "/a/b", Then::Ask)),
        ] {
            assert!(warned(&[allow(a), r.clone()], 1), "allow {a} with {r:?}");
            assert!(warned(&[r.clone(), allow(a)], 0), "whatever the order: allow {a} with {r:?}");
            assert!(!rule_warnings(&[allow(a), r], 0).contains(RULE_UNDER_ALLOW), "the allow rule itself is not warned for it");
        }
        // no warning: the allow names the same segment, lies elsewhere, has no wildcard, or
        // is for other requests
        for (a, r) in [
            ("/reports/export", rule("*", "/reports/export", Then::Ask)),
            ("/reports/*", rule("*", "/reports/*", Then::Ask)),
            ("/reports/*", rule("*", "/reports/a/b", Then::Block)),
            ("/reports/*", rule("*", "/other/export", Then::Block)),
            ("/reports/*", rule("*", "/reports", Then::Block)),
            ("/customers/*", rule("*", "/customers/*/keys", Then::Block)),
            ("/reports/*", rule("DELETE", "/reports/export", Then::Block)),
            ("/reports/*", rule("*", "/reports/a%20b", Then::Block)),
        ] {
            assert!(!warned(&[allow(a), r.clone()], 1), "allow {a} with {r:?}");
        }
        // a rule of a read method covers every read: an allow for HEAD or a POST meets it
        assert!(warned(&[rule("HEAD", "/r/*", Then::Allow), rule("GET", "/r/x", Then::Ask)], 1));
        assert!(warned(&[rule("POST", "/r/*", Then::Allow), rule("GET", "/r/x", Then::Ask)], 1));
        assert!(!warned(&[rule("PUT", "/r/*", Then::Allow), rule("GET", "/r/x", Then::Ask)], 1));
        assert!(warned(&[rule("*", "/r/*", Then::Allow), rule("DELETE", "/r/x", Then::Block)], 1));
    }

    #[test]
    fn a_whole_subtree_and_a_write_only_rule_are_warned_about() {
        let w = |r: PathRule| rule_warnings(&[r], 0);
        assert_eq!(w(rule("GET", "/v1/**", Then::Allow)), "Allows every path under /v1.");
        assert_eq!(w(rule("*", "/a/b/**", Then::Allow)), "Allows every path under /a/b.");
        assert_eq!(w(rule("GET", "/**", Then::Allow)), RULE_EVERY_PATH);
        assert_eq!(w(rule("GET", "/v1/*", Then::Allow)), "");
        assert_eq!(w(rule("*", "/v1/**", Then::Block)), "", "a block of a subtree is what it is for");
        for m in ["POST", "PUT", "PATCH", "DELETE"] {
            assert_eq!(w(rule(m, "/admin", Then::Block)), RULE_WRITES_ONLY, "{m}");
            assert_eq!(w(rule(m, "/admin", Then::Ask)), RULE_WRITES_ONLY, "{m}");
            assert_eq!(w(rule(m, "/admin", Then::Allow)), "", "{m}");
        }
        for m in ["*", "GET", "HEAD"] {
            assert_eq!(w(rule(m, "/admin", Then::Block)), "", "{m}");
        }
        // both at once, on the rule's row
        let list = [rule("*", "/r/*", Then::Allow), rule("DELETE", "/r/x", Then::Block)];
        assert_eq!(rule_warnings(&list, 1), format!("{RULE_UNDER_ALLOW} {RULE_WRITES_ONLY}"));
        let mut f = filled();
        f.draft.path_rules = list.to_vec();
        assert_eq!(value_of(&f, "path_rules.1.path").unwrap().hint, rule_warnings(&list, 1));
        assert_eq!(value_of(&f, "path_rules.0.path").unwrap().hint, "");
        assert!(f.validate(&empty()).is_ok(), "a warning refuses nothing");
    }

    #[test]
    fn the_add_row_says_a_locked_vault_is_needed_for_the_rules() {
        let mut f = filled();
        f.locked = true;
        assert!(value_of(&f, RULES_ADD).unwrap().hint.ends_with(LOCKED_HINT));
    }
}
