//! An agent's proposal of a key setup
//! plain facts for a new quick key, **never a key**, checked by one pure
//! function, [`check`].
//!
//! **The rules.** A proposal has only the listed members, each with a grammar that admits
//! no white space and a short limit, so none can hold a sentence. A member named like a
//! credential, or a value with a key's shape anywhere, refuses the whole proposal
//! ([`Refused::HoldsKey`]); an ordinary long word that only trips the piece rule refuses it
//! too, without the user's key notice ([`Refused::LooksLong`]). Every member passes the
//! function `curl.rs` uses for the same thing (made `pub(crate)`, not copied), and [`check`]
//! ends with **the parse-back rule**: the proposal written as the `curl` command it stands for,
//! with a fixed placeholder as the key, must come back from [`curl::parse`] as exactly the
//! same facts, with no further key, no dropped header and no key in the path. So a proposal
//! never holds what a paste would have refused or dropped; the one member wider than a paste
//! is the address's path prefix (a paste keeps the origin alone), which passes the path rule
//! through the parse-back's `path_key`.
//!
//! **Nothing of a refused proposal leaves [`check`]:** [`Refused`] is a `Copy` enum with fixed
//! sentences, and [`Checked`] can be built only here; its `Debug` prints `Checked(..)`.
//!
//! Pure: no IO, no thread, linear in the size of the arguments (bounded by
//! [`MAX_ARGS_BYTES`], measured first).

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing, clippy::panic, clippy::arithmetic_side_effects)]

use std::fmt;
use std::io;

use serde_json::{Map, Value};

use crate::curl;
use crate::engine::url;
use crate::model::{self, Auth};

/// The whole argument object, as compact JSON, at most this many bytes (the route measures
/// the body it received).
pub const MAX_ARGS_BYTES: usize = 4096;
pub const MAX_ADDRESS: usize = 200;
/// The host's bytes before an optional `:<port>`.
pub const MAX_HOST: usize = 80;
pub const MAX_HOST_LABELS: usize = 6;
/// The address's path prefix.
pub const MAX_PREFIX: usize = 64;
pub const MAX_PREFIX_SEGMENTS: usize = 3;
pub const MAX_VERSION_HEADERS: usize = 4;
pub const MAX_EXAMPLE_PATH: usize = 120;
pub const MAX_EXAMPLE_SEGMENTS: usize = 6;
/// One segment of the example's path.
pub const MAX_SEGMENT: usize = 24;
pub const MAX_QUERY_NAMES: usize = 8;
pub const MAX_HEADER_NAME: usize = 40;
pub const MAX_PARAMETER_NAME: usize = 40;
pub const MAX_USER_NAME: usize = 64;
/// A `version_headers` name: bytes, and words between `-`.
pub const MAX_VERSION_NAME: usize = 32;
pub const MAX_VERSION_NAME_WORDS: usize = 4;
/// Words (runs of two or more letters) in one example path segment or query name (final
/// The example line becomes the saved Notes, which later chats' agents read.
pub const MAX_EXAMPLE_WORDS: usize = 2;

/// The local address's route for a proposal (`POST /k/<token>/_propose`); never a
/// connection's name (a name starts with a letter).
pub const SEGMENT: &str = "_propose";

/// The one answer to every taken proposal, whether it was shown, dropped, opened, dismissed or
/// saved.
pub const TAKEN: &str = "Ferrum took the proposal. It shows the user at most one proposal at a time and three in one turn, and the user decides in Ferrum. You are not told whether it was shown or what the user did. Do not ask for the key, and do not propose again unless the user asks.";

/// The answer to the 11th proposal call of a turn and every later one (the app's count:
/// `ferrum::vault::propose`), taken or refused.
pub const RATE_LIMITED: &str = "too many proposals in this turn; nothing was shown";

/// Hosts that receive requests for anyone (request catchers, tunnels, echo services): a
/// proposal for one of them or a name under it is refused. Not complete.
pub const CATCHER_HOSTS: [&str; 48] = [
    "webhook.site",
    "requestbin.com",
    "requestbin.net",
    "pipedream.net",
    "requestcatcher.com",
    "beeceptor.com",
    "ngrok.io",
    "ngrok.app",
    "ngrok.dev",
    "ngrok-free.app",
    "trycloudflare.com",
    "loca.lt",
    "httpbin.org",
    "postman-echo.com",
    "interact.sh",
    "oast.fun",
    "oastify.com",
    "burpcollaborator.net",
    "canarytokens.com",
    "mockbin.org",
    "hookbin.com",
    "smee.io",
    "hookdeck.com",
    "requestrepo.com",
    "webhook.cool",
    "serveo.net",
    "localhost.run",
    "lhr.life",
    "bore.pub",
    "pagekite.me",
    "zrok.io",
    "playit.gg",
    "dnslog.cn",
    "ceye.io",
    "mocky.io",
    "postb.in",
    "ptsv3.com",
    "httpbun.com",
    // a tunnel: its owner receives the requests
    "devtunnels.ms",
    // an IP address in another spelling: `<ip>.nip.io` resolves to that IP, and the other
    // three to loopback; no IP in any spelling is taken
    "nip.io",
    "sslip.io",
    "localtest.me",
    "lvh.me",
    "traefik.me",
    // newer tunnels
    "ngrok-free.dev",
    "pinggy.link",
    "tunnelmole.net",
    "localtunnel.me",
];

