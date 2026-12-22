//! The connection model: templates × projects × environments,
//! instances and their names, the per-folder switches. Plain data with `serde`; members a
//! newer Ferrum wrote and this one does not know are kept on rewrite (`extra`). Nothing
//! here holds a secret: the values are in the vault, an instance only records which fields
//! are set, their lengths and dates.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::engine::path_rules::{self, PathRule};

pub const MAX_TEMPLATES: usize = 64;
pub const MAX_INSTANCES_PER_TEMPLATE: usize = 2000;
pub const MAX_INSTANCES: usize = 10_000;
pub const MAX_ENVIRONMENTS: usize = 16;
pub const MAX_NOTES: usize = 32 * 1024;
pub const MAX_EXTRA_SECRET_HEADERS: usize = 3;
/// Item counts checked when `connections.json` is loaded and saved (a file over
/// one is refused whole, naming the file and the limit). Each is well above real use.
/// Variables of one template.
pub const MAX_VARS: usize = 32;
/// `read_posts` of one template.
pub const MAX_READ_POSTS: usize = 256;
/// Fixed headers of one template.
pub const MAX_FIXED_HEADERS: usize = 64;
/// `agent_headers` of one template.
pub const MAX_AGENT_HEADERS: usize = 64;
/// Variables, plain fields or set fields of one instance (each).
pub const MAX_INSTANCE_FIELDS: usize = 64;
/// `folders.json` entries (folders) on load and save...
pub const MAX_FOLDER_ENTRIES: usize = 10_000;
/// ...and switches, or read grants, of one entry on load (a Ferrum save never writes more than
/// [`MAX_FOLDER_ITEMS`] grants; an entry between the two loads and is one review row).
pub const MAX_FOLDER_LOAD_ITEMS: usize = 1024;
/// `folders.json` bounds: a folder key, a switch's name or a grant pattern longer
/// than this many bytes...
pub const MAX_FOLDER_TEXT: usize = 4096;
/// ...a folder entry with more switches, or more `reads` entries, than this...
pub const MAX_FOLDER_ITEMS: usize = 256;
/// ...or a folder past this many that the sealed copy does not have, is never adopted and
/// never expanded into a row per item: it is one row, and Confirm removes it.
pub const MAX_FOLDERS: usize = 1024;
pub const METHODS: [&str; 6] = ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE"];
pub const RESERVED_TEMPLATE_NAMES: [&str; 2] = ["ferrum", "mcp"];

/// A refused name, reference, template or instance; the message is one sentence for the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelError(pub String);

impl fmt::Display for ModelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ModelError {}

fn err<T>(s: impl Into<String>) -> Result<T, ModelError> {
    Err(ModelError(s.into()))
}

fn lower_alnum(b: u8) -> bool {
    b.is_ascii_lowercase() || b.is_ascii_digit()
}

// No message of this module repeats what was typed into a name box: a key pasted into the wrong box is never shown back, logged or dumped. A
// message says what is wrong and what a name may hold; a value is shown only when it is one
// of a fixed set of words (`GET`, `env`).

/// A byte of a template or environment name (`[a-z0-9-]`).
pub fn env_name_byte(b: u8) -> bool {
    lower_alnum(b) || b == b'-'
}

/// A byte of a field or variable name (`[a-z0-9_]`).
pub fn field_name_byte(b: u8) -> bool {
    lower_alnum(b) || b == b'_'
}

/// A byte of a project name (`[a-z0-9._-]`).
pub fn project_name_byte(b: u8) -> bool {
    lower_alnum(b) || matches!(b, b'.' | b'_' | b'-')
}

/// A byte of a header name (`[A-Za-z0-9-]`).
pub fn header_name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-'
}

/// A byte of a query parameter name (`[A-Za-z0-9._-]`).
pub fn query_param_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')
}

/// At least this many bytes with one outside a name's alphabet is taken for a key.
pub const KEY_LIKE_MIN: usize = 20;

/// Prefixes of common API keys and tokens (compared in lower case; `AKIA` as written).
const KEY_PREFIXES: [&str; 9] = ["sk-", "pk-", "sk_", "pk_", "ghp_", "github_pat_", "glpat-", "xox", "eyj"];

/// The SHAPE of a key, whatever box it is in (the form fix): at least 24
/// characters with more than 2 digits (32/40/64-character hex keys, base64 keys, UUIDs, JWTs,
/// `ifk_test_...`), or a common key prefix (`sk-`, `sk_live_`, `ghp_`, `github_pat_`,
/// `glpat-`, `xox`, a JWT's `eyJ`, AWS's `AKIA`). A name that a person types (`token`, `prod-eu-west-1`, `orders2024`) is short or has
/// few digits; one that is refused costs a retype. Shared by every name box and the import's
/// name cells (`import::looks_like_key`).
pub fn looks_like_key(s: &str) -> bool {
    let s = s.trim();
    let lower = s.to_ascii_lowercase();
    (s.chars().count() >= 24 && s.chars().filter(char::is_ascii_digit).count() > 2) || KEY_PREFIXES.iter().any(|p| lower.starts_with(p)) || s.starts_with("AKIA")
}

/// The text of a name box looks like a key pasted into the wrong box: by its shape
/// ([`looks_like_key`], even when it is a valid name), or, refused as a name, it is longer
/// than the box's limit (`max` bytes) or at least [`KEY_LIKE_MIN`] bytes with a byte outside
/// the name's alphabet. Text with whitespace is a phrase, never a key (it gets the plain
/// "not valid" sentence and is kept).
pub fn looks_like_a_key(s: &str, max: usize, alphabet: fn(u8) -> bool) -> bool {
    let s = s.trim();
    if s.chars().any(char::is_whitespace) {
        return false;
    }
    looks_like_key(s) || s.len() > max || (s.len() >= KEY_LIKE_MIN && !s.bytes().all(alphabet))
}

/// What a name box says after it was emptied because its text looked like a key: `what` is
/// the box ("the field's name"), `example` a name it could hold ("token").
pub fn key_in_name_box(what: &str, example: &str) -> String {
    format!("That looks like a key. This box is {what} (for example {example}). The key itself is entered when you add a connection (Add Instance...).")
}

/// A placeholder's name as a message may show it: `{name}` when it is a valid variable name
/// that does not look like a key (so never a pasted key), else "a placeholder".
pub fn placeholder_shown(name: &str) -> String {
    if check_field_name(name).is_ok() && !looks_like_key(name) { format!("{{{name}}}") } else { "a placeholder".into() }
}

/// `[a-z][a-z0-9-]{0,31}`, not `ferrum` or `mcp`.
pub fn check_template_name(s: &str) -> Result<(), ModelError> {
    check_env_like(s, "template")?;
    if RESERVED_TEMPLATE_NAMES.contains(&s) {
        // (only `ferrum` or `mcp`: a fixed word, never what was typed otherwise)
        return err(format!("the name '{s}' is reserved"));
    }
    Ok(())
}

/// `[a-z][a-z0-9-]{0,31}`.
pub fn check_environment_name(s: &str) -> Result<(), ModelError> {
    check_env_like(s, "environment")
}

fn check_env_like(s: &str, what: &str) -> Result<(), ModelError> {
    let b = s.as_bytes();
    if b.is_empty() || b.len() > 32 || !b[0].is_ascii_lowercase() || !b.iter().all(|&c| env_name_byte(c)) {
        return err(format!("this {what} name is not valid: a-z, 0-9 and -, starting with a letter, at most 32"));
    }
    Ok(())
}

/// `[a-z0-9][a-z0-9._-]{0,63}` (so never `.` or `..`).
pub fn check_project_name(s: &str) -> Result<(), ModelError> {
    let b = s.as_bytes();
    if b.is_empty() || b.len() > 64 || !lower_alnum(b[0]) || !b.iter().all(|&c| project_name_byte(c)) {
        return err("this project name is not valid: a-z, 0-9, '.', '_' and -, starting with a letter or digit, at most 64");
    }
    Ok(())
}

