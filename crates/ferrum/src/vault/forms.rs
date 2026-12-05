//! The template form's model (add and edit a connection template);
//! dumped as `/vault/form`. `form_view` paints it.
//!
//! * The form edits a draft [`Template`]; [`TemplateForm::rows`] lists its fields in a
//!   fixed order, each with a field id that `vault.form.set` takes.
//! * The `auth.*` rows hold the NAMES of the auth fields (`token`, `secret_key`), never a
//!   value: no secret ever enters the form or its dump.
//! * [`TemplateForm::validate`] is `Template::validate` plus the form's own rules, and names
//!   the field a refusal belongs to. Names use the model's `check_*` functions.
//! * Save sends `SaveTemplate`; nothing is sent to any network.

use super::st;
use crate::modal::Modal;
use crate::notify::Level;
use crate::workbench::Workbench;
use ferrum_vault::engine::url::{parse_base, substitute};
use ferrum_vault::model::{
    Auth, Environment, ExtraSecretHeader, Limits, MAX_ENVIRONMENTS, MAX_EXTRA_SECRET_HEADERS, MAX_NOTES, METHODS, ModelError, Reads, Reference, Template, TestRequest,
    check_environment_name, check_field_name, check_template_name,
};
use ferrum_vault::service::{Command, Snapshot};
use ferrum_gfx::Cx;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};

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
/// The hint under Variables (comma-separated names, used as `{name}` in base URLs).
pub const VARS_HINT: &str = "Not secret. Shown in the UI and given to the agent.";
/// The refusal of notes longer than [`MAX_NOTES`].
pub const NOTES_LIMIT: &str = "Notes are limited to 32 KiB.";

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
        Ok(_) => Ok(()),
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
            openapi: None,
            allow_http: false,
            allow_encoded_slash: false,
            ca_file: None,
            log_bodies: false,
            log_query_values: false,
            allow_in_routines: false,
            vars: Vec::new(),
            extra: Map::new(),
        };
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        TemplateForm { base: draft.clone(), draft, original: None, error: None, more: false, rev: 0, saving: false, focus: None, id }
    }

    /// Edit `t` (members this Ferrum does not know are kept). Its name is read-only: Rename...
    /// renames.
    pub fn edit(t: &Template) -> TemplateForm {
        TemplateForm { draft: t.clone(), base: t.clone(), original: Some(t.name.clone()), ..TemplateForm::new() }
    }

    /// This form among the forms opened in this process.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// The draft differs from the template the form opened with.
    pub fn changed(&self) -> bool {
        self.draft != self.base
    }

    pub fn rows(&self) -> Vec<FormRow> {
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
        v.push(row("auth.scheme", "Auth", pick(&SCHEMES), scheme_word(&t.auth), "", 0));
        let field = "The field's name, not its value";
        match &t.auth {
            Auth::Bearer { token } => v.push(row("auth.token", "Token field", FieldKind::Text, token, field, 1)),
            Auth::Basic { username, password, username_is_secret } => {
                v.push(row("auth.username", "User name field", FieldKind::Text, username, field, 1));
                v.push(row("auth.password", "Password field", FieldKind::Text, password, field, 1));
                v.push(row("auth.username_is_secret", "User name is secret", FieldKind::Check, b(*username_is_secret), "", 1));
            }
            Auth::Header { header, prefix, value } => {
                v.push(row("auth.header", "Header", FieldKind::Text, header, "", 1));
                v.push(row("auth.prefix", "Prefix", FieldKind::Text, prefix.clone().unwrap_or_default(), "Text before the value, like Token", 1));
                v.push(row("auth.value", "Value field", FieldKind::Text, value, field, 1));
            }
            Auth::Query { param, value } => {
                v.push(row("auth.param", "Query parameter", FieldKind::Text, param, "", 1));
                v.push(row("auth.value", "Value field", FieldKind::Text, value, field, 1));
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
        v.push(row("notes", "Notes for the agent", FieldKind::MultiLine, &t.notes, "At most 32 KiB", 0));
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
        v.push(row("ca_file", "Extra CA certificate file", FieldKind::Text, t.ca_file.clone().unwrap_or_default(), "", 0));
        v.push(row("log_bodies", "Log request and response bodies", FieldKind::Switch, b(t.log_bodies), "", 0));
        v.push(row("log_query_values", "Log query values", FieldKind::Switch, b(t.log_query_values), "", 0));
        v.push(row("allow_in_routines", "Allow in routines", FieldKind::Switch, b(t.allow_in_routines), "", 0));
        v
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
                check_environment_name(&name).map_err(|e| sentence(&e.0))?;
                if t.environment(&name).is_some() {
                    return Err(format!("The environment '{name}' is listed already."));
                }
                if t.environments.len() >= MAX_ENVIRONMENTS {
                    return Err(format!("At most {MAX_ENVIRONMENTS} environments."));
                }
                t.environments.push(Environment::new(&name));
            }
            "auth.scheme" => {
                let w = text(value)?;
                let a = scheme(&w).ok_or_else(|| format!("'{w}' is not an auth scheme."))?;
                if scheme_word(&t.auth) != w {
                    t.auth = a;
                }
            }
            "auth.token" | "auth.username" | "auth.password" | "auth.username_is_secret" | "auth.header" | "auth.prefix" | "auth.value" | "auth.param" => {
                let scheme = scheme_word(&t.auth);
                let slot: Option<&mut String> = match (&mut t.auth, field) {
                    (Auth::Bearer { token }, "auth.token") => Some(token),
                    (Auth::Basic { username, .. }, "auth.username") => Some(username),
                    (Auth::Basic { password, .. }, "auth.password") => Some(password),
                    (Auth::Basic { username_is_secret, .. }, "auth.username_is_secret") => {
                        *username_is_secret = flag(value)?;
                        return Ok(());
                    }
                    (Auth::Header { header, .. }, "auth.header") => Some(header),
                    (Auth::Header { prefix, .. }, "auth.prefix") => {
                        // the prefix keeps its spaces ("Token ")
                        let p = text(value)?;
                        *prefix = (!p.is_empty()).then_some(p);
                        return Ok(());
                    }
                    (Auth::Header { value: v, .. } | Auth::Query { value: v, .. }, "auth.value") => Some(v),
                    (Auth::Query { param, .. }, "auth.param") => Some(param),
                    _ => None,
                };
                let slot = slot.ok_or_else(|| format!("The {scheme} scheme has no {field}."))?;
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
                alone(|p| p.extra_secret_headers = vec![h.clone()]).map_err(|e| sentence(&e.0))?;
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
            return refuse("name", format!("A template named '{}' exists", t.name));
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
                return refuse(format!("env.{i}.name"), format!("The environment '{}' is listed twice", e.name));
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
            Auth::Basic { username, password, .. } => vec![("auth.username", username), ("auth.password", password)],
            Auth::Header { value, .. } | Auth::Query { value, .. } => vec![("auth.value", value)],
            Auth::None => vec![],
        };
        for (i, (id, n)) in names.iter().enumerate() {
            check_field_name(n).or_else(|e| refuse(*id, e.0))?;
            if names[..i].iter().any(|(_, o)| o == n) {
                return refuse(*id, format!("The field '{n}' is used twice"));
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

    /// `/vault/form`: the rows, the refusal shown, whether More is open, the name
    /// being edited (null: a new template), whether Save is in flight. Field names only:
    /// never a value.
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
    wb.agent.custom.form = None;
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

/// `vault.form.set {"field", "value", "confirmed"?}`. Turning on plain HTTP asks
/// first (unless confirmed under `vault.test.confirmed`); the draft changes only on Allow.
fn form_set(wb: &mut Workbench, a: &Value) {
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
}

/// `vault.form.save`: validate, then send `SaveTemplate`. Success closes the form and
/// selects the template's row; a refusal stays on the form.
fn save(wb: &mut Workbench) {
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
    let checked = f.validate(&snap);
    let replaces = f.original.clone();
    let Some(f) = st(wb).form.as_mut() else { return };
    let template = match checked {
        Ok(t) => t,
        Err(e) => {
            f.error = Some(e);
            return;
        }
    };
    f.saving = true;
    f.error = None;
    let name = template.name.clone();
    // a template the sealed copy does not hold shows its settings first (the review step);
    // the form stays open, saving, until the answer; a cancelled review leaves it as it was
    let make = move |_: &mut Workbench, seen| Command::SaveTemplate { template: template.clone(), ca_seen: None, seen, replaces: replaces.clone() };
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
            Err(e) => f.error = Some((SAVE_FIELD.into(), sentence(&e.message))),
        }
    }).on_cancel(cancelled));
}