/// Endings under which a provider gives a name to anyone (the host facts). **Never
/// refused** (a user's own API may be under one); the form says "Anyone can create an address
/// ending in …". `execute-api` hosts are under `amazonaws.com`.
pub const SHARED_SUFFIXES: &[&str] = &[
    "cloudapp.azure.com",
    "azurewebsites.net",
    "azure-api.net",
    "azurecontainerapps.io",
    "azureedge.net",
    "core.windows.net",
    "amazonaws.com",
    "on.aws",
    "awsapprunner.com",
    "cloudfront.net",
    "cloudfunctions.net",
    "run.app",
    "web.app",
    "firebaseapp.com",
    "appspot.com",
    "workers.dev",
    "pages.dev",
    "r2.dev",
    "vercel.app",
    "netlify.app",
    "herokuapp.com",
    "fly.dev",
    "onrender.com",
    "railway.app",
    "github.io",
    "gitlab.io",
    "supabase.co",
    "deno.dev",
    "replit.app",
    "repl.co",
    "glitch.me",
    "surge.sh",
    "ondigitalocean.app",
    "koyeb.app",
    "azurestaticapps.net",
    "trafficmanager.net",
    "cloudapp.net",
];

/// The members of a proposal, in the order of the contract's table.
const MEMBERS: [&str; 9] = ["name", "address", "sent_as", "header_name", "prefix", "parameter_name", "user_name", "version_headers", "example"];
const EXAMPLE_MEMBERS: [&str; 3] = ["method", "path", "query_names"];
const SENT_AS: [&str; 5] = ["bearer", "basic", "basic_user", "header", "query"];
/// A member named so is the key's field (the scheme's own name for it), besides the parts of
/// [`curl::CREDENTIAL_NAME_PARTS`].
const KEY_FIELD_NAMES: [&str; 1] = ["value"];
/// A query name of the example: bytes.
const MAX_QUERY_NAME: usize = 32;
/// The example line in the form, "Example: " included, is never longer (so never cut).
const EXAMPLE_LINE_MAX: usize = 200;
const EXAMPLE_LABEL: &str = "Example: ";

/// The key in the parse-back's command: a key's shape (24 or more characters with digits),
/// built from a repeated pattern; it never leaves [`check`].
const PLACEHOLDER: &str = "Pq7wPq7wPq7wPq7wPq7wPq7wPq7w";

/// The enum and [`Refused::ALL`] from one list:
/// a refusal added to the enum is in `ALL` by construction, so the local address can never
/// pass its sentence as the generic answer by omission.
macro_rules! refusals {
    ($(#[$a:meta])* pub enum $name:ident { $($(#[$va:meta])* $v:ident,)* }) => {
        $(#[$a])*
        pub enum $name {
            $($(#[$va])* $v,)*
        }

        impl $name {
            /// Every refusal, in the enum's order (built from the enum's own list).
            pub const ALL: &'static [$name] = &[$($name::$v,)*];
        }
    };
}

refusals! {
    /// Why a proposal was refused. Each has a fixed sentence; none carries
    /// any text of the proposal. `Method`, `Query`, `Headers` and `Body` are the local address
    /// route's, `RateLimited` the app's count of the turn, `TurnedOff` the user
    /// setting's.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Refused {
        TooLarge,
        Members,
        /// A member named like a credential, or a value with a key's shape: the user's chat gets
        /// the key notice.
        HoldsKey,
        /// A piece-rule trip alone (an ordinary long word): the same answer, no notice.
        LooksLong,
        Name,
        Address,
        Host,
        CatcherHost,
        SentAs,
        VersionHeaders,
        Example,
        /// The parse-back failed with no rule above to name.
        Unreadable,
        Method,
        Query,
        Headers,
        Body,
        /// [`Refused::Headers`] where a header named like a credential held a key's shape that is
        /// not the request's own address token: the same code and sentence,
        /// byte for byte, so the agent learns nothing new; the user's chat gets the key notice.
        HeaderKey,
        /// The 11th proposal call of a turn, or a later one ([`RATE_LIMITED`]).
        RateLimited,
        TurnedOff,
    }
}

impl Refused {
    /// The sentence the agent gets, word for word from the contract.
    pub fn sentence(self) -> &'static str {
        match self {
            Refused::TooLarge => "the proposal is too large (at most 4 KiB); nothing was shown",
            Refused::Members => "a proposal has only these members: name, address, sent_as, header_name, prefix, parameter_name, user_name, version_headers, example; nothing was shown",
            Refused::HoldsKey | Refused::LooksLong => {
                "part of the proposal looks like a key (a long word, or letters mixed with digits). A proposal never holds a key: the user types it in Ferrum. Leave that part out (the example is optional); nothing was shown"
            }
            Refused::Name => "name must be lower-case letters, digits and -, start with a letter and have at most 32 characters; nothing was shown",
            Refused::Address => "address must be https://host or https://host/prefix: no user name, no query, no fragment, a prefix of at most three short segments; nothing was shown",
            Refused::Host => "a proposed address needs an ordinary host name in ASCII, at most 80 characters: no IP address, no international name. The user can type such an address in Ferrum himself; nothing was shown",
            Refused::CatcherHost => "Ferrum takes no proposal for that host: it receives requests for anyone; nothing was shown",
            Refused::SentAs => "sent_as is bearer, basic, basic_user, header or query; header needs header_name, query needs parameter_name, basic needs user_name; nothing was shown",
            Refused::VersionHeaders => "version_headers takes only headers named *-version with a date or a version number, or openai-beta; nothing was shown",
            Refused::Example => "example needs a method and a path that starts with /, and query names without values; a path segment or a query name has at most two words; nothing was shown",
            Refused::Unreadable => "Ferrum could not read the proposal safely; nothing was shown",
            Refused::Method => "a proposal is sent with POST; nothing was shown",
            Refused::Query => "a proposal takes no query; nothing was shown",
            Refused::Headers | Refused::HeaderKey => "send only Content-Type with a proposal; nothing was shown",
            Refused::Body => "a proposal is one JSON object; nothing was shown",
            Refused::RateLimited => RATE_LIMITED,
            Refused::TurnedOff => "the user turned key proposals off in Ferrum; nothing was shown",
        }
    }

    /// The error code of the answer.
    pub fn code(self) -> &'static str {
        match self {
            Refused::TooLarge => "too_large",
            Refused::Method => "not_allowed",
            Refused::Headers | Refused::HeaderKey => "bad_header",
            Refused::RateLimited => "rate_limited",
            Refused::TurnedOff => "denied",
            _ => "bad_request",
        }
    }

    /// Whether the user's chat gets the notice "part of it looked like a key": only
    /// for a credential's member name or a key's shape, never for a long word; and for a
    /// key's shape in a credential-named header of the request.
    pub fn key_notice(self) -> bool {
        matches!(self, Refused::HoldsKey | Refused::HeaderKey)
    }
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.sentence())
    }
}