/// A secret or plain auth field name, and a variable name: `[a-z][a-z0-9_]{0,31}`.
pub fn check_field_name(s: &str) -> Result<(), ModelError> {
    let b = s.as_bytes();
    if b.is_empty() || b.len() > 32 || !b[0].is_ascii_lowercase() || !b.iter().all(|&c| field_name_byte(c)) {
        return err("this field name is not valid: a-z, 0-9 and _, starting with a letter, at most 32");
    }
    Ok(())
}

/// A project or environment name as imported ("Big Catalog_2") → its normal form
/// ("big-catalog-2"): trimmed, lower case, spaces and `_` to `-`.
pub fn normalise_name(s: &str) -> String {
    s.trim().chars().map(|c| if c == ' ' || c == '_' { '-' } else { c.to_ascii_lowercase() }).collect()
}

// ---------------------------------------------------------------------------------------
// Quick keys

/// Names a quick key may not have (the local address's own words).
pub const RESERVED_QUICK_NAMES: [&str; 1] = ["vault"];

/// A quick key's name or address that has a key's shape (the form fix's sentence).
pub const KEY_SHAPED: &str = "That looks like a key.";

/// A quick key's reserved name.
pub const QUICK_RESERVED: &str = "That name is used by Ferrum.";

/// An address whose path holds a key's shape.
pub const ADDRESS_PATH_KEY: &str = "This address holds a key in its path. Ferrum cannot keep that path; type the address without it.";

/// A Basic template with an empty password field name (the key sent as the user name,
/// `curl -u <key>:`) whose user name is not a secret: it would hold no key at all.
pub const BASIC_NEEDS_A_SECRET: &str = "A Basic connection with no password sends the key as the user name: the user name must be secret.";

/// A quick key's template has one environment and no projects.
pub const QUICK_NOT_SINGLE: &str = "A key added this way is one connection: one environment, no projects.";

/// The name typed in Add key as the form shows it: lower case, spaces and `_` to `-`; no
/// other change (the template name rule then judges it).
pub fn quick_name(typed: &str) -> String {
    typed.chars().flat_map(|c| if c == ' ' || c == '_' { vec!['-'] } else { c.to_lowercase().collect() }).collect()
}

/// A single connection: a template without projects that has exactly one environment
/// (derived, never stored).
pub fn is_single(t: &Template) -> bool {
    !t.has_projects && t.environments.len() == 1
}