/// Register the form's commands.
pub fn register(wb: &mut Workbench) {
    use crate::commands::Command as Cmd;
    wb.commands.register(
        Cmd::new("vault.addTemplate", "Add Connection Template...", |wb, cx, _| {
            super::ensure_started(wb);
            open(wb, cx, TemplateForm::new());
        })
        .category("Vault"),
    );
    wb.commands.register(Cmd::new("vault.edit", "Edit Connection...", |wb, cx, a| edit(wb, cx, a, None)).hidden());
    wb.commands.register(Cmd::new("vault.openNotes", "Open API Notes", |wb, cx, a| edit(wb, cx, a, Some("notes"))).hidden());
    wb.commands.register(Cmd::new("vault.form.set", "Set Connection Template Field", |wb, _cx, a| form_set(wb, a)).hidden());
    wb.commands.register(Cmd::new("vault.form.save", "Save Connection Template", |wb, _cx, _| save(wb)).hidden());
    wb.commands.register(
        Cmd::new("vault.form.cancel", "Cancel Connection Template", |wb, _cx, _| {
            st(wb).form = None;
        })
        .hidden(),
    );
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
        Snapshot { rev: 1, connections, folders: Folders::default(), vault: VaultState::Locked, kind: None, elsewhere: false, previous: Default::default(), drift: Vec::new(), dir: None, notices: Vec::new() }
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
            "name", "description", "base_url", "has_projects", "env.add", "auth.scheme", "auth.token", "methods.GET", "methods.HEAD", "methods.POST", "methods.PUT", "methods.PATCH",
            "methods.DELETE", "test.method", "limits.per_second", "limits.concurrent", "limits.timeout_secs", "notes", "more",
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
        assert!(m.contains("orders"), "{m}");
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

}