impl std::error::Error for Refused {}

/// A proposal that passed [`check`]: the facts of a new quick key, none of them a key. Built
/// only by [`check`]; its `Debug` prints `Checked(..)`.
#[derive(Clone, PartialEq)]
pub struct Checked {
    name: String,
    base_url: String,
    host: String,
    port: Option<u16>,
    prefix: String,
    auth: Auth,
    user_name: Option<String>,
    fixed_headers: Vec<(String, String)>,
    example: Option<String>,
}

impl Checked {
    /// The key's name, exactly as proposed.
    pub fn name(&self) -> &str {
        &self.name
    }
    /// The base URL as the base URL rule reads it: `https://<host>[:<port>][<prefix>]`.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }
    /// The host in lower case.
    pub fn host(&self) -> &str {
        &self.host
    }
    /// The port, when it is not 443.
    pub fn port(&self) -> Option<u16> {
        self.port
    }
    /// The path prefix: empty, or `/a/b` without a trailing `/`.
    pub fn prefix(&self) -> &str {
        &self.prefix
    }
    /// How the key is sent, as the Add key form writes it (`basic_user`: an empty password
    /// field name).
    pub fn auth(&self) -> &Auth {
        &self.auth
    }
    /// The plain Basic user name (`basic` only).
    pub fn user_name(&self) -> Option<&str> {
        self.user_name.as_deref()
    }
    /// The version headers, names and values, in the proposal's order.
    pub fn fixed_headers(&self) -> &[(String, String)] {
        &self.fixed_headers
    }
    /// Ferrum's example line: `GET /prefix/path?name=…&…` (the form adds "Example: ").
    pub fn example(&self) -> Option<&str> {
        self.example.as_deref()
    }
}

impl fmt::Debug for Checked {
    /// Fixed: no fact of the proposal.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Checked(..)")
    }
}

/// Check a proposal (in this order): its size; its member names; every string
/// for a key's shape and for visible ASCII without white space; each member's rule; then the
/// parse-back rule.
pub fn check(args: &Map<String, Value>) -> Result<Checked, Refused> {
    if too_large(args) {
        return Err(Refused::TooLarge);
    }
    credential_members(args)?;
    for (k, v) in args {
        // the address is judged by its labels and segments, as a paste's is (a host whole is
        // no key)
        if any_key_shaped(v, 3, k != "address") {
            return Err(Refused::HoldsKey);
        }
    }
    // after the key scan: a key's shape under an unknown member is the key's refusal (and
    // notice); an unknown member with an ordinary value is the plain one
    members(args)?;
    for (k, v) in args {
        if !all_words(v, 3) {
            return Err(if k == "address" && authority_unclean(v) { Refused::Host } else { refusal_of(k) });
        }
    }

    let name = text(args, "name", Refused::Name)?.ok_or(Refused::Name)?;
    model::check_quick_name(name).map_err(|_| Refused::Name)?;
    let addr = address(text(args, "address", Refused::Address)?.ok_or(Refused::Address)?)?;

    let sent_as = text(args, "sent_as", Refused::SentAs)?.ok_or(Refused::SentAs)?;
    let mut user_name = None;
    let auth = match sent_as {
        "bearer" => Auth::Bearer { token: "token".into() },
        "basic" => {
            let u = text(args, "user_name", Refused::SentAs)?.ok_or(Refused::SentAs)?;
            user(u)?;
            user_name = Some(u.to_string());
            Auth::Basic { username: "username".into(), password: "password".into(), username_is_secret: false }
        }
        "basic_user" => Auth::Basic { username: "username".into(), password: String::new(), username_is_secret: true },
        "header" => {
            let h = text(args, "header_name", Refused::SentAs)?.ok_or(Refused::SentAs)?;
            if h.is_empty() || h.len() > MAX_HEADER_NAME || !h.bytes().all(model::header_name_byte) || !curl::storable_header(h) {
                return Err(Refused::SentAs);
            }
            let prefix = match text(args, "prefix", Refused::SentAs)? {
                Some(w) if curl::prefix_word_ok(w) => Some(format!("{w} ")),
                Some(_) => return Err(Refused::SentAs),
                None => None,
            };
            Auth::Header { header: h.to_string(), prefix, value: "value".into() }
        }
        "query" => {
            let p = text(args, "parameter_name", Refused::SentAs)?.ok_or(Refused::SentAs)?;
            if p.is_empty() || p.len() > MAX_PARAMETER_NAME || !p.bytes().all(model::query_param_byte) {
                return Err(Refused::SentAs);
            }
            if curl::pieces_suspicious(p) {
                return Err(Refused::LooksLong);
            }
            Auth::Query { param: p.to_string(), value: "value".into() }
        }
        _ => return Err(Refused::SentAs),
    };

    let header_name = match &auth {
        Auth::Header { header, .. } => Some(header.as_str()),
        _ => None,
    };
    let fixed_headers = version_headers(args.get("version_headers"), header_name)?;
    let param = match &auth {
        Auth::Query { param, .. } => Some(param.as_str()),
        _ => None,
    };
    let example = example(args.get("example"), &addr.prefix, param)?;

    let c = Checked { name: name.to_string(), base_url: addr.base_url, host: addr.host, port: addr.port, prefix: addr.prefix, auth, user_name, fixed_headers, example };
    parse_back(&c)?;
    Ok(c)
}