/// The shape of an environment variable's name that every shell and system takes.
pub fn env_name_ok(name: &str) -> bool {
    name.len() <= 64 && !name.starts_with(|c: char| c.is_ascii_digit()) && !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// A quick key's name: a key's shape first (the name box's rule; the text is never repeated),
/// then Ferrum's own words, then the template name rule. The sentences are fixed.
pub fn check_quick_name(name: &str) -> Result<(), String> {
    if looks_like_a_key(name, 32, env_name_byte) {
        return Err(KEY_SHAPED.into());
    }
    if RESERVED_QUICK_NAMES.contains(&name) {
        return Err(QUICK_RESERVED.into());
    }
    check_template_name(name).map_err(|e| e.0)
}

/// A quick key's address: a key's shape typed alone, then the base URL rule as the
/// engine applies it (no user name or password, no query or fragment, no `.` or `..`, https
/// unless loopback), then a host label or any path segment (or `name=value` part of one) with
/// a key's shape.
/// The sentences are fixed: the text is never repeated (it may hold a key).
pub fn check_quick_address(url: &str, allow_http: bool) -> Result<(), String> {
    let lower = url.get(..8).unwrap_or(url).to_ascii_lowercase();
    if !lower.starts_with("https://") && !lower.starts_with("http://") && looks_like_a_key(url, 2048, |b| b.is_ascii_graphic()) {
        return Err(KEY_SHAPED.into());
    }
    let base = crate::engine::url::parse_base(url, allow_http).map_err(|e| e.reason().to_string())?;
    if base.host().split('.').any(looks_like_key) {
        return Err(KEY_SHAPED.into());
    }
    let keyed = base.prefix().split('/').any(|seg| looks_like_key(seg) || seg.split([';', '=', ',', '&']).any(looks_like_key));
    if keyed {
        return Err(ADDRESS_PATH_KEY.into());
    }
    Ok(())
}

/// A quick key's plain value (the Basic user name), written unsealed where agents can read
/// it: a key's shape is refused with a fixed sentence.
pub fn check_quick_user(name: &str) -> Result<(), String> {
    if looks_like_key(name) { Err(KEY_SHAPED.into()) } else { Ok(()) }
}

/// The template a quick key is: no projects, one environment
/// `default` (not protected; reads `allow` when `reads_allow`, else `ask`: the caller's choice), methods GET HEAD POST PUT PATCH, limits 5 per second, 4 at once, 30 s, no test
/// request, https only. The errors are fixed sentences.
pub fn quick_template(name: &str, base_url: &str, auth: Auth, reads_allow: bool) -> Result<Template, String> {
    check_quick_name(name)?;
    check_quick_address(base_url, false)?;
    let mut env = Environment::new("default");
    env.reads = if reads_allow { Reads::Allow } else { Reads::Ask };
    let t = Template {
        name: name.to_string(),
        description: String::new(),
        base_url: base_url.to_string(),
        has_projects: false,
        environments: vec![env],
        auth,
        extra_secret_headers: Vec::new(),
        methods: d_methods(),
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
    t.validate().map_err(|e| e.0)?;
    Ok(t)
}

/// Header names a template may never set.
fn header_forbidden_for_template(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    matches!(n.as_str(), "host" | "content-length" | "transfer-encoding" | "connection" | "cookie") || n.starts_with("proxy-")
}

/// Header names the agent may never set, so a template may not
/// list them in `agent_headers` either.
fn header_forbidden_for_agent(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    header_forbidden_for_template(&n) || n == "authorization" || n == "forwarded" || n.starts_with("x-forwarded-")
}

/// `[A-Za-z0-9-]{1,64}`.
pub fn check_header_name(s: &str) -> Result<(), ModelError> {
    if s.is_empty() || s.len() > 64 || !s.bytes().all(header_name_byte) {
        return err("this header name is not valid: A-Z, a-z, 0-9 and -, at most 64");
    }
    Ok(())
}

fn check_header_value(v: &str) -> Result<(), ModelError> {
    if v.len() > 1024 || !v.bytes().all(|b| (0x20..0x7f).contains(&b)) {
        return err("a header's value (or its prefix) must be visible ASCII, at most 1024 bytes");
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------
// References

/// The name of one instance: `template/project/environment`, or `template/environment` for
/// a template without projects. Compared exactly.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Reference {
    pub template: String,
    pub project: Option<String>,
    pub environment: String,
}

impl Reference {
    pub fn new(template: &str, project: Option<&str>, environment: &str) -> Result<Self, ModelError> {
        check_env_like(template, "template")?;
        if let Some(p) = project {
            check_project_name(p)?;
        }
        check_environment_name(environment)?;
        Ok(Reference { template: template.into(), project: project.map(Into::into), environment: environment.into() })
    }

    pub fn parse(s: &str) -> Result<Self, ModelError> {
        let parts: Vec<&str> = s.split('/').collect();
        match parts.as_slice() {
            [t, e] => Reference::new(t, None, e),
            [t, p, e] => Reference::new(t, Some(p), e),
            _ => err("this is not a connection name (template/project/environment)"),
        }
    }
}

impl fmt::Display for Reference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.project {
            Some(p) => write!(f, "{}/{}/{}", self.template, p, self.environment),
            None => write!(f, "{}/{}", self.template, self.environment),
        }
    }
}

// ---------------------------------------------------------------------------------------
// Templates

/// Whether reads in an environment run without a card. Default `ask`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Reads {
    #[default]
    Ask,
    Allow,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Environment {
    pub name: String,
    #[serde(default)]
    pub protected: bool,
    #[serde(default)]
    pub reads: Reads,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Environment {
    pub fn new(name: &str) -> Self {
        Environment { name: name.into(), protected: false, reads: Reads::Ask, base_url: None, extra: Map::new() }
    }
}

fn d_token() -> String {
    "token".into()
}
fn d_username() -> String {
    "username".into()
}
fn d_password() -> String {
    "password".into()
}
fn d_value() -> String {
    "value".into()
}
fn d_true() -> bool {
    true
}

/// The auth scheme and the names of its fields. The field names
/// are the template's own; the defaults are `token`, `username` / `password`, `value`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "scheme", rename_all = "lowercase")]
pub enum Auth {
    /// `Authorization: Bearer <token>`.
    Bearer {
        #[serde(default = "d_token")]
        token: String,
    },
    /// `Authorization: Basic <base64(username ":" password)>`. With `username_is_secret:
    /// false` the user name is a plain per-instance value ([`Instance::plain`]). An empty
    /// `password` (field name) with a secret user name: no password is stored and the empty
    /// one is sent, so the user name is the one key (`curl -u <key>:`).
    Basic {
        #[serde(default = "d_username")]
        username: String,
        #[serde(default = "d_password")]
        password: String,
        #[serde(default = "d_true")]
        username_is_secret: bool,
    },
    /// `<header>: <prefix><value>`.
    Header {
        header: String,
        #[serde(default)]
        prefix: Option<String>,
        #[serde(default = "d_value")]
        value: String,
    },
    /// `<param>=<value>` appended to the query.
    Query {
        param: String,
        #[serde(default = "d_value")]
        value: String,
    },
    None,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtraSecretHeader {
    pub header: String,
    pub field: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TestRequest {
    pub method: String,
    pub path: String,
    #[serde(default = "d_expect")]
    pub expect: String,
}

fn d_expect() -> String {
    "200-299".into()
}

impl TestRequest {
    /// The expected statuses: `"200-299"`, `"200"`, `"200,204,300-399"`.
    pub fn expects(&self, status: u16) -> bool {
        parse_expect(&self.expect).is_ok_and(|r| r.iter().any(|&(a, b)| (a..=b).contains(&status)))
    }
}

fn parse_expect(s: &str) -> Result<Vec<(u16, u16)>, ModelError> {
    let mut out = Vec::new();
    for part in s.split(',') {
        let part = part.trim();
        let (a, b) = part.split_once('-').unwrap_or((part, part));
        let p = |x: &str| x.trim().parse::<u16>().ok().filter(|v| (100..=599).contains(v));
        match (p(a), p(b)) {
            (Some(a), Some(b)) if a <= b => out.push((a, b)),
            _ => return err("the expected statuses are not a list of statuses (like 200-299)"),
        }
    }
    Ok(out)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    #[serde(default = "d_rate")]
    pub per_second: u32,
    #[serde(default = "d_concurrent")]
    pub concurrent: u32,
    #[serde(default = "d_timeout")]
    pub timeout_secs: u32,
    /// Agents' calls allowed in any 24 hours (None: no budget). Past it, each call waits on a
    /// card (Stop, the default, or Allow More). Counted in the vault (`crate::usage`); the
    /// user's own Save and Test calls do not count. The one member the sealed copy keeps
    /// (`crate::seal::sealable`): agents are judged on the stricter of the copy's and the files'.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub per_day: Option<u32>,
}

/// The largest budget a key can have (calls in 24 hours).
pub const MAX_PER_DAY: u32 = 1_000_000;

fn d_rate() -> u32 {
    5
}
fn d_concurrent() -> u32 {
    4
}
fn d_timeout() -> u32 {
    30
}

impl Default for Limits {
    fn default() -> Self {
        Limits { per_second: 5, concurrent: 4, timeout_secs: 30, per_day: None }
    }
}

/// The stored OpenAPI document's source, digest and operation count (the document itself
/// is a separate file).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpenApiRef {
    pub source: String,
    #[serde(default)]
    pub fetched: Option<String>,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub operations: Option<u64>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn d_methods() -> Vec<String> {
    ["GET", "HEAD", "POST", "PUT", "PATCH"].iter().map(|s| s.to_string()).collect()
}

/// A connection type.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Template {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub base_url: String,
    #[serde(default)]
    pub has_projects: bool,
    pub environments: Vec<Environment>,
    pub auth: Auth,
    #[serde(default)]
    pub extra_secret_headers: Vec<ExtraSecretHeader>,
    /// GET, HEAD, POST, PUT, PATCH by default; DELETE off.
    #[serde(default = "d_methods")]
    pub methods: Vec<String>,
    /// `POST` path patterns that are reads (path-pattern syntax, `*` = one segment).
    #[serde(default)]
    pub read_posts: Vec<String>,
    #[serde(default)]
    pub fixed_headers: BTreeMap<String, String>,
    #[serde(default)]
    pub agent_headers: Vec<String>,
    #[serde(default)]
    pub test: Option<TestRequest>,
    #[serde(default)]
    pub limits: Limits,
    #[serde(default)]
    pub notes: String,
    /// Set up from an agent's proposal: the agent's kind, the date
    /// and whether a request of the key was sent. Absent in a file of an older build (none);
    /// an older build keeps it in `extra` and seals without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposed: Option<Proposed>,
    #[serde(default)]
    pub openapi: Option<OpenApiRef>,
    #[serde(default)]
    pub allow_http: bool,
    #[serde(default)]
    pub allow_encoded_slash: bool,
    #[serde(default)]
    pub ca_file: Option<String>,
    #[serde(default)]
    pub log_bodies: bool,
    #[serde(default)]
    pub log_query_values: bool,
    #[serde(default)]
    pub allow_in_routines: bool,
    /// Non-secret per-instance variables usable as `{name}` in base URLs.
    #[serde(default)]
    pub vars: Vec<String>,
    /// The key's path rules: which paths may be read without a card, which ask and which are
    /// refused (`engine::path_rules`). Empty: every read follows the environment's `reads`.
    /// Not written when empty, so a file without rules is rewritten byte for byte.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub path_rules: Vec<PathRule>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Which agent proposed a key: its kind only, never a chat's
/// title. A kind this Ferrum does not know reads as [`Proposer::Other`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Proposer {
    ClaudeCode,
    Codex,
    #[serde(other)]
    Other,
}

impl Proposer {
    /// "Claude Code", "Codex"; `None` for a kind Ferrum does not know (the UI then says "an
    /// agent", never the stored text).
    pub fn label(self) -> Option<&'static str> {
        match self {
            Proposer::ClaudeCode => Some("Claude Code"),
            Proposer::Codex => Some("Codex"),
            Proposer::Other => None,
        }
    }
}

/// The mark of a template set up from an agent's proposal: the
/// agent's kind, the day (`YYYY-MM-DD`) and whether a request of the key was ever sent (the
/// service sets `used` with the first one).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Proposed {
    pub agent: Proposer,
    pub on: String,
    #[serde(default)]
    pub used: bool,
}

impl Proposed {
    /// The day, only when it is `YYYY-MM-DD` of digits (a mark edited outside is never shown
    /// as its text).
    pub fn date(&self) -> Option<&str> {
        let b = self.on.as_bytes();
        let ok = b.len() == 10 && b.iter().enumerate().all(|(i, c)| if i == 4 || i == 7 { *c == b'-' } else { c.is_ascii_digit() });
        ok.then_some(self.on.as_str())
    }
}

/// The light structural check of a base URL done here: scheme, a host, no whitespace or
/// control characters, placeholders only from `allowed`. The exact rule of
///  (no user info, query, fragment, dot segments; IDNA; loopback for
/// `http`) belongs to the request engine (`engine::url`), which checks it at
/// save and again before every request.
fn check_base_url_shape(url: &str, allowed: &[&str]) -> Result<(), ModelError> {
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"));
    let Some(rest) = rest else {
        return err("the base URL must start with https://");
    };
    if url.len() > 2048 || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return err("the base URL contains spaces or control characters");
    }
    let host = rest.split('/').next().unwrap_or("");
    if host.is_empty() {
        return err("the base URL has no host");
    }
    let mut s = url;
    while let Some(i) = s.find('{') {
        let Some(j) = s[i..].find('}') else {
            return err("the base URL has an unclosed {");
        };
        let name = &s[i + 1..i + j];
        if !allowed.contains(&name) {
            return err(format!("the base URL uses {}, which is not a placeholder of this template", placeholder_shown(name)));
        }
        s = &s[i + j + 1..];
    }
    if s.contains('}') {
        return err("the base URL has a stray }");
    }
    Ok(())
}