// ---------------------------------------------------------------------------------------
// The size, the member names, the strings.

/// A writer that counts down a byte budget and fails past it.
struct Budget(usize);

impl io::Write for Budget {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0 = self.0.checked_sub(buf.len()).ok_or_else(|| io::Error::other("over the budget"))?;
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Over [`MAX_ARGS_BYTES`] as compact JSON; writing stops at the bound.
fn too_large(args: &Map<String, Value>) -> bool {
    serde_json::to_writer(Budget(MAX_ARGS_BYTES), args).is_err()
}

/// A member named like a credential (or with a key's shape) is [`Refused::HoldsKey`];
/// the example's own members likewise.
fn credential_members(args: &Map<String, Value>) -> Result<(), Refused> {
    let example = match args.get("example") {
        Some(Value::Object(e)) => e.keys().filter(|k| !EXAMPLE_MEMBERS.contains(&k.as_str())).collect(),
        _ => Vec::new(),
    };
    let mut unknown = args.keys().filter(|k| !MEMBERS.contains(&k.as_str())).chain(example);
    if unknown.any(|k| credential_named(k)) {
        return Err(Refused::HoldsKey);
    }
    Ok(())
}

/// The member names, after [`credential_members`] and the key scan: another unknown one, or
/// one of another `sent_as`, is [`Refused::Members`]. The example's own members likewise.
fn members(args: &Map<String, Value>) -> Result<(), Refused> {
    let example: Vec<&String> = match args.get("example") {
        Some(Value::Object(e)) => e.keys().filter(|k| !EXAMPLE_MEMBERS.contains(&k.as_str())).collect(),
        _ => Vec::new(),
    };
    let unknown: Vec<&String> = args.keys().filter(|k| !MEMBERS.contains(&k.as_str())).chain(example).collect();
    if !unknown.is_empty() {
        return Err(Refused::Members);
    }
    // A member of another `sent_as` (an unknown `sent_as` is refused by its own rule).
    let own: &[&str] = match args.get("sent_as").and_then(Value::as_str) {
        Some("header") => &["header_name", "prefix"],
        Some("query") => &["parameter_name"],
        Some("basic") => &["user_name"],
        Some(s) if SENT_AS.contains(&s) => &[],
        _ => return Ok(()),
    };
    let foreign = ["header_name", "prefix", "parameter_name", "user_name"].iter().any(|m| args.contains_key(*m) && !own.contains(m));
    if foreign { Err(Refused::Members) } else { Ok(()) }
}

fn credential_named(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    curl::CREDENTIAL_NAME_PARTS.iter().any(|p| lower.contains(p)) || KEY_FIELD_NAMES.contains(&lower.as_str()) || key_shaped(name, true)
}

/// A key's shape ([`model::looks_like_key`]) in a piece of `s`: cut at white space and at
/// `; , = : & @ / ? # \`, each piece judged again cut at `.` and, when `dotted`, whole too.
pub(crate) fn key_shaped(s: &str, dotted: bool) -> bool {
    key_shaped_but(s, dotted, None)
}

/// [`key_shaped`], a piece equal to `skip` not judged (the request's own
/// address token in a header is no key of the user's).
pub(crate) fn key_shaped_but(s: &str, dotted: bool, skip: Option<&str>) -> bool {
    s.split(|c: char| c.is_whitespace() || matches!(c, ';' | ',' | '=' | ':' | '&' | '@' | '/' | '?' | '#' | '\\'))
        .filter(|p| skip != Some(*p))
        .any(|p| (dotted && model::looks_like_key(p)) || p.split('.').any(model::looks_like_key))
}

/// A key's shape in any string of `v` (object names included), `depth` levels down.
fn any_key_shaped(v: &Value, depth: u8, dotted: bool) -> bool {
    let Some(down) = depth.checked_sub(1) else { return false };
    match v {
        Value::String(s) => key_shaped(s, dotted),
        Value::Array(a) => a.iter().any(|x| any_key_shaped(x, down, dotted)),
        Value::Object(m) => m.iter().any(|(k, x)| key_shaped(k, dotted) || any_key_shaped(x, down, dotted)),
        _ => false,
    }
}

/// Visible ASCII without white space (`!` to `~`).
fn word(s: &str) -> bool {
    s.bytes().all(|b| b.is_ascii_graphic())
}

/// Every string of `v` (object names included) is a [`word`], `depth` levels down; deeper
/// values are no member's and are refused by the member's own rule.
fn all_words(v: &Value, depth: u8) -> bool {
    let Some(down) = depth.checked_sub(1) else { return true };
    match v {
        Value::String(s) => word(s),
        Value::Array(a) => a.iter().all(|x| all_words(x, down)),
        Value::Object(m) => m.iter().all(|(k, x)| word(k) && all_words(x, down)),
        _ => true,
    }
}

/// The address's text has a byte that is no [`word`]'s in its authority (`https://<here>/`).
fn authority_unclean(v: &Value) -> bool {
    let Some(rest) = v.as_str().and_then(|s| s.strip_prefix("https://")) else { return false };
    !word(rest.split('/').next().unwrap_or(""))
}

/// The refusal that names a member.
fn refusal_of(member: &str) -> Refused {
    match member {
        "name" => Refused::Name,
        "address" => Refused::Address,
        "version_headers" => Refused::VersionHeaders,
        "example" => Refused::Example,
        _ => Refused::SentAs,
    }
}

/// A string member: `None` when absent; another type is `wrong`.
fn text<'a>(args: &'a Map<String, Value>, member: &str, wrong: Refused) -> Result<Option<&'a str>, Refused> {
    match args.get(member) {
        None => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        Some(_) => Err(wrong),
    }
}

// ---------------------------------------------------------------------------------------
// The members' rules.

struct Address {
    base_url: String,
    host: String,
    port: Option<u16>,
    prefix: String,
}

/// The address rule: `https://` exactly, a host name in ASCII of 2 to 6 labels and at most 80 bytes
/// (no IP address in any spelling, no `xn--` label), an optional port, a short prefix that
/// passes the piece rule, no catcher or webhook host.
fn address(text: &str) -> Result<Address, Refused> {
    if text.len() > MAX_ADDRESS {
        return Err(Refused::Address);
    }
    let rest = text.strip_prefix("https://").ok_or(Refused::Address)?;
    if text.contains(['?', '#', '\\', '%', '@']) {
        return Err(Refused::Address);
    }
    let (authority, path) = match rest.find('/') {
        Some(i) => (rest.get(..i).unwrap_or(""), rest.get(i..).unwrap_or("")),
        None => (rest, ""),
    };
    if !word(authority) || authority.contains(['[', ']']) {
        return Err(Refused::Host);
    }
    if authority.is_empty() || !word(path) {
        return Err(Refused::Address);
    }
    let (host_text, port) = match authority.split_once(':') {
        Some((h, p)) => (h, Some(port_of(p).ok_or(Refused::Address)?)),
        None => (authority, None),
    };
    if host_text.len() > MAX_HOST {
        return Err(Refused::Host);
    }
    let host = host_text.to_ascii_lowercase();
    if !host_name(&host) {
        return Err(Refused::Host);
    }
    let base = url::parse_base(text, false).map_err(|_| Refused::Address)?;
    if !base.is_https() || base.host() != host {
        return Err(Refused::Host);
    }
    if base.port() != port.filter(|p| *p != 443) {
        return Err(Refused::Address);
    }
    let prefix = base.prefix().to_string();
    let segments = prefix.split('/').skip(1);
    let segment_ok = |s: &str| !s.is_empty() && s != "." && s != ".." && s.bytes().all(path_byte);
    if prefix.len() > MAX_PREFIX || segments.clone().count() > MAX_PREFIX_SEGMENTS || !segments.clone().all(segment_ok) {
        return Err(Refused::Address);
    }
    if curl::pieces_suspicious(&prefix) {
        return Err(Refused::LooksLong);
    }
    if catcher(&host) || curl::webhook(&host, if prefix.is_empty() { "/" } else { &prefix }) {
        return Err(Refused::CatcherHost);
    }
    Ok(Address { base_url: base.as_url(), host, port: base.port(), prefix })
}

/// `1` to `65535`, digits only, as written (no leading zero).
fn port_of(p: &str) -> Option<u16> {
    if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) || p.starts_with('0') {
        return None;
    }
    p.parse::<u16>().ok().filter(|n| *n != 0)
}

/// A lower-case ASCII host name: 2 to [`MAX_HOST_LABELS`] labels of `[a-z0-9-]`, none empty,
/// none starting or ending with `-`, none starting `xn--`, the last not all digits and not `localhost`.
fn host_name(host: &str) -> bool {
    let labels = host.split('.');
    let count = labels.clone().count();
    let label_ok = |l: &str| {
        !l.is_empty()
            && l.len() <= 63
            && l.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            && !l.starts_with('-')
            && !l.ends_with('-')
            && !l.starts_with("xn--")
    };
    let last_numeric = host.rsplit('.').next().is_some_and(|l| l.bytes().all(|b| b.is_ascii_digit()));
    // `localhost` and every name under it is the machine itself (RFC 6761)
    let loopback = host.rsplit('.').next() == Some("localhost");
    (2..=MAX_HOST_LABELS).contains(&count) && labels.clone().all(label_ok) && !last_numeric && !loopback
}

/// A byte of a prefix or example path segment: `[A-Za-z0-9._~-]`.
fn path_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'~' | b'-')
}

/// One of [`CATCHER_HOSTS`] or a name under it.
fn catcher(host: &str) -> bool {
    CATCHER_HOSTS.iter().any(|h| host == *h || host.strip_suffix(h).is_some_and(|r| r.ends_with('.')))
}

/// The Basic user name: `[A-Za-z0-9._@+-]`, 1 to [`MAX_USER_NAME`]; the piece rule.
fn user(u: &str) -> Result<(), Refused> {
    let byte = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'@' | b'+' | b'-');
    if u.is_empty() || u.len() > MAX_USER_NAME || !u.bytes().all(byte) {
        return Err(Refused::SentAs);
    }
    if curl::pieces_suspicious(u) {
        return Err(Refused::LooksLong);
    }
    Ok(())
}