/// A `read_posts` pattern: a path starting with `/`, segments of path characters or `*`.
fn check_path_pattern(p: &str) -> Result<(), ModelError> {
    let ok = p.starts_with('/')
        && p.len() <= 2048
        && p[1..].split('/').all(|seg| !seg.is_empty() && seg != "." && seg != ".." && seg.bytes().all(|b| b.is_ascii_graphic() && !matches!(b, b'?' | b'#' | b'\\')));
    if ok { Ok(()) } else { err("a POST path is not a path pattern (like /api/search or /api/*/search)") }
}

impl Template {
    /// The names of the secret fields an instance holds in the vault, in order.
    pub fn secret_fields(&self) -> Vec<&str> {
        let mut v: Vec<&str> = match &self.auth {
            Auth::Bearer { token } => vec![token],
            Auth::Basic { username, password, username_is_secret } => {
                let mut v = if *username_is_secret { vec![username.as_str()] } else { Vec::new() };
                // an empty password field name: no password is stored (the key sent as the
                // user name, `curl -u <key>:`)
                if !password.is_empty() {
                    v.push(password);
                }
                v
            }
            Auth::Header { value, .. } | Auth::Query { value, .. } => vec![value],
            Auth::None => vec![],
        };
        v.extend(self.extra_secret_headers.iter().map(|h| h.field.as_str()));
        v
    }

    /// Auth fields that are plain per-instance values (the Basic user name with
    /// `username_is_secret: false`).
    pub fn plain_fields(&self) -> Vec<&str> {
        match &self.auth {
            Auth::Basic { username, username_is_secret: false, .. } => vec![username],
            _ => vec![],
        }
    }

    /// Every auth field, secret or plain, in the scheme's order (user name before password).
    pub fn auth_fields(&self) -> Vec<&str> {
        let mut v: Vec<&str> = match &self.auth {
            Auth::Basic { username, password, .. } => [username.as_str(), password.as_str()].into_iter().filter(|f| !f.is_empty()).collect(),
            _ => return self.secret_fields(),
        };
        v.extend(self.extra_secret_headers.iter().map(|h| h.field.as_str()));
        v
    }

    pub fn environment(&self, name: &str) -> Option<&Environment> {
        self.environments.iter().find(|e| e.name == name)
    }

    /// The shape check of an instance's base URL override (placeholders of this template).
    pub fn check_instance_base_url(&self, url: &str) -> Result<(), ModelError> {
        check_base_url_shape(url, &self.placeholders())
    }

    fn placeholders(&self) -> Vec<&str> {
        let mut v = vec!["env"];
        if self.has_projects {
            v.push("project");
        }
        v.extend(self.vars.iter().map(String::as_str));
        v
    }

    /// The first item count of this template over its limit.
    pub fn over_a_count(&self) -> Option<String> {
        let counts = [
            (self.vars.len(), MAX_VARS, "variables"),
            (self.environments.len(), MAX_ENVIRONMENTS, "environments"),
            (self.extra_secret_headers.len(), MAX_EXTRA_SECRET_HEADERS, "extra secret headers"),
            (self.methods.len(), METHODS.len(), "methods"),
            (self.read_posts.len(), MAX_READ_POSTS, "read POST paths"),
            (self.fixed_headers.len(), MAX_FIXED_HEADERS, "fixed headers"),
            (self.agent_headers.len(), MAX_AGENT_HEADERS, "agent headers"),
        ];
        counts.into_iter().find(|(n, max, _)| n > max).map(|(n, max, what)| format!("at most {max} {what} in one template (one has {n})"))
    }

    /// Every rule that does not need the network.
    pub fn validate(&self) -> Result<(), ModelError> {
        if let Some(m) = self.over_a_count() {
            return err(m);
        }
        check_template_name(&self.name)?;
        if self.description.chars().count() > 200 || self.description.contains(['\n', '\r']) {
            return err("the description must be one line of at most 200 characters");
        }
        for v in &self.vars {
            check_field_name(v).map_err(|e| ModelError(format!("variable: {e}")))?;
            if v == "env" || v == "project" {
                // (one of the two words: never other text)
                return err(format!("'{v}' is a reserved placeholder name"));
            }
        }
        let ph = self.placeholders();
        check_base_url_shape(&self.base_url, &ph)?;
        if self.environments.is_empty() {
            return err("a template needs at least one environment");
        }
        if self.environments.len() > MAX_ENVIRONMENTS {
            return err(format!("at most {MAX_ENVIRONMENTS} environments"));
        }
        for (i, e) in self.environments.iter().enumerate() {
            check_environment_name(&e.name)?;
            if self.environments[..i].iter().any(|o| o.name == e.name) {
                return err("an environment name is listed twice");
            }
            if let Some(u) = &e.base_url {
                check_base_url_shape(u, &ph)?;
            }
        }
        // Auth fields: valid, distinct; header names allowed.
        let mut fields: Vec<&str> = self.secret_fields();
        fields.extend(self.plain_fields());
        for (i, f) in fields.iter().enumerate() {
            check_field_name(f)?;
            if fields[..i].contains(f) {
                return err("a field name is used twice");
            }
        }
        if self.extra_secret_headers.len() > MAX_EXTRA_SECRET_HEADERS {
            return err(format!("at most {MAX_EXTRA_SECRET_HEADERS} extra secret headers"));
        }
        let mut secret_headers: Vec<&str> = self.extra_secret_headers.iter().map(|h| h.header.as_str()).collect();
        match &self.auth {
            // no password and a plain user name: nothing of it would be a key
            Auth::Basic { password, username_is_secret: false, .. } if password.is_empty() => {
                return err(BASIC_NEEDS_A_SECRET);
            }
            Auth::Header { header, prefix, .. } => {
                secret_headers.push(header);
                if let Some(p) = prefix {
                    check_header_value(p)?;
                }
            }
            Auth::Query { param, .. } if param.is_empty() || param.len() > 64 || !param.bytes().all(query_param_byte) => {
                return err("this query parameter name is not valid: A-Z, a-z, 0-9, '-', '_' and '.', at most 64");
            }
            _ => {}
        }
        for h in &secret_headers {
            check_header_name(h)?;
            if header_forbidden_for_template(h) {
                return err("this header cannot carry a key (Host, Content-Length, Transfer-Encoding, Connection, Cookie and Proxy-* are refused)");
            }
        }
        for (i, m) in self.methods.iter().enumerate() {
            if !METHODS.contains(&m.as_str()) {
                return err("a method is not one Ferrum sends (GET, HEAD, POST, PUT, PATCH, DELETE)");
            }
            if self.methods[..i].contains(m) {
                // (one of METHODS: a fixed word)
                return err(format!("the method {m} is listed twice"));
            }
        }
        for p in &self.read_posts {
            check_path_pattern(p)?;
        }
        path_rules::check_rules(&self.path_rules).map_err(ModelError)?;
        for (k, v) in &self.fixed_headers {
            check_header_name(k)?;
            if header_forbidden_for_template(k) || k.eq_ignore_ascii_case("authorization") {
                return err("this header cannot be a fixed header (Host, Content-Length, Transfer-Encoding, Connection, Cookie, Proxy-* and Authorization are refused)");
            }
            check_header_value(v)?;
        }
        for h in &self.agent_headers {
            check_header_name(h)?;
            if header_forbidden_for_agent(h) || secret_headers.iter().any(|s| s.eq_ignore_ascii_case(h)) {
                return err("the agent may not set one of these headers (a header that carries a key, Authorization, Forwarded, X-Forwarded-*, Host, Content-Length, Transfer-Encoding, Connection, Cookie, Proxy-*)");
            }
        }
        if let Some(t) = &self.test {
            if t.method != "GET" && t.method != "HEAD" {
                return err("the test request's method must be GET or HEAD");
            }
            if !t.path.starts_with('/') || t.path.len() > 2048 || t.path.contains(['?', '#', ' ']) {
                return err("the test request's path must start with / and have no query");
            }
            parse_expect(&t.expect)?;
        }
        let l = &self.limits;
        if !(1..=100).contains(&l.per_second) {
            return err("requests per second must be 1 to 100");
        }
        if !(1..=8).contains(&l.concurrent) {
            return err("requests at once must be 1 to 8");
        }
        if !(1..=120).contains(&l.timeout_secs) {
            return err("the timeout must be 1 to 120 seconds");
        }
        if l.per_day.is_some_and(|n| !(1..=MAX_PER_DAY).contains(&n)) {
            return err("calls per 24 hours must be 1 to 1 000 000, or empty for no limit");
        }
        if self.notes.len() > MAX_NOTES {
            return err("the notes are longer than 32 KiB");
        }
        Ok(())
    }

    /// The instance's base URL with its placeholders replaced:
    /// the instance's, else the environment's, else the template's. A value must match
    /// `[a-z0-9][a-z0-9.-]{0,62}`. The engine applies the full rule to the result.
    pub fn effective_base_url(&self, inst: &Instance) -> Result<String, ModelError> {
        let raw = inst
            .base_url
            .as_deref()
            .or_else(|| self.environment(&inst.environment).and_then(|e| e.base_url.as_deref()))
            .unwrap_or(&self.base_url);
        let mut out = String::with_capacity(raw.len() + 32);
        let mut s = raw;
        while let Some(i) = s.find('{') {
            out.push_str(&s[..i]);
            let j = s[i..].find('}').ok_or_else(|| ModelError("unclosed placeholder".into()))?;
            let name = &s[i + 1..i + j];
            let value = match name {
                "env" => Some(inst.environment.as_str()),
                "project" => inst.project.as_deref(),
                v if self.vars.iter().any(|x| x == v) => inst.vars.get(v).map(String::as_str),
                _ => None,
            };
            let Some(value) = value else {
                return err(format!("the base URL needs a value for {}", placeholder_shown(name)));
            };
            let b = value.as_bytes();
            let ok = !b.is_empty() && b.len() <= 63 && lower_alnum(b[0]) && b.iter().all(|&c| lower_alnum(c) || c == b'.' || c == b'-');
            if !ok || value.contains("..") {
                return err(format!("the value for {} cannot go into a URL (a-z, 0-9, '.' and -, at most 63)", placeholder_shown(name)));
            }
            out.push_str(value);
            s = &s[i + j + 1..];
        }
        out.push_str(s);
        check_base_url_shape(&out, &[])?;
        Ok(out)
    }
}

// ---------------------------------------------------------------------------------------
// Instances

/// Which secret field is set, its length and the date it changed. Never the value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldInfo {
    pub len: usize,
    pub changed: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LastTest {
    pub at: String,
    #[serde(default)]
    pub status: Option<u16>,
    #[serde(default)]
    pub ms: Option<u64>,
    pub ok: bool,
    #[serde(default)]
    pub error: Option<String>,
}

/// One template × project × environment.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Instance {
    pub template: String,
    #[serde(default)]
    pub project: Option<String>,
    pub environment: String,
    /// The display name as imported ("Catalog").
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub base_url: Option<String>,
    /// NOT secret: shown in the UI and given to the agent.
    #[serde(default)]
    pub vars: BTreeMap<String, String>,
    /// Plain (non-secret) auth values, e.g. the Basic user name of a template with
    /// `username_is_secret: false`. Shown and not masked.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub plain: BTreeMap<String, String>,
    #[serde(default)]
    pub fields_set: BTreeMap<String, FieldInfo>,
    #[serde(default)]
    pub last_test: Option<LastTest>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Instance {
    pub fn new(r: &Reference) -> Self {
        Instance {
            template: r.template.clone(),
            project: r.project.clone(),
            environment: r.environment.clone(),
            label: None,
            base_url: None,
            vars: BTreeMap::new(),
            plain: BTreeMap::new(),
            fields_set: BTreeMap::new(),
            last_test: None,
            extra: Map::new(),
        }
    }

    pub fn reference(&self) -> Reference {
        Reference { template: self.template.clone(), project: self.project.clone(), environment: self.environment.clone() }
    }

    fn is(&self, r: &Reference) -> bool {
        self.template == r.template && self.project == r.project && self.environment == r.environment
    }
}

/// `connections.json`: every template and instance, no secret.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Connections {
    #[serde(default = "d_version")]
    pub version: u32,
    #[serde(default)]
    pub templates: Vec<Template>,
    /// Vault in Agent Mode as the file says it: the plain reflection of
    /// `seal::Sealed::agent_mode`, shown and compared like every sealed setting. On only where
    /// the sealed copy says on too (`seal::agent_mode_on`); absent: off (off is not written).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub agent_mode: bool,
    #[serde(default)]
    pub instances: Vec<Instance>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn d_version() -> u32 {
    1
}

impl Default for Connections {
    fn default() -> Self {
        Connections { version: 1, templates: Vec::new(), agent_mode: false, instances: Vec::new(), extra: Map::new() }
    }
}

impl Connections {
    /// The first item count over its limit, as "at most N <items>": checked on
    /// load before anything else of the file is looked at, so a file over one is refused
    /// whole. Linear in the items.
    pub fn over_a_count(&self) -> Option<String> {
        if self.templates.len() > MAX_TEMPLATES {
            return Some(format!("at most {MAX_TEMPLATES} templates ({} listed)", self.templates.len()));
        }
        if self.instances.len() > MAX_INSTANCES {
            return Some(format!("at most {MAX_INSTANCES} instances ({} listed)", self.instances.len()));
        }
        for t in &self.templates {
            if let Some(m) = t.over_a_count() {
                return Some(m);
            }
        }
        let mut per: BTreeMap<&str, usize> = BTreeMap::new();
        for i in &self.instances {
            let n = per.entry(i.template.as_str()).or_default();
            *n += 1;
            if *n > MAX_INSTANCES_PER_TEMPLATE {
                return Some(format!("at most {MAX_INSTANCES_PER_TEMPLATE} instances of one template"));
            }
        }
        for i in &self.instances {
            for (n, what) in [(i.vars.len(), "variables"), (i.plain.len(), "plain fields"), (i.fields_set.len(), "set fields")] {
                if n > MAX_INSTANCE_FIELDS {
                    return Some(format!("at most {MAX_INSTANCE_FIELDS} {what} of one instance (one has {n})"));
                }
            }
        }
        None
    }

    pub fn template(&self, name: &str) -> Option<&Template> {
        self.templates.iter().find(|t| t.name == name)
    }

    pub fn template_mut(&mut self, name: &str) -> Option<&mut Template> {
        self.templates.iter_mut().find(|t| t.name == name)
    }