/// At most [`MAX_VERSION_HEADERS`] headers of the paste's fixed-header rule
/// ([`curl::allow_listed`], [`curl::version_value`]); a name of at most
/// [`MAX_VERSION_NAME`] bytes and [`MAX_VERSION_NAME_WORDS`] words, never a credential's;
/// names compared without case, none twice, none the key's header.
fn version_headers(v: Option<&Value>, header_name: Option<&str>) -> Result<Vec<(String, String)>, Refused> {
    let m = match v {
        None => return Ok(Vec::new()),
        Some(Value::Object(m)) => m,
        Some(_) => return Err(Refused::VersionHeaders),
    };
    if m.len() > MAX_VERSION_HEADERS {
        return Err(Refused::VersionHeaders);
    }
    let mut seen: Vec<String> = header_name.map(str::to_ascii_lowercase).into_iter().collect();
    let mut out = Vec::new();
    for (name, value) in m {
        let lower = name.to_ascii_lowercase();
        let words = name.split('-');
        let name_ok = !name.is_empty()
            && name.len() <= MAX_VERSION_NAME
            && name.bytes().all(model::header_name_byte)
            && words.clone().count() <= MAX_VERSION_NAME_WORDS
            && words.clone().all(|w| !w.is_empty())
            && curl::allow_listed(&lower)
            && !curl::CREDENTIAL_NAME_PARTS.iter().any(|p| lower.contains(p))
            && !seen.contains(&lower);
        let value = value.as_str().ok_or(Refused::VersionHeaders)?;
        let value_ok = !value.is_empty() && value.len() <= MAX_VERSION_NAME && word(value) && !value.contains('\'') && curl::version_value(&lower, value);
        if !name_ok || !value_ok {
            return Err(Refused::VersionHeaders);
        }
        seen.push(lower);
        out.push((name.clone(), value.to_string()));
    }
    Ok(out)
}

/// The example: a method of [`model::METHODS`], a path of at most [`MAX_EXAMPLE_SEGMENTS`]
/// segments of `[A-Za-z0-9._~-]`, query names of `[A-Za-z0-9_.-]` that are no credential's,
/// each segment and name of at most [`MAX_EXAMPLE_WORDS`] [`words`];
/// the line Ferrum writes from it (`GET /prefix/path?name=…`), never longer than the form shows.
fn example(v: Option<&Value>, prefix: &str, param: Option<&str>) -> Result<Option<String>, Refused> {
    let e = match v {
        None => return Ok(None),
        Some(Value::Object(e)) => e,
        Some(_) => return Err(Refused::Example),
    };
    let method = text(e, "method", Refused::Example)?.filter(|m| model::METHODS.contains(m)).ok_or(Refused::Example)?;
    let path = text(e, "path", Refused::Example)?.ok_or(Refused::Example)?;
    let segments = path.strip_prefix('/').ok_or(Refused::Example)?;
    let segment_ok = |s: &str| !s.is_empty() && s.len() <= MAX_SEGMENT && s != "." && s != ".." && s.bytes().all(path_byte) && words(s) <= MAX_EXAMPLE_WORDS;
    let path_ok = path.len() <= MAX_EXAMPLE_PATH && (segments.is_empty() || (segments.split('/').count() <= MAX_EXAMPLE_SEGMENTS && segments.split('/').all(segment_ok)));
    if !path_ok {
        return Err(Refused::Example);
    }
    let names: Vec<&str> = match e.get("query_names") {
        None => Vec::new(),
        Some(Value::Array(a)) if a.len() <= MAX_QUERY_NAMES => a.iter().map(Value::as_str).collect::<Option<Vec<&str>>>().ok_or(Refused::Example)?,
        Some(_) => return Err(Refused::Example),
    };
    for n in &names {
        let ok = !n.is_empty() && n.len() <= MAX_QUERY_NAME && n.bytes().all(model::query_param_byte) && !credential_word(n) && Some(*n) != param && words(n) <= MAX_EXAMPLE_WORDS;
        if !ok {
            return Err(Refused::Example);
        }
    }
    if curl::pieces_suspicious(path) || names.iter().any(|n| curl::pieces_suspicious(n)) {
        return Err(Refused::LooksLong);
    }
    let mut line = format!("{method} {prefix}{path}");
    if !names.is_empty() {
        line.push('?');
        line.push_str(&names.iter().map(|n| format!("{n}=\u{2026}")).collect::<Vec<_>>().join("&"));
    }
    if EXAMPLE_LABEL.len().saturating_add(line.chars().count()) > EXAMPLE_LINE_MAX {
        return Err(Refused::Example);
    }
    Ok(Some(line))
}

/// The words of `s`: runs of two or more ASCII letters, cut at every other
/// byte (`-`, `_`, `.`, `~`, a digit) and before a capital that follows a small letter
/// (`maxResults` is two words). A single letter is no word (`a_b-c`, `v1`).
fn words(s: &str) -> usize {
    let mut count = 0usize;
    let mut run = 0usize;
    let mut prev_small = false;
    for b in s.bytes() {
        let hump = b.is_ascii_uppercase() && prev_small;
        if !b.is_ascii_alphabetic() || hump {
            if run >= 2 {
                count = count.saturating_add(1);
            }
            run = 0;
        }
        if b.is_ascii_alphabetic() {
            run = run.saturating_add(1);
        }
        prev_small = b.is_ascii_lowercase();
    }
    if run >= 2 {
        count = count.saturating_add(1);
    }
    count
}