    pub fn add_template(&mut self, t: Template) -> Result<(), ModelError> {
        t.validate()?;
        if self.template(&t.name).is_some() {
            return err("a template with this name exists");
        }
        if self.templates.len() >= MAX_TEMPLATES {
            return err(format!("at most {MAX_TEMPLATES} templates"));
        }
        self.templates.push(t);
        Ok(())
    }

    /// Replace a template's definition (same name). Instances whose environment it no
    /// longer lists are refused: remove them first.
    pub fn replace_template(&mut self, t: Template) -> Result<(), ModelError> {
        t.validate()?;
        for i in self.instances_of(&t.name) {
            if t.environment(&i.environment).is_none() || i.project.is_some() != t.has_projects {
                return err(format!("the instance {} does not fit the changed template", i.reference()));
            }
        }
        match self.template_mut(&t.name) {
            Some(slot) => {
                *slot = t;
                Ok(())
            }
            None => err(format!("no template named '{}'", t.name)),
        }
    }

    /// Remove a template and all its instances; returns the removed instances' references
    /// (the caller removes their vault entries).
    pub fn remove_template(&mut self, name: &str) -> Vec<Reference> {
        let gone: Vec<Reference> = self.instances_of(name).map(Instance::reference).collect();
        self.instances.retain(|i| i.template != name);
        self.templates.retain(|t| t.name != name);
        gone
    }

    pub fn instances_of<'a>(&'a self, template: &'a str) -> impl Iterator<Item = &'a Instance> + 'a {
        self.instances.iter().filter(move |i| i.template == template)
    }

    pub fn instance(&self, r: &Reference) -> Option<&Instance> {
        self.instances.iter().find(|i| i.is(r))
    }

    pub fn instance_mut(&mut self, r: &Reference) -> Option<&mut Instance> {
        self.instances.iter_mut().find(|i| i.is(r))
    }

    /// Does `r` name a possible instance of an existing template (right shape, listed
    /// environment)?
    pub fn check_reference(&self, r: &Reference) -> Result<&Template, ModelError> {
        let Some(t) = self.template(&r.template) else {
            return err(format!("no template named '{}'", r.template));
        };
        if t.has_projects != r.project.is_some() {
            return err(if t.has_projects {
                format!("{r}: the template {} has projects (template/project/environment)", t.name)
            } else {
                format!("{r}: the template {} has no projects (template/environment)", t.name)
            });
        }
        if t.environment(&r.environment).is_none() {
            return err(format!("{r}: the template {} has no environment '{}'", t.name, r.environment));
        }
        Ok(t)
    }

    /// Add or replace an instance.
    pub fn upsert_instance(&mut self, inst: Instance) -> Result<(), ModelError> {
        let r = inst.reference();
        let t = self.check_reference(&r)?;
        for k in inst.vars.keys() {
            if !t.vars.contains(k) {
                return err(format!("{r}: the template has no such variable"));
            }
        }
        if let Some(u) = &inst.base_url {
            check_base_url_shape(u, &t.placeholders())?;
        }
        if let Some(slot) = self.instance_mut(&r) {
            *slot = inst;
            return Ok(());
        }
        if self.instances_of(&r.template).count() >= MAX_INSTANCES_PER_TEMPLATE {
            return err(format!("at most {MAX_INSTANCES_PER_TEMPLATE} instances per template"));
        }
        if self.instances.len() >= MAX_INSTANCES {
            return err(format!("at most {MAX_INSTANCES} instances in all"));
        }
        self.instances.push(inst);
        Ok(())
    }

    pub fn remove_instance(&mut self, r: &Reference) -> Option<Instance> {
        let i = self.instances.iter().position(|i| i.is(r))?;
        Some(self.instances.remove(i))
    }

    /// Every template valid, every instance fits its template, the limits hold.
    pub fn validate(&self) -> Result<(), ModelError> {
        if self.templates.len() > MAX_TEMPLATES {
            return err(format!("at most {MAX_TEMPLATES} templates"));
        }
        if self.instances.len() > MAX_INSTANCES {
            return err(format!("at most {MAX_INSTANCES} instances in all"));
        }
        for (i, t) in self.templates.iter().enumerate() {
            t.validate()?;
            if self.templates[..i].iter().any(|o| o.name == t.name) {
                return err(format!("the template '{}' is listed twice", t.name));
            }
        }
        let mut seen = std::collections::BTreeSet::new();
        let mut per: BTreeMap<&str, usize> = BTreeMap::new();
        if let Some(m) = self.over_a_count() {
            return err(m);
        }
        for i in &self.instances {
            let r = Reference::new(&i.template, i.project.as_deref(), &i.environment)?;
            self.check_reference(&r)?;
            if !seen.insert(r.clone()) {
                return err(format!("the instance {r} is listed twice"));
            }
            let n = per.entry(i.template.as_str()).or_default();
            *n += 1;
            if *n > MAX_INSTANCES_PER_TEMPLATE {
                return err(format!("at most {MAX_INSTANCES_PER_TEMPLATE} instances per template"));
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------
// Folders

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FolderState {
    /// Templates turned on for this folder.
    #[serde(default)]
    pub on: Vec<String>,
    /// "Always allow reads" grants: a reference pattern (`*` = one segment) → `allow`.
    #[serde(default)]
    pub reads: BTreeMap<String, Reads>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl FolderState {
    /// Over a bound of [`MAX_FOLDER_TEXT`] or [`MAX_FOLDER_ITEMS`] (the entry of `key`).
    pub fn oversized(&self, key: &str) -> bool {
        self.on.len() > MAX_FOLDER_ITEMS || self.reads.len() > MAX_FOLDER_ITEMS || self.too_long(key)
    }

    /// A text of the entry is over [`MAX_FOLDER_TEXT`] (its key, a switch, a pattern).
    pub fn too_long(&self, key: &str) -> bool {
        key.len() > MAX_FOLDER_TEXT || self.on.iter().any(|t| t.len() > MAX_FOLDER_TEXT) || self.reads.keys().any(|g| g.len() > MAX_FOLDER_TEXT)
    }
}

/// `folders.json`: folder key (as `agent-modes.json` keys it) → state.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Folders(pub BTreeMap<String, FolderState>);

/// Whether `k` is a folder key of the app's own forms (`agent::customize::root_key` in the
/// `ferrum` crate; a test there checks both agree):
///
/// ```text
/// key    = local | remote
/// local  = "/" …                     (Unix)
///        | letter ":" ("\" | "/") … (Windows drive)
///        | "\\" …                    (Windows UNC, "\\?\" included)
/// remote = label ":" "/" …           (the host's label, then its absolute path)
/// label  = ("WSL" | "Collaboration") [": " name] | ("SSH" | "Container") ": " name
/// name   = one or more characters
/// ```
///
/// and no control, bidi or zero-width character anywhere.
pub fn folder_key_ok(k: &str) -> bool {
    if k.chars().any(|c| c.is_control() || crate::hub::is_format_char(c)) {
        return false;
    }
    let b = k.as_bytes();
    if k.starts_with('/') || k.starts_with("\\\\") {
        return true;
    }
    if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/') {
        return true;
    }
    for (kind, bare) in [("WSL", true), ("Collaboration", true), ("SSH", false), ("Container", false)] {
        let Some(rest) = k.strip_prefix(kind) else { continue };
        if bare && rest.starts_with(":/") {
            return true;
        }
        if let Some(rest) = rest.strip_prefix(": ")
            && let Some(i) = rest.find(":/")
        {
            return i > 0;
        }
    }
    false
}

impl Folders {
    /// The first item count over its limit: entries, then switches and read
    /// grants of one entry. Checked on load (the file refused whole) and on save.
    pub fn over_a_count(&self) -> Option<String> {
        if self.0.len() > MAX_FOLDER_ENTRIES {
            return Some(format!("at most {MAX_FOLDER_ENTRIES} folders ({} listed)", self.0.len()));
        }
        for f in self.0.values() {
            if f.on.len() > MAX_FOLDER_LOAD_ITEMS {
                return Some(format!("at most {MAX_FOLDER_LOAD_ITEMS} switches in one folder (one has {})", f.on.len()));
            }
            if f.reads.len() > MAX_FOLDER_LOAD_ITEMS {
                return Some(format!("at most {MAX_FOLDER_LOAD_ITEMS} read grants in one folder (one has {})", f.reads.len()));
            }
        }
        None
    }

    pub fn is_on(&self, folder: &str, template: &str) -> bool {
        self.0.get(folder).is_some_and(|f| f.on.iter().any(|t| t == template))
    }

    pub fn set_on(&mut self, folder: &str, template: &str, on: bool) {
        let f = self.0.entry(folder.to_string()).or_default();
        f.on.retain(|t| t != template);
        if on {
            f.on.push(template.to_string());
        }
    }

    /// The read grant that covers `r` in `folder`, if any: `allow` when any pattern that
    /// covers it says so. A pattern counts only when its first segment is `r`'s template name
    /// itself: one with `*` (or anything else) there is never honoured, so dropping a template's
    /// grants by that first segment drops every grant that can reach it. Its last
    /// segment, the environment, is literal too.
    pub fn read_grant(&self, folder: &str, r: &Reference) -> Option<Reads> {
        let f = self.0.get(folder)?;
        let name = r.to_string();
        let segs: Vec<&str> = name.split('/').collect();
        let mut found = None;
        for (pat, reads) in &f.reads {
            let p: Vec<&str> = pat.split('/').collect();
            // the environment is literal too: a stored `*` there is never honoured
            if p.first() == Some(&r.template.as_str()) && p.last() != Some(&"*") && p.len() == segs.len() && p.iter().zip(&segs).all(|(a, b)| *a == "*" || a == b) {
                if *reads == Reads::Allow {
                    return Some(Reads::Allow);
                }
                found = Some(*reads);
            }
        }
        found
    }

    /// Add the "Always allow reads" grant `pattern` (`<template>/*/<env>` for a template with
    /// projects, `<template>/<env>` without) to `folder`. Refused: a first segment that is not
    /// a template name (`*` included), a shape other than those two, an empty segment, a
    /// pattern or folder key over [`MAX_FOLDER_TEXT`], or a folder that already holds
    /// [`MAX_FOLDER_ITEMS`] `reads` entries (one already there is no new entry).
    pub fn set_read_grant(&mut self, folder: &str, pattern: &str) -> Result<(), String> {
        let segs: Vec<&str> = pattern.split('/').collect();
        let Some(first) = segs.first() else { return Err("an empty grant".into()) };
        check_template_name(first).map_err(|e| format!("a grant names its template first: {e}"))?;
        let shape = "a grant is <template>/*/<environment> or <template>/<environment>";
        if !(segs.len() == 2 || segs.len() == 3) {
            return Err(shape.into());
        }
        // The environment is named (never `*`); a middle segment is `*` or a project name.
        check_environment_name(segs[segs.len() - 1]).map_err(|_| shape.to_string())?;
        if segs.len() == 3 && segs[1] != "*" {
            check_project_name(segs[1]).map_err(|_| shape.to_string())?;
        }
        if pattern.len() > MAX_FOLDER_TEXT || folder.len() > MAX_FOLDER_TEXT {
            return Err(format!("a grant or folder longer than {MAX_FOLDER_TEXT} bytes"));
        }
        let f = self.0.entry(folder.to_string()).or_default();
        if !f.reads.contains_key(pattern) && f.reads.len() >= MAX_FOLDER_ITEMS {
            return Err(format!("this folder holds {MAX_FOLDER_ITEMS} read grants already"));
        }
        f.reads.insert(pattern.to_string(), Reads::Allow);
        Ok(())
    }

    /// Remove the template from every folder's `on` and every grant pattern of it (by its
    /// first segment): a deleted template, or one whose base URL moved, path included.
    pub fn drop_template(&mut self, template: &str) {
        for f in self.0.values_mut() {
            f.on.retain(|t| t != template);
            f.reads.retain(|p, _| p.split('/').next() != Some(template));
        }
    }
}

#[cfg(test)]
mod no_echo_tests {
    //! No message of this module repeats what was typed. The
    //! leak oracle is `zq7canary`.

    use super::*;

    const CANARY: &str = "zq7canary";

    fn base() -> Template {
        serde_json::from_value(serde_json::json!({
            "name": "orders", "description": "", "base_url": "https://orders.example/{env}",
            "has_projects": false, "environments": [{"name": "stage", "protected": false, "reads": "ask", "base_url": null}],
            "auth": {"scheme": "bearer", "token": "token"}, "methods": ["GET"], "read_posts": [], "fixed_headers": {},
            "agent_headers": [], "test": null, "limits": {"per_second": 5, "concurrent": 4, "timeout_secs": 30}, "notes": "",
            "openapi": null, "allow_http": false, "allow_encoded_slash": false, "ca_file": null, "log_bodies": false,
            "log_query_values": false, "allow_in_routines": false, "vars": ["region"]
        }))
        .unwrap()
    }

    fn with(part: impl FnOnce(&mut Template)) -> Result<(), ModelError> {
        let mut t = base();
        part(&mut t);
        t.validate()
    }

    /// A key as it would be pasted: long, upper case, `+`, `/`, `=`.
    fn pasted() -> String {
        format!("ifk_test_{CANARY}AbCdEfGhIjKlMnOpQrStUvWxYz0123456789+/AbCdEfGhIjKl==")
    }

    #[test]
    fn no_validator_message_repeats_the_typed_value() {
        let p = pasted();
        let s = format!("{CANARY}-x");
        let cases: Vec<(&str, Result<(), ModelError>)> = vec![
            ("template name", check_template_name(&p)),
            ("environment name", check_environment_name(&p)),
            ("project name", check_project_name(&p)),
            ("field name", check_field_name(&p)),
            ("short field name", check_field_name(&format!("My {CANARY}"))),
            ("header name", check_header_name(&p)),
            ("connection name", Reference::parse(CANARY).map(drop)),
            ("reference", Reference::new(&p, None, "stage").map(drop)),
            ("the template's name", with(|t| t.name = p.clone())),
            ("variable", with(|t| t.vars = vec![p.clone()])),
            ("base URL scheme", with(|t| t.base_url = format!("ftp://{CANARY}.example"))),
            ("base URL host", with(|t| t.base_url = format!("https:///{CANARY}"))),
            ("base URL unclosed", with(|t| t.base_url = format!("https://{CANARY}.example/{{env"))),
            ("base URL stray", with(|t| t.base_url = format!("https://{CANARY}.example/}}"))),
            ("base URL placeholder", with(|t| t.base_url = format!("https://x.example/{{{p}}}"))),
            ("environment base URL", with(|t| t.environments[0].base_url = Some(format!("http:/{CANARY}")))),
            ("environment", with(|t| t.environments[0].name = p.clone())),
            ("environment twice", with(|t| t.environments = vec![Environment::new(CANARY), Environment::new(CANARY)])),
            ("token field", with(|t| t.auth = Auth::Bearer { token: p.clone() })),
            ("value field", with(|t| t.auth = Auth::Header { header: "X-Key".into(), prefix: None, value: p.clone() })),
            ("header", with(|t| t.auth = Auth::Header { header: p.clone(), prefix: None, value: "value".into() })),
            ("header with a prefix", with(|t| t.auth = Auth::Header { header: s.clone(), prefix: Some("\u{1}".into()), value: "value".into() })),
            ("a key's header", with(|t| t.auth = Auth::Header { header: format!("Proxy-{CANARY}"), prefix: None, value: "value".into() })),
            ("query parameter", with(|t| t.auth = Auth::Query { param: p.clone(), value: "value".into() })),
            ("query value field", with(|t| t.auth = Auth::Query { param: "api_key".into(), value: p.clone() })),
            ("basic user name field", with(|t| t.auth = Auth::Basic { username: p.clone(), password: "password".into(), username_is_secret: true })),
            ("basic password field", with(|t| t.auth = Auth::Basic { username: "username".into(), password: p.clone(), username_is_secret: true })),
            ("a field twice", with(|t| t.auth = Auth::Basic { username: CANARY.into(), password: CANARY.into(), username_is_secret: true })),
            ("extra secret header", with(|t| t.extra_secret_headers = vec![ExtraSecretHeader { header: p.clone(), field: "org".into() }])),
            ("extra secret field", with(|t| t.extra_secret_headers = vec![ExtraSecretHeader { header: "X-Org".into(), field: p.clone() }])),
            ("method", with(|t| t.methods = vec![CANARY.into()])),
            ("POST path", with(|t| t.read_posts = vec![format!("/{CANARY}?x")])),
            ("fixed header name", with(|t| drop(t.fixed_headers.insert(p.clone(), "v".into())))),
            ("fixed header refused", with(|t| drop(t.fixed_headers.insert(format!("Proxy-{CANARY}"), "v".into())))),
            ("fixed header value", with(|t| drop(t.fixed_headers.insert(s.clone(), "\u{1}".into())))),
            ("agent header", with(|t| t.agent_headers = vec![format!("Proxy-{CANARY}")])),
            ("agent header name", with(|t| t.agent_headers = vec![p.clone()])),
            ("test path", with(|t| t.test = Some(TestRequest { method: "GET".into(), path: CANARY.to_string(), expect: "200".into() }))),
            ("test statuses", with(|t| t.test = Some(TestRequest { method: "GET".into(), path: "/".into(), expect: CANARY.into() }))),
        ];
        let mut leaks = Vec::new();
        for (what, r) in cases {
            let m = r.expect_err(what).0;
            if m.contains(CANARY) || m.contains("AbCdEf") {
                leaks.push(format!("{what}: {m}"));
            }
        }
        assert!(leaks.is_empty(), "{} messages repeat the value:\n{}", leaks.len(), leaks.join("\n"));
    }

    #[test]
    fn connections_and_instances_do_not_repeat_the_typed_value() {
        let mut c = Connections::default();
        let mut t = base();
        t.name = CANARY.into();
        c.add_template(t.clone()).unwrap();
        let m = c.add_template(t).unwrap_err().0;
        assert!(!m.contains(CANARY), "a name taken: {m}");
        let r = Reference::new("zz", None, "stage").unwrap();
        let mut c = Connections::default();
        let mut t = base();
        t.name = "zz".into();
        c.add_template(t.clone()).unwrap();
        let mut i = Instance::new(&r);
        i.vars.insert(format!("{CANARY}_x"), "v".into());
        let m = c.upsert_instance(i).unwrap_err().0;
        assert!(!m.contains(CANARY), "an unknown variable: {m}");
        // a variable's value that cannot go into a URL
        t.base_url = "https://{region}.example".into();
        let mut i = Instance::new(&r);
        i.vars.insert("region".into(), format!("{CANARY}_ABC"));
        let m = t.effective_base_url(&i).unwrap_err().0;
        assert!(!m.contains(CANARY), "a variable's value: {m}");
        assert!(m.contains("{region}"), "a valid placeholder name is said: {m}");
    }

    #[test]
    fn a_key_in_a_name_box_is_told_from_a_mistyped_name() {
        let p = pasted();
        // a pasted key: too long for the box, or long with a byte outside the name's alphabet
        assert!(looks_like_a_key(&p, 32, field_name_byte));
        assert!(looks_like_a_key(&"a".repeat(33), 32, field_name_byte), "over the limit");
        assert!(looks_like_a_key("sk_live_ABCDEFGHIJKLMN", 32, field_name_byte), "20 bytes with upper case");
        assert!(looks_like_a_key(&p, 64, header_name_byte));
        assert!(looks_like_a_key(&p, 64, query_param_byte));
        assert!(looks_like_a_key(&p, 32, env_name_byte));
        // a name the user can fix: short, or long but only the name's bytes
        for s in ["My Token", "token", "API Key", "x-api-key", "public_key secret", "a_b_c_d_e_f_g_h_i_j_k_l"] {
            assert!(!looks_like_a_key(s, 32, field_name_byte), "{s:?}");
        }
        assert!(!looks_like_a_key("X-Api-Key-With-A-Long-Name", 64, header_name_byte));
        // exactly at the bound: 19 bytes with a byte outside the alphabet is a name
        assert!(!looks_like_a_key("abcdefghi.jklmnopqr", 32, field_name_byte)); // (a phrase with a space is never a key; was "abcdefghi jklmnopqr")
        assert!(looks_like_a_key("abcdefghi.jklmnopqrs", 32, field_name_byte)); // (a phrase with a space is never a key; was "abcdefghi jklmnopqrs")
        assert!(!looks_like_a_key("abcdefghi jklmnopqrs", 32, field_name_byte), "a phrase");
        assert_eq!(
            key_in_name_box("the field's name", "token"),
            "That looks like a key. This box is the field's name (for example token). The key itself is entered when you add a connection (Add Instance...)."
        );
    }

    /// Real key shapes are refused in every name box, valid names or not; the
    /// names people type pass.
    #[test]
    fn key_shapes_are_refused_in_every_name_box() {
        let keys = [
            "0f3a9c2e7b5d4f1a8c6e2b9d7a4f1c3e",                         // hex 32 (a valid field name)
            "d41d8cd98f00b204e9800998ecf8427e",                         // hex 32, starting a-f
            "da39a3ee5e6b4b0d3255bfef95601890afd80709",                 // hex 40
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855", // hex 64
            "q8w7e6r5t4y3u2i1o0p9a8s7d6f5g4h3",                         // lower-case alphanumeric (a valid project)
            "YWJjZGVmMTIzNDU2Nzg5MGFiY2RlZg==",                         // base64-ish
            "sk_live_51HqZ2bExampleKey00001",                           // Stripe
            "ghp_abcdefghijklmnopqrstuvwxyz0123456789",                 // GitHub
            "ifk_test_zq7canaryQ2xV9pLmN4tR8sWkY1zB6cH3dF7gJ0aE5uI",     // the incident's shape
            "AKIAIOSFODNN7EXAMPLE",                                     // AWS
            "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0In0.c2lnbmF0dXJl",    // a JWT
            "123e4567-e89b-12d3-a456-426614174000",                     // a UUID
        ];
        // (box, limit, alphabet)
        type NameBox = (&'static str, usize, fn(u8) -> bool);
        let boxes: [NameBox; 7] = [
            ("field name", 32, field_name_byte),
            ("variable name", 32, field_name_byte),
            ("template name", 32, env_name_byte),
            ("environment name", 32, env_name_byte),
            ("project name", 64, project_name_byte),
            ("header name", 64, header_name_byte),
            ("query parameter name", 64, query_param_byte),
        ];
        for (what, max, alphabet) in boxes {
            for k in keys {
                assert!(looks_like_a_key(k, max, alphabet), "{what}: {k}");
            }
            for name in ["token", "api_key", "stage", "prod-eu-west-1", "catalog", "x-api-key", "X-API-Key", "orders2024", "public_key"] {
                assert!(!looks_like_a_key(name, max, alphabet), "{what}: {name}");
            }
            if alphabet(b'-') {
                assert!(!looks_like_a_key("catalog-north-east-2026", max, alphabet), "{what}");
            }
            // a phrase is not a key: it gets the plain sentence and is kept
            assert!(!looks_like_a_key("Customer Orders Service And More Words", max, alphabet), "{what}");
        }
        assert_eq!(placeholder_shown(keys[0]), "a placeholder", "a valid name shaped like a key is not shown");
        assert_eq!(placeholder_shown("region"), "{region}");
    }
}