/// A query name that is a credential's: a word of it (between `_ - .`) is one of
/// [`curl::CREDENTIAL_NAME_PARTS`], or it holds one of five or more letters (`accesstoken`),
/// so `author`, `keyword` and `assignee` stay names.
fn credential_word(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.split(['_', '-', '.']).any(|w| curl::CREDENTIAL_NAME_PARTS.contains(&w)) || curl::CREDENTIAL_NAME_PARTS.iter().any(|p| p.len() >= 5 && lower.contains(p))
}

// ---------------------------------------------------------------------------------------
// The parse-back rule.

/// The bytes a value may have inside the command's single quotes.
fn quotable(s: &str) -> bool {
    s.bytes().all(|b| b.is_ascii_graphic() && b != b'\'')
}

/// The proposal as the `curl` command it stands for, the key as [`PLACEHOLDER`]: `curl -X
/// <METHOD> '<origin><path>?<name>=x…' -H '<name>: <value>'…`. Without an example, a `GET` of
/// the prefix (or `/`). Every member was limited to bytes that need no quoting; a byte that
/// would need it gives an empty text, which the parser refuses.
pub(crate) fn as_curl(c: &Checked) -> String {
    let cmd = write_curl(c);
    debug_assert!(cmd.is_some(), "a member outside the quoting rule");
    cmd.unwrap_or_default()
}

fn write_curl(c: &Checked) -> Option<String> {
    let origin = c.base_url.strip_suffix(c.prefix.as_str())?;
    let (method, path, names): (&str, &str, Vec<&str>) = match &c.example {
        Some(line) => {
            let (method, rest) = line.split_once(' ')?;
            let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
            let names = query.split('&').filter(|q| !q.is_empty()).map(|q| q.strip_suffix("=\u{2026}")).collect::<Option<Vec<&str>>>()?;
            (method, path, names)
        }
        None => ("GET", if c.prefix.is_empty() { "/" } else { c.prefix.as_str() }, Vec::new()),
    };
    let mut query: Vec<String> = Vec::new();
    let mut flags: Vec<String> = Vec::new();
    let mut pieces: Vec<&str> = vec![origin, method, path];
    match &c.auth {
        Auth::Bearer { .. } => flags.push(format!("-H 'Authorization: Bearer {PLACEHOLDER}'")),
        Auth::Basic { username_is_secret: false, .. } => {
            let u = c.user_name.as_deref()?;
            pieces.push(u);
            flags.push(format!("-u '{u}:{PLACEHOLDER}'"));
        }
        Auth::Basic { username_is_secret: true, .. } => flags.push(format!("-u '{PLACEHOLDER}:'")),
        Auth::Header { header, prefix, .. } => {
            let word = prefix.as_deref().unwrap_or("");
            pieces.extend([header.as_str(), word.trim_end_matches(' ')]);
            flags.push(format!("-H '{header}: {word}{PLACEHOLDER}'"));
        }
        Auth::Query { param, .. } => {
            pieces.push(param);
            query.push(format!("{param}={PLACEHOLDER}"));
        }
        Auth::None => return None,
    }
    for n in &names {
        pieces.push(n);
        query.push(format!("{n}=x"));
    }
    for (n, v) in &c.fixed_headers {
        pieces.extend([n.as_str(), v.as_str()]);
        flags.push(format!("-H '{n}: {v}'"));
    }
    if !pieces.iter().all(|p| quotable(p)) {
        return None;
    }
    let mut url = format!("{origin}{path}");
    if !query.is_empty() {
        url.push('?');
        url.push_str(&query.join("&"));
    }
    Some(format!("curl -X {method} '{url}' {}", flags.join(" ")))
}

/// The parser's further key is a key (the user's notice) unless a fact has no key's shape and
/// the proposal without its version headers has no further key: then a version header's long
/// value (20 bytes or more with `=` or `,`) alone tripped the parser, an ordinary long word.
fn holds_key(c: &Checked) -> bool {
    let shaped = |t: &str| key_shaped(t, true);
    if shaped(&c.name) || shaped(&c.prefix) || c.user_name.as_deref().is_some_and(shaped) || c.example.as_deref().is_some_and(shaped) || c.fixed_headers.iter().any(|(n, v)| shaped(n) || shaped(v)) {
        return true;
    }
    let bare = Checked { fixed_headers: Vec::new(), ..c.clone() };
    c.fixed_headers.is_empty() || !matches!(curl::parse(&as_curl(&bare)), Ok(p) if !p.more_keys)
}

/// [`curl::parse`] of [`as_curl`] must give back exactly the proposed facts: the origin, the
/// scheme (field names included), the one key, the plain user name, the version headers, no
/// further key, no dropped header, no key in the path, and (when one was proposed) the
/// example line. A further key is [`Refused::HoldsKey`], a key in the path
/// [`Refused::LooksLong`], another difference [`Refused::Unreadable`]. A parser error is the
/// address's when the bare proposal (bearer, no version headers, no example) fails too.
fn parse_back(c: &Checked) -> Result<(), Refused> {
    let p = match curl::parse(&as_curl(c)) {
        Ok(p) => p,
        Err(_) => {
            let bare = Checked { auth: Auth::Bearer { token: "token".into() }, user_name: None, fixed_headers: Vec::new(), example: None, ..c.clone() };
            return Err(if curl::parse(&as_curl(&bare)).is_ok() { Refused::Unreadable } else { Refused::Address });
        }
    };
    if p.more_keys {
        // The user's key notice only for what looks like a key: a key's shape in a fact,
        // or a query name that names a credential. Another trip (a version header's long value
        // with `=` or `,`) is an ordinary long word.
        return Err(if holds_key(c) { Refused::HoldsKey } else { Refused::LooksLong });
    }
    if p.path_key {
        return Err(Refused::LooksLong);
    }
    // The parser's names for the key and its Basic form: a lone user name keeps the default
    // password field name there; the form writes it empty.
    let (want_auth, key_field) = match &c.auth {
        Auth::Bearer { .. } => (c.auth.clone(), "token"),
        Auth::Basic { username_is_secret: false, .. } => (c.auth.clone(), "password"),
        Auth::Basic { username, username_is_secret: true, .. } => (Auth::Basic { username: username.clone(), password: "password".into(), username_is_secret: true }, "username"),
        Auth::Header { .. } | Auth::Query { .. } => (c.auth.clone(), "value"),
        Auth::None => return Err(Refused::Unreadable),
    };
    let one_key = matches!(p.secrets.as_slice(), [(field, v)] if field == key_field && v.expose() == PLACEHOLDER);
    let plain = match &c.user_name {
        Some(u) => p.plain.len() == 1 && p.plain.get("username") == Some(u),
        None => p.plain.is_empty(),
    };
    let origin = c.base_url.strip_suffix(c.prefix.as_str()).unwrap_or("");
    let same = p.base_url == origin
        && p.auth == want_auth
        && one_key
        && plain
        && p.fixed_headers == c.fixed_headers
        && !p.dropped_headers
        && (c.example.is_none() || p.example == c.example);
    if same { Ok(()) } else { Err(Refused::Unreadable) }
}

// ---------------------------------------------------------------------------------------
// Host facts for the form (computed in the app from the user's own keys; never the agent's
// answer).

/// The longest of [`SHARED_SUFFIXES`] that `host` ends with after a dot (a name under it; the
/// ending alone is none).
pub fn shared_suffix(host: &str) -> Option<&'static str> {
    SHARED_SUFFIXES
        .iter()
        .filter(|s| host.strip_suffix(**s).is_some_and(|r| r.len() > 1 && r.ends_with('.')))
        .max_by_key(|s| s.len())
        .copied()
}

/// The two differ and share their last two or more labels.
pub fn same_ending(a: &str, b: &str) -> bool {
    a != b && a.rsplit('.').zip(b.rsplit('.')).take_while(|(x, y)| x == y).count() >= 2
}

/// The two differ (both 6 bytes or more), and are equal after folding look-alike letters
/// (`rn`→`m`, `vv`→`w`, `cl`→`d`, `0`→`o`, `1` / `i` / `l`→`l`), or are at most two edits
/// apart (insert, delete, replace), or one is the other with a label, or a hyphenated word
/// of one label, added or removed.
pub fn close_host(a: &str, b: &str) -> bool {
    if a.len() < 6 || b.len() < 6 {
        return false;
    }
    let (a, b) = (a.to_ascii_lowercase(), b.to_ascii_lowercase());
    if a == b {
        return false;
    }
    let la: Vec<&str> = a.split('.').collect();
    let lb: Vec<&str> = b.split('.').collect();
    let word_added = la.len() == lb.len() && {
        let diff: Vec<(&&str, &&str)> = la.iter().zip(lb.iter()).filter(|(x, y)| x != y).collect();
        matches!(diff.as_slice(), [(x, y)] if one_more(&x.split('-').collect::<Vec<_>>(), &y.split('-').collect::<Vec<_>>()))
    };
    fold(&a) == fold(&b) || within(a.as_bytes(), b.as_bytes(), 2) || one_more(&la, &lb) || word_added
}

/// The two differ, and one starts with the other or they are at most two edits apart.
pub fn close_name(a: &str, b: &str) -> bool {
    !a.is_empty() && !b.is_empty() && a != b && (a.starts_with(b) || b.starts_with(a) || within(a.as_bytes(), b.as_bytes(), 2))
}

fn fold(s: &str) -> String {
    let single: String = s.chars().map(|c| match c {
        '0' => 'o',
        '1' | 'i' | 'l' => 'l',
        c => c,
    }).collect();
    single.replace("rn", "m").replace("vv", "w").replace("cl", "d")
}

/// At most `k` edits apart (insert, delete, replace); `k` is small, so linear in the length.
fn within(a: &[u8], b: &[u8], k: u8) -> bool {
    let n = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let (a, b) = (a.get(n..).unwrap_or(&[]), b.get(n..).unwrap_or(&[]));
    if a.is_empty() || b.is_empty() {
        return a.len().max(b.len()) <= usize::from(k);
    }
    let Some(k) = k.checked_sub(1) else { return false };
    let (ra, rb) = (a.get(1..).unwrap_or(&[]), b.get(1..).unwrap_or(&[]));
    within(ra, rb, k) || within(ra, b, k) || within(a, rb, k)
}

/// One list is the other with one item added.
fn one_more<T: PartialEq>(x: &[T], y: &[T]) -> bool {
    let (long, short) = if x.len() > y.len() { (x, y) } else { (y, x) };
    if short.len().checked_add(1) != Some(long.len()) {
        return false;
    }
    let head = long.iter().zip(short).take_while(|(p, q)| p == q).count();
    let tail = long.iter().rev().zip(short.iter().rev()).take_while(|(p, q)| p == q).count();
    head.saturating_add(tail) >= short.len()
}
